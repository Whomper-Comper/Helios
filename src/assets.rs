//! Secure raster-only branding asset validation, sanitization, and SQLite storage.
//!
//! Defenses:
//! - Strict slot allowlist (`header-logo`, `hero-emblem`, `favicon`)
//! - Hard safety byte limit (`50 MiB`) and pixel-bomb dimension cap (`2048 × 2048`)
//! - Magic-byte format detection allowing only PNG, JPEG, WebP, and GIF (SVG blocked)
//! - Full bitmap decode, proportional resize, and clean PNG re-encode (strips EXIF/XMP/polyglots)
//! - Animated WebP preservation for `header-logo` and `hero-emblem` via strict RIFF chunk allowlist
//!   (strips EXIF/XMP/ICCP/unknown/trailing bytes, validates VP8X/ANIM/ANMF bounds and frame count)

use std::io::Cursor;

use chrono::Utc;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageFormat, ImageReader, RgbaImage};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};

pub const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024; // 50 MiB transport/OOM safety ceiling
pub const MAX_INPUT_DIMENSION: u32 = 2048;
pub const MAX_ANIMATION_FRAMES: usize = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetSlot {
    HeaderLogo,
    HeroEmblem,
    Favicon,
}

impl AssetSlot {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "header-logo" => Some(Self::HeaderLogo),
            "hero-emblem" => Some(Self::HeroEmblem),
            "favicon" => Some(Self::Favicon),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::HeaderLogo => "header-logo",
            Self::HeroEmblem => "hero-emblem",
            Self::Favicon => "favicon",
        }
    }

    pub fn max_bounds(self) -> (u32, u32) {
        match self {
            Self::HeaderLogo => (256, 128),
            Self::HeroEmblem => (512, 512),
            Self::Favicon => (64, 64),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SanitizedAsset {
    pub slot: AssetSlot,
    pub content_type: &'static str,
    pub data: Vec<u8>,
    pub sha256: String,
    pub width: u32,
    pub height: u32,
    pub byte_size: usize,
}

#[derive(Debug, Clone)]
pub struct StoredAsset {
    pub content_type: String,
    pub data: Vec<u8>,
    pub sha256: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetMetadata {
    pub slot: String,
    pub url: String,
    pub content_type: String,
    pub sha256: String,
    pub width: i64,
    pub height: i64,
    pub byte_size: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetSlotsMetadata {
    pub header_logo: Option<AssetMetadata>,
    pub hero_emblem: Option<AssetMetadata>,
    pub favicon: Option<AssetMetadata>,
}

/// Validate magic bytes, enforce byte & dimension bounds, decode pixels, resize,
/// and re-encode as a clean PNG stripping all metadata and trailing payloads.
pub fn validate_and_reencode(slot: AssetSlot, raw: &[u8]) -> Result<SanitizedAsset, String> {
    if raw.is_empty() {
        return Err("Uploaded file is empty.".to_string());
    }
    if raw.len() > MAX_UPLOAD_BYTES {
        return Err("File exceeds the 50 MB server safety limit.".to_string());
    }

    // Explicitly explain why SVG / HTML-like uploads are blocked.
    let head = &raw[..raw.len().min(256)];
    let head_lower = String::from_utf8_lossy(head).to_ascii_lowercase();
    if head_lower.contains("<svg") || head_lower.contains("<?xml") || head_lower.contains("<html") {
        return Err(
            "SVG and HTML files are blocked for security. Upload a PNG, JPEG, WebP, or GIF image."
                .to_string(),
        );
    }

    let format = image::guess_format(raw).map_err(|_| {
        "Unsupported image format. Upload a valid PNG, JPEG, WebP, or GIF file.".to_string()
    })?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        return Err(
            "Unsupported image format. Only PNG, JPEG, WebP, and GIF images are allowed."
                .to_string(),
        );
    }

    // Inspect header dimensions before decoding to reject decompression bombs.
    let dims = ImageReader::with_format(Cursor::new(raw), format)
        .into_dimensions()
        .map_err(|_| "Could not read image dimensions. The file may be corrupted.".to_string())?;
    if dims.0 == 0 || dims.1 == 0 || dims.0 > MAX_INPUT_DIMENSION || dims.1 > MAX_INPUT_DIMENSION {
        return Err(format!(
            "Image dimensions ({}x{}) exceed the allowed maximum of {MAX_INPUT_DIMENSION}x{MAX_INPUT_DIMENSION}.",
            dims.0, dims.1
        ));
    }

    // Preserve animated WebP for logo and hero emblem slots after strict chunk sanitization.
    if format == ImageFormat::WebP
        && matches!(slot, AssetSlot::HeaderLogo | AssetSlot::HeroEmblem)
        && let Some((encoded, out_w, out_h)) = sanitize_animated_webp(raw)?
    {
        // Confirm the sanitized stream can still be decoded by the WebP decoder.
        ImageReader::with_format(Cursor::new(&encoded), ImageFormat::WebP)
            .into_dimensions()
            .map_err(|_| "Animated WebP header could not be verified.".to_string())?;
        let mut hasher = Sha256::new();
        hasher.update(&encoded);
        let sha256 = hex::encode(hasher.finalize());
        let byte_size = encoded.len();
        return Ok(SanitizedAsset {
            slot,
            content_type: "image/webp",
            data: encoded,
            sha256,
            width: out_w,
            height: out_h,
            byte_size,
        });
    }

    let mut img = ImageReader::with_format(Cursor::new(raw), format)
        .decode()
        .map_err(|_| "Could not decode image data. The file may be corrupted.".to_string())?;

    let (max_w, max_h) = slot.max_bounds();
    if slot == AssetSlot::Favicon {
        let resized = img.resize(max_w, max_h, FilterType::Lanczos3);
        let (rw, rh) = resized.dimensions();
        let mut canvas = RgbaImage::new(max_w, max_h);
        let ox = (max_w.saturating_sub(rw)) / 2;
        let oy = (max_h.saturating_sub(rh)) / 2;
        image::imageops::overlay(&mut canvas, &resized.to_rgba8(), ox.into(), oy.into());
        img = DynamicImage::ImageRgba8(canvas);
    } else if img.width() > max_w || img.height() > max_h {
        img = img.resize(max_w, max_h, FilterType::Lanczos3);
    }

    let (out_w, out_h) = img.dimensions();
    let mut encoded = Vec::new();
    img.write_to(&mut Cursor::new(&mut encoded), ImageFormat::Png)
        .map_err(|_| "Failed to re-encode sanitized image.".to_string())?;

    let mut hasher = Sha256::new();
    hasher.update(&encoded);
    let sha256 = hex::encode(hasher.finalize());
    let byte_size = encoded.len();

    Ok(SanitizedAsset {
        slot,
        content_type: "image/png",
        data: encoded,
        sha256,
        width: out_w,
        height: out_h,
        byte_size,
    })
}

fn read_u24_le(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
}

fn push_riff_chunk(out: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]) -> Result<(), String> {
    let size = u32::try_from(payload.len())
        .map_err(|_| "WebP chunk exceeds supported size.".to_string())?;
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
    Ok(())
}

/// Inspect a WebP RIFF container. Returns `Ok(None)` for static WebP files so they
/// continue through the normal resize + PNG re-encode path. For animated WebP files,
/// validates VP8X/ANIM/ANMF bounds and rewrites a clean RIFF stream containing only
/// safe image/animation chunks (stripping EXIF, XMP, ICCP, unknown chunks, and trailing bytes).
fn sanitize_animated_webp(raw: &[u8]) -> Result<Option<(Vec<u8>, u32, u32)>, String> {
    if raw.len() < 12 || &raw[0..4] != b"RIFF" || &raw[8..12] != b"WEBP" {
        return Err("Invalid WebP RIFF header.".to_string());
    }
    let riff_size = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
    if riff_size < 4 {
        return Err("Invalid WebP RIFF size.".to_string());
    }
    let riff_end = 8usize
        .checked_add(riff_size)
        .filter(|&end| end <= raw.len())
        .ok_or_else(|| "Truncated WebP RIFF payload.".to_string())?;

    let mut pos = 12usize;
    let mut is_animated = false;
    let mut canvas_w = 0u32;
    let mut canvas_h = 0u32;
    let mut has_anim = false;
    let mut frame_count = 0usize;
    let mut body = Vec::new();

    while pos < riff_end {
        if riff_end - pos < 8 {
            return Err("Malformed WebP chunk header.".to_string());
        }
        let fourcc: [u8; 4] = raw[pos..pos + 4]
            .try_into()
            .map_err(|_| "Malformed WebP chunk tag.".to_string())?;
        let chunk_size =
            u32::from_le_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]) as usize;
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(chunk_size)
            .filter(|&e| e <= riff_end)
            .ok_or_else(|| "Truncated WebP chunk payload.".to_string())?;
        let pad = chunk_size & 1;
        let next = data_end
            .checked_add(pad)
            .filter(|&e| e <= riff_end)
            .ok_or_else(|| "Truncated WebP chunk padding.".to_string())?;
        let payload = &raw[data_start..data_end];

        match &fourcc {
            b"VP8X" => {
                if payload.len() != 10 {
                    return Err("Malformed WebP VP8X chunk.".to_string());
                }
                let flags = payload[0];
                is_animated = (flags & 0x02) != 0;
                if !is_animated {
                    return Ok(None);
                }
                canvas_w = read_u24_le(&payload[4..7]) + 1;
                canvas_h = read_u24_le(&payload[7..10]) + 1;
                if canvas_w == 0
                    || canvas_h == 0
                    || canvas_w > MAX_INPUT_DIMENSION
                    || canvas_h > MAX_INPUT_DIMENSION
                {
                    return Err(format!(
                        "Animated WebP dimensions ({canvas_w}x{canvas_h}) exceed maximum {MAX_INPUT_DIMENSION}x{MAX_INPUT_DIMENSION}."
                    ));
                }
                let mut clean_vp8x = payload.to_vec();
                // Clear EXIF (0x04), XMP (0x08), and ICCP (0x20) metadata flags.
                clean_vp8x[0] &= !(0x04 | 0x08 | 0x20);
                push_riff_chunk(&mut body, &fourcc, &clean_vp8x)?;
            }
            b"ANIM" if is_animated => {
                if payload.len() != 6 {
                    return Err("Malformed WebP ANIM chunk.".to_string());
                }
                has_anim = true;
                push_riff_chunk(&mut body, &fourcc, payload)?;
            }
            b"ANMF" if is_animated => {
                if payload.len() < 16 {
                    return Err("Malformed WebP ANMF chunk.".to_string());
                }
                frame_count += 1;
                if frame_count > MAX_ANIMATION_FRAMES {
                    return Err(format!(
                        "Animated WebP exceeds maximum of {MAX_ANIMATION_FRAMES} frames."
                    ));
                }
                let fx = read_u24_le(&payload[0..3]).saturating_mul(2);
                let fy = read_u24_le(&payload[3..6]).saturating_mul(2);
                let fw = read_u24_le(&payload[6..9]) + 1;
                let fh = read_u24_le(&payload[9..12]) + 1;
                if fx.checked_add(fw).is_none_or(|x| x > canvas_w)
                    || fy.checked_add(fh).is_none_or(|y| y > canvas_h)
                {
                    return Err("Animated WebP frame bounds exceed canvas size.".to_string());
                }
                // Rebuild ANMF subchunks keeping only safe image payloads (ALPH, VP8 , VP8L).
                let mut clean_anmf = Vec::with_capacity(payload.len());
                clean_anmf.extend_from_slice(&payload[..16]);
                let mut sp = 16usize;
                let mut has_frame_data = false;
                while sp < payload.len() {
                    if payload.len() - sp < 8 {
                        return Err("Malformed WebP ANMF subchunk header.".to_string());
                    }
                    let sfcc: [u8; 4] = payload[sp..sp + 4]
                        .try_into()
                        .map_err(|_| "Malformed WebP ANMF subchunk tag.".to_string())?;
                    let ssize = u32::from_le_bytes([
                        payload[sp + 4],
                        payload[sp + 5],
                        payload[sp + 6],
                        payload[sp + 7],
                    ]) as usize;
                    let s_start = sp + 8;
                    let s_end = s_start
                        .checked_add(ssize)
                        .filter(|&e| e <= payload.len())
                        .ok_or_else(|| "Truncated WebP ANMF subchunk.".to_string())?;
                    let s_next = s_end
                        .checked_add(ssize & 1)
                        .filter(|&e| e <= payload.len())
                        .ok_or_else(|| "Truncated WebP ANMF subchunk padding.".to_string())?;
                    match &sfcc {
                        b"ALPH" => {
                            push_riff_chunk(&mut clean_anmf, &sfcc, &payload[s_start..s_end])?
                        }
                        b"VP8 " | b"VP8L" => {
                            has_frame_data = true;
                            push_riff_chunk(&mut clean_anmf, &sfcc, &payload[s_start..s_end])?;
                        }
                        _ => {}
                    }
                    sp = s_next;
                }
                if !has_frame_data {
                    return Err("Animated WebP frame is missing image data.".to_string());
                }
                push_riff_chunk(&mut body, &fourcc, &clean_anmf)?;
            }
            b"VP8 " | b"VP8L" | b"ALPH" if is_animated => {
                push_riff_chunk(&mut body, &fourcc, payload)?;
            }
            // Drop EXIF, XMP , ICCP, and unknown chunks.
            _ => {}
        }

        pos = next;
    }

    if !is_animated {
        return Ok(None);
    }
    if !has_anim || frame_count == 0 {
        return Err("Animated WebP is missing ANIM or frame data.".to_string());
    }

    let total_size = u32::try_from(4 + body.len())
        .map_err(|_| "Animated WebP exceeds RIFF size limit.".to_string())?;
    let mut out = Vec::with_capacity(12 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&total_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&body);
    Ok(Some((out, canvas_w, canvas_h)))
}

pub async fn upsert_asset(
    pool: &SqlitePool,
    asset: &SanitizedAsset,
) -> Result<AssetMetadata, sqlx::Error> {
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let slot_str = asset.slot.as_str();
    let byte_size = asset.byte_size as i64;
    let width = asset.width as i64;
    let height = asset.height as i64;

    sqlx::query(
        r#"
        INSERT INTO site_assets (slot, content_type, data, sha256, width, height, byte_size, updated_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        ON CONFLICT(slot) DO UPDATE SET
            content_type = excluded.content_type,
            data = excluded.data,
            sha256 = excluded.sha256,
            width = excluded.width,
            height = excluded.height,
            byte_size = excluded.byte_size,
            updated_at = excluded.updated_at
        "#,
    )
    .bind(slot_str)
    .bind(asset.content_type)
    .bind(&asset.data)
    .bind(&asset.sha256)
    .bind(width)
    .bind(height)
    .bind(byte_size)
    .bind(&now)
    .execute(pool)
    .await?;

    Ok(AssetMetadata {
        slot: slot_str.to_string(),
        url: format!("/api/assets/{slot_str}?v={}", &asset.sha256[..12]),
        content_type: asset.content_type.to_string(),
        sha256: asset.sha256.clone(),
        width,
        height,
        byte_size,
        updated_at: now,
    })
}

pub async fn get_asset(
    pool: &SqlitePool,
    slot: AssetSlot,
) -> Result<Option<StoredAsset>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT content_type, data, sha256, updated_at FROM site_assets WHERE slot = ?1",
    )
    .bind(slot.as_str())
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| StoredAsset {
        content_type: r.get("content_type"),
        data: r.get("data"),
        sha256: r.get("sha256"),
        updated_at: r.get("updated_at"),
    }))
}

pub async fn delete_asset(pool: &SqlitePool, slot: AssetSlot) -> Result<bool, sqlx::Error> {
    let res = sqlx::query("DELETE FROM site_assets WHERE slot = ?1")
        .bind(slot.as_str())
        .execute(pool)
        .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn list_asset_metadata(pool: &SqlitePool) -> Result<AssetSlotsMetadata, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT slot, content_type, sha256, width, height, byte_size, updated_at FROM site_assets",
    )
    .fetch_all(pool)
    .await?;

    let mut out = AssetSlotsMetadata::default();
    for r in rows {
        let slot: String = r.get("slot");
        let sha256: String = r.get("sha256");
        let short_hash = &sha256[..sha256.len().min(12)];
        let meta = AssetMetadata {
            url: format!("/api/assets/{slot}?v={short_hash}"),
            slot: slot.clone(),
            content_type: r.get("content_type"),
            sha256,
            width: r.get("width"),
            height: r.get("height"),
            byte_size: r.get("byte_size"),
            updated_at: r.get("updated_at"),
        };
        match slot.as_str() {
            "header-logo" => out.header_logo = Some(meta),
            "hero-emblem" => out.hero_emblem = Some(meta),
            "favicon" => out.favicon = Some(meta),
            _ => {}
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use image::Rgba;

    fn make_png(w: u32, h: u32) -> Vec<u8> {
        let mut img = RgbaImage::new(w, h);
        for pixel in img.pixels_mut() {
            *pixel = Rgba([116, 235, 213, 255]);
        }
        let mut buf = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
            .unwrap();
        buf
    }

    #[test]
    fn validates_resizes_and_reencodes_png_and_blocks_svg() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"></svg>"#;
        let err = validate_and_reencode(AssetSlot::HeaderLogo, svg).unwrap_err();
        assert!(err.to_ascii_lowercase().contains("svg"));

        let html = b"<html><script>alert(1)</script></html>";
        assert!(validate_and_reencode(AssetSlot::Favicon, html).is_err());

        // Verify >1 MB uploads are no longer rejected for size.
        let mut big_png = make_png(400, 200);
        big_png.resize(2 * 1024 * 1024, 0);
        let big_sanitized = validate_and_reencode(AssetSlot::HeaderLogo, &big_png).unwrap();
        assert_eq!(big_sanitized.content_type, "image/png");

        let oversized = vec![0u8; MAX_UPLOAD_BYTES + 1];
        assert!(validate_and_reencode(AssetSlot::HeroEmblem, &oversized).is_err());

        // Trailing polyglot bytes should be stripped by PNG re-encode.
        let mut png = make_png(400, 200);
        png.extend_from_slice(b"TRAILING_SECRET_PAYLOAD");
        let sanitized = validate_and_reencode(AssetSlot::HeaderLogo, &png).unwrap();
        assert_eq!(sanitized.content_type, "image/png");
        assert!(sanitized.width <= 256 && sanitized.height <= 128);
        assert!(
            !sanitized
                .data
                .windows(b"TRAILING_SECRET_PAYLOAD".len())
                .any(|w| w == b"TRAILING_SECRET_PAYLOAD")
        );

        let fav = validate_and_reencode(AssetSlot::Favicon, &make_png(120, 60)).unwrap();
        assert_eq!((fav.width, fav.height), (64, 64));
    }

    fn write_u24_le(v: u32) -> [u8; 3] {
        [
            (v & 0xff) as u8,
            ((v >> 8) & 0xff) as u8,
            ((v >> 16) & 0xff) as u8,
        ]
    }

    #[test]
    fn preserves_animated_webp_strips_metadata_and_trailing_bytes() {
        // Minimal valid 2x2 lossless VP8L frame encoded with `image` crate to embed in ANMF.
        let mut img = RgbaImage::new(2, 2);
        for p in img.pixels_mut() {
            *p = Rgba([0, 200, 255, 255]);
        }
        let mut static_webp = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut static_webp), ImageFormat::WebP)
            .unwrap();
        // Extract the VP8L/VP8 chunk from the static WebP container.
        let frame_chunk = &static_webp[12..];
        let mut body = Vec::new();
        let mut vp8x = [0u8; 10];
        // Animation (0x02) + EXIF (0x08) + XMP (0x04) + ICCP (0x20)
        vp8x[0] = 0x02 | 0x04 | 0x08 | 0x20;
        vp8x[4..7].copy_from_slice(&write_u24_le(1)); // width 2
        vp8x[7..10].copy_from_slice(&write_u24_le(1)); // height 2
        push_riff_chunk(&mut body, b"VP8X", &vp8x).unwrap();
        push_riff_chunk(&mut body, b"ICCP", b"FAKE_ICC").unwrap();
        push_riff_chunk(&mut body, b"ANIM", &[0, 0, 0, 0, 0, 0]).unwrap();
        let mut anmf = Vec::new();
        anmf.extend_from_slice(&write_u24_le(0)); // x
        anmf.extend_from_slice(&write_u24_le(0)); // y
        anmf.extend_from_slice(&write_u24_le(1)); // w-1
        anmf.extend_from_slice(&write_u24_le(1)); // h-1
        anmf.extend_from_slice(&write_u24_le(100)); // duration 100ms
        anmf.push(0); // flags
        anmf.extend_from_slice(frame_chunk);
        push_riff_chunk(&mut body, b"ANMF", &anmf).unwrap();
        push_riff_chunk(&mut body, b"EXIF", b"SECRET_EXIF").unwrap();
        push_riff_chunk(&mut body, b"XMP ", b"SECRET_XMP").unwrap();

        let total = (4 + body.len()) as u32;
        let mut anim_webp = Vec::new();
        anim_webp.extend_from_slice(b"RIFF");
        anim_webp.extend_from_slice(&total.to_le_bytes());
        anim_webp.extend_from_slice(b"WEBP");
        anim_webp.extend_from_slice(&body);
        anim_webp.extend_from_slice(b"TRAILING_POLYGLOT");

        let res = validate_and_reencode(AssetSlot::HeaderLogo, &anim_webp).unwrap();
        assert_eq!(res.content_type, "image/webp");
        assert_eq!((res.width, res.height), (2, 2));
        // Metadata chunks, flags, and trailing polyglot bytes must all be gone.
        assert_eq!(res.data[20] & (0x04 | 0x08 | 0x20), 0);
        assert_eq!(res.data[20] & 0x02, 0x02);
        for forbidden in [
            b"FAKE_ICC".as_slice(),
            b"SECRET_EXIF".as_slice(),
            b"SECRET_XMP".as_slice(),
            b"TRAILING_POLYGLOT".as_slice(),
        ] {
            assert!(!res.data.windows(forbidden.len()).any(|w| w == forbidden));
        }

        // Favicon slot still converts to static 64x64 PNG.
        let fav = validate_and_reencode(AssetSlot::Favicon, &anim_webp).unwrap();
        assert_eq!(fav.content_type, "image/png");
        assert_eq!((fav.width, fav.height), (64, 64));
    }

    #[tokio::test]
    async fn asset_upsert_get_metadata_and_delete_roundtrip() {
        let pool = db::init_pool("sqlite::memory:").await.unwrap();
        let asset = validate_and_reencode(AssetSlot::HeaderLogo, &make_png(64, 64)).unwrap();

        let meta = upsert_asset(&pool, &asset).await.unwrap();
        assert!(meta.url.starts_with("/api/assets/header-logo?v="));

        let stored = get_asset(&pool, AssetSlot::HeaderLogo)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.sha256, asset.sha256);

        let all = list_asset_metadata(&pool).await.unwrap();
        assert!(all.header_logo.is_some());
        assert!(all.hero_emblem.is_none());

        assert!(delete_asset(&pool, AssetSlot::HeaderLogo).await.unwrap());
        assert!(
            get_asset(&pool, AssetSlot::HeaderLogo)
                .await
                .unwrap()
                .is_none()
        );
    }
}

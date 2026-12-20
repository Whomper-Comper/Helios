//! Localhost-only `.env` & Elo calculation tweaking studio (`hvn-elo --tuner`).
//!
//! Security & isolation guarantees:
//! - Only started when `--tuner` is explicitly passed; never mounted on the public router.
//! - Hardcoded loopback bind (`127.0.0.1:<port>`, default `3030`).
//! - Strict `Host` allowlist (`127.0.0.1:<port>` / `localhost:<port>`) blocking DNS rebinding.
//! - Per-launch random 64-hex `X-Tuner-Token` embedded in `GET /` and required on `/tuner/api/*`.
//! - `Sec-Fetch-Site` + `Origin` checks on all `/tuner/api/*` endpoints.
//! - Never returns raw `ADMIN_PASSWORD` or `ADMIN_PASSWORD_SHA256` values; creates `.env.bak`
//!   before every atomic `.env` write and backs up SQLite before confirmed `--replay` applies.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tokio::sync::RwLock;
use tracing::info;

use crate::db::{self, CachedMatch, MatchPickerItem, ReplaySimulation};
use crate::elo::EloConfig;
use crate::ingest;

const INDEX_HTML: &str = include_str!("../tools/tuner/index.html");
const TUNER_CSS: &str = include_str!("../tools/tuner/tuner.css");
const TUNER_JS: &str = include_str!("../tools/tuner/tuner.js");

const TOKEN_PLACEHOLDER: &str = "__TUNER_TOKEN__";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvFieldSpec {
    pub key: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub kind: &'static str,
    pub default_value: &'static str,
    pub description: &'static str,
    pub secret: bool,
}

pub const KNOWN_ENV_KEYS: &[&str] = &[
    // Server & Paths
    "HOST",
    "PORT",
    "DATABASE_URL",
    "PUBLIC_DIR",
    "RUST_LOG",
    // Admin & Security
    "ADMIN_USERNAME",
    "ADMIN_PASSWORD",
    "ADMIN_PASSWORD_SHA256",
    "ADMIN_SESSION_TTL_SECS",
    "ADMIN_COOKIE_SECURE",
    // OpenFront Poller
    "INGEST_ENABLED",
    "OPENFRONT_API_BASE",
    "INGEST_MAX_REQ_PER_10S",
    "INGEST_CONCURRENCY",
    "INGEST_LIVE_POLL_SECS",
    // Clan Standing Rules
    "MIN_CLAN_PLAYERS",
    "CLAN_ACTIVE_DAYS",
    // Elo Formula
    "ELO_VERSION",
    "ELO_MIN_TEAM_SIZE",
    "ELO_MIN_DURATION_SECS",
    "ELO_SKIP_MODDED_RULES",
    "ELO_WEIGHT_COMBAT",
    "ELO_WEIGHT_CONQUESTS",
    "ELO_WEIGHT_TERRITORY",
    "ELO_WEIGHT_ECONOMY",
    "ELO_WEIGHT_ASSETS",
    "ELO_MAX_STAT_RATIO",
    "ELO_EARLY_DEATH_THRESHOLD_PCT",
    "ELO_EARLY_DEATH_MULTIPLIER",
    "ELO_BETRAYAL_PENALTY_PER",
    "ELO_BETRAYAL_PENALTY_CAP",
    "ELO_DUEL_EXPONENT",
    "ELO_INITIAL_RATING",
    "ELO_INITIAL_RD",
    "ELO_MIN_RATING",
    "ELO_PLACEMENT_GAMES",
    "ELO_K_PLACEMENT",
    "ELO_K_NORMAL",
];

struct CachedSimState {
    matches: Vec<CachedMatch>,
    baseline_cfg: EloConfig,
    baseline_sim: ReplaySimulation,
    env_raw: String,
    env_map: HashMap<String, String>,
}

#[derive(Clone)]
pub struct TunerState {
    pool: SqlitePool,
    env_path: PathBuf,
    db_path: Option<PathBuf>,
    port: u16,
    token: String,
    inner: Arc<RwLock<CachedSimState>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SecretStatus {
    admin_password_set: bool,
    admin_password_mode: &'static str, // "sha256" | "plaintext" | "unset"
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct StateResponse {
    env_path: String,
    env_exists: bool,
    db_path: String,
    db_exists: bool,
    total_matches: usize,
    total_players: usize,
    ranked_clans: usize,
    values: BTreeMap<String, String>,
    defaults: BTreeMap<String, String>,
    secret_status: SecretStatus,
    baseline_elo: EloConfig,
    default_elo: EloConfig,
    matches: Vec<MatchPickerItem>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvUpdatePayload {
    values: HashMap<String, String>,
    #[serde(default)]
    new_admin_password: Option<String>,
    #[serde(default)]
    new_admin_password_sha256: Option<String>,
    #[serde(default)]
    clear_admin_password: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HashPasswordPayload {
    password: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SimulateReplayPayload {
    elo: EloConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SimulateMatchPayload {
    match_id: String,
    elo: EloConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyReplayPayload {
    confirm: bool,
    elo: EloConfig,
    #[serde(default)]
    env_values: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
struct MatchSearchQuery {
    q: Option<String>,
}

fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).expect("OS CSPRNG unavailable");
    hex::encode(bytes)
}

fn extract_sqlite_file_path(database_url: &str) -> Option<PathBuf> {
    if database_url.contains(":memory:") {
        return None;
    }
    let stripped = database_url
        .strip_prefix("sqlite://")
        .or_else(|| database_url.strip_prefix("sqlite:"))?;
    let path_part = stripped.split('?').next()?.trim();
    if path_part.is_empty() {
        None
    } else {
        Some(PathBuf::from(path_part))
    }
}

fn default_env_map() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("HOST".to_string(), "0.0.0.0".to_string());
    map.insert("PORT".to_string(), "3000".to_string());
    map.insert(
        "DATABASE_URL".to_string(),
        "sqlite://./data/hvn-elo.db?mode=rwc".to_string(),
    );
    map.insert("PUBLIC_DIR".to_string(), "public".to_string());
    map.insert(
        "RUST_LOG".to_string(),
        "hvn_elo=info,tower_http=info".to_string(),
    );
    map.insert("ADMIN_USERNAME".to_string(), "admin".to_string());
    map.insert("ADMIN_SESSION_TTL_SECS".to_string(), "86400".to_string());
    map.insert("ADMIN_COOKIE_SECURE".to_string(), "".to_string());
    map.insert("INGEST_ENABLED".to_string(), "false".to_string());
    map.insert(
        "OPENFRONT_API_BASE".to_string(),
        ingest::DEFAULT_API_BASE.to_string(),
    );
    map.insert(
        "INGEST_MAX_REQ_PER_10S".to_string(),
        ingest::DEFAULT_MAX_REQ_PER_10S.to_string(),
    );
    map.insert(
        "INGEST_CONCURRENCY".to_string(),
        ingest::DEFAULT_CONCURRENCY.to_string(),
    );
    map.insert(
        "INGEST_LIVE_POLL_SECS".to_string(),
        ingest::DEFAULT_LIVE_POLL_SECS.to_string(),
    );
    for (k, v) in EloConfig::default().to_env_pairs() {
        map.insert(k.to_string(), v);
    }
    map
}

/// Parse a `.env` file into key/value pairs (skipping comments and blank lines).
pub fn parse_env_text(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let Some((k, v)) = body.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let mut val = v.trim().to_string();
        if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
            || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
        {
            val = val[1..val.len() - 1].to_string();
        }
        map.insert(key.to_string(), val);
    }
    map
}

fn format_env_value(val: &str) -> String {
    let clean = val.replace(['\r', '\n'], "");
    if clean.contains(' ') || clean.contains('#') || clean.contains('"') {
        format!("\"{}\"", clean.replace('"', "\\\""))
    } else {
        clean
    }
}

/// Merge updated key/value entries into existing `.env` text while preserving comments,
/// blank lines, and unknown custom variables. Empty values delete only explicitly cleared keys.
pub fn merge_env_text(
    existing: &str,
    updates: &BTreeMap<String, String>,
    remove_keys: &[&str],
) -> String {
    let mut remaining = updates.clone();
    let mut out_lines: Vec<String> = Vec::new();

    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            out_lines.push(line.to_string());
            continue;
        }
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        if let Some((raw_k, _)) = body.split_once('=') {
            let key = raw_k.trim();
            if remove_keys.contains(&key) {
                continue;
            }
            if let Some(new_val) = remaining.remove(key) {
                out_lines.push(format!("{key}={}", format_env_value(&new_val)));
                continue;
            }
        }
        out_lines.push(line.to_string());
    }

    if !remaining.is_empty() {
        if !out_lines.is_empty() && !out_lines.last().is_some_and(|l| l.trim().is_empty()) {
            out_lines.push(String::new());
        }
        let mut emitted_header = false;
        for (k, v) in remaining {
            if remove_keys.contains(&k.as_str()) {
                continue;
            }
            if !emitted_header {
                out_lines.push("# Updated by hvn-elo --tuner".to_string());
                emitted_header = true;
            }
            out_lines.push(format!("{k}={}", format_env_value(&v)));
        }
    }

    let mut out = out_lines.join("\n");
    out.push('\n');
    out
}

fn secret_status(env_map: &HashMap<String, String>) -> SecretStatus {
    let sha = env_map
        .get("ADMIN_PASSWORD_SHA256")
        .map(|s| s.trim())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    if sha.is_some() {
        return SecretStatus {
            admin_password_set: true,
            admin_password_mode: "sha256",
        };
    }
    let plain = env_map
        .get("ADMIN_PASSWORD")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    if plain.is_some() {
        return SecretStatus {
            admin_password_set: true,
            admin_password_mode: "plaintext",
        };
    }
    SecretStatus {
        admin_password_set: false,
        admin_password_mode: "unset",
    }
}

fn sanitize_env_key_value_updates(
    payload: &EnvUpdatePayload,
    current_map: &HashMap<String, String>,
) -> Result<(BTreeMap<String, String>, Vec<&'static str>), String> {
    let defaults = default_env_map();
    let mut updates = BTreeMap::new();
    let mut remove_keys: Vec<&'static str> = Vec::new();

    for (k, raw_v) in &payload.values {
        if !KNOWN_ENV_KEYS.contains(&k.as_str()) {
            return Err(format!("Unknown configuration key '{k}'."));
        }
        if matches!(k.as_str(), "ADMIN_PASSWORD" | "ADMIN_PASSWORD_SHA256") {
            continue; // handled explicitly via dedicated secret fields
        }
        let v = raw_v.trim().replace(['\r', '\n'], "");
        if k == "PORT" && !v.is_empty() {
            let p: u16 = v
                .parse()
                .map_err(|_| "PORT must be an integer between 1 and 65535.".to_string())?;
            if p == 0 {
                return Err("PORT must be between 1 and 65535.".to_string());
            }
        }
        if k == "INGEST_MAX_REQ_PER_10S" && !v.is_empty() {
            let r: u32 = v
                .parse()
                .map_err(|_| "INGEST_MAX_REQ_PER_10S must be an integer.".to_string())?;
            if !(1..=ingest::MAX_ALLOWED_REQ_PER_10S).contains(&r) {
                return Err(format!(
                    "INGEST_MAX_REQ_PER_10S must be between 1 and {} (OpenFront.io guideline ceiling).",
                    ingest::MAX_ALLOWED_REQ_PER_10S
                ));
            }
        }
        if k == "INGEST_CONCURRENCY" && !v.is_empty() {
            let c: usize = v
                .parse()
                .map_err(|_| "INGEST_CONCURRENCY must be an integer.".to_string())?;
            if !(1..=16).contains(&c) {
                return Err("INGEST_CONCURRENCY must be between 1 and 16.".to_string());
            }
        }
        if k == "INGEST_LIVE_POLL_SECS" && !v.is_empty() {
            let s: u64 = v
                .parse()
                .map_err(|_| "INGEST_LIVE_POLL_SECS must be an integer.".to_string())?;
            if s < 15 {
                return Err("INGEST_LIVE_POLL_SECS must be at least 15 seconds.".to_string());
            }
        }
        if k == "ADMIN_SESSION_TTL_SECS" && !v.is_empty() {
            let ttl: u64 = v
                .parse()
                .map_err(|_| "ADMIN_SESSION_TTL_SECS must be an integer.".to_string())?;
            if !(300..=604_800).contains(&ttl) {
                return Err(
                    "ADMIN_SESSION_TTL_SECS must be between 300 (5m) and 604800 (7d).".to_string(),
                );
            }
        }
        if k == "ADMIN_COOKIE_SECURE" && v.is_empty() {
            remove_keys.push("ADMIN_COOKIE_SECURE");
            continue;
        }
        if k == "OPENFRONT_API_BASE"
            && !v.is_empty()
            && !v.starts_with("https://")
            && !v.starts_with("http://")
        {
            return Err("OPENFRONT_API_BASE must start with http:// or https://.".to_string());
        }
        if v.is_empty() && defaults.get(k).is_some_and(|d| d.is_empty()) {
            continue;
        }
        updates.insert(k.clone(), v);
    }

    // Validate EloConfig resulting from merging updates into current env map.
    let mut merged = current_map.clone();
    for (k, v) in &updates {
        merged.insert(k.clone(), v.clone());
    }
    EloConfig::from_map(&merged).validate()?;

    // Explicit secret updates (never echo old secret values).
    if payload.clear_admin_password {
        remove_keys.push("ADMIN_PASSWORD");
        remove_keys.push("ADMIN_PASSWORD_SHA256");
    } else if let Some(hash) = payload
        .new_admin_password_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("ADMIN_PASSWORD_SHA256 must be a 64-character hex string.".to_string());
        }
        updates.insert(
            "ADMIN_PASSWORD_SHA256".to_string(),
            hash.to_ascii_lowercase(),
        );
        remove_keys.push("ADMIN_PASSWORD");
    } else if let Some(plain) = payload
        .new_admin_password
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        if plain.len() < 8 {
            return Err("New admin password must be at least 8 characters.".to_string());
        }
        updates.insert("ADMIN_PASSWORD".to_string(), plain.to_string());
        remove_keys.push("ADMIN_PASSWORD_SHA256");
    }

    Ok((updates, remove_keys))
}

fn build_diff_preview(old_text: &str, new_text: &str) -> String {
    let old_map = parse_env_text(old_text);
    let new_map = parse_env_text(new_text);
    let mut all_keys: Vec<String> = old_map
        .keys()
        .chain(new_map.keys())
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    all_keys.sort();

    let mask = |k: &str, v: &str| {
        if matches!(k, "ADMIN_PASSWORD" | "ADMIN_PASSWORD_SHA256") {
            "<redacted>".to_string()
        } else {
            v.to_string()
        }
    };

    let mut lines = Vec::new();
    for k in all_keys {
        match (old_map.get(&k), new_map.get(&k)) {
            (Some(a), Some(b)) if a != b => {
                lines.push(format!("- {k}={}", mask(&k, a)));
                lines.push(format!("+ {k}={}", mask(&k, b)));
            }
            (None, Some(b)) => lines.push(format!("+ {k}={}", mask(&k, b))),
            (Some(a), None) => lines.push(format!("- {k}={}", mask(&k, a))),
            _ => {}
        }
    }
    if lines.is_empty() {
        "No changes compared to current .env.".to_string()
    } else {
        lines.join("\n")
    }
}

fn build_vm_snippet(values: &BTreeMap<String, String>, new_hash: Option<&str>) -> String {
    let mut lines = vec![
        "# Paste changed lines into /opt/hvn-elo/.env on the Oracle VM".to_string(),
        "# (Never overwrite DATABASE_URL or existing secrets unless intended)".to_string(),
    ];
    let skip_keys = [
        "HOST",
        "PORT",
        "DATABASE_URL",
        "PUBLIC_DIR",
        "ADMIN_PASSWORD",
        "ADMIN_PASSWORD_SHA256",
    ];
    for (k, v) in values {
        if skip_keys.contains(&k.as_str()) || v.is_empty() {
            continue;
        }
        lines.push(format!("{k}={}", format_env_value(v)));
    }
    if let Some(h) = new_hash {
        lines.push(format!("ADMIN_PASSWORD_SHA256={h}"));
    }
    lines.join("\n")
}

fn write_env_atomically(path: &Path, content: &str) -> Result<Option<PathBuf>, String> {
    let mut backup_path = None;
    if path.exists() {
        let bak = path.with_file_name(format!(
            "{}.bak",
            path.file_name().and_then(|n| n.to_str()).unwrap_or(".env")
        ));
        std::fs::copy(path, &bak).map_err(|e| format!("Failed to back up .env: {e}"))?;
        backup_path = Some(bak);
    }
    let tmp = path.with_file_name(format!(
        "{}.tmp.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or(".env"),
        std::process::id()
    ));
    std::fs::write(&tmp, content).map_err(|e| format!("Failed to write temp .env: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Failed to replace .env atomically: {e}")
    })?;
    Ok(backup_path)
}

fn error_json(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "error": msg.into() }))).into_response()
}

fn verify_local_request(
    state: &TunerState,
    headers: &HeaderMap,
    require_token: bool,
) -> Result<(), Response> {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let ok_host =
        host == format!("127.0.0.1:{}", state.port) || host == format!("localhost:{}", state.port);
    if !ok_host {
        return Err(error_json(
            StatusCode::FORBIDDEN,
            "Forbidden Host header (tuner only accepts localhost / 127.0.0.1).",
        ));
    }

    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok())
        && !matches!(sfs.trim(), "same-origin" | "none")
    {
        return Err(error_json(
            StatusCode::FORBIDDEN,
            "Cross-site request blocked.",
        ));
    }

    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let o = origin.trim().to_ascii_lowercase();
        let allowed = o == format!("http://127.0.0.1:{}", state.port)
            || o == format!("http://localhost:{}", state.port);
        if !allowed {
            return Err(error_json(
                StatusCode::FORBIDDEN,
                "Cross-origin request blocked.",
            ));
        }
    }

    if require_token {
        let tok = headers
            .get("x-tuner-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !constant_time_eq(tok.as_bytes(), state.token.as_bytes()) {
            return Err(error_json(
                StatusCode::FORBIDDEN,
                "Missing or invalid X-Tuner-Token header.",
            ));
        }
    }

    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn with_security_headers(mut res: Response, content_type: &'static str) -> Response {
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; object-src 'none'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    res
}

fn build_picker_items(matches: &[CachedMatch], q: Option<&str>) -> Vec<MatchPickerItem> {
    let needle = q.map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
    matches
        .iter()
        .rev()
        .filter(|m| {
            if needle.is_empty() {
                return true;
            }
            m.external_id.to_ascii_lowercase().contains(&needle)
                || m.parsed.map.to_ascii_lowercase().contains(&needle)
                || m.parsed.difficulty.to_ascii_lowercase().contains(&needle)
        })
        .take(80)
        .map(|m| MatchPickerItem {
            external_id: m.external_id.clone(),
            map: m.parsed.map.clone(),
            difficulty: m.parsed.difficulty.clone(),
            duration_secs: m.parsed.duration_secs,
            num_players: m.parsed.num_players,
            humans_won: m.parsed.humans_won,
            ended_at: m.ended_at.clone(),
        })
        .collect()
}

fn masked_env_values(env_map: &HashMap<String, String>) -> BTreeMap<String, String> {
    let defaults = default_env_map();
    let mut out = BTreeMap::new();
    for (k, def) in defaults {
        let val = env_map.get(&k).cloned().unwrap_or(def);
        out.insert(k, val);
    }
    out
}

async fn tuner_index(State(state): State<TunerState>, headers: HeaderMap) -> Response {
    if let Err(resp) = verify_local_request(&state, &headers, false) {
        return resp;
    }
    let html = INDEX_HTML.replace(TOKEN_PLACEHOLDER, &state.token);
    with_security_headers(Html(html).into_response(), "text/html; charset=utf-8")
}

async fn tuner_css(State(state): State<TunerState>, headers: HeaderMap) -> Response {
    if let Err(resp) = verify_local_request(&state, &headers, false) {
        return resp;
    }
    with_security_headers(TUNER_CSS.into_response(), "text/css; charset=utf-8")
}

async fn tuner_js(State(state): State<TunerState>, headers: HeaderMap) -> Response {
    if let Err(resp) = verify_local_request(&state, &headers, false) {
        return resp;
    }
    with_security_headers(
        TUNER_JS.into_response(),
        "application/javascript; charset=utf-8",
    )
}

async fn api_state(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Query(q): Query<MatchSearchQuery>,
) -> Response {
    if let Err(resp) = verify_local_request(&state, &headers, true) {
        return resp;
    }
    let inner = state.inner.read().await;
    let resp = StateResponse {
        env_path: state.env_path.display().to_string(),
        env_exists: state.env_path.exists(),
        db_path: state
            .db_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| ":memory:".to_string()),
        db_exists: state.db_path.as_ref().is_some_and(|p| p.exists()),
        total_matches: inner.matches.len(),
        total_players: inner.baseline_sim.total_players,
        ranked_clans: inner.baseline_sim.ranked_clans_count,
        values: masked_env_values(&inner.env_map),
        defaults: default_env_map(),
        secret_status: secret_status(&inner.env_map),
        baseline_elo: inner.baseline_cfg.clone(),
        default_elo: EloConfig::default(),
        matches: build_picker_items(&inner.matches, q.q.as_deref()),
    };
    Json(resp).into_response()
}

async fn api_hash_password(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<HashPasswordPayload>,
) -> Response {
    if let Err(resp) = verify_local_request(&state, &headers, true) {
        return resp;
    }
    if payload.password.len() < 8 {
        return error_json(
            StatusCode::BAD_REQUEST,
            "Password must be at least 8 characters.",
        );
    }
    let mut hasher = Sha256::new();
    hasher.update(payload.password.as_bytes());
    let sha256 = hex::encode(hasher.finalize());
    Json(serde_json::json!({ "sha256": sha256 })).into_response()
}

async fn api_env_preview(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<EnvUpdatePayload>,
) -> Response {
    if let Err(resp) = verify_local_request(&state, &headers, true) {
        return resp;
    }
    let inner = state.inner.read().await;
    let (updates, remove_keys) = match sanitize_env_key_value_updates(&payload, &inner.env_map) {
        Ok(ok) => ok,
        Err(msg) => return error_json(StatusCode::BAD_REQUEST, msg),
    };
    let merged_text = merge_env_text(&inner.env_raw, &updates, &remove_keys);
    let diff = build_diff_preview(&inner.env_raw, &merged_text);
    let new_hash = updates.get("ADMIN_PASSWORD_SHA256").map(String::as_str);
    let vm_snippet = build_vm_snippet(&updates, new_hash);
    Json(serde_json::json!({
        "diff": diff,
        "vmSnippet": vm_snippet,
    }))
    .into_response()
}

async fn api_env_save(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<EnvUpdatePayload>,
) -> Response {
    if let Err(resp) = verify_local_request(&state, &headers, true) {
        return resp;
    }
    let mut inner = state.inner.write().await;
    let (updates, remove_keys) = match sanitize_env_key_value_updates(&payload, &inner.env_map) {
        Ok(ok) => ok,
        Err(msg) => return error_json(StatusCode::BAD_REQUEST, msg),
    };
    let merged_text = merge_env_text(&inner.env_raw, &updates, &remove_keys);
    let diff = build_diff_preview(&inner.env_raw, &merged_text);
    let backup = match write_env_atomically(&state.env_path, &merged_text) {
        Ok(b) => b,
        Err(msg) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, msg),
    };

    let new_map = parse_env_text(&merged_text);
    let new_elo = EloConfig::from_map(&new_map);
    if new_elo != inner.baseline_cfg {
        inner.baseline_sim = db::simulate_replay_in_memory(&inner.matches, &new_elo);
        inner.baseline_cfg = new_elo.clone();
    }
    inner.env_raw = merged_text;
    inner.env_map = new_map;

    Json(serde_json::json!({
        "ok": true,
        "backupPath": backup.map(|p| p.display().to_string()),
        "diff": diff,
        "secretStatus": secret_status(&inner.env_map),
        "values": masked_env_values(&inner.env_map),
        "baselineElo": inner.baseline_cfg,
    }))
    .into_response()
}

async fn api_simulate_replay(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<SimulateReplayPayload>,
) -> Response {
    if let Err(resp) = verify_local_request(&state, &headers, true) {
        return resp;
    }
    if let Err(msg) = payload.elo.validate() {
        return error_json(StatusCode::BAD_REQUEST, msg);
    }
    let started = Instant::now();
    let inner = state.inner.read().await;
    let candidate = db::simulate_replay_in_memory(&inner.matches, &payload.elo);
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let diff = db::diff_simulations(&inner.baseline_sim, &candidate, 50, 25, elapsed_ms);
    Json(diff).into_response()
}

async fn api_simulate_match(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<SimulateMatchPayload>,
) -> Response {
    if let Err(resp) = verify_local_request(&state, &headers, true) {
        return resp;
    }
    if let Err(msg) = payload.elo.validate() {
        return error_json(StatusCode::BAD_REQUEST, msg);
    }
    let inner = state.inner.read().await;
    let Some(cmp) = db::simulate_single_match(
        &inner.matches,
        payload.match_id.trim(),
        &inner.baseline_cfg,
        &payload.elo,
    ) else {
        return error_json(StatusCode::NOT_FOUND, "Match not found in local database.");
    };
    Json(cmp).into_response()
}

async fn api_replay_apply(
    State(state): State<TunerState>,
    headers: HeaderMap,
    Json(payload): Json<ApplyReplayPayload>,
) -> Response {
    if let Err(resp) = verify_local_request(&state, &headers, true) {
        return resp;
    }
    if !payload.confirm {
        return error_json(
            StatusCode::BAD_REQUEST,
            "Confirmation flag `confirm: true` is required to replay the local database.",
        );
    }
    if let Err(msg) = payload.elo.validate() {
        return error_json(StatusCode::BAD_REQUEST, msg);
    }

    let mut inner = state.inner.write().await;

    // 1. Back up local SQLite database file if file-backed.
    let db_backup = if let Some(ref db_path) = state.db_path
        && db_path.exists()
    {
        let stamp = Utc::now().format("%Y%m%d-%H%M%S");
        let name = db_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("hvn-elo.db");
        let bak = db_path.with_file_name(format!("{name}.pre-replay-{stamp}.bak"));
        if let Err(e) = std::fs::copy(db_path, &bak) {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to back up local SQLite database: {e}"),
            );
        }
        Some(bak.display().to_string())
    } else {
        None
    };

    // 2. Persist updated Elo (+ optional .env values) with .env.bak backup.
    let mut env_vals = payload.env_values.unwrap_or_default();
    for (k, v) in payload.elo.to_env_pairs() {
        env_vals.insert(k.to_string(), v);
    }
    let env_payload = EnvUpdatePayload {
        values: env_vals,
        new_admin_password: None,
        new_admin_password_sha256: None,
        clear_admin_password: false,
    };
    let (updates, remove_keys) = match sanitize_env_key_value_updates(&env_payload, &inner.env_map)
    {
        Ok(ok) => ok,
        Err(msg) => return error_json(StatusCode::BAD_REQUEST, msg),
    };
    let merged_text = merge_env_text(&inner.env_raw, &updates, &remove_keys);
    let env_backup = match write_env_atomically(&state.env_path, &merged_text) {
        Ok(b) => b.map(|p| p.display().to_string()),
        Err(msg) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, msg),
    };

    // 3. Execute deterministic replay against the local SQLite database.
    let started = Instant::now();
    let summary = match db::replay_all_matches_with_config(&state.pool, &payload.elo).await {
        Ok(s) => s,
        Err(e) => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Replay failed: {e}"),
            );
        }
    };
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    // 4. Refresh cached tuner state.
    inner.env_raw = merged_text;
    inner.env_map = parse_env_text(&inner.env_raw);
    inner.baseline_cfg = payload.elo.clone();
    inner.baseline_sim = db::simulate_replay_in_memory(&inner.matches, &inner.baseline_cfg);

    Json(serde_json::json!({
        "ok": true,
        "dbBackup": db_backup,
        "envBackup": env_backup,
        "elapsedMs": (elapsed_ms * 100.0).round() / 100.0,
        "summary": {
            "totalMatches": summary.total_matches,
            "ratedMatches": summary.rated_matches,
            "unratedMatches": summary.unrated_matches,
            "players": summary.players,
            "nations": summary.nations,
        },
        "baselineElo": inner.baseline_cfg,
        "values": masked_env_values(&inner.env_map),
    }))
    .into_response()
}

pub async fn build_tuner_router(
    pool: SqlitePool,
    env_path: PathBuf,
    database_url: &str,
    port: u16,
) -> Result<(Router, String), sqlx::Error> {
    let env_raw = std::fs::read_to_string(&env_path).unwrap_or_default();
    let env_map = parse_env_text(&env_raw);
    let baseline_cfg = EloConfig::from_map(&env_map);
    let matches = db::load_chronological_matches(&pool).await?;
    let baseline_sim = db::simulate_replay_in_memory(&matches, &baseline_cfg);
    let token = generate_token();

    let state = TunerState {
        pool,
        env_path,
        db_path: extract_sqlite_file_path(database_url),
        port,
        token: token.clone(),
        inner: Arc::new(RwLock::new(CachedSimState {
            matches,
            baseline_cfg,
            baseline_sim,
            env_raw,
            env_map,
        })),
    };

    let router = Router::new()
        .route("/", get(tuner_index))
        .route("/tuner.css", get(tuner_css))
        .route("/tuner.js", get(tuner_js))
        .route("/tuner/api/state", get(api_state))
        .route("/tuner/api/hash-password", post(api_hash_password))
        .route("/tuner/api/env/preview", post(api_env_preview))
        .route("/tuner/api/env/save", post(api_env_save))
        .route("/tuner/api/simulate/replay", post(api_simulate_replay))
        .route("/tuner/api/simulate/match", post(api_simulate_match))
        .route("/tuner/api/replay/apply", post(api_replay_apply))
        .with_state(state);

    Ok((router, token))
}

/// Start the localhost-only tuner server (`127.0.0.1:<port>`). Never binds to `0.0.0.0`.
pub async fn serve_tuner(
    pool: SqlitePool,
    env_path: PathBuf,
    database_url: &str,
    port: u16,
) -> Result<(), String> {
    let (app, _token) = build_tuner_router(pool, env_path.clone(), database_url, port)
        .await
        .map_err(|e| format!("Failed to initialize tuner state: {e}"))?;
    let addr: SocketAddr = format!("127.0.0.1:{port}")
        .parse()
        .map_err(|e| format!("Invalid tuner port: {e}"))?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("Failed to bind tuner on http://{addr}: {e}"))?;
    info!(
        env_path = %env_path.display(),
        "HvN Elo Local Tuner ready at http://{addr} (localhost only; press Ctrl+C to exit)"
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .map_err(|e| format!("Tuner server error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[test]
    fn env_merge_preserves_comments_unknown_keys_and_masks_secrets() {
        let initial =
            "# Top comment\nCUSTOM_FLAG=keep-me\nADMIN_PASSWORD=super-secret\nELO_K_NORMAL=20\n";
        let mut updates = BTreeMap::new();
        updates.insert("ELO_K_NORMAL".to_string(), "28".to_string());
        updates.insert("MIN_CLAN_PLAYERS".to_string(), "9".to_string());
        let merged = merge_env_text(initial, &updates, &[]);
        assert!(merged.contains("# Top comment"));
        assert!(merged.contains("CUSTOM_FLAG=keep-me"));
        assert!(merged.contains("ADMIN_PASSWORD=super-secret"));
        assert!(merged.contains("ELO_K_NORMAL=28"));
        assert!(merged.contains("MIN_CLAN_PLAYERS=9"));

        let diff = build_diff_preview(initial, &merged);
        assert!(diff.contains("- ELO_K_NORMAL=20"));
        assert!(diff.contains("+ ELO_K_NORMAL=28"));
        assert!(!diff.contains("super-secret"));
    }

    #[tokio::test]
    async fn tuner_guards_host_token_and_hashes_password_without_exposing_secrets() {
        let pool = db::init_pool("sqlite::memory:").await.unwrap();
        let tmp_dir = std::env::temp_dir().join(format!("hvn-tuner-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let env_path = tmp_dir.join(".env");
        std::fs::write(
            &env_path,
            "ADMIN_USERNAME=admin\nADMIN_PASSWORD=my-secret-pass\n",
        )
        .unwrap();

        let (app, token) = build_tuner_router(pool, env_path.clone(), "sqlite::memory:", 3030)
            .await
            .unwrap();

        // Wrong Host blocked (DNS rebinding guard).
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header("host", "evil.example:3030")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // Missing token blocked on API route.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/tuner/api/state")
                    .header("host", "127.0.0.1:3030")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // Valid state request masks secret password.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/tuner/api/state")
                    .header("host", "127.0.0.1:3030")
                    .header("x-tuner-token", &token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("my-secret-pass"));
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["secretStatus"]["adminPasswordMode"], "plaintext");

        // Hash password endpoint returns valid 64-hex SHA-256.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/tuner/api/hash-password")
                    .header("host", "127.0.0.1:3030")
                    .header("x-tuner-token", &token)
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"password":"new-strong-password"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let hash_json: serde_json::Value =
            serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(hash_json["sha256"].as_str().unwrap().len(), 64);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}

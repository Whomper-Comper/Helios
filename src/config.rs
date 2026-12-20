//! Runtime site theme, dual Dark/Light palettes, typography, button palettes,
//! layout/surface, motion, shader, and branding configuration.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::assets::{self, AssetSlotsMetadata};

pub const CONFIG_KEY: &str = "theme_v1";
pub const MAX_SAVED_PALETTES: usize = 12;

/// 36 curated allowlisted heading/body fonts (Sans, Tech/Display, Serif).
pub const ALLOWED_HEADING_BODY_FONTS: &[&str] = &[
    // Modern Sans
    "Outfit",
    "Inter",
    "Plus Jakarta Sans",
    "Sora",
    "DM Sans",
    "Manrope",
    "Urbanist",
    "Figtree",
    "Rubik",
    "Poppins",
    "Montserrat",
    "Raleway",
    "Lexend",
    "IBM Plex Sans",
    "Work Sans",
    "Nunito",
    "System UI",
    // Tech / Gaming / Display
    "Space Grotesk",
    "Chakra Petch",
    "Orbitron",
    "Oxanium",
    "Rajdhani",
    "Exo 2",
    "Audiowide",
    "Syne",
    "Unbounded",
    "Bricolage Grotesque",
    "Archivo",
    "Teko",
    "Barlow Condensed",
    // Editorial / Grand-Strategy Serif
    "Playfair Display",
    "Fraunces",
    "Cinzel",
    "Cormorant Garamond",
    "Newsreader",
    "Merriweather",
];

/// 10 curated allowlisted monospace fonts.
pub const ALLOWED_MONO_FONTS: &[&str] = &[
    "UI Monospace",
    "JetBrains Mono",
    "Fira Code",
    "IBM Plex Mono",
    "Space Mono",
    "Source Code Pro",
    "Roboto Mono",
    "Inconsolata",
    "Martian Mono",
    "Victor Mono",
];

pub const ALLOWED_BUTTON_SHAPES: &[&str] = &[
    "pill",
    "rounded",
    "squircle",
    "soft-square",
    "square",
    "chamfer",
    "notched",
    "skew",
    "leaf",
    "bracket",
];

pub const ALLOWED_BUTTON_VARIANTS: &[&str] = &[
    "gradient",
    "solid",
    "outline",
    "soft",
    "glass",
    "neon",
    "hard-shadow",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct SiteConfig {
    pub preset_name: String,
    pub color_scheme: String, // "dark" | "light" | "system"
    /// Active/default-mode mirror kept for backwards compatibility with older clients.
    pub colors: ColorPalette,
    /// Independent Dark Mode palette profile (`None` in legacy JSON -> migrated from `colors`).
    #[serde(default)]
    pub dark_colors: Option<ColorPalette>,
    /// Independent Light Mode palette profile (`None` in legacy JSON -> migrated from `colors`).
    #[serde(default)]
    pub light_colors: Option<ColorPalette>,
    pub glow: GlowConfig,
    pub typography: TypographyConfig,
    pub layout: LayoutConfig,
    pub motion: MotionConfig,
    pub background: BackgroundConfig,
    pub branding: BrandingConfig,
    pub testing: TestingConfig,
    pub saved_palettes: Vec<SavedPalette>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ColorPalette {
    pub bg_color: String,
    pub surface_bar: String,
    pub card_bg: String,
    pub card_bg_hover: String,
    pub modal_bg: String,
    pub accent_primary: String,
    pub accent_secondary: String,
    pub text: String,
    pub text_muted: String,
    pub text_dim: String,
    pub btn_primary_bg: String,
    pub btn_primary_bg_end: String,
    pub btn_primary_text: String,
    pub btn_secondary_bg: String,
    pub btn_secondary_text: String,
    pub btn_secondary_border: String,
    pub border_color: String,
    pub border_opacity: f64,
    pub green: String,
    pub red: String,
    pub gold: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct GlowConfig {
    pub enabled: bool,
    pub intensity: f64,
    pub spread_px: i64,
    pub color_mode: String, // "accent" | "dual" | "custom"
    pub custom_color: String,
    pub hero_glow: f64,
    pub card_hover_glow: f64,
    pub button_glow: f64,
    pub nav_glow: f64,
    pub shadow_intensity: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct TypographyConfig {
    pub font_heading: String,
    pub font_body: String,
    pub font_mono: String,
    pub font_scale: f64,
    pub heading_weight: i64,
    pub heading_tracking: f64,
    pub heading_transform: String, // "none" | "uppercase" | "capitalize"
    pub line_height: f64,
    pub mono_ratings: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct LayoutConfig {
    pub radius: i64,
    pub radius_sm: i64,
    pub button_style: String,
    pub button_variant: String,
    pub btn_gradient_angle: i64,
    pub button_size: String,         // "compact" | "normal" | "large"
    pub button_hover_effect: String, // "lift" | "scale" | "glow" | "shine" | "press" | "none"
    pub button_border_width_px: i64,
    pub button_font_weight: i64,
    pub button_uppercase: bool,
    pub card_style: String, // "flat" | "glass" | "elevated" | "outlined" | "tinted" | "brutalist"
    pub header_style: String, // "sticky" | "floating" | "static"
    pub nav_style: String,  // "pills" | "underline" | "boxed" | "minimal"
    pub hero_layout: String, // "split" | "centered" | "compact"
    pub hero_title_style: String, // "gradient" | "solid" | "accent-gradient" | "glow"
    pub density: String,    // "compact" | "comfortable" | "spacious"
    pub max_width_px: i64,  // 0 = full width, else 1120..=1680
    pub table_striped: bool,
    pub table_col_dividers: bool,
    pub table_hover_bar: bool,
    pub show_stats_strip: bool,
    pub show_feature_cards: bool,
    pub show_insights_strip: bool,
    pub card_glass_opacity: f64,
    pub card_blur_px: i64,
    pub border_width_px: i64,
    pub show_hero_emblem: bool,
    pub show_hero_glow: bool,
    pub header_logo_height_px: i64,
    pub hero_emblem_size_px: i64,
    pub logo_shape: String, // "original" | "rounded" | "circle"
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct MotionConfig {
    pub level: String,            // "full" | "reduced" | "none"
    pub emblem_animation: String, // "float" | "pulse" | "spin-slow" | "none"
    pub card_hover_lift: String,  // "none" | "subtle" | "lift" | "pop"
    pub row_animations: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct BackgroundConfig {
    pub mode: String,                // "shader" | "gradient" | "grid" | "solid"
    pub shader_palette_mode: String, // "tod" | "theme" | "custom"
    pub shader_dark_base: String,
    pub shader_dark_a: String,
    pub shader_dark_b: String,
    pub shader_light_base: String,
    pub shader_light_a: String,
    pub shader_light_b: String,
    pub gradient_angle: i64,
    pub swirl_strength: f64,
    pub brightness: f64,
    pub tod_mode: String,
    pub fixed_hour: f64,
    pub time_scale: f64,
    pub pixel_size: f64,
    pub scanlines: f64,
    pub vignette: f64,
    pub geminify_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct BrandingConfig {
    pub hero_subtitle: String,
    pub announcement_enabled: bool,
    pub announcement_text: String,
    pub announcement_tone: String,
    pub announcement_link: String,
    pub announcement_dismissible: bool,
    pub footer_note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct TestingConfig {
    pub canary_badge: bool,
    pub allow_visitor_themes: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct SavedPalette {
    pub id: String,
    pub name: String,
    pub color_scheme: String,
    pub colors: ColorPalette,
    #[serde(default)]
    pub dark: Option<ColorPalette>,
    #[serde(default)]
    pub light: Option<ColorPalette>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteConfigResponse {
    pub config: SiteConfig,
    pub updated_at: Option<String>,
    pub assets: AssetSlotsMetadata,
}

impl ColorPalette {
    pub fn default_dark() -> Self {
        Self::default()
    }

    pub fn default_light() -> Self {
        Self {
            bg_color: "#f4f6fa".to_string(),
            surface_bar: "#ffffff".to_string(),
            card_bg: "#ffffff".to_string(),
            card_bg_hover: "#f1f5f9".to_string(),
            modal_bg: "#ffffff".to_string(),
            accent_primary: "#0f766e".to_string(),
            accent_secondary: "#2563eb".to_string(),
            text: "#0f172a".to_string(),
            text_muted: "#475569".to_string(),
            text_dim: "#64748b".to_string(),
            btn_primary_bg: "#0f766e".to_string(),
            btn_primary_bg_end: "#0284c7".to_string(),
            btn_primary_text: "#ffffff".to_string(),
            btn_secondary_bg: "#f1f5f9".to_string(),
            btn_secondary_text: "#0f172a".to_string(),
            btn_secondary_border: "#cbd5e1".to_string(),
            border_color: "#0f172a".to_string(),
            border_opacity: 0.14,
            green: "#15803d".to_string(),
            red: "#b91c1c".to_string(),
            gold: "#b45309".to_string(),
        }
    }
}

impl Default for SiteConfig {
    fn default() -> Self {
        let dark = ColorPalette::default_dark();
        let light = ColorPalette::default_light();
        Self {
            preset_name: "midnight-glass".to_string(),
            color_scheme: "dark".to_string(),
            colors: dark.clone(),
            dark_colors: Some(dark),
            light_colors: Some(light),
            glow: GlowConfig::default(),
            typography: TypographyConfig::default(),
            layout: LayoutConfig::default(),
            motion: MotionConfig::default(),
            background: BackgroundConfig::default(),
            branding: BrandingConfig::default(),
            testing: TestingConfig::default(),
            saved_palettes: Vec::new(),
        }
    }
}

impl Default for ColorPalette {
    fn default() -> Self {
        Self {
            bg_color: "#0b0d17".to_string(),
            surface_bar: "#0f1220".to_string(),
            card_bg: "#131728".to_string(),
            card_bg_hover: "#1a1f36".to_string(),
            modal_bg: "#121626".to_string(),
            accent_primary: "#74ebd5".to_string(),
            accent_secondary: "#9face6".to_string(),
            text: "#ececec".to_string(),
            text_muted: "#a0a0a0".to_string(),
            text_dim: "#666666".to_string(),
            btn_primary_bg: "#74ebd5".to_string(),
            btn_primary_bg_end: "#9face6".to_string(),
            btn_primary_text: "#0b0d17".to_string(),
            btn_secondary_bg: "#161b2e".to_string(),
            btn_secondary_text: "#ececec".to_string(),
            btn_secondary_border: "#2a3454".to_string(),
            border_color: "#74ebd5".to_string(),
            border_opacity: 0.16,
            green: "#34d399".to_string(),
            red: "#f87171".to_string(),
            gold: "#fbbf24".to_string(),
        }
    }
}

impl Default for GlowConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            intensity: 1.0,
            spread_px: 24,
            color_mode: "dual".to_string(),
            custom_color: "#74ebd5".to_string(),
            hero_glow: 1.0,
            card_hover_glow: 0.35,
            button_glow: 0.45,
            nav_glow: 0.3,
            shadow_intensity: 0.45,
        }
    }
}

impl Default for TypographyConfig {
    fn default() -> Self {
        Self {
            font_heading: "Outfit".to_string(),
            font_body: "Inter".to_string(),
            font_mono: "UI Monospace".to_string(),
            font_scale: 1.0,
            heading_weight: 700,
            heading_tracking: -0.01,
            heading_transform: "none".to_string(),
            line_height: 1.55,
            mono_ratings: false,
        }
    }
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            radius: 16,
            radius_sm: 8,
            button_style: "pill".to_string(),
            button_variant: "gradient".to_string(),
            btn_gradient_angle: 135,
            button_size: "normal".to_string(),
            button_hover_effect: "lift".to_string(),
            button_border_width_px: 1,
            button_font_weight: 600,
            button_uppercase: false,
            card_style: "glass".to_string(),
            header_style: "sticky".to_string(),
            nav_style: "pills".to_string(),
            hero_layout: "split".to_string(),
            hero_title_style: "gradient".to_string(),
            density: "comfortable".to_string(),
            max_width_px: 1400,
            table_striped: false,
            table_col_dividers: true,
            table_hover_bar: false,
            show_stats_strip: true,
            show_feature_cards: true,
            show_insights_strip: true,
            card_glass_opacity: 1.0,
            card_blur_px: 0,
            border_width_px: 1,
            show_hero_emblem: true,
            show_hero_glow: true,
            header_logo_height_px: 24,
            hero_emblem_size_px: 240,
            logo_shape: "original".to_string(),
        }
    }
}

impl Default for MotionConfig {
    fn default() -> Self {
        Self {
            level: "full".to_string(),
            emblem_animation: "float".to_string(),
            card_hover_lift: "lift".to_string(),
            row_animations: true,
        }
    }
}

impl Default for BackgroundConfig {
    fn default() -> Self {
        Self {
            mode: "shader".to_string(),
            shader_palette_mode: "tod".to_string(),
            shader_dark_base: "#04091a".to_string(),
            shader_dark_a: "#16316e".to_string(),
            shader_dark_b: "#1e4280".to_string(),
            shader_light_base: "#3e4f7a".to_string(),
            shader_light_a: "#6b85bf".to_string(),
            shader_light_b: "#80a2c2".to_string(),
            gradient_angle: 135,
            swirl_strength: 1.0,
            brightness: 1.0,
            tod_mode: "auto".to_string(),
            fixed_hour: 0.0,
            time_scale: 1.0,
            pixel_size: 4.0,
            scanlines: 0.04,
            vignette: 0.85,
            geminify_enabled: true,
        }
    }
}

impl Default for BrandingConfig {
    fn default() -> Self {
        Self {
            hero_subtitle: "Community Human vs Nation leaderboard, clan/nation standings, and live match telemetry ingested from OpenFront.io's public API.".to_string(),
            announcement_enabled: false,
            announcement_text: String::new(),
            announcement_tone: "info".to_string(),
            announcement_link: String::new(),
            announcement_dismissible: true,
            footer_note: "Live API Sync · HvN Elo (hvn-teammate-v1)".to_string(),
        }
    }
}

impl Default for SavedPalette {
    fn default() -> Self {
        let dark = ColorPalette::default_dark();
        Self {
            id: "palette-default".to_string(),
            name: "Custom Palette".to_string(),
            color_scheme: "dark".to_string(),
            colors: dark.clone(),
            dark: Some(dark),
            light: Some(ColorPalette::default_light()),
        }
    }
}

impl SiteConfig {
    /// Strict validation, legacy single-palette migration, and normalization.
    pub fn validate_and_normalize(&mut self) -> Result<(), String> {
        self.preset_name = sanitize_text(&self.preset_name, 48);
        if self.preset_name.is_empty() {
            self.preset_name = "custom".to_string();
        }

        self.color_scheme = match self.color_scheme.trim().to_ascii_lowercase().as_str() {
            "dark" => "dark".to_string(),
            "light" => "light".to_string(),
            "system" => "system".to_string(),
            _ => return Err("colorScheme must be 'dark', 'light', or 'system'".to_string()),
        };

        validate_palette(&mut self.colors, "colors")?;

        // Populate independent darkColors & lightColors from legacy `colors` when omitted.
        let mut dark = self.dark_colors.take().unwrap_or_else(|| {
            if self.color_scheme == "light" {
                ColorPalette::default_dark()
            } else {
                self.colors.clone()
            }
        });
        let mut light = self.light_colors.take().unwrap_or_else(|| {
            if self.color_scheme == "light" {
                migrate_legacy_light_palette(&self.colors)
            } else {
                ColorPalette::default_light()
            }
        });
        validate_palette(&mut dark, "darkColors")?;
        validate_palette(&mut light, "lightColors")?;
        self.colors = if self.color_scheme == "light" {
            light.clone()
        } else {
            dark.clone()
        };
        self.dark_colors = Some(dark);
        self.light_colors = Some(light);

        let g = &mut self.glow;
        g.intensity = clamp_finite(g.intensity, 0.0, 2.0, "glow.intensity")?;
        g.spread_px = g.spread_px.clamp(0, 64);
        g.color_mode = match g.color_mode.trim().to_ascii_lowercase().as_str() {
            "accent" => "accent".to_string(),
            "dual" => "dual".to_string(),
            "custom" => "custom".to_string(),
            _ => return Err("glow.colorMode must be 'accent', 'dual', or 'custom'".to_string()),
        };
        normalize_hex(&mut g.custom_color, "glow.customColor")?;
        g.hero_glow = clamp_finite(g.hero_glow, 0.0, 2.0, "glow.heroGlow")?;
        g.card_hover_glow = clamp_finite(g.card_hover_glow, 0.0, 2.0, "glow.cardHoverGlow")?;
        g.button_glow = clamp_finite(g.button_glow, 0.0, 2.0, "glow.buttonGlow")?;
        g.nav_glow = clamp_finite(g.nav_glow, 0.0, 2.0, "glow.navGlow")?;
        g.shadow_intensity = clamp_finite(g.shadow_intensity, 0.0, 1.5, "glow.shadowIntensity")?;

        let t = &mut self.typography;
        if !ALLOWED_HEADING_BODY_FONTS.contains(&t.font_heading.as_str()) {
            return Err(format!("unsupported heading font '{}'", t.font_heading));
        }
        if !ALLOWED_HEADING_BODY_FONTS.contains(&t.font_body.as_str()) {
            return Err(format!("unsupported body font '{}'", t.font_body));
        }
        if !ALLOWED_MONO_FONTS.contains(&t.font_mono.as_str()) {
            return Err(format!("unsupported mono font '{}'", t.font_mono));
        }
        t.font_scale = clamp_finite(t.font_scale, 0.85, 1.25, "typography.fontScale")?;
        t.heading_weight = ((t.heading_weight.clamp(500, 800) + 50) / 100) * 100;
        t.heading_tracking = clamp_finite(
            t.heading_tracking,
            -0.04,
            0.14,
            "typography.headingTracking",
        )?;
        t.heading_transform = validate_enum(
            &t.heading_transform,
            &["none", "uppercase", "capitalize"],
            "typography.headingTransform",
        )?;
        t.line_height = clamp_finite(t.line_height, 1.3, 1.85, "typography.lineHeight")?;

        let l = &mut self.layout;
        l.radius = l.radius.clamp(0, 28);
        l.radius_sm = l.radius_sm.clamp(0, 16);
        l.button_style =
            validate_enum(&l.button_style, ALLOWED_BUTTON_SHAPES, "layout.buttonStyle")?;
        l.button_variant = validate_enum(
            &l.button_variant,
            ALLOWED_BUTTON_VARIANTS,
            "layout.buttonVariant",
        )?;
        l.btn_gradient_angle = l.btn_gradient_angle.clamp(0, 360);
        l.button_size = validate_enum(
            &l.button_size,
            &["compact", "normal", "large"],
            "layout.buttonSize",
        )?;
        l.button_hover_effect = validate_enum(
            &l.button_hover_effect,
            &["lift", "scale", "glow", "shine", "press", "none"],
            "layout.buttonHoverEffect",
        )?;
        l.button_border_width_px = l.button_border_width_px.clamp(0, 3);
        l.button_font_weight = ((l.button_font_weight.clamp(500, 800) + 50) / 100) * 100;
        l.card_style = validate_enum(
            &l.card_style,
            &[
                "flat",
                "glass",
                "elevated",
                "outlined",
                "tinted",
                "brutalist",
            ],
            "layout.cardStyle",
        )?;
        l.header_style = validate_enum(
            &l.header_style,
            &["sticky", "floating", "static"],
            "layout.headerStyle",
        )?;
        l.nav_style = validate_enum(
            &l.nav_style,
            &["pills", "underline", "boxed", "minimal"],
            "layout.navStyle",
        )?;
        l.hero_layout = validate_enum(
            &l.hero_layout,
            &["split", "centered", "compact"],
            "layout.heroLayout",
        )?;
        l.hero_title_style = validate_enum(
            &l.hero_title_style,
            &["gradient", "solid", "accent-gradient", "glow"],
            "layout.heroTitleStyle",
        )?;
        l.density = validate_enum(
            &l.density,
            &["compact", "comfortable", "spacious"],
            "layout.density",
        )?;
        if l.max_width_px != 0 {
            l.max_width_px = l.max_width_px.clamp(1120, 1680);
        }
        l.card_glass_opacity =
            clamp_finite(l.card_glass_opacity, 0.45, 1.0, "layout.cardGlassOpacity")?;
        l.card_blur_px = l.card_blur_px.clamp(0, 24);
        l.border_width_px = l.border_width_px.clamp(0, 3);
        l.header_logo_height_px = l.header_logo_height_px.clamp(20, 40);
        l.hero_emblem_size_px = l.hero_emblem_size_px.clamp(140, 300);
        l.logo_shape = validate_enum(
            &l.logo_shape,
            &["original", "rounded", "circle"],
            "layout.logoShape",
        )?;
        l.show_hero_glow = g.enabled && g.hero_glow > 0.0;

        let m = &mut self.motion;
        m.level = validate_enum(&m.level, &["full", "reduced", "none"], "motion.level")?;
        m.emblem_animation = validate_enum(
            &m.emblem_animation,
            &["float", "pulse", "spin-slow", "none"],
            "motion.emblemAnimation",
        )?;
        m.card_hover_lift = validate_enum(
            &m.card_hover_lift,
            &["none", "subtle", "lift", "pop"],
            "motion.cardHoverLift",
        )?;

        let bg = &mut self.background;
        bg.mode = validate_enum(
            &bg.mode,
            &["shader", "gradient", "grid", "solid"],
            "background.mode",
        )?;
        bg.shader_palette_mode = validate_enum(
            &bg.shader_palette_mode,
            &["tod", "theme", "custom"],
            "background.shaderPaletteMode",
        )?;
        normalize_hex(&mut bg.shader_dark_base, "background.shaderDarkBase")?;
        normalize_hex(&mut bg.shader_dark_a, "background.shaderDarkA")?;
        normalize_hex(&mut bg.shader_dark_b, "background.shaderDarkB")?;
        normalize_hex(&mut bg.shader_light_base, "background.shaderLightBase")?;
        normalize_hex(&mut bg.shader_light_a, "background.shaderLightA")?;
        normalize_hex(&mut bg.shader_light_b, "background.shaderLightB")?;
        bg.gradient_angle = bg.gradient_angle.clamp(0, 360);
        bg.swirl_strength = clamp_finite(bg.swirl_strength, 0.0, 1.5, "background.swirlStrength")?;
        bg.brightness = clamp_finite(bg.brightness, 0.5, 1.5, "background.brightness")?;
        bg.tod_mode = validate_enum(&bg.tod_mode, &["auto", "fixed"], "background.todMode")?;
        bg.fixed_hour = clamp_finite(bg.fixed_hour, 0.0, 23.99, "background.fixedHour")?;
        bg.time_scale = clamp_finite(bg.time_scale, 0.0, 4.0, "background.timeScale")?;
        bg.pixel_size = clamp_finite(bg.pixel_size, 1.0, 12.0, "background.pixelSize")?;
        bg.scanlines = clamp_finite(bg.scanlines, 0.0, 0.2, "background.scanlines")?;
        bg.vignette = clamp_finite(bg.vignette, 0.0, 1.5, "background.vignette")?;

        let b = &mut self.branding;
        b.hero_subtitle = sanitize_text(&b.hero_subtitle, 240);
        if b.hero_subtitle.is_empty() {
            b.hero_subtitle = BrandingConfig::default().hero_subtitle;
        }
        b.announcement_text = sanitize_text(&b.announcement_text, 200);
        b.announcement_tone = validate_enum(
            &b.announcement_tone,
            &["info", "success", "warning", "danger"],
            "branding.announcementTone",
        )?;
        b.announcement_link = validate_safe_link(&b.announcement_link)?;
        b.footer_note = sanitize_text(&b.footer_note, 140);
        if b.footer_note.is_empty() {
            b.footer_note = BrandingConfig::default().footer_note;
        }

        if self.saved_palettes.len() > MAX_SAVED_PALETTES {
            return Err(format!(
                "savedPalettes cannot exceed {MAX_SAVED_PALETTES} entries"
            ));
        }
        for (idx, pal) in self.saved_palettes.iter_mut().enumerate() {
            let safe_id: String = pal
                .id
                .trim()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .take(40)
                .collect();
            pal.id = if safe_id.is_empty() {
                format!("palette-{idx}")
            } else {
                safe_id
            };
            pal.name = sanitize_text(&pal.name, 40);
            if pal.name.is_empty() {
                pal.name = format!("Saved Palette {}", idx + 1);
            }
            pal.color_scheme = match pal.color_scheme.trim().to_ascii_lowercase().as_str() {
                "light" => "light".to_string(),
                _ => "dark".to_string(),
            };
            validate_palette(&mut pal.colors, &format!("savedPalettes[{idx}].colors"))?;
            let mut p_dark = pal.dark.take().unwrap_or_else(|| {
                if pal.color_scheme == "light" {
                    ColorPalette::default_dark()
                } else {
                    pal.colors.clone()
                }
            });
            let mut p_light = pal.light.take().unwrap_or_else(|| {
                if pal.color_scheme == "light" {
                    migrate_legacy_light_palette(&pal.colors)
                } else {
                    ColorPalette::default_light()
                }
            });
            validate_palette(&mut p_dark, &format!("savedPalettes[{idx}].dark"))?;
            validate_palette(&mut p_light, &format!("savedPalettes[{idx}].light"))?;
            pal.dark = Some(p_dark);
            pal.light = Some(p_light);
        }

        Ok(())
    }
}

fn migrate_legacy_light_palette(colors: &ColorPalette) -> ColorPalette {
    let dark = ColorPalette::default_dark();
    let light = ColorPalette::default_light();
    let mut out = colors.clone();
    if out.bg_color.eq_ignore_ascii_case(&dark.bg_color) {
        out.bg_color = light.bg_color;
    }
    if out
        .btn_secondary_border
        .eq_ignore_ascii_case(&dark.btn_secondary_border)
    {
        out.btn_secondary_border = light.btn_secondary_border;
    }
    out
}

fn validate_enum(value: &str, allowed: &[&str], field: &str) -> Result<String, String> {
    let lower = value.trim().to_ascii_lowercase();
    if allowed.contains(&lower.as_str()) {
        Ok(lower)
    } else {
        Err(format!("{field} must be one of: {}", allowed.join(", ")))
    }
}

fn validate_palette(c: &mut ColorPalette, prefix: &str) -> Result<(), String> {
    normalize_hex(&mut c.bg_color, &format!("{prefix}.bgColor"))?;
    normalize_hex(&mut c.surface_bar, &format!("{prefix}.surfaceBar"))?;
    normalize_hex(&mut c.card_bg, &format!("{prefix}.cardBg"))?;
    normalize_hex(&mut c.card_bg_hover, &format!("{prefix}.cardBgHover"))?;
    normalize_hex(&mut c.modal_bg, &format!("{prefix}.modalBg"))?;
    normalize_hex(&mut c.accent_primary, &format!("{prefix}.accentPrimary"))?;
    normalize_hex(
        &mut c.accent_secondary,
        &format!("{prefix}.accentSecondary"),
    )?;
    normalize_hex(&mut c.text, &format!("{prefix}.text"))?;
    normalize_hex(&mut c.text_muted, &format!("{prefix}.textMuted"))?;
    normalize_hex(&mut c.text_dim, &format!("{prefix}.textDim"))?;
    normalize_hex(&mut c.btn_primary_bg, &format!("{prefix}.btnPrimaryBg"))?;
    normalize_hex(
        &mut c.btn_primary_bg_end,
        &format!("{prefix}.btnPrimaryBgEnd"),
    )?;
    normalize_hex(&mut c.btn_primary_text, &format!("{prefix}.btnPrimaryText"))?;
    normalize_hex(&mut c.btn_secondary_bg, &format!("{prefix}.btnSecondaryBg"))?;
    normalize_hex(
        &mut c.btn_secondary_text,
        &format!("{prefix}.btnSecondaryText"),
    )?;
    normalize_hex(
        &mut c.btn_secondary_border,
        &format!("{prefix}.btnSecondaryBorder"),
    )?;
    normalize_hex(&mut c.border_color, &format!("{prefix}.borderColor"))?;
    normalize_hex(&mut c.green, &format!("{prefix}.green"))?;
    normalize_hex(&mut c.red, &format!("{prefix}.red"))?;
    normalize_hex(&mut c.gold, &format!("{prefix}.gold"))?;
    c.border_opacity = clamp_finite(
        c.border_opacity,
        0.02,
        0.85,
        &format!("{prefix}.borderOpacity"),
    )?;
    Ok(())
}

fn validate_safe_link(raw: &str) -> Result<String, String> {
    let trimmed = sanitize_text(raw, 200);
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        return Ok(trimmed);
    }
    if trimmed.starts_with("https://") && !trimmed.contains(char::is_whitespace) {
        return Ok(trimmed);
    }
    Err(
        "branding.announcementLink must be empty, a relative path (/...), or an https:// URL"
            .to_string(),
    )
}

fn sanitize_text(input: &str, max_chars: usize) -> String {
    input
        .chars()
        .filter(|ch| !ch.is_control() || *ch == ' ')
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

fn normalize_hex(value: &mut String, field: &str) -> Result<(), String> {
    let trimmed = value.trim();
    let bytes = trimmed.as_bytes();
    let valid =
        bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(|b| b.is_ascii_hexdigit());
    if !valid {
        return Err(format!("{field} must be a 6-digit hex color like #74ebd5"));
    }
    *value = trimmed.to_ascii_lowercase();
    Ok(())
}

fn clamp_finite(value: f64, min: f64, max: f64, field: &str) -> Result<f64, String> {
    if !value.is_finite() {
        return Err(format!("{field} must be a finite number"));
    }
    Ok(value.clamp(min, max))
}

/// Load the active site config + uploaded asset metadata from SQLite.
pub async fn load_site_config(pool: &SqlitePool) -> Result<SiteConfigResponse, sqlx::Error> {
    let row = sqlx::query("SELECT value, updated_at FROM site_config WHERE key = ?1")
        .bind(CONFIG_KEY)
        .fetch_optional(pool)
        .await?;

    let assets = assets::list_asset_metadata(pool).await.unwrap_or_default();

    if let Some(r) = row {
        let raw: String = r.get(0);
        let updated_at: String = r.get(1);
        if let Ok(mut parsed) = serde_json::from_str::<SiteConfig>(&raw)
            && parsed.validate_and_normalize().is_ok()
        {
            return Ok(SiteConfigResponse {
                config: parsed,
                updated_at: Some(updated_at),
                assets,
            });
        }
        tracing::warn!("stored site_config failed validation; serving default");
    }

    Ok(SiteConfigResponse {
        config: SiteConfig::default(),
        updated_at: None,
        assets,
    })
}

/// Persist a validated site config into SQLite.
pub async fn save_site_config(
    pool: &SqlitePool,
    config: &SiteConfig,
) -> Result<SiteConfigResponse, sqlx::Error> {
    let json = serde_json::to_string(config).expect("SiteConfig is always serializable");
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    sqlx::query(
        r#"
        INSERT INTO site_config (key, value, updated_at)
        VALUES (?1, ?2, ?3)
        ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            updated_at = excluded.updated_at
        "#,
    )
    .bind(CONFIG_KEY)
    .bind(&json)
    .bind(&now)
    .execute(pool)
    .await?;

    let assets = assets::list_asset_metadata(pool).await.unwrap_or_default();

    Ok(SiteConfigResponse {
        config: config.clone(),
        updated_at: Some(now),
        assets,
    })
}

/// Reset site config back to defaults by removing the override row.
pub async fn reset_site_config(pool: &SqlitePool) -> Result<SiteConfigResponse, sqlx::Error> {
    sqlx::query("DELETE FROM site_config WHERE key = ?1")
        .bind(CONFIG_KEY)
        .execute(pool)
        .await?;
    let assets = assets::list_asset_metadata(pool).await.unwrap_or_default();
    Ok(SiteConfigResponse {
        config: SiteConfig::default(),
        updated_at: None,
        assets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[test]
    fn default_config_is_valid_with_dual_palettes() {
        let mut cfg = SiteConfig::default();
        assert!(cfg.validate_and_normalize().is_ok());
        assert!(cfg.dark_colors.is_some());
        assert!(cfg.light_colors.is_some());
        assert_eq!(ALLOWED_HEADING_BODY_FONTS.len(), 36);
        assert_eq!(ALLOWED_MONO_FONTS.len(), 10);
        assert_eq!(ALLOWED_BUTTON_SHAPES.len(), 10);
    }

    #[test]
    fn validates_new_fonts_shapes_layout_motion_and_system_scheme() {
        let mut cfg = SiteConfig {
            color_scheme: "system".to_string(),
            ..SiteConfig::default()
        };
        cfg.typography.font_heading = "Orbitron".to_string();
        cfg.typography.font_body = "Manrope".to_string();
        cfg.typography.font_mono = "Martian Mono".to_string();
        cfg.typography.heading_transform = "uppercase".to_string();
        cfg.layout.button_style = "leaf".to_string();
        cfg.layout.button_hover_effect = "shine".to_string();
        cfg.layout.card_style = "brutalist".to_string();
        cfg.layout.header_style = "floating".to_string();
        cfg.layout.nav_style = "underline".to_string();
        cfg.layout.hero_layout = "centered".to_string();
        cfg.motion.emblem_animation = "pulse".to_string();
        cfg.background.mode = "grid".to_string();
        cfg.background.shader_palette_mode = "custom".to_string();
        assert!(cfg.validate_and_normalize().is_ok());

        cfg.layout.button_style = "hexagon".to_string();
        assert!(cfg.validate_and_normalize().is_err());

        cfg.layout.button_style = "bracket".to_string();
        cfg.typography.font_heading = "EvilFont;url(x)".to_string();
        assert!(cfg.validate_and_normalize().is_err());
    }

    #[test]
    fn migrates_legacy_single_palette_config_into_dual_profiles() {
        let legacy = r##"{"presetName":"crisp-daylight","colorScheme":"light","colors":{"accentPrimary":"#ff5500"}}"##;
        let mut parsed: SiteConfig = serde_json::from_str(legacy).unwrap();
        assert!(parsed.validate_and_normalize().is_ok());
        assert_eq!(
            parsed.light_colors.as_ref().unwrap().accent_primary,
            "#ff5500"
        );
        assert_eq!(parsed.light_colors.as_ref().unwrap().bg_color, "#f4f6fa");
        assert_eq!(
            parsed.light_colors.as_ref().unwrap().btn_secondary_border,
            "#cbd5e1"
        );
        assert_eq!(
            parsed.dark_colors.as_ref().unwrap().accent_primary,
            "#74ebd5"
        );
        assert_eq!(parsed.layout.card_style, "glass");
        assert_eq!(parsed.motion.level, "full");
    }

    #[tokio::test]
    async fn save_load_and_reset_roundtrip_dual_profiles() {
        let pool = db::init_pool("sqlite::memory:").await.unwrap();
        let mut custom = SiteConfig {
            preset_name: "solar-ember".to_string(),
            ..SiteConfig::default()
        };
        custom.dark_colors.as_mut().unwrap().accent_primary = "#ff8a3d".to_string();
        custom.light_colors.as_mut().unwrap().accent_primary = "#c2410c".to_string();
        custom.typography.font_heading = "Cinzel".to_string();
        custom.layout.button_style = "leaf".to_string();
        custom.validate_and_normalize().unwrap();

        save_site_config(&pool, &custom).await.unwrap();
        let loaded = load_site_config(&pool).await.unwrap();
        assert_eq!(
            loaded.config.dark_colors.as_ref().unwrap().accent_primary,
            "#ff8a3d"
        );
        assert_eq!(
            loaded.config.light_colors.as_ref().unwrap().accent_primary,
            "#c2410c"
        );
        assert_eq!(loaded.config.typography.font_heading, "Cinzel");

        let reset = reset_site_config(&pool).await.unwrap();
        assert_eq!(reset.config.preset_name, "midnight-glass");
    }
}

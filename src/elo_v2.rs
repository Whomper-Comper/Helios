//! Pure, I/O-free Humans vs. Nations Elo v2 (`hvn-elo-v2.1`) rating engine.
//!
//! Implements the complete `hvn-elo-v2.1` specification:
//! - Forward-only daily winrate-adaptive lobby difficulty offsets (`lobby_difficulty_daily`).
//! - Two-tier contribution scoring:
//!   * `hvn-elo-v2-full`: Hash-verified replay telemetry (`player_features`), generalized power
//!     mean ($r = 4.0$) Role-Adaptive Core ($0.68 S_{\text{role}} + 0.32 S_{\text{macro}}$),
//!     global-netted & Bayesian-shrunk support, allied rail/trade gold credit, post-spawn-phase
//!     spawnkills, funnel accountability discount, tanking, naval denial, and hoarding/feed/early-death/betrayal multipliers.
//!   * `hvn-elo-v2-lite`: Summary `?turns=false` category fallback when full replay telemetry is
//!     pending, unsupported, failed, or desynced.
//! - Outer chronological rating equation anchored to daily lobby difficulty benchmarks.
//! - Parallel 30-day Bradley-Terry role sub-ladders (`slayer`, `feeder`, `rail-eco`) via `rayon`.

use std::collections::HashMap;
use std::sync::OnceLock;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::openfront::PlayerMatchStats;

pub const DEFAULT_ELO_VERSION: &str = "hvn-elo-v2.1";
pub const INITIAL_RATING: f64 = 1000.0;
pub const INITIAL_RD: f64 = 350.0;
pub const MIN_RATING: f64 = 100.0;

static ACTIVE_CONFIG: OnceLock<WeightsConfig> = OnceLock::new();

/// Tunable `hvn-elo-v2.1` weights & parameters loaded from `config/weights.private.toml`
/// (if present) and/or environment variables.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WeightsConfig {
    pub elo_version: String,

    // Eligibility & Clan Thresholds
    pub min_active_humans: usize,
    pub min_duration_secs: i64,
    pub skip_modded_rules: bool,
    /// Also rate matches whose replay is not verified yet, from the summary stats alone. Off: only
    /// verified matches change a rating.
    pub rate_unverified: bool,
    pub min_clan_players: i64,
    pub clan_active_days: i64,

    // Outer Rating Equation
    pub initial_rating: f64,
    pub initial_rd: f64,
    pub min_rating: f64,
    pub placement_games: i64,
    pub k_placement: f64,
    pub k_normal: f64,
    pub alpha_full: f64,
    pub alpha_lite: f64,
    pub sigma_floor: f64,
    pub small_lobby_scale_denom: f64,
    pub early_death_dampen_secs: f64,

    // Difficulty Base Benchmarks
    pub benchmark_easy: f64,
    pub benchmark_medium: f64,
    pub benchmark_hard: f64,
    pub benchmark_impossible: f64,
    pub benchmark_default: f64,

    // Daily Winrate-Adaptive Lobby Difficulty
    pub daily_lookback_days: i64,
    pub daily_min_difficulty_games: i64,
    pub daily_prior_games: f64,
    pub daily_clamp_min: f64,
    pub daily_clamp_max: f64,
    pub daily_max_offset: f64,
    pub daily_smoothing: f64,
    pub daily_max_swing: f64,

    // Normalization & Role-Adaptive Core
    pub max_stat_ratio: f64,
    pub role_power_r: f64,
    pub weight_role: f64,
    pub weight_macro: f64,

    // Support & Allied Economy Weights
    pub allied_rail_gold_weight: f64,
    pub allied_trade_gold_weight: f64,
    pub effort_prior_fraction: f64,
    pub support_rate_weight: f64,
    pub support_volume_weight: f64,
    pub sup_troop_weight: f64,
    pub sup_eco_weight: f64,
    pub sup_sam_weight: f64,

    // Slayer & Frontline Weights
    pub conquest_spawnkill_weight: f64,
    pub conquest_nation_kill_weight: f64,
    pub conquest_bot_kill_weight: f64,
    pub funnel_conquest_discount: f64,
    pub funnel_damage_discount: f64,
    pub slay_conq_weight: f64,
    pub slay_dmg_weight: f64,
    pub slay_tank_weight: f64,
    pub slay_asset_weight: f64,
    pub warship_effectiveness_weight: f64,

    // Macro Foundation Weights
    pub macro_gold_weight: f64,
    pub macro_troop_weight: f64,
    pub macro_structures_weight: f64,
    pub macro_tiles_weight: f64,

    // Behavioral Multipliers
    pub cap_waste_grace: f64,
    pub cap_waste_slope: f64,
    pub cap_penalty_max: f64,
    pub feed_ratio_grace: f64,
    pub feed_ratio_slope: f64,
    pub feed_penalty_max: f64,
    pub early_death_threshold_pct: f64,
    pub early_death_multiplier: f64,
    pub early_death_waiver_troop_rate: f64,
    pub betrayal_penalty_per: f64,
    pub betrayal_penalty_cap: f64,

    // Lite (?turns=false) Category Weights
    pub lite_weight_combat: f64,
    pub lite_weight_conquests: f64,
    pub lite_weight_territory: f64,
    pub lite_weight_economy: f64,
    pub lite_weight_assets: f64,

    // Parallel 30-Day Bradley-Terry Sub-Ladders
    pub subladder_window_days: i64,
    pub subladder_min_humans: usize,
    pub subladder_min_games: i64,
    pub subladder_duel_exponent: f64,
    pub subladder_virtual_draws: f64,
    pub subladder_center: f64,
}

pub type EloConfig = WeightsConfig;

impl Default for WeightsConfig {
    fn default() -> Self {
        Self {
            elo_version: DEFAULT_ELO_VERSION.to_string(),

            min_active_humans: 2,
            min_duration_secs: 120,
            skip_modded_rules: true,
            rate_unverified: false,
            min_clan_players: 11,
            clan_active_days: 30,

            initial_rating: INITIAL_RATING,
            initial_rd: INITIAL_RD,
            min_rating: MIN_RATING,
            placement_games: 20,
            k_placement: 64.0,
            k_normal: 40.0,
            alpha_full: 0.40,
            alpha_lite: 0.25,
            sigma_floor: 0.25,
            small_lobby_scale_denom: 5.0,
            early_death_dampen_secs: 180.0,

            benchmark_easy: 750.0,
            benchmark_medium: 900.0,
            benchmark_hard: 1050.0,
            benchmark_impossible: 1200.0,
            benchmark_default: 1000.0,

            daily_lookback_days: 14,
            daily_min_difficulty_games: 20,
            daily_prior_games: 25.0,
            daily_clamp_min: 0.05,
            daily_clamp_max: 0.95,
            daily_max_offset: 80.0,
            daily_smoothing: 0.20,
            daily_max_swing: 6.0,

            max_stat_ratio: 4.0,
            role_power_r: 4.0,
            weight_role: 0.68,
            weight_macro: 0.32,

            allied_rail_gold_weight: 0.65,
            allied_trade_gold_weight: 0.50,
            effort_prior_fraction: 0.25,
            support_rate_weight: 0.75,
            support_volume_weight: 0.25,
            sup_troop_weight: 0.52,
            sup_eco_weight: 0.38,
            sup_sam_weight: 0.10,

            conquest_spawnkill_weight: 2.25,
            conquest_nation_kill_weight: 1.00,
            conquest_bot_kill_weight: 0.15,
            funnel_conquest_discount: 0.20,
            funnel_damage_discount: 0.55,
            slay_conq_weight: 0.42,
            slay_dmg_weight: 0.28,
            slay_tank_weight: 0.15,
            slay_asset_weight: 0.15,
            warship_effectiveness_weight: 1.0,

            macro_gold_weight: 0.35,
            macro_troop_weight: 0.30,
            macro_structures_weight: 0.20,
            macro_tiles_weight: 0.15,

            cap_waste_grace: 0.08,
            cap_waste_slope: 0.60,
            cap_penalty_max: 0.25,
            feed_ratio_grace: 0.20,
            feed_ratio_slope: 0.25,
            feed_penalty_max: 0.15,
            early_death_threshold_pct: 0.25,
            early_death_multiplier: 0.88,
            early_death_waiver_troop_rate: 0.35,
            betrayal_penalty_per: 0.05,
            betrayal_penalty_cap: 0.25,

            lite_weight_combat: 0.25,
            lite_weight_conquests: 0.25,
            lite_weight_territory: 0.20,
            lite_weight_economy: 0.15,
            lite_weight_assets: 0.15,

            subladder_window_days: 30,
            subladder_min_humans: 5,
            subladder_min_games: 5,
            subladder_duel_exponent: 2.0,
            subladder_virtual_draws: 3.0,
            subladder_center: 1000.0,
        }
    }
}

fn env_i64(key: &str, default: i64) -> i64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(default)
}

fn env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(default)
}

fn env_bool(key: &str, default: bool) -> bool {
    std::env::var(key)
        .ok()
        .map(|v| match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => default,
        })
        .unwrap_or(default)
}

fn env_string(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

impl WeightsConfig {
    /// Parse a `weights.private.toml` / `weights.example.toml` string cleanly (pure, no I/O).
    pub fn from_toml_str(toml_str: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(toml_str)
    }

    /// Reject values that would break or silently distort every rating.
    pub fn validate(&self) -> Result<(), String> {
        let value = serde_json::to_value(self).map_err(|e| e.to_string())?;
        let fields = value.as_object().ok_or("weights are not a table")?;
        for (name, v) in fields {
            if name == "elo_version" || v.is_boolean() {
                continue;
            }
            // Infinity and NaN have no JSON form and arrive here as null.
            if !v.as_f64().is_some_and(|n| n >= 0.0) {
                return Err(format!("{name} must be a number of at least 0"));
            }
        }
        let positive = [
            ("k_normal", self.k_normal),
            ("max_stat_ratio", self.max_stat_ratio),
            ("sigma_floor", self.sigma_floor),
            ("small_lobby_scale_denom", self.small_lobby_scale_denom),
            (
                "weight_role + weight_macro",
                self.weight_role + self.weight_macro,
            ),
        ];
        match positive.iter().find(|(_, v)| *v <= 0.0) {
            Some((name, _)) => Err(format!("{name} must be greater than 0")),
            None => Ok(()),
        }
    }

    /// Operational switches from the environment. The rating formula itself comes only from the
    /// weights file: the `ELO_K_*`-style variables belong to the legacy v1 engine in the tuner.
    pub fn with_env_overrides(base: Self) -> Self {
        Self {
            elo_version: env_string("ELO_VERSION", &base.elo_version),
            min_active_humans: env_usize("ELO_MIN_ACTIVE_HUMANS", base.min_active_humans).max(2),
            min_duration_secs: env_i64("ELO_MIN_DURATION_SECS", base.min_duration_secs).max(0),
            skip_modded_rules: env_bool("ELO_SKIP_MODDED_RULES", base.skip_modded_rules),
            rate_unverified: env_bool("ELO_RATE_UNVERIFIED", base.rate_unverified),
            min_clan_players: env_i64("MIN_CLAN_PLAYERS", base.min_clan_players).max(1),
            clan_active_days: env_i64("CLAN_ACTIVE_DAYS", base.clan_active_days).max(0),
            ..base
        }
    }

    pub fn from_env() -> Self {
        Self::with_env_overrides(Self::default())
    }

    pub fn k_factor(&self, games_played: i64) -> f64 {
        if games_played < self.placement_games {
            self.k_placement
        } else {
            self.k_normal
        }
    }

    pub fn difficulty_benchmark(&self, difficulty: &str) -> f64 {
        match difficulty.trim().to_ascii_lowercase().as_str() {
            "easy" => self.benchmark_easy,
            "medium" => self.benchmark_medium,
            "hard" => self.benchmark_hard,
            "impossible" => self.benchmark_impossible,
            _ => self.benchmark_default,
        }
    }
}

/// Legacy variables that used to change v2 ratings and no longer do.
pub const IGNORED_ENV: [&str; 8] = [
    "ELO_INITIAL_RATING",
    "ELO_INITIAL_RD",
    "ELO_MIN_RATING",
    "ELO_PLACEMENT_GAMES",
    "ELO_K_PLACEMENT",
    "ELO_K_NORMAL",
    "ELO_ALPHA_FULL",
    "ELO_ALPHA_LITE",
];

/// Initialize the global `WeightsConfig` once from an already-read TOML string (if any) + env.
/// A file that cannot be used is an error: falling back to defaults would change every rating.
pub fn init_active_config(toml_override: Option<&str>) -> Result<&'static WeightsConfig, String> {
    let base = match toml_override {
        Some(s) => WeightsConfig::from_toml_str(s).map_err(|e| e.to_string())?,
        None => WeightsConfig::default(),
    };
    base.validate()?;
    Ok(ACTIVE_CONFIG.get_or_init(|| WeightsConfig::with_env_overrides(base)))
}

/// Global process-wide Elo configuration.
pub fn active_config() -> &'static WeightsConfig {
    ACTIVE_CONFIG.get_or_init(|| {
        let cfg = WeightsConfig::from_env();
        // Most unit tests rate short summary-only fixtures; the verified-only rule has its own.
        #[cfg(test)]
        let cfg = WeightsConfig {
            rate_unverified: true,
            ..cfg
        };
        cfg
    })
}

/// Active Elo formula version string (default `hvn-elo-v2.1`).
pub fn active_elo_version() -> &'static str {
    &active_config().elo_version
}

/// Round to 2 decimal places to keep deterministic storage and diffs clean.
pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Lobby-size bucket classification based on active human count (Section 1.2).
pub fn lobby_size_bucket(active_humans: usize) -> &'static str {
    match active_humans {
        0..=9 => "small",
        10..=19 => "medium",
        20..=34 => "large",
        _ => "huge",
    }
}

/// Standard Elo expected score probability against `opponent_rating`.
pub fn expected_score(player_rating: f64, opponent_rating: f64) -> f64 {
    1.0 / (1.0 + 10.0_f64.powf((opponent_rating - player_rating) / 400.0))
}

/// Difficulty benchmark rating helper using active config.
pub fn difficulty_benchmark(difficulty: &str) -> f64 {
    active_config().difficulty_benchmark(difficulty)
}

/// Result of computing the next UTC day's frozen winrate-adaptive difficulty offset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DailyOffsetResult {
    pub offset: f64,
    pub target: f64,
    pub shrunk_win_rate: f64,
    pub updated: bool,
}

/// Forward-only daily winrate-adaptive lobby difficulty computation (Section 1.2).
///
/// Aggregates strictly prior-day matches `[D - 14d, D - 1d]`. If total 14-day games for
/// difficulty `d` is `< min_difficulty_games` (20), holds `prev_offset` unchanged.
pub fn compute_next_day_offset(
    prev_offset: f64,
    bucket_wins: i64,
    bucket_games: i64,
    diff_wins: i64,
    diff_games: i64,
    w: &WeightsConfig,
) -> DailyOffsetResult {
    if diff_games < w.daily_min_difficulty_games || diff_games <= 0 {
        let wr = if bucket_games > 0 {
            (bucket_wins as f64 / bucket_games as f64).clamp(w.daily_clamp_min, w.daily_clamp_max)
        } else {
            0.5
        };
        return DailyOffsetResult {
            offset: round2(prev_offset.clamp(-w.daily_max_offset, w.daily_max_offset)),
            target: prev_offset,
            shrunk_win_rate: wr,
            updated: false,
        };
    }

    let p_bar = (diff_wins as f64 / diff_games as f64).clamp(w.daily_clamp_min, w.daily_clamp_max);
    let p_db = ((bucket_wins as f64 + w.daily_prior_games * p_bar)
        / (bucket_games as f64 + w.daily_prior_games))
        .clamp(w.daily_clamp_min, w.daily_clamp_max);

    let odds_ratio = ((1.0 - p_db) * p_bar) / (p_db * (1.0 - p_bar));
    let target = (400.0 * odds_ratio.log10()).clamp(-w.daily_max_offset, w.daily_max_offset);
    let delta =
        (w.daily_smoothing * (target - prev_offset)).clamp(-w.daily_max_swing, w.daily_max_swing);
    let next = round2((prev_offset + delta).clamp(-w.daily_max_offset, w.daily_max_offset));

    DailyOffsetResult {
        offset: next,
        target: round2(target),
        shrunk_win_rate: p_db,
        updated: true,
    }
}

/// 1:1 typed mapping of the SQLite `player_features` table (Section 3.1).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PlayerFeatureRow {
    pub external_id: String,
    pub player_id: i64,
    pub is_afk: bool,
    pub survival_secs: i64,
    pub early_death_legit: bool,
    pub troops_gen: i64,
    pub troops_sent_net: i64,
    pub troops_sent_qual: i64,
    pub troops_recv: i64,
    pub gold_gen: i64,
    pub gold_sent_net: i64,
    pub gold_sent_qual: i64,
    pub gold_recv: i64,
    pub allied_rail_gold: i64,
    pub allied_trade_gold: i64,
    pub nation_kills_milli: i64,
    pub nation_spawnkills_milli: i64,
    pub bot_kills: i64,
    pub nation_troops_killed: i64,
    pub tank_score: i64,
    pub enemy_assets: i64,
    pub naval_denial: i64,
    pub warships_built: i64,
    pub warship_effectiveness: i64,
    pub net_enemy_nuke_dmg: i64,
    pub sams_teammate: i64,
    pub units_built: i64,
    pub structures_fed_milli: i64,
    pub peak_tiles: i64,
    pub active_ticks: i64,
    pub unbordered_cap_ticks: i64,
    pub unbordered_regen_waste: i64,
    pub killed_at: Option<i64>,
    pub betrayals: i64,
}

/// Lite (`?turns=false`) per-player stats used when full telemetry is unavailable.
#[derive(Debug, Clone, PartialEq)]
pub struct LitePlayerStats {
    pub external_id: String,
    pub is_afk: bool,
    pub survival_secs: i64,
    pub early_death_legit: bool,
    pub stats: Option<PlayerMatchStats>,
}

/// Match metadata needed for both full and lite contribution calculations.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchMeta {
    pub difficulty: String,
    pub duration_secs: i64,
    pub num_turns: i64,
    pub is_modded_rules: bool,
    pub humans_won: bool,
}

/// Full per-player contribution breakdown produced by `compute_v2_contributions`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerBreakdown {
    pub external_id: String,
    pub is_afk: bool,
    pub survival_secs: i64,
    pub early_death_legit: bool,
    pub s_slay: f64,
    pub s_sup: f64,
    pub s_eco: f64,
    pub s_role: f64,
    pub s_macro: f64,
    pub base_score: f64,
    pub cap_mult: f64,
    pub feed_mult: f64,
    pub early_death_mult: f64,
    pub betrayal_mult: f64,
    pub contribution: f64,
}

/// Contribution score output for `hvn-elo-v2-lite`.
#[derive(Debug, Clone, PartialEq)]
pub struct Contribution {
    pub external_id: String,
    pub is_afk: bool,
    pub survival_secs: i64,
    pub early_death_legit: bool,
    pub contribution: f64,
}

/// Current player rating state passed into `rate_match`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerRatingState {
    pub external_id: String,
    pub rating: f64,
    pub rd: f64,
    pub wins: i64,
    pub losses: i64,
    pub streak: i64,
    pub games_played: i64,
}

impl PlayerRatingState {
    pub fn new(external_id: impl Into<String>) -> Self {
        Self::with_config(external_id, active_config())
    }

    pub fn with_config(external_id: impl Into<String>, cfg: &WeightsConfig) -> Self {
        Self {
            external_id: external_id.into(),
            rating: cfg.initial_rating,
            rd: cfg.initial_rd,
            wins: 0,
            losses: 0,
            streak: 0,
            games_played: 0,
        }
    }
}

/// Telemetry mode used to rate a match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EloMode {
    Full,
    Lite,
}

impl EloMode {
    pub fn as_str(self) -> &'static str {
        match self {
            EloMode::Full => "full",
            EloMode::Lite => "lite",
        }
    }
}

/// Input to `rate_match`.
#[derive(Debug, Clone)]
pub struct RateMatchInput {
    pub meta: MatchMeta,
    pub mode: EloMode,
    pub contributions: Vec<Contribution>,
}

/// Deterministic per-player rating delta produced by `rate_match`.
#[derive(Debug, Clone, PartialEq)]
pub struct RatingDelta {
    pub external_id: String,
    pub rated: bool,
    pub won: bool,
    pub contribution: f64,
    pub rating_before: f64,
    pub rating_after: f64,
    pub delta: f64,
    pub rd_after: f64,
    pub wins_after: i64,
    pub losses_after: i64,
    pub streak_after: i64,
    pub games_played_after: i64,
}

/// Aggregate stats for a clan calculated from its active roster.
#[derive(Debug, Clone, PartialEq)]
pub struct NationAggregate {
    pub avg_rating: f64,
    pub last_delta: f64,
    pub active_players: i64,
    pub wins: i64,
    pub losses: i64,
}

/// Capped log-flattening normalization across active (non-AFK) teammates (Section 1.4).
///
/// Returns `None` if the sum across active players is `<= 0.0` so callers can redistribute
/// the stat's weight proportionally among the remaining terms.
pub fn normalize_stat_masked(
    values: &[f64],
    active_mask: &[bool],
    max_stat_ratio: f64,
) -> Option<Vec<f64>> {
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for (&v, &active) in values.iter().zip(active_mask.iter()) {
        if active {
            sum += v.max(0.0);
            count += 1;
        }
    }
    if count == 0 || sum <= 0.0 {
        return None;
    }
    let avg = sum / count as f64;
    let ln2 = 2.0_f64.ln();
    Some(
        values
            .iter()
            .map(|&v| {
                let ratio = (v.max(0.0) / avg).min(max_stat_ratio);
                (1.0 + ratio).ln() / ln2
            })
            .collect(),
    )
}

/// Combine optional normalized vectors using weights, redistributing skipped (all-zero) weights
/// proportionally among present terms.
fn combine_weighted(len: usize, terms: &[(f64, Option<Vec<f64>>)]) -> Vec<f64> {
    let active_weight: f64 = terms
        .iter()
        .filter(|(w, v)| *w > 0.0 && v.is_some())
        .map(|(w, _)| *w)
        .sum();
    if active_weight <= 0.0 {
        return vec![0.0; len];
    }
    let mut out = vec![0.0; len];
    for (w, opt_vec) in terms {
        if *w <= 0.0 {
            continue;
        }
        if let Some(vec) = opt_vec {
            let scaled = *w / active_weight;
            for (acc, &val) in out.iter_mut().zip(vec.iter()) {
                *acc += scaled * val;
            }
        }
    }
    out
}

fn mean_active(values: &[f64], active_mask: &[bool]) -> f64 {
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for (&v, &active) in values.iter().zip(active_mask.iter()) {
        if active {
            sum += v;
            count += 1;
        }
    }
    if count == 0 { 0.0 } else { sum / count as f64 }
}

/// Compute `hvn-elo-v2-full` contribution breakdowns from hash-verified `player_features` (Section 1.4).
pub fn compute_v2_contributions(
    meta: &MatchMeta,
    players: &[PlayerFeatureRow],
    w: &WeightsConfig,
) -> Vec<PlayerBreakdown> {
    let n = players.len();
    if n == 0 {
        return Vec::new();
    }

    let active_mask: Vec<bool> = players.iter().map(|p| !p.is_afk).collect();

    // A. Raw generation, global-netted quality donations, and allied economy credit
    let troops_gen: Vec<f64> = players
        .iter()
        .map(|p| (p.troops_gen.max(0)) as f64)
        .collect();
    let gold_gen: Vec<f64> = players.iter().map(|p| (p.gold_gen.max(0)) as f64).collect();
    let d_troop: Vec<f64> = players
        .iter()
        .map(|p| (p.troops_sent_qual.max(0)) as f64)
        .collect();
    let d_gold: Vec<f64> = players
        .iter()
        .map(|p| (p.gold_sent_qual.max(0)) as f64)
        .collect();
    let rail_trade: Vec<f64> = players
        .iter()
        .map(|p| {
            w.allied_rail_gold_weight * (p.allied_rail_gold.max(0) as f64)
                + w.allied_trade_gold_weight * (p.allied_trade_gold.max(0) as f64)
        })
        .collect();
    let e_ally: Vec<f64> = (0..n).map(|i| d_gold[i] + rail_trade[i]).collect();

    // Lobby-level support timeliness retention over active players so late/discounted
    // donations cannot re-inflate back to 1.0 under within-lobby normalization.
    let mut sum_d_troop = 0.0_f64;
    let mut sum_net_troop = 0.0_f64;
    let mut sum_d_gold = 0.0_f64;
    let mut sum_net_gold = 0.0_f64;
    let mut sum_rail_trade = 0.0_f64;
    for (i, p) in players.iter().enumerate() {
        if active_mask[i] {
            sum_d_troop += d_troop[i];
            sum_net_troop += (p.troops_sent_net.max(0)) as f64;
            sum_d_gold += d_gold[i];
            sum_net_gold += (p.gold_sent_net.max(0)) as f64;
            sum_rail_trade += rail_trade[i];
        }
    }
    let troop_retention = if sum_net_troop > 0.0 {
        (sum_d_troop / sum_net_troop).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let gold_retention = if sum_net_gold > 0.0 {
        (sum_d_gold / sum_net_gold).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let sum_e_ally = sum_d_gold + sum_rail_trade;
    let eco_retention = if sum_e_ally > 0.0 {
        ((sum_d_gold * gold_retention + sum_rail_trade) / sum_e_ally).clamp(0.0, 1.0)
    } else {
        1.0
    };

    // B. Support Score (S_sup) & Eco Support (S_eco)
    let g_bar_troop = mean_active(&troops_gen, &active_mask);
    let g_bar_gold = mean_active(&gold_gen, &active_mask);

    let r_troop: Vec<f64> = (0..n)
        .map(|i| {
            let denom = troops_gen[i] + w.effort_prior_fraction * g_bar_troop;
            if denom > 0.0 { d_troop[i] / denom } else { 0.0 }
        })
        .collect();
    let r_gold: Vec<f64> = (0..n)
        .map(|i| {
            let denom = gold_gen[i] + w.effort_prior_fraction * g_bar_gold;
            if denom > 0.0 { e_ally[i] / denom } else { 0.0 }
        })
        .collect();

    let norm_r_troop = normalize_stat_masked(&r_troop, &active_mask, w.max_stat_ratio);
    let norm_d_troop = normalize_stat_masked(&d_troop, &active_mask, w.max_stat_ratio);
    let mut troop_sup = combine_weighted(
        n,
        &[
            (w.support_rate_weight, norm_r_troop),
            (w.support_volume_weight, norm_d_troop),
        ],
    );
    for v in &mut troop_sup {
        *v *= troop_retention;
    }

    let norm_r_gold = normalize_stat_masked(&r_gold, &active_mask, w.max_stat_ratio);
    let norm_e_ally = normalize_stat_masked(&e_ally, &active_mask, w.max_stat_ratio);
    let mut eco_sup = combine_weighted(
        n,
        &[
            (w.support_rate_weight, norm_r_gold),
            (w.support_volume_weight, norm_e_ally),
        ],
    );
    for v in &mut eco_sup {
        *v *= eco_retention;
    }

    let sams_vec: Vec<f64> = players
        .iter()
        .map(|p| (p.sams_teammate.max(0)) as f64)
        .collect();
    let norm_sams = normalize_stat_masked(&sams_vec, &active_mask, w.max_stat_ratio);

    let has_troop_sup = d_troop
        .iter()
        .zip(&active_mask)
        .any(|(&v, &a)| a && v > 0.0);
    let has_eco_sup = e_ally.iter().zip(&active_mask).any(|(&v, &a)| a && v > 0.0);
    let s_sup = combine_weighted(
        n,
        &[
            (
                w.sup_troop_weight,
                if has_troop_sup { Some(troop_sup) } else { None },
            ),
            (
                w.sup_eco_weight,
                if has_eco_sup {
                    Some(eco_sup.clone())
                } else {
                    None
                },
            ),
            (w.sup_sam_weight, norm_sams),
        ],
    );

    // C. Slayer & Frontline Score (S_slay)
    let mut adj_conq = Vec::with_capacity(n);
    let mut adj_dmg = Vec::with_capacity(n);
    let mut tank_score = Vec::with_capacity(n);
    let mut asset_denial = Vec::with_capacity(n);

    for (i, p) in players.iter().enumerate() {
        let spawnkills = (p.nation_spawnkills_milli.max(0) as f64) / 1000.0;
        let nation_kills = (p.nation_kills_milli.max(0) as f64) / 1000.0;
        let bot_kills = p.bot_kills.max(0) as f64;
        let k_pts = w.conquest_spawnkill_weight * spawnkills
            + w.conquest_nation_kill_weight * nation_kills
            + w.conquest_bot_kill_weight * bot_kills;

        let recv = p.troops_recv.max(0) as f64;
        let f_i = recv / (troops_gen[i] + recv + 1.0);
        adj_conq.push(k_pts / (1.0 + w.funnel_conquest_discount * f_i));
        adj_dmg
            .push((p.nation_troops_killed.max(0) as f64) / (1.0 + w.funnel_damage_discount * f_i));
        tank_score.push(p.tank_score.max(0) as f64);
        let raw_asset = (p.enemy_assets as f64)
            + (p.naval_denial.max(0) as f64)
            + w.warship_effectiveness_weight * (p.warship_effectiveness.max(0) as f64)
            + (p.net_enemy_nuke_dmg as f64);
        asset_denial.push(raw_asset.max(0.0));
    }

    let s_slay = combine_weighted(
        n,
        &[
            (
                w.slay_conq_weight,
                normalize_stat_masked(&adj_conq, &active_mask, w.max_stat_ratio),
            ),
            (
                w.slay_dmg_weight,
                normalize_stat_masked(&adj_dmg, &active_mask, w.max_stat_ratio),
            ),
            (
                w.slay_tank_weight,
                normalize_stat_masked(&tank_score, &active_mask, w.max_stat_ratio),
            ),
            (
                w.slay_asset_weight,
                normalize_stat_masked(&asset_denial, &active_mask, w.max_stat_ratio),
            ),
        ],
    );

    // D. Role-Adaptive Core (Generalized Power Mean r = 4.0) & Macro Foundation
    let r = w.role_power_r.max(1.0);
    let s_role_raw: Vec<f64> = (0..n)
        .map(|i| ((s_slay[i].powf(r) + s_sup[i].powf(r)) / 2.0).powf(1.0 / r))
        .collect();
    let s_role_bar = mean_active(&s_role_raw, &active_mask);
    let s_role: Vec<f64> = if s_role_bar > 0.0 {
        s_role_raw.iter().map(|&v| v / s_role_bar).collect()
    } else {
        vec![1.0; n]
    };

    let units_built: Vec<f64> = players
        .iter()
        .map(|p| (p.units_built.max(0)) as f64)
        .collect();
    let peak_tiles: Vec<f64> = players
        .iter()
        .map(|p| (p.peak_tiles.max(0)) as f64)
        .collect();

    let s_macro = combine_weighted(
        n,
        &[
            (
                w.macro_gold_weight,
                normalize_stat_masked(&gold_gen, &active_mask, w.max_stat_ratio),
            ),
            (
                w.macro_troop_weight,
                normalize_stat_masked(&troops_gen, &active_mask, w.max_stat_ratio),
            ),
            (
                w.macro_structures_weight,
                normalize_stat_masked(&units_built, &active_mask, w.max_stat_ratio),
            ),
            (
                w.macro_tiles_weight,
                normalize_stat_masked(&peak_tiles, &active_mask, w.max_stat_ratio),
            ),
        ],
    );

    // E. Behavioral Multipliers & Final Contribution (C_i)
    let mut out = Vec::with_capacity(n);
    for (i, p) in players.iter().enumerate() {
        let base_score = w.weight_role * s_role[i] + w.weight_macro * s_macro[i];

        // 1. Unbordered Cap & Growth-Curve Waste
        let cap_frac = (p.unbordered_cap_ticks.max(0) as f64) / (p.active_ticks.max(1) as f64);
        let regen_waste = p.unbordered_regen_waste.max(0) as f64;
        let regen_frac = regen_waste / (troops_gen[i] + regen_waste + 1.0);
        let w_i = 0.50 * cap_frac + 0.50 * regen_frac;
        let cap_mult =
            1.0 - (w.cap_waste_slope * (w_i - w.cap_waste_grace).max(0.0)).min(w.cap_penalty_max);

        // 2. Structure Feed Penalty
        let fed_val = (p.structures_fed_milli.max(0) as f64) / 1000.0;
        let fed_ratio = fed_val / (units_built[i].max(3.0));
        let feed_mult = 1.0
            - (w.feed_ratio_slope * (fed_ratio - w.feed_ratio_grace).max(0.0))
                .min(w.feed_penalty_max);

        // 3. Early Death with Heroic Waiver
        let spawnkills = (p.nation_spawnkills_milli.max(0) as f64) / 1000.0;
        let early_death_mult = if let Some(killed_at) = p.killed_at
            && meta.num_turns > 0
            && (killed_at as f64 / meta.num_turns as f64) < w.early_death_threshold_pct
        {
            if spawnkills >= 1.0 || r_troop[i] >= w.early_death_waiver_troop_rate {
                1.0
            } else {
                w.early_death_multiplier
            }
        } else {
            1.0
        };

        // 4. Betrayal Penalty
        let betrayal_mult = 1.0
            - (w.betrayal_penalty_per * (p.betrayals.max(0) as f64)).min(w.betrayal_penalty_cap);

        let contribution =
            (base_score * cap_mult * feed_mult * early_death_mult * betrayal_mult).max(0.01);

        out.push(PlayerBreakdown {
            external_id: p.external_id.clone(),
            is_afk: p.is_afk,
            survival_secs: p.survival_secs,
            early_death_legit: p.early_death_legit,
            s_slay: s_slay[i],
            s_sup: s_sup[i],
            s_eco: eco_sup[i],
            s_role: s_role[i],
            s_macro: s_macro[i],
            base_score,
            cap_mult,
            feed_mult,
            early_death_mult,
            betrayal_mult,
            contribution,
        });
    }

    out
}

/// Compute `hvn-elo-v2-lite` contributions from `?turns=false` summary stats (Section 1.5).
pub fn compute_lite_contributions(
    meta: &MatchMeta,
    players: &[LitePlayerStats],
    w: &WeightsConfig,
) -> Vec<Contribution> {
    let n = players.len();
    if n == 0 {
        return Vec::new();
    }

    let active_mask: Vec<bool> = players
        .iter()
        .map(|p| !p.is_afk && p.stats.is_some())
        .collect();

    let extract = |f: fn(&PlayerMatchStats) -> f64| -> Vec<f64> {
        players
            .iter()
            .map(|p| p.stats.as_ref().map(f).unwrap_or(0.0).max(0.0))
            .collect()
    };

    // Category 1: Combat (attacks_sent + attacks_recv)
    let combat = combine_weighted(
        n,
        &[
            (
                1.0,
                normalize_stat_masked(&extract(|s| s.attacks_sent), &active_mask, w.max_stat_ratio),
            ),
            (
                1.0,
                normalize_stat_masked(&extract(|s| s.attacks_recv), &active_mask, w.max_stat_ratio),
            ),
        ],
    );
    // Category 2: Conquests
    let conquests = combine_weighted(
        n,
        &[
            (
                1.0,
                normalize_stat_masked(
                    &extract(|s| s.nations_conquered),
                    &active_mask,
                    w.max_stat_ratio,
                ),
            ),
            (
                1.0,
                normalize_stat_masked(
                    &extract(|s| s.bots_conquered),
                    &active_mask,
                    w.max_stat_ratio,
                ),
            ),
            (
                1.0,
                normalize_stat_masked(&extract(|s| s.human_kills), &active_mask, w.max_stat_ratio),
            ),
        ],
    );
    // Category 3: Territory
    let territory = combine_weighted(
        n,
        &[
            (
                1.0,
                normalize_stat_masked(&extract(|s| s.peak_tiles), &active_mask, w.max_stat_ratio),
            ),
            (
                1.0,
                normalize_stat_masked(&extract(|s| s.final_tiles), &active_mask, w.max_stat_ratio),
            ),
            (
                1.0,
                normalize_stat_masked(&extract(|s| s.peak_troops), &active_mask, w.max_stat_ratio),
            ),
        ],
    );
    // Category 4: Economy (earned gold excluding received gold donations at index 6)
    let economy =
        normalize_stat_masked(&extract(|s| s.gold_earned), &active_mask, w.max_stat_ratio);
    // Category 5: Assets (units built, enemy assets destroyed, and effective warships deployed)
    let warship_eff_vec: Vec<f64> = players
        .iter()
        .map(|p| {
            p.stats
                .as_ref()
                .map(|s| {
                    compute_lite_warship_effectiveness(
                        s.warships_built,
                        s.warships_destroyed,
                        s.warships_lost,
                        s.enemy_transports_destroyed,
                        s.enemy_trades_raided,
                    )
                })
                .unwrap_or(0.0)
        })
        .collect();
    let assets = combine_weighted(
        n,
        &[
            (
                1.0,
                normalize_stat_masked(&extract(|s| s.units_built), &active_mask, w.max_stat_ratio),
            ),
            (
                1.0,
                normalize_stat_masked(
                    &extract(|s| s.enemy_assets_destroyed),
                    &active_mask,
                    w.max_stat_ratio,
                ),
            ),
            (
                w.warship_effectiveness_weight,
                normalize_stat_masked(&warship_eff_vec, &active_mask, w.max_stat_ratio),
            ),
        ],
    );

    let has_any = |v: &[f64]| v.iter().any(|&x| x > 0.0);
    let base = combine_weighted(
        n,
        &[
            (
                w.lite_weight_combat,
                if has_any(&combat) { Some(combat) } else { None },
            ),
            (
                w.lite_weight_conquests,
                if has_any(&conquests) {
                    Some(conquests)
                } else {
                    None
                },
            ),
            (
                w.lite_weight_territory,
                if has_any(&territory) {
                    Some(territory)
                } else {
                    None
                },
            ),
            (w.lite_weight_economy, economy),
            (
                w.lite_weight_assets,
                if has_any(&assets) { Some(assets) } else { None },
            ),
        ],
    );

    players
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut score = if base[i] > 0.0 { base[i] } else { 0.01 };
            if let Some(st) = &p.stats {
                if let Some(killed_at) = st.killed_at
                    && meta.num_turns > 0
                    && (killed_at / meta.num_turns as f64) < w.early_death_threshold_pct
                {
                    score *= w.early_death_multiplier;
                }
                if st.betrayals > 0.0 {
                    let pen = (w.betrayal_penalty_per * st.betrayals).min(w.betrayal_penalty_cap);
                    score *= 1.0 - pen;
                }
            }
            Contribution {
                external_id: p.external_id.clone(),
                is_afk: p.is_afk || p.stats.is_none(),
                survival_secs: p.survival_secs,
                early_death_legit: p.early_death_legit,
                contribution: score.max(0.01),
            }
        })
        .collect()
}

/// Compute effectiveness-weighted warship contribution from `?turns=false` stats.
///
/// Putting out warships only earns credit when those warships are effective (sinking enemy
/// warships, sinking enemy transports, or raiding enemy trade ships), scaled by survival/K:D
/// efficiency so spamming ineffective warships yields `0.0`.
pub fn compute_lite_warship_effectiveness(
    warships_built: f64,
    warships_destroyed: f64,
    warships_lost: f64,
    enemy_transports_destroyed: f64,
    enemy_trades_raided: f64,
) -> f64 {
    if warships_built <= 0.0 {
        return 0.0;
    }
    let raw_impact = 2.0 * warships_destroyed.max(0.0)
        + 1.5 * enemy_transports_destroyed.max(0.0)
        + 0.5 * enemy_trades_raided.max(0.0);
    if raw_impact <= 0.0 {
        return 0.0;
    }
    let efficiency = (raw_impact / (warships_lost.max(0.0) + 1.0)).clamp(0.0, 2.5);
    let eff_factor = 0.5 + 0.5 * (efficiency / 2.5);
    raw_impact * eff_factor + 0.25 * warships_built.min(raw_impact)
}

/// Whether a match counts for ratings at all: long enough, enough active humans, standard rules.
pub fn is_eligible(meta: &MatchMeta, active_humans: usize, w: &WeightsConfig) -> bool {
    meta.duration_secs >= w.min_duration_secs
        && active_humans >= w.min_active_humans
        && !(w.skip_modded_rules && meta.is_modded_rules)
}

/// `rating_swing` of an eligible match that waits for its replay to be verified.
pub const PENDING_SWING: &str = "Pending";

/// Apply the `hvn-elo-v2.1` outer chronological rating equation to a single match (Section 1.3).
pub fn rate_match(
    input: &RateMatchInput,
    current_ratings: &HashMap<String, PlayerRatingState>,
    frozen_day_offset: f64,
    w: &WeightsConfig,
) -> Vec<RatingDelta> {
    let active_indices: Vec<usize> = input
        .contributions
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.is_afk)
        .map(|(idx, _)| idx)
        .collect();
    let active_humans = active_indices.len();

    let is_rated = is_eligible(&input.meta, active_humans, w)
        && (input.mode == EloMode::Full || w.rate_unverified);

    if !is_rated {
        return input
            .contributions
            .iter()
            .map(|c| {
                let st = current_ratings
                    .get(&c.external_id)
                    .cloned()
                    .unwrap_or_else(|| PlayerRatingState::with_config(&c.external_id, w));
                RatingDelta {
                    external_id: c.external_id.clone(),
                    rated: false,
                    won: input.meta.humans_won,
                    contribution: c.contribution,
                    rating_before: st.rating,
                    rating_after: st.rating,
                    delta: 0.0,
                    rd_after: st.rd,
                    wins_after: st.wins,
                    losses_after: st.losses,
                    streak_after: st.streak,
                    games_played_after: st.games_played,
                }
            })
            .collect();
    }

    // Lobby normalization over non-AFK active humans only.
    let c_bar = active_indices
        .iter()
        .map(|&idx| input.contributions[idx].contribution)
        .sum::<f64>()
        / active_humans as f64;
    let variance = active_indices
        .iter()
        .map(|&idx| {
            let d = input.contributions[idx].contribution - c_bar;
            d * d
        })
        .sum::<f64>()
        / active_humans as f64;
    let sigma_c = variance.sqrt().max(w.sigma_floor);

    let r_eff = w.difficulty_benchmark(&input.meta.difficulty) + frozen_day_offset;
    let s_team = if input.meta.humans_won { 1.0 } else { 0.0 };
    let base_alpha = match input.mode {
        EloMode::Full => w.alpha_full,
        EloMode::Lite => w.alpha_lite,
    };
    let lobby_damp = (active_humans as f64 / w.small_lobby_scale_denom).min(1.0);

    input
        .contributions
        .iter()
        .map(|c| {
            let st = current_ratings
                .get(&c.external_id)
                .cloned()
                .unwrap_or_else(|| PlayerRatingState::with_config(&c.external_id, w));
            if c.is_afk {
                return RatingDelta {
                    external_id: c.external_id.clone(),
                    rated: false,
                    won: input.meta.humans_won,
                    contribution: c.contribution,
                    rating_before: st.rating,
                    rating_after: st.rating,
                    delta: 0.0,
                    rd_after: st.rd,
                    wins_after: st.wins,
                    losses_after: st.losses,
                    streak_after: st.streak,
                    games_played_after: st.games_played,
                };
            }
            let k = w.k_factor(st.games_played);
            let expected = expected_score(st.rating, r_eff);

            let early_damp = if c.early_death_legit && w.early_death_dampen_secs > 0.0 {
                (c.survival_secs.max(0) as f64 / w.early_death_dampen_secs).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let alpha_eff = base_alpha * lobby_damp * early_damp;
            let perf_term = alpha_eff * ((c.contribution - c_bar) / sigma_c).tanh();

            let raw_after = (st.rating + k * ((s_team - expected) + perf_term)).max(w.min_rating);
            let after = round2(raw_after);
            let delta = round2(after - st.rating);
            let rd_after = round2((st.rd * 0.96).max(50.0));
            let (wins_after, losses_after, streak_after) = if input.meta.humans_won {
                (
                    st.wins + 1,
                    st.losses,
                    if st.streak >= 0 { st.streak + 1 } else { 1 },
                )
            } else {
                (
                    st.wins,
                    st.losses + 1,
                    if st.streak <= 0 { st.streak - 1 } else { -1 },
                )
            };

            RatingDelta {
                external_id: c.external_id.clone(),
                rated: true,
                won: input.meta.humans_won,
                contribution: c.contribution,
                rating_before: st.rating,
                rating_after: after,
                delta,
                rd_after,
                wins_after,
                losses_after,
                streak_after,
                games_played_after: st.games_played + 1,
            }
        })
        .collect()
}

/// Format a match-level rating swing string from rated player deltas.
pub fn format_rating_swing(deltas: &[RatingDelta]) -> String {
    let mut best_pos = 0.0_f64;
    let mut worst_neg = 0.0_f64;
    let mut any_rated = false;
    for u in deltas {
        if !u.rated {
            continue;
        }
        any_rated = true;
        if u.delta > best_pos {
            best_pos = u.delta;
        }
        if u.delta < worst_neg {
            worst_neg = u.delta;
        }
    }
    if !any_rated {
        return "Unrated".to_string();
    }
    if best_pos > 0.0 && worst_neg < 0.0 {
        format!("+{best_pos:.1} / {worst_neg:.1}")
    } else if best_pos > 0.0 {
        format!("+{best_pos:.1}")
    } else if worst_neg < 0.0 {
        format!("{worst_neg:.1}")
    } else {
        "0.0".to_string()
    }
}

/// Per-match role scores for one active player used by Bradley-Terry sub-ladders.
#[derive(Debug, Clone, PartialEq)]
pub struct RoleMatchPlayer {
    pub player_id: i64,
    pub s_slay: f64,
    pub s_sup: f64,
    pub s_eco: f64,
}

/// One full-telemetry match inside the rolling 30-day sub-ladder window.
#[derive(Debug, Clone, PartialEq)]
pub struct RoleWindowMatch {
    pub players: Vec<RoleMatchPlayer>,
}

/// One player's solved Bradley-Terry rating on a role sub-ladder.
#[derive(Debug, Clone, PartialEq)]
pub struct RoleLadderEntry {
    pub player_id: i64,
    pub rating: f64,
    pub theta: f64,
    pub games_played: i64,
    pub avg_role_score: f64,
}

/// Output of `solve_role_subladders_parallel`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RoleLadders {
    pub slayer: Vec<RoleLadderEntry>,
    pub feeder: Vec<RoleLadderEntry>,
    pub rail_eco: Vec<RoleLadderEntry>,
}

/// Solve the 3 parallel 30-day Bradley-Terry role sub-ladders (`slayer`, `feeder`, `rail-eco`)
/// using `rayon` (Section 1.3 & Section 4.2).
pub fn solve_role_subladders_parallel(
    window_matches: &[RoleWindowMatch],
    warm_thetas: &HashMap<String, HashMap<i64, f64>>,
    w: &WeightsConfig,
) -> RoleLadders {
    type RoleScoreExtractor = fn(&RoleMatchPlayer) -> f64;
    let roles: [(&str, RoleScoreExtractor); 3] = [
        ("slayer", |p| p.s_slay),
        ("feeder", |p| p.s_sup),
        ("rail-eco", |p| p.s_eco),
    ];

    let solved: Vec<(&str, Vec<RoleLadderEntry>)> = roles
        .par_iter()
        .map(|&(role_name, score_fn)| {
            let warm = warm_thetas.get(role_name);
            let entries = solve_single_role_bt(window_matches, score_fn, warm, w);
            (role_name, entries)
        })
        .collect();

    let mut out = RoleLadders::default();
    for (role_name, entries) in solved {
        match role_name {
            "slayer" => out.slayer = entries,
            "feeder" => out.feeder = entries,
            "rail-eco" => out.rail_eco = entries,
            _ => {}
        }
    }
    out
}

fn solve_single_role_bt(
    window_matches: &[RoleWindowMatch],
    score_fn: fn(&RoleMatchPlayer) -> f64,
    warm_thetas: Option<&HashMap<i64, f64>>,
    w: &WeightsConfig,
) -> Vec<RoleLadderEntry> {
    let mut id_to_idx: HashMap<i64, usize> = HashMap::new();
    let mut idx_to_id: Vec<i64> = Vec::new();
    let mut games_count: Vec<i64> = Vec::new();
    let mut score_sum: Vec<f64> = Vec::new();

    // Pre-aggregate pairwise duels keyed by (min_idx, max_idx) -> (total_w, wins_for_low)
    let mut pair_acc: HashMap<(usize, usize), (f64, f64)> = HashMap::new();
    let p_exp = w.subladder_duel_exponent;

    for m in window_matches {
        let count = m.players.len();
        if count < w.subladder_min_humans {
            continue;
        }
        let w_match = (count as f64).sqrt() / (count - 1) as f64;

        let mut local: Vec<(usize, f64)> = Vec::with_capacity(count);
        for pl in &m.players {
            let idx = *id_to_idx.entry(pl.player_id).or_insert_with(|| {
                let next = idx_to_id.len();
                idx_to_id.push(pl.player_id);
                games_count.push(0);
                score_sum.push(0.0);
                next
            });
            let s = score_fn(pl).max(0.0);
            games_count[idx] += 1;
            score_sum[idx] += s;
            local.push((idx, s));
        }

        for a in 0..local.len() {
            let (ia, sa) = local[a];
            let sa_p = sa.powf(p_exp);
            for &(ib, sb) in &local[(a + 1)..] {
                if ia == ib {
                    continue;
                }
                let sb_p = sb.powf(p_exp);
                let denom = sa_p + sb_p;
                let res_a = if denom > 0.0 { sa_p / denom } else { 0.5 };
                let (low, high, res_low) = if ia < ib {
                    (ia, ib, res_a)
                } else {
                    (ib, ia, 1.0 - res_a)
                };
                let entry = pair_acc.entry((low, high)).or_insert((0.0, 0.0));
                entry.0 += w_match;
                entry.1 += w_match * res_low;
            }
        }
    }

    let n = idx_to_id.len();
    if n == 0 {
        return Vec::new();
    }

    // Flat contiguous vectors for cache-friendly Newton-Raphson iterations.
    let mut pair_i = Vec::with_capacity(pair_acc.len());
    let mut pair_j = Vec::with_capacity(pair_acc.len());
    let mut pair_w = Vec::with_capacity(pair_acc.len());
    let mut pair_wins_low = Vec::with_capacity(pair_acc.len());
    for ((lo, hi), (tw, wl)) in pair_acc {
        pair_i.push(lo);
        pair_j.push(hi);
        pair_w.push(tw);
        pair_wins_low.push(wl);
    }

    let mut theta: Vec<f64> = idx_to_id
        .iter()
        .map(|pid| {
            warm_thetas
                .and_then(|m| m.get(pid).copied())
                .unwrap_or(0.0)
                .clamp(-8.0, 8.0)
        })
        .collect();

    let prior = w.subladder_virtual_draws.max(0.01);
    let mut grad = vec![0.0_f64; n];
    let mut hess = vec![0.0_f64; n];

    for _iter in 0..40 {
        grad.fill(0.0);
        hess.fill(0.0);

        // Virtual draws against a dummy average player at theta = 0.0
        for idx in 0..n {
            let p_virt = 1.0 / (1.0 + (-theta[idx]).exp());
            grad[idx] += prior * (0.5 - p_virt);
            hess[idx] += prior * p_virt * (1.0 - p_virt);
        }

        for k in 0..pair_i.len() {
            let i = pair_i[k];
            let j = pair_j[k];
            let tw = pair_w[k];
            let wl = pair_wins_low[k];
            let diff = (theta[i] - theta[j]).clamp(-15.0, 15.0);
            let prob_i = 1.0 / (1.0 + (-diff).exp());
            let g = wl - tw * prob_i;
            let h = tw * prob_i * (1.0 - prob_i);
            grad[i] += g;
            grad[j] -= g;
            hess[i] += h;
            hess[j] += h;
        }

        let mut max_step = 0.0_f64;
        for idx in 0..n {
            if hess[idx] > 1e-12 {
                let step = (grad[idx] / hess[idx]).clamp(-1.0, 1.0);
                theta[idx] = (theta[idx] + step).clamp(-10.0, 10.0);
                max_step = max_step.max(step.abs());
            }
        }

        // Re-center mean theta to 0.0
        let mean_t = theta.iter().sum::<f64>() / n as f64;
        for t in &mut theta {
            *t -= mean_t;
        }

        if max_step < 1e-6 {
            break;
        }
    }

    let scale = 400.0 / 10.0_f64.ln();
    let mut entries: Vec<RoleLadderEntry> = (0..n)
        .filter(|&idx| games_count[idx] >= w.subladder_min_games)
        .map(|idx| RoleLadderEntry {
            player_id: idx_to_id[idx],
            rating: round2((w.subladder_center + theta[idx] * scale).max(w.min_rating)),
            theta: theta[idx],
            games_played: games_count[idx],
            avg_role_score: round2(score_sum[idx] / games_count[idx].max(1) as f64),
        })
        .collect();

    entries.sort_by(|a, b| {
        b.rating
            .total_cmp(&a.rating)
            .then_with(|| b.games_played.cmp(&a.games_played))
            .then_with(|| a.player_id.cmp(&b.player_id))
    });
    entries
}

/// Deterministic Elo update for an individual named AI Nation against the human team's average rating.
pub fn evaluate_ai_nation_outcome(
    nation_rating: f64,
    games_played: i64,
    opponent_avg_rating: f64,
    won: bool,
    cfg: &WeightsConfig,
) -> (f64, f64) {
    let expected = expected_score(nation_rating, opponent_avg_rating);
    let actual = if won { 1.0 } else { 0.0 };
    let k = cfg.k_factor(games_played);
    let after = round2((nation_rating + k * (actual - expected)).max(cfg.min_rating));
    let delta = round2(after - nation_rating);
    (after, delta)
}

/// Compute a clan's aggregate standing from its members' `(rating, last_delta, wins, losses)`.
pub fn aggregate_nation(members: &[(f64, f64, i64, i64)]) -> NationAggregate {
    if members.is_empty() {
        return NationAggregate {
            avg_rating: active_config().initial_rating,
            last_delta: 0.0,
            active_players: 0,
            wins: 0,
            losses: 0,
        };
    }

    let count = members.len() as f64;
    let avg_rating = round2(members.iter().map(|m| m.0).sum::<f64>() / count);
    let last_delta = round2(members.iter().map(|m| m.1).sum::<f64>() / count);
    let wins = members.iter().map(|m| m.2).sum();
    let losses = members.iter().map(|m| m.3).sum();

    NationAggregate {
        avg_rating,
        last_delta,
        active_players: members.len() as i64,
        wins,
        losses,
    }
}

/// Map numeric Elo rating to UI tier badge (`S`, `A`, `B`, `C`).
pub fn rating_tier(rating: f64) -> &'static str {
    if rating >= 1200.0 {
        "S"
    } else if rating >= 1075.0 {
        "A"
    } else if rating >= 950.0 {
        "B"
    } else {
        "C"
    }
}

/// Format integer streak (`+3` -> `"W3"`, `-2` -> `"L2"`, `0` -> `"—"`).
pub fn format_streak(streak: i64) -> String {
    if streak > 0 {
        format!("W{streak}")
    } else if streak < 0 {
        format!("L{}", streak.unsigned_abs())
    } else {
        "—".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_meta() -> MatchMeta {
        MatchMeta {
            difficulty: "Hard".to_string(),
            duration_secs: 600,
            num_turns: 6000,
            is_modded_rules: false,
            humans_won: true,
        }
    }

    fn base_feature(id: &str) -> PlayerFeatureRow {
        PlayerFeatureRow {
            external_id: id.to_string(),
            player_id: 0,
            is_afk: false,
            survival_secs: 600,
            early_death_legit: false,
            troops_gen: 500_000,
            troops_sent_net: 0,
            troops_sent_qual: 0,
            troops_recv: 0,
            gold_gen: 500_000,
            gold_sent_net: 0,
            gold_sent_qual: 0,
            gold_recv: 0,
            allied_rail_gold: 0,
            allied_trade_gold: 0,
            nation_kills_milli: 0,
            nation_spawnkills_milli: 0,
            bot_kills: 0,
            nation_troops_killed: 0,
            tank_score: 0,
            enemy_assets: 0,
            naval_denial: 0,
            warships_built: 0,
            warship_effectiveness: 0,
            net_enemy_nuke_dmg: 0,
            sams_teammate: 0,
            units_built: 10,
            structures_fed_milli: 0,
            peak_tiles: 20_000,
            active_ticks: 5_000,
            unbordered_cap_ticks: 0,
            unbordered_regen_waste: 0,
            killed_at: None,
            betrayals: 0,
        }
    }

    #[test]
    fn test_1_small_feeder_beats_big_one_time_donor_and_tiny_afk_cannot_cheese() {
        let w = WeightsConfig::default();
        let meta = default_meta();

        // Small 50% feeder: 300k gen, 150k net donated
        let mut small_feeder = base_feature("small_feeder");
        small_feeder.troops_gen = 300_000;
        small_feeder.troops_sent_net = 150_000;
        small_feeder.troops_sent_qual = 150_000;

        // Big 1-time donor: 1.5M gen, 160k donated (~10.7% effort)
        let mut big_donor = base_feature("big_donor");
        big_donor.troops_gen = 1_500_000;
        big_donor.troops_sent_net = 160_000;
        big_donor.troops_sent_qual = 160_000;

        // Tiny low-gen cheeser: 20k gen, 10k donated (50% raw, but Bayesian prior suppresses rate!)
        let mut tiny_cheeser = base_feature("tiny_cheeser");
        tiny_cheeser.troops_gen = 20_000;
        tiny_cheeser.troops_sent_net = 10_000;
        tiny_cheeser.troops_sent_qual = 10_000;

        let filler1 = base_feature("filler1");
        let filler2 = base_feature("filler2");

        let b = compute_v2_contributions(
            &meta,
            &[small_feeder, big_donor, tiny_cheeser, filler1, filler2],
            &w,
        );
        assert!(
            b[0].s_sup > b[1].s_sup,
            "small 50% feeder ({}) must out-support big 1-time donor ({})",
            b[0].s_sup,
            b[1].s_sup
        );
        assert!(
            b[0].s_sup > b[2].s_sup,
            "small active feeder ({}) must crush tiny 20k/10k cheeser ({})",
            b[0].s_sup,
            b[2].s_sup
        );
        assert!(
            b[1].s_sup > b[2].s_sup,
            "real 160k donor ({}) must beat tiny 10k cheeser ({})",
            b[1].s_sup,
            b[2].s_sup
        );
    }

    #[test]
    fn test_2_carry_and_feeder_score_symmetrically_while_greedy_receiver_drops() {
        let w = WeightsConfig::default();
        let meta = default_meta();

        // Funneled Carry: 0 donations, 4 Nation kills, strong frontline damage
        let mut carry = base_feature("carry");
        carry.troops_recv = 400_000;
        carry.nation_kills_milli = 4_000;
        carry.nation_troops_killed = 1_200_000;
        carry.tank_score = 400_000;
        carry.enemy_assets = 25;

        // Pure Feeder: 0 kills, high troop & eco support
        let mut feeder = base_feature("feeder");
        feeder.troops_sent_net = 400_000;
        feeder.troops_sent_qual = 480_000;
        feeder.gold_sent_net = 350_000;
        feeder.gold_sent_qual = 400_000;
        feeder.allied_rail_gold = 150_000;

        // Greedy receiver: 0 kills, 0 donations, hogged troops
        let mut greedy = base_feature("greedy");
        greedy.troops_recv = 400_000;

        // Two average teammates
        let mut mid1 = base_feature("mid1");
        mid1.nation_kills_milli = 1_000;
        mid1.nation_troops_killed = 300_000;
        mid1.troops_sent_net = 100_000;
        mid1.troops_sent_qual = 100_000;

        let mut mid2 = base_feature("mid2");
        mid2.nation_kills_milli = 1_000;
        mid2.nation_troops_killed = 300_000;
        mid2.troops_sent_net = 100_000;
        mid2.troops_sent_qual = 100_000;

        let b = compute_v2_contributions(&meta, &[carry, feeder, greedy, mid1, mid2], &w);
        assert!(
            b[0].contribution > b[2].contribution && b[1].contribution > b[2].contribution,
            "carry ({}) and feeder ({}) must both beat greedy receiver ({})",
            b[0].contribution,
            b[1].contribution,
            b[2].contribution
        );
        // Carry and feeder should both sit well above average via r=4.0 role-adaptive core
        let ratio = (b[0].s_role / b[1].s_role).max(b[1].s_role / b[0].s_role);
        assert!(
            ratio < 1.35,
            "carry ({}) and feeder ({}) role scores should be symmetric (ratio={ratio:.2})",
            b[0].s_role,
            b[1].s_role
        );
    }

    #[test]
    fn test_3_global_netting_cancels_ping_pong_and_ring_loops() {
        // Pure global netting property: sent == recv -> net == 0 -> D_i == 0
        // Both A <-> B (100k each way) and A -> B -> C -> A (100k around ring) yield sent - recv == 0.
        let w = WeightsConfig::default();
        let meta = default_meta();

        let make_ring_farmer = |id: &str| {
            let sent = 200_000_i64;
            let recv = 200_000_i64;
            let net = (sent - recv).max(0);
            let mut f = base_feature(id);
            f.troops_sent_net = net;
            f.troops_sent_qual = net;
            f.troops_recv = recv;
            f.gold_sent_net = net;
            f.gold_sent_qual = net;
            f.gold_recv = recv;
            f
        };

        let a = make_ring_farmer("A");
        let b_p = make_ring_farmer("B");
        let c = make_ring_farmer("C");
        let res = compute_v2_contributions(&meta, &[a, b_p, c], &w);
        for p in &res {
            assert_eq!(
                p.s_sup, 0.0,
                "ring farmer {} must get 0 support credit",
                p.external_id
            );
        }
    }

    #[test]
    fn test_4_allied_rail_city_credits_eco_while_dead_end_earns_zero() {
        let w = WeightsConfig::default();
        let meta = default_meta();

        let mut rail_architect = base_feature("rail_architect");
        rail_architect.allied_rail_gold = 300_000;

        let mut dead_end = base_feature("dead_end");
        dead_end.allied_rail_gold = 0;

        let filler = base_feature("filler");

        let res = compute_v2_contributions(&meta, &[rail_architect, dead_end, filler], &w);
        assert!(res[0].s_eco > 0.0);
        assert_eq!(res[1].s_eco, 0.0);
        assert!(res[0].contribution > res[1].contribution);
    }

    #[test]
    fn test_5_spawnkills_outweigh_normal_kills_and_split_damage_credit() {
        let w = WeightsConfig::default();
        let meta = default_meta();

        // Spawnkill split 50/50 between p1 and p2 (0.5 spawnkills each = 500 milli)
        let mut p1 = base_feature("p1");
        p1.nation_spawnkills_milli = 500;
        let mut p2 = base_feature("p2");
        p2.nation_spawnkills_milli = 500;

        // Post-spawn kill for p3 (1.0 kill = 1000 milli, worth 1.00 vs 2.25*0.5=1.125)
        let mut p3 = base_feature("p3");
        p3.nation_kills_milli = 1_000;

        let res = compute_v2_contributions(&meta, &[p1, p2, p3], &w);
        assert!(
            (res[0].s_slay - res[1].s_slay).abs() < 1e-9,
            "equal damage split must yield identical slayer score"
        );
        assert!(
            res[0].s_slay > res[2].s_slay,
            "0.5 spawnkill (1.125 pts) must outscore 1.0 normal kill (1.00 pts)"
        );
    }

    #[test]
    fn test_6_unbordered_regen_waste_penalizes_while_bordering_nation_is_exempt() {
        let w = WeightsConfig::default();
        let meta = default_meta();

        // Unbordered player sitting at 88% cap accumulating soft regen waste
        let mut hoarder = base_feature("hoarder");
        hoarder.unbordered_cap_ticks = 0;
        hoarder.unbordered_regen_waste = 450_000;

        // Nation-bordering player at 98% cap (exempt -> 0 unbordered ticks & 0 unbordered waste)
        let mut frontliner = base_feature("frontliner");
        frontliner.unbordered_cap_ticks = 0;
        frontliner.unbordered_regen_waste = 0;

        let res = compute_v2_contributions(&meta, &[hoarder, frontliner], &w);
        assert!(
            res[0].cap_mult < 1.0,
            "unbordered regen waste must reduce CapMult (got {})",
            res[0].cap_mult
        );
        assert_eq!(
            res[1].cap_mult, 1.0,
            "Nation-bordering player must incur 0 cap penalty"
        );
        assert!(res[1].contribution > res[0].contribution);
    }

    #[test]
    fn test_7_daily_offsets_cap_swing_anon_identical_and_lite_fallback_clean() {
        let w = WeightsConfig {
            rate_unverified: true,
            ..Default::default()
        };

        // Daily offset never exceeds +/- 6.0 per day
        let res = compute_next_day_offset(0.0, 2, 100, 70, 100, &w);
        assert!(res.updated);
        assert!(
            res.offset > 0.0 && res.offset <= 6.0,
            "daily swing must be capped at +6.0 (got {})",
            res.offset
        );
        let res_neg = compute_next_day_offset(0.0, 95, 100, 30, 100, &w);
        assert!(res_neg.offset < 0.0 && res_neg.offset >= -6.0);

        // < 20 difficulty games holds prior offset unchanged
        let held = compute_next_day_offset(12.5, 1, 10, 5, 15, &w);
        assert!(!held.updated);
        assert_eq!(held.offset, 12.5);

        // Anon usernames produce byte-for-byte identical deltas & lite fallback runs cleanly
        let meta = default_meta();
        let mk_lite = |id: &str| LitePlayerStats {
            external_id: id.to_string(),
            is_afk: false,
            survival_secs: 600,
            early_death_legit: false,
            stats: Some(PlayerMatchStats {
                attacks_sent: 500_000.0,
                attacks_recv: 200_000.0,
                nations_conquered: 2.0,
                bots_conquered: 5.0,
                human_kills: 0.0,
                peak_tiles: 30_000.0,
                final_tiles: 25_000.0,
                peak_troops: 400_000.0,
                gold_earned: 300_000.0,
                units_built: 8.0,
                enemy_assets_destroyed: 5.0,
                warships_built: 0.0,
                warships_destroyed: 0.0,
                warships_lost: 0.0,
                enemy_transports_destroyed: 0.0,
                enemy_trades_raided: 0.0,
                killed_at: None,
                betrayals: 0.0,
            }),
        };
        let contribs =
            compute_lite_contributions(&meta, &[mk_lite("Anon1"), mk_lite("NamedPlayer")], &w);
        let input = RateMatchInput {
            meta,
            mode: EloMode::Lite,
            contributions: contribs,
        };
        let deltas = rate_match(&input, &HashMap::new(), 10.0, &w);
        assert_eq!(deltas.len(), 2);
        assert!(deltas[0].rated && deltas[1].rated);
        assert_eq!(deltas[0].delta.to_bits(), deltas[1].delta.to_bits());
        assert_eq!(
            deltas[0].rating_after.to_bits(),
            deltas[1].rating_after.to_bits()
        );
    }

    #[test]
    fn parallel_bradley_terry_subladders_rank_specialists() {
        let w = WeightsConfig::default();
        let mut window = Vec::new();
        for _ in 0..6 {
            window.push(RoleWindowMatch {
                players: vec![
                    RoleMatchPlayer {
                        player_id: 1,
                        s_slay: 2.2,
                        s_sup: 0.3,
                        s_eco: 0.4,
                    },
                    RoleMatchPlayer {
                        player_id: 2,
                        s_slay: 0.3,
                        s_sup: 2.3,
                        s_eco: 0.8,
                    },
                    RoleMatchPlayer {
                        player_id: 3,
                        s_slay: 0.5,
                        s_sup: 1.1,
                        s_eco: 2.5,
                    },
                    RoleMatchPlayer {
                        player_id: 4,
                        s_slay: 0.9,
                        s_sup: 0.9,
                        s_eco: 0.9,
                    },
                    RoleMatchPlayer {
                        player_id: 5,
                        s_slay: 0.7,
                        s_sup: 0.7,
                        s_eco: 0.7,
                    },
                ],
            });
        }
        let ladders = solve_role_subladders_parallel(&window, &HashMap::new(), &w);
        assert_eq!(ladders.slayer[0].player_id, 1);
        assert_eq!(ladders.feeder[0].player_id, 2);
        assert_eq!(ladders.rail_eco[0].player_id, 3);
    }

    #[test]
    fn effective_warships_boost_contribution_while_useless_spam_scores_zero() {
        let w = WeightsConfig::default();
        let meta = default_meta();

        // Lite mode: effective naval commander vs useless warship spammer vs non-naval player
        assert_eq!(
            compute_lite_warship_effectiveness(10.0, 0.0, 8.0, 0.0, 0.0),
            0.0
        );
        let eff_high = compute_lite_warship_effectiveness(4.0, 4.0, 1.0, 6.0, 4.0);
        let eff_low = compute_lite_warship_effectiveness(4.0, 1.0, 4.0, 0.0, 0.0);
        assert!(eff_high > eff_low && eff_low > 0.0);

        let mk_player = |id: &str, built: f64, sunk: f64, lost: f64, trans: f64| LitePlayerStats {
            external_id: id.to_string(),
            is_afk: false,
            survival_secs: 600,
            early_death_legit: false,
            stats: Some(PlayerMatchStats {
                attacks_sent: 400_000.0,
                attacks_recv: 100_000.0,
                nations_conquered: 1.0,
                bots_conquered: 2.0,
                human_kills: 0.0,
                peak_tiles: 20_000.0,
                final_tiles: 20_000.0,
                peak_troops: 300_000.0,
                gold_earned: 250_000.0,
                units_built: 10.0,
                enemy_assets_destroyed: 4.0,
                warships_built: built,
                warships_destroyed: sunk,
                warships_lost: lost,
                enemy_transports_destroyed: trans,
                enemy_trades_raided: 0.0,
                killed_at: None,
                betrayals: 0.0,
            }),
        };
        let lite = compute_lite_contributions(
            &meta,
            &[
                mk_player("admiral", 5.0, 5.0, 1.0, 6.0),
                mk_player("spammer", 10.0, 0.0, 9.0, 0.0),
                mk_player("land", 0.0, 0.0, 0.0, 0.0),
            ],
            &w,
        );
        assert!(
            lite[0].contribution > lite[1].contribution,
            "effective warship player ({}) must outscore useless spammer ({})",
            lite[0].contribution,
            lite[1].contribution
        );
        assert!(
            (lite[1].contribution - lite[2].contribution).abs() < 1e-9,
            "useless warship spammer must gain 0 warship effectiveness over non-naval player"
        );

        // Full mode: warship_effectiveness boosts Slayer & Contribution Score
        let mut full_admiral = base_feature("full_admiral");
        full_admiral.warships_built = 5;
        full_admiral.warship_effectiveness = 40;
        let mut full_spammer = base_feature("full_spammer");
        full_spammer.warships_built = 10;
        full_spammer.warship_effectiveness = 0;

        let full = compute_v2_contributions(&meta, &[full_admiral, full_spammer], &w);
        assert!(full[0].s_slay > full[1].s_slay);
        assert!(full[0].contribution > full[1].contribution);
    }

    #[test]
    fn lobby_buckets_and_helpers_match_spec() {
        assert_eq!(lobby_size_bucket(2), "small");
        assert_eq!(lobby_size_bucket(9), "small");
        assert_eq!(lobby_size_bucket(10), "medium");
        assert_eq!(lobby_size_bucket(19), "medium");
        assert_eq!(lobby_size_bucket(20), "large");
        assert_eq!(lobby_size_bucket(34), "large");
        assert_eq!(lobby_size_bucket(35), "huge");
        assert_eq!(format_streak(3), "W3");
        assert_eq!(format_streak(-2), "L2");
        assert_eq!(format_streak(0), "—");
    }

    #[test]
    fn late_donor_is_dampened_while_early_front_donor_and_rail_builder_keep_full_credit() {
        let w = WeightsConfig::default();
        let meta = default_meta();
        let solo_norm = 3.0_f64.log2(); // 2-player match: ratio = 2.0 -> log2(1 + 2.0)

        // 1. Single late donor in a 2-player match cannot tie frontline slayer.
        let mut slayer = base_feature("slayer");
        slayer.nation_kills_milli = 2_000;
        slayer.nation_troops_killed = 500_000;
        slayer.tank_score = 150_000;
        slayer.enemy_assets = 10;

        let mut late_donor = base_feature("late_donor");
        late_donor.troops_sent_net = 200_000;
        late_donor.troops_sent_qual = 50_000; // troop_retention = 0.25

        let late_res = compute_v2_contributions(&meta, &[slayer.clone(), late_donor], &w);
        assert!(
            (late_res[1].s_sup - 0.25 * solo_norm).abs() < 1e-9,
            "late donor s_sup must stay dampened at 0.25 * log2(3), got {}",
            late_res[1].s_sup
        );
        assert!(
            late_res[0].s_slay > late_res[1].s_sup * 3.5,
            "frontline slayer ({}) must strongly outscore single late donor ({})",
            late_res[0].s_slay,
            late_res[1].s_sup
        );
        assert!(
            late_res[0].contribution > late_res[1].contribution,
            "frontline slayer ({}) must beat late donor ({}) in contribution",
            late_res[0].contribution,
            late_res[1].contribution
        );

        // 2. Early frontline donor (troops_sent_qual >= troops_sent_net) gets troop_retention == 1.0.
        let mut early_donor = base_feature("early_donor");
        early_donor.troops_sent_net = 200_000;
        early_donor.troops_sent_qual = 240_000;

        // Include an AFK low-quality donor to confirm active_mask excludes AFK from retention.
        let mut afk_donor = base_feature("afk_donor");
        afk_donor.is_afk = true;
        afk_donor.troops_sent_net = 500_000;
        afk_donor.troops_sent_qual = 10_000;

        let early_res = compute_v2_contributions(&meta, &[slayer, early_donor, afk_donor], &w);
        assert!(
            (early_res[1].s_sup - solo_norm).abs() < 1e-9,
            "early frontline donor must have zero penalty (expected {solo_norm}, got {})",
            early_res[1].s_sup
        );
        assert!(early_res[1].contribution > late_res[1].contribution);

        // 3. Rail/trade builder with d_gold == 0 has eco_retention == 1.0 (zero penalty).
        let mut rail_builder = base_feature("rail_builder");
        rail_builder.allied_rail_gold = 200_000;
        rail_builder.allied_trade_gold = 100_000;
        let idle = base_feature("idle");
        let rail_only = compute_v2_contributions(&meta, &[rail_builder.clone(), idle], &w);
        assert!(
            (rail_only[0].s_eco - solo_norm).abs() < 1e-9,
            "rail/trade builder with d_gold == 0 must get eco_retention == 1.0 (got {})",
            rail_only[0].s_eco
        );

        // 4. Rail/trade builder preserves eco credit alongside a late gold donor.
        let mut late_gold = base_feature("late_gold");
        late_gold.gold_sent_net = 100_000;
        late_gold.gold_sent_qual = 25_000; // gold_retention = 0.25
        let mixed = compute_v2_contributions(&meta, &[rail_builder, late_gold.clone()], &w);
        // rail_trade = 0.65 * 200_000 + 0.50 * 100_000 = 180_000; d_gold = 25_000.
        let expected_eco_retention = (25_000.0 * 0.25 + 180_000.0) / 205_000.0;
        let expected_rail_unscaled = (1.0 + 180_000.0 / 102_500.0_f64).log2();
        assert!(
            (mixed[0].s_eco - expected_rail_unscaled * expected_eco_retention).abs() < 1e-9,
            "rail/trade builder s_eco ({}) should match blended eco_retention ({expected_eco_retention})",
            mixed[0].s_eco
        );
        assert!(
            mixed[0].s_eco > mixed[1].s_eco && mixed[0].contribution > mixed[1].contribution,
            "rail/trade builder must clearly outscore late gold donor"
        );

        // Pure late gold donor without rail/trade is dampened to 0.25.
        let pure_late_gold =
            compute_v2_contributions(&meta, &[base_feature("other"), late_gold], &w);
        assert!(
            (pure_late_gold[1].s_eco - 0.25 * solo_norm).abs() < 1e-9,
            "pure late gold donor must be dampened to 0.25 * log2(3), got {}",
            pure_late_gold[1].s_eco
        );
    }

    #[test]
    fn a_weights_file_must_be_right_or_refused() {
        let example = include_str!("../config/weights.example.toml");
        let parsed = WeightsConfig::from_toml_str(example).unwrap();
        assert_eq!(parsed, WeightsConfig::default());
        parsed.validate().unwrap();
        for bad in [
            "slay_tnak_weight = 0.2",
            "k_normal = 0.0",
            "alpha_full = -0.4",
            "alpha_full = nan",
            "weight_role = inf",
            "k_normal = \"fast\"",
        ] {
            let checked = WeightsConfig::from_toml_str(bad)
                .map_err(|e| e.to_string())
                .and_then(|w| w.validate());
            assert!(checked.is_err(), "accepted: {bad}");
        }
    }
}

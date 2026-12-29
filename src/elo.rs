//! Humans vs. Nations teammate-comparison Elo engine (legacy/tuner compatibility layer).
//!
//! Retained for `src/tuner.rs` dry-run simulations and `.env` parameter editing;
//! live scoring and `--replay` use the role-adaptive `hvn-elo-v2.1` engine in `src/elo_v2.rs`.
//!
//! 1. Filter valid HvN matches (min duration, unmodded rules, min active human team size).
//! 2. Normalize each per-match stat across active teammates relative to team average,
//!    capped at `max_stat_ratio` and log-flattened via `ln(1 + ratio) / ln(2)`.
//! 3. Combine category averages (`combat`, `conquests`, `territory`, `economy`, `assets`)
//!    using configured weights and apply early-death & betrayal multipliers.
//! 4. Run pairwise teammate duels (`score_a^p / (score_a^p + score_b^p)`) with
//!    placement vs. normal K-factors and rating floor clamping.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::openfront::PlayerMatchStats;

pub const DEFAULT_ELO_VERSION: &str = "hvn-elo-v2.1";
pub const INITIAL_RATING: f64 = 1000.0;
pub const INITIAL_RD: f64 = 350.0;
pub const MIN_RATING: f64 = 100.0;

static ACTIVE_CONFIG: OnceLock<EloConfig> = OnceLock::new();

/// Tunable Elo parameters loaded from `.env` / process environment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EloConfig {
    pub elo_version: String,
    pub min_team_size: usize,
    pub min_duration_secs: i64,
    pub skip_modded_rules: bool,

    pub weight_combat: f64,
    pub weight_conquests: f64,
    pub weight_territory: f64,
    pub weight_economy: f64,
    pub weight_assets: f64,

    pub max_stat_ratio: f64,
    pub early_death_threshold_pct: f64,
    pub early_death_multiplier: f64,
    pub betrayal_penalty_per: f64,
    pub betrayal_penalty_cap: f64,
    pub duel_exponent: f64,

    pub initial_rating: f64,
    pub initial_rd: f64,
    pub min_rating: f64,
    pub placement_games: i64,
    pub k_placement: f64,
    pub k_normal: f64,

    /// Minimum active players a human clan needs to appear on the ranked Clan Elo
    /// leaderboard (`MIN_CLAN_PLAYERS`, default 11). Never applied to AI Nations.
    pub min_clan_players: i64,

    /// Only members whose last rated match is within this many days count as a clan's
    /// active players (`CLAN_ACTIVE_DAYS`, default 30; 0 = no time window).
    pub clan_active_days: i64,
}

impl Default for EloConfig {
    fn default() -> Self {
        Self {
            elo_version: DEFAULT_ELO_VERSION.to_string(),
            min_team_size: 5,
            min_duration_secs: 120,
            skip_modded_rules: true,

            weight_combat: 0.25,
            weight_conquests: 0.25,
            weight_territory: 0.20,
            weight_economy: 0.15,
            weight_assets: 0.15,

            max_stat_ratio: 4.0,
            early_death_threshold_pct: 0.25,
            early_death_multiplier: 0.88,
            betrayal_penalty_per: 0.05,
            betrayal_penalty_cap: 0.25,
            duel_exponent: 2.0,

            initial_rating: INITIAL_RATING,
            initial_rd: INITIAL_RD,
            min_rating: MIN_RATING,
            placement_games: 15,
            k_placement: 72.0,
            k_normal: 40.0,

            min_clan_players: DEFAULT_MIN_CLAN_PLAYERS,
            clan_active_days: DEFAULT_CLAN_ACTIVE_DAYS,
        }
    }
}

/// Default ranked-clan threshold: clans with 10 or fewer active players stay unranked.
pub const DEFAULT_MIN_CLAN_PLAYERS: i64 = 11;

/// Default activity window for counting a clan's active players.
pub const DEFAULT_CLAN_ACTIVE_DAYS: i64 = 30;

/// Parse `MIN_CLAN_PLAYERS`, falling back to the default when unset, invalid, or non-positive.
pub fn sanitize_min_clan_players(raw: Option<String>) -> i64 {
    raw.and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_MIN_CLAN_PLAYERS)
}

impl EloConfig {
    /// Load calculation parameters from environment variables (falling back to defaults).
    pub fn from_env() -> Self {
        let keys = [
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
            "MIN_CLAN_PLAYERS",
            "CLAN_ACTIVE_DAYS",
        ];
        let mut map = HashMap::new();
        for k in keys {
            if let Ok(v) = std::env::var(k) {
                map.insert(k.to_string(), v);
            }
        }
        Self::from_map(&map)
    }

    /// Load calculation parameters from an arbitrary key/value map (e.g. parsed `.env`).
    pub fn from_map(map: &HashMap<String, String>) -> Self {
        let d = Self::default();
        let get_f64 = |k: &str, def: f64| {
            map.get(k)
                .and_then(|v| v.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(def)
        };
        let get_i64 = |k: &str, def: i64| {
            map.get(k)
                .and_then(|v| v.trim().parse::<i64>().ok())
                .unwrap_or(def)
        };
        let get_usize = |k: &str, def: usize| {
            map.get(k)
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(def)
        };
        let get_bool = |k: &str, def: bool| {
            map.get(k)
                .map(|v| match v.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => true,
                    "0" | "false" | "no" | "off" => false,
                    _ => def,
                })
                .unwrap_or(def)
        };
        let get_string = |k: &str, def: &str| {
            map.get(k)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| def.to_string())
        };

        Self {
            elo_version: get_string("ELO_VERSION", &d.elo_version),
            min_team_size: get_usize("ELO_MIN_TEAM_SIZE", d.min_team_size),
            min_duration_secs: get_i64("ELO_MIN_DURATION_SECS", d.min_duration_secs),
            skip_modded_rules: get_bool("ELO_SKIP_MODDED_RULES", d.skip_modded_rules),

            weight_combat: get_f64("ELO_WEIGHT_COMBAT", d.weight_combat),
            weight_conquests: get_f64("ELO_WEIGHT_CONQUESTS", d.weight_conquests),
            weight_territory: get_f64("ELO_WEIGHT_TERRITORY", d.weight_territory),
            weight_economy: get_f64("ELO_WEIGHT_ECONOMY", d.weight_economy),
            weight_assets: get_f64("ELO_WEIGHT_ASSETS", d.weight_assets),

            max_stat_ratio: get_f64("ELO_MAX_STAT_RATIO", d.max_stat_ratio),
            early_death_threshold_pct: get_f64(
                "ELO_EARLY_DEATH_THRESHOLD_PCT",
                d.early_death_threshold_pct,
            ),
            early_death_multiplier: get_f64("ELO_EARLY_DEATH_MULTIPLIER", d.early_death_multiplier),
            betrayal_penalty_per: get_f64("ELO_BETRAYAL_PENALTY_PER", d.betrayal_penalty_per),
            betrayal_penalty_cap: get_f64("ELO_BETRAYAL_PENALTY_CAP", d.betrayal_penalty_cap),
            duel_exponent: get_f64("ELO_DUEL_EXPONENT", d.duel_exponent),

            initial_rating: get_f64("ELO_INITIAL_RATING", d.initial_rating),
            initial_rd: get_f64("ELO_INITIAL_RD", d.initial_rd),
            min_rating: get_f64("ELO_MIN_RATING", d.min_rating),
            placement_games: get_i64("ELO_PLACEMENT_GAMES", d.placement_games),
            k_placement: get_f64("ELO_K_PLACEMENT", d.k_placement),
            k_normal: get_f64("ELO_K_NORMAL", d.k_normal),

            min_clan_players: sanitize_min_clan_players(map.get("MIN_CLAN_PLAYERS").cloned()),
            clan_active_days: get_i64("CLAN_ACTIVE_DAYS", d.clan_active_days),
        }
        .sanitize()
    }

    /// Clamp all fields to the same safe runtime bounds enforced by `from_env()`.
    pub fn sanitize(mut self) -> Self {
        let ver = self.elo_version.trim().to_string();
        self.elo_version = if ver.is_empty() {
            DEFAULT_ELO_VERSION.to_string()
        } else {
            ver.chars().take(64).collect()
        };
        self.min_team_size = self.min_team_size.clamp(2, 500);
        self.min_duration_secs = self.min_duration_secs.max(0);
        self.weight_combat = finite_or(self.weight_combat, 0.25).max(0.0);
        self.weight_conquests = finite_or(self.weight_conquests, 0.25).max(0.0);
        self.weight_territory = finite_or(self.weight_territory, 0.20).max(0.0);
        self.weight_economy = finite_or(self.weight_economy, 0.15).max(0.0);
        self.weight_assets = finite_or(self.weight_assets, 0.15).max(0.0);
        self.max_stat_ratio = finite_or(self.max_stat_ratio, 4.0).max(1.0);
        self.early_death_threshold_pct =
            finite_or(self.early_death_threshold_pct, 0.25).clamp(0.0, 1.0);
        self.early_death_multiplier = finite_or(self.early_death_multiplier, 0.88).clamp(0.01, 2.0);
        self.betrayal_penalty_per = finite_or(self.betrayal_penalty_per, 0.05).clamp(0.0, 1.0);
        self.betrayal_penalty_cap = finite_or(self.betrayal_penalty_cap, 0.25).clamp(0.0, 1.0);
        self.duel_exponent = finite_or(self.duel_exponent, 2.0).max(0.1);
        self.initial_rating = finite_or(self.initial_rating, INITIAL_RATING);
        self.initial_rd = finite_or(self.initial_rd, INITIAL_RD).max(1.0);
        self.min_rating = finite_or(self.min_rating, MIN_RATING);
        self.placement_games = self.placement_games.max(0);
        self.k_placement = finite_or(self.k_placement, 36.0).max(0.0);
        self.k_normal = finite_or(self.k_normal, 20.0).max(0.0);
        self.min_clan_players = self.min_clan_players.max(1);
        self.clan_active_days = self.clan_active_days.max(0);
        self
    }

    /// Validate parameters strictly for interactive editors before saving or simulating.
    pub fn validate(&self) -> Result<(), String> {
        let ver = self.elo_version.trim();
        if ver.is_empty() || ver.len() > 64 {
            return Err("ELO_VERSION must be 1–64 characters.".to_string());
        }
        if !ver
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(
                "ELO_VERSION may contain only letters, numbers, '.', '_', and '-'.".to_string(),
            );
        }
        if self.min_team_size < 2 || self.min_team_size > 500 {
            return Err("ELO_MIN_TEAM_SIZE must be between 2 and 500.".to_string());
        }
        if self.min_duration_secs < 0 || self.min_duration_secs > 86_400 {
            return Err("ELO_MIN_DURATION_SECS must be between 0 and 86400.".to_string());
        }
        for (name, v) in [
            ("ELO_WEIGHT_COMBAT", self.weight_combat),
            ("ELO_WEIGHT_CONQUESTS", self.weight_conquests),
            ("ELO_WEIGHT_TERRITORY", self.weight_territory),
            ("ELO_WEIGHT_ECONOMY", self.weight_economy),
            ("ELO_WEIGHT_ASSETS", self.weight_assets),
        ] {
            if !v.is_finite() || v < 0.0 || v > 10.0 {
                return Err(format!("{name} must be a number between 0 and 10."));
            }
        }
        let weight_sum = self.weight_combat
            + self.weight_conquests
            + self.weight_territory
            + self.weight_economy
            + self.weight_assets;
        if weight_sum <= 0.0 {
            return Err("At least one category weight must be greater than 0.".to_string());
        }
        if !self.max_stat_ratio.is_finite()
            || self.max_stat_ratio < 1.0
            || self.max_stat_ratio > 100.0
        {
            return Err("ELO_MAX_STAT_RATIO must be between 1.0 and 100.0.".to_string());
        }
        if !self.early_death_threshold_pct.is_finite()
            || !(0.0..=1.0).contains(&self.early_death_threshold_pct)
        {
            return Err("ELO_EARLY_DEATH_THRESHOLD_PCT must be between 0.0 and 1.0.".to_string());
        }
        if !self.early_death_multiplier.is_finite()
            || !(0.01..=2.0).contains(&self.early_death_multiplier)
        {
            return Err("ELO_EARLY_DEATH_MULTIPLIER must be between 0.01 and 2.0.".to_string());
        }
        if !self.betrayal_penalty_per.is_finite()
            || !(0.0..=1.0).contains(&self.betrayal_penalty_per)
        {
            return Err("ELO_BETRAYAL_PENALTY_PER must be between 0.0 and 1.0.".to_string());
        }
        if !self.betrayal_penalty_cap.is_finite()
            || !(0.0..=1.0).contains(&self.betrayal_penalty_cap)
        {
            return Err("ELO_BETRAYAL_PENALTY_CAP must be between 0.0 and 1.0.".to_string());
        }
        if !self.duel_exponent.is_finite() || !(0.1..=10.0).contains(&self.duel_exponent) {
            return Err("ELO_DUEL_EXPONENT must be between 0.1 and 10.0.".to_string());
        }
        if !self.initial_rating.is_finite() || !(100.0..=5000.0).contains(&self.initial_rating) {
            return Err("ELO_INITIAL_RATING must be between 100 and 5000.".to_string());
        }
        if !self.initial_rd.is_finite() || !(1.0..=1000.0).contains(&self.initial_rd) {
            return Err("ELO_INITIAL_RD must be between 1 and 1000.".to_string());
        }
        if !self.min_rating.is_finite()
            || self.min_rating < 0.0
            || self.min_rating > self.initial_rating
        {
            return Err("ELO_MIN_RATING must be between 0 and ELO_INITIAL_RATING.".to_string());
        }
        if self.placement_games < 0 || self.placement_games > 500 {
            return Err("ELO_PLACEMENT_GAMES must be between 0 and 500.".to_string());
        }
        if !self.k_placement.is_finite() || !(0.0..=200.0).contains(&self.k_placement) {
            return Err("ELO_K_PLACEMENT must be between 0 and 200.".to_string());
        }
        if !self.k_normal.is_finite() || !(0.0..=200.0).contains(&self.k_normal) {
            return Err("ELO_K_NORMAL must be between 0 and 200.".to_string());
        }
        if self.min_clan_players < 1 || self.min_clan_players > 1000 {
            return Err("MIN_CLAN_PLAYERS must be between 1 and 1000.".to_string());
        }
        if self.clan_active_days < 0 || self.clan_active_days > 3650 {
            return Err("CLAN_ACTIVE_DAYS must be between 0 and 3650.".to_string());
        }
        Ok(())
    }

    /// Serialize all Elo & clan calculation parameters as deterministic `.env` entries.
    pub fn to_env_pairs(&self) -> Vec<(&'static str, String)> {
        vec![
            ("ELO_VERSION", self.elo_version.clone()),
            ("ELO_MIN_TEAM_SIZE", self.min_team_size.to_string()),
            ("ELO_MIN_DURATION_SECS", self.min_duration_secs.to_string()),
            ("ELO_SKIP_MODDED_RULES", self.skip_modded_rules.to_string()),
            ("ELO_WEIGHT_COMBAT", fmt_env_f64(self.weight_combat)),
            ("ELO_WEIGHT_CONQUESTS", fmt_env_f64(self.weight_conquests)),
            ("ELO_WEIGHT_TERRITORY", fmt_env_f64(self.weight_territory)),
            ("ELO_WEIGHT_ECONOMY", fmt_env_f64(self.weight_economy)),
            ("ELO_WEIGHT_ASSETS", fmt_env_f64(self.weight_assets)),
            ("ELO_MAX_STAT_RATIO", fmt_env_f64(self.max_stat_ratio)),
            (
                "ELO_EARLY_DEATH_THRESHOLD_PCT",
                fmt_env_f64(self.early_death_threshold_pct),
            ),
            (
                "ELO_EARLY_DEATH_MULTIPLIER",
                fmt_env_f64(self.early_death_multiplier),
            ),
            (
                "ELO_BETRAYAL_PENALTY_PER",
                fmt_env_f64(self.betrayal_penalty_per),
            ),
            (
                "ELO_BETRAYAL_PENALTY_CAP",
                fmt_env_f64(self.betrayal_penalty_cap),
            ),
            ("ELO_DUEL_EXPONENT", fmt_env_f64(self.duel_exponent)),
            ("ELO_INITIAL_RATING", fmt_env_f64(self.initial_rating)),
            ("ELO_INITIAL_RD", fmt_env_f64(self.initial_rd)),
            ("ELO_MIN_RATING", fmt_env_f64(self.min_rating)),
            ("ELO_PLACEMENT_GAMES", self.placement_games.to_string()),
            ("ELO_K_PLACEMENT", fmt_env_f64(self.k_placement)),
            ("ELO_K_NORMAL", fmt_env_f64(self.k_normal)),
            ("MIN_CLAN_PLAYERS", self.min_clan_players.to_string()),
            ("CLAN_ACTIVE_DAYS", self.clan_active_days.to_string()),
        ]
    }

    /// K-factor for a player who currently has `games_played` completed rated games.
    pub fn k_factor(&self, games_played: i64) -> f64 {
        if games_played < self.placement_games {
            self.k_placement
        } else {
            self.k_normal
        }
    }
}

fn finite_or(v: f64, fallback: f64) -> f64 {
    if v.is_finite() { v } else { fallback }
}

fn fmt_env_f64(v: f64) -> String {
    let s = format!("{v:.4}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Global process-wide Elo configuration initialized once from env (after `.env` is loaded).
pub fn active_config() -> &'static EloConfig {
    ACTIVE_CONFIG.get_or_init(EloConfig::from_env)
}

/// Active Elo formula version string (from `ELO_VERSION` or default `hvn-elo-v2.1`).
pub fn active_elo_version() -> &'static str {
    &active_config().elo_version
}

/// Current player state passed into the pure Elo calculator.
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

    pub fn with_config(external_id: impl Into<String>, cfg: &EloConfig) -> Self {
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

/// Match-level metadata required to filter and score a match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchContext {
    pub duration_secs: i64,
    pub num_turns: i64,
    pub is_modded_rules: bool,
}

/// Per-participant input to teammate-comparison Elo scoring.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchParticipantInput {
    pub state: PlayerRatingState,
    pub won: bool,
    /// Present only for active spawned human teammates with a valid `publicID`.
    pub stats: Option<PlayerMatchStats>,
}

/// Deterministic per-participant rating update produced by `evaluate_match`.
#[derive(Debug, Clone, PartialEq)]
pub struct RatingUpdate {
    pub external_id: String,
    pub won: bool,
    /// `true` if this player was actively rated in the match.
    pub rated: bool,
    /// Normalized composite teammate performance score (when rated).
    pub performance_score: Option<f64>,
    pub rating_before: f64,
    pub rating_after: f64,
    pub delta: f64,
    pub rd_after: f64,
    pub wins_after: i64,
    pub losses_after: i64,
    pub streak_after: i64,
    pub games_played_after: i64,
}

/// Result of evaluating a single match.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchEvaluation {
    pub rated: bool,
    pub updates: Vec<RatingUpdate>,
}

/// Aggregate stats for a nation/clan calculated from its active roster.
#[derive(Debug, Clone, PartialEq)]
pub struct NationAggregate {
    pub avg_rating: f64,
    pub last_delta: f64,
    pub active_players: i64,
    pub wins: i64,
    pub losses: i64,
}

/// Standard Elo expected score probability against `opponent_rating`.
pub fn expected_score(player_rating: f64, opponent_rating: f64) -> f64 {
    1.0 / (1.0 + 10.0_f64.powf((opponent_rating - player_rating) / 400.0))
}

/// Pairwise duel weight `sqrt(team_size) / (team_size - 1)` from TeamStats.pro Step 4.
pub fn duel_weight(team_size: usize) -> f64 {
    if team_size <= 1 {
        0.0
    } else {
        (team_size as f64).sqrt() / (team_size - 1) as f64
    }
}

/// Round to 2 decimal places to keep deterministic storage and diffs clean.
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Normalize one stat vector across active teammates:
/// cap `v / team_avg` at `max_stat_ratio`, then log-flatten via `ln(1 + ratio) / ln(2)`
/// so an average teammate scores `1.0`.
///
/// Returns `None` if nobody on the team recorded a positive value for this stat.
pub fn normalize_stat(values: &[f64], max_stat_ratio: f64) -> Option<Vec<f64>> {
    if values.is_empty() {
        return None;
    }
    let sum: f64 = values.iter().copied().sum();
    if sum <= 0.0 {
        return None;
    }
    let avg = sum / values.len() as f64;
    let denom = 2.0_f64.ln();
    Some(
        values
            .iter()
            .map(|&v| {
                let ratio = (v / avg).clamp(0.0, max_stat_ratio);
                ratio.ln_1p() / denom
            })
            .collect(),
    )
}

fn compute_category_scores(
    stats: &[&PlayerMatchStats],
    extractors: &[fn(&PlayerMatchStats) -> f64],
    max_stat_ratio: f64,
) -> Option<Vec<f64>> {
    let n = stats.len();
    let mut totals = vec![0.0; n];
    let mut active_stats = 0usize;

    for extract in extractors {
        let raw: Vec<f64> = stats.iter().map(|s| extract(s)).collect();
        if let Some(normed) = normalize_stat(&raw, max_stat_ratio) {
            active_stats += 1;
            for i in 0..n {
                totals[i] += normed[i];
            }
        }
    }

    if active_stats == 0 {
        None
    } else {
        let denom = active_stats as f64;
        Some(totals.into_iter().map(|v| v / denom).collect())
    }
}

/// Compute composite teammate performance scores for all active teammates in one match.
pub fn score_team(stats: &[&PlayerMatchStats], total_turns: i64, cfg: &EloConfig) -> Vec<f64> {
    let n = stats.len();
    if n == 0 {
        return Vec::new();
    }

    let combat = compute_category_scores(
        stats,
        &[|s| s.attacks_sent, |s| s.attacks_recv],
        cfg.max_stat_ratio,
    );
    let conquests = compute_category_scores(
        stats,
        &[
            |s| s.nations_conquered,
            |s| s.bots_conquered,
            |s| s.human_kills,
        ],
        cfg.max_stat_ratio,
    );
    let territory = compute_category_scores(
        stats,
        &[|s| s.peak_tiles, |s| s.final_tiles, |s| s.peak_troops],
        cfg.max_stat_ratio,
    );
    let economy = compute_category_scores(stats, &[|s| s.gold_earned], cfg.max_stat_ratio);
    let assets = compute_category_scores(
        stats,
        &[
            |s| s.units_built,
            |s| s.enemy_assets_destroyed,
            |s| {
                crate::elo_v2::compute_lite_warship_effectiveness(
                    s.warships_built,
                    s.warships_destroyed,
                    s.warships_lost,
                    s.enemy_transports_destroyed,
                    s.enemy_trades_raided,
                )
            },
        ],
        cfg.max_stat_ratio,
    );

    let categories: [(Option<Vec<f64>>, f64); 5] = [
        (combat, cfg.weight_combat),
        (conquests, cfg.weight_conquests),
        (territory, cfg.weight_territory),
        (economy, cfg.weight_economy),
        (assets, cfg.weight_assets),
    ];

    let mut scores = Vec::with_capacity(n);
    for (i, st) in stats.iter().enumerate() {
        let mut weighted_sum = 0.0;
        let mut weight_total = 0.0;

        for (cat_scores, weight) in &categories {
            if *weight <= 0.0 {
                continue;
            }
            if let Some(vals) = cat_scores {
                weighted_sum += vals[i] * weight;
                weight_total += weight;
            }
        }

        let mut score = if weight_total > 0.0 {
            weighted_sum / weight_total
        } else {
            1.0
        };

        // Early-death penalty: dying in first early_death_threshold_pct of match.
        if total_turns > 0
            && let Some(killed_at) = st.killed_at
            && killed_at > 0.0
            && (killed_at / total_turns as f64) < cfg.early_death_threshold_pct
        {
            score *= cfg.early_death_multiplier;
        }

        // Betrayal penalty: -betrayal_penalty_per per betrayal, capped at betrayal_penalty_cap.
        if st.betrayals > 0.0 {
            let pen = (st.betrayals * cfg.betrayal_penalty_per).min(cfg.betrayal_penalty_cap);
            score *= (1.0 - pen).max(0.0);
        }

        scores.push(score.max(0.01));
    }

    scores
}

fn unrated_update(p: &MatchParticipantInput) -> RatingUpdate {
    let before = round2(p.state.rating);
    RatingUpdate {
        external_id: p.state.external_id.clone(),
        won: p.won,
        rated: false,
        performance_score: None,
        rating_before: before,
        rating_after: before,
        delta: 0.0,
        rd_after: round2(p.state.rd),
        wins_after: p.state.wins,
        losses_after: p.state.losses,
        streak_after: p.state.streak,
        games_played_after: p.state.games_played,
    }
}

/// Evaluate a single HvN match using the process-wide `active_config()`.
pub fn evaluate_match(
    ctx: MatchContext,
    participants: &[MatchParticipantInput],
) -> MatchEvaluation {
    evaluate_match_with_config(ctx, participants, active_config())
}

/// Evaluate a single HvN match under teammate-comparison pairwise Elo with explicit `cfg`.
pub fn evaluate_match_with_config(
    ctx: MatchContext,
    participants: &[MatchParticipantInput],
    cfg: &EloConfig,
) -> MatchEvaluation {
    let unrated_all = || MatchEvaluation {
        rated: false,
        updates: participants.iter().map(unrated_update).collect(),
    };

    // Step 1: Match-level filters.
    if ctx.duration_secs < cfg.min_duration_secs {
        return unrated_all();
    }
    if cfg.skip_modded_rules && ctx.is_modded_rules {
        return unrated_all();
    }

    let active_indices: Vec<usize> = participants
        .iter()
        .enumerate()
        .filter_map(|(idx, p)| p.stats.as_ref().map(|_| idx))
        .collect();

    let m = active_indices.len();
    if m < cfg.min_team_size || m < 2 {
        return unrated_all();
    }

    // Step 2: Team-normalized category scores + penalties.
    let active_stats: Vec<&PlayerMatchStats> = active_indices
        .iter()
        .map(|&idx| participants[idx].stats.as_ref().expect("filtered active"))
        .collect();
    let scores = score_team(&active_stats, ctx.num_turns, cfg);
    let score_pows: Vec<f64> = scores.iter().map(|s| s.powf(cfg.duel_exponent)).collect();

    // Step 3 & 4: Pairwise teammate duels & sequential Elo update.
    let mut updates: Vec<RatingUpdate> = participants.iter().map(unrated_update).collect();
    let denom = (m - 1) as f64;

    for i in 0..m {
        let idx_a = active_indices[i];
        let p_a = &participants[idx_a];
        let r_a = p_a.state.rating;
        let a_pow = score_pows[i];
        let mut delta_sum = 0.0;

        for j in 0..m {
            if i == j {
                continue;
            }
            let idx_b = active_indices[j];
            let b_pow = score_pows[j];
            let pow_sum = a_pow + b_pow;
            let result_a = if pow_sum > 0.0 { a_pow / pow_sum } else { 0.5 };
            let r_b = participants[idx_b].state.rating;
            let expected = expected_score(r_a, r_b);
            delta_sum += result_a - expected;
        }

        let k = cfg.k_factor(p_a.state.games_played);
        let raw_delta = (k * delta_sum) / denom;
        let raw_after = (r_a + raw_delta).max(cfg.min_rating);
        let after = round2(raw_after);
        let before_r = round2(r_a);
        let delta = round2(after - before_r);
        let rd_after = round2((p_a.state.rd * 0.96).max(60.0));

        let (wins_after, losses_after, streak_after) = if p_a.won {
            let next_streak = if p_a.state.streak >= 0 {
                p_a.state.streak + 1
            } else {
                1
            };
            (p_a.state.wins + 1, p_a.state.losses, next_streak)
        } else {
            let next_streak = if p_a.state.streak <= 0 {
                p_a.state.streak - 1
            } else {
                -1
            };
            (p_a.state.wins, p_a.state.losses + 1, next_streak)
        };

        updates[idx_a] = RatingUpdate {
            external_id: p_a.state.external_id.clone(),
            won: p_a.won,
            rated: true,
            performance_score: Some((scores[i] * 1000.0).round() / 1000.0),
            rating_before: before_r,
            rating_after: after,
            delta,
            rd_after,
            wins_after,
            losses_after,
            streak_after,
            games_played_after: p_a.state.games_played + 1,
        };
    }

    MatchEvaluation {
        rated: true,
        updates,
    }
}

/// Benchmark rating representing the AI Nations side for each OpenFront difficulty.
pub fn difficulty_benchmark(difficulty: &str) -> f64 {
    match difficulty.trim().to_ascii_lowercase().as_str() {
        "easy" => 750.0,
        "medium" => 900.0,
        "hard" => 1050.0,
        "impossible" => 1200.0,
        _ => 1000.0,
    }
}

/// Compute a nation/clan's aggregate standing from its members' `(rating, last_delta, wins, losses)`.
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
    let rating_sum: f64 = members.iter().map(|m| m.0).sum();
    let delta_sum: f64 = members.iter().map(|m| m.1).sum();
    let wins: i64 = members.iter().map(|m| m.2).sum();
    let losses: i64 = members.iter().map(|m| m.3).sum();

    NationAggregate {
        avg_rating: round2(rating_sum / count),
        last_delta: round2(delta_sum / count),
        active_players: members.len() as i64,
        wins,
        losses,
    }
}

/// Format a human-readable rating swing summary for a match (e.g. `+18 / -14` or `Unrated`).
pub fn format_rating_swing(eval: &MatchEvaluation) -> String {
    if !eval.rated {
        return "Unrated".to_string();
    }
    let max_pos = eval
        .updates
        .iter()
        .filter(|u| u.rated)
        .map(|u| u.delta)
        .filter(|d| *d > 0.0)
        .fold(None::<f64>, |acc, d| Some(acc.map_or(d, |a| a.max(d))));
    let min_neg = eval
        .updates
        .iter()
        .filter(|u| u.rated)
        .map(|u| u.delta)
        .filter(|d| *d < 0.0)
        .fold(None::<f64>, |acc, d| Some(acc.map_or(d, |a| a.min(d))));

    match (max_pos, min_neg) {
        (Some(p), Some(n)) => format!("+{:.0} / {:.0}", p.round(), n.round()),
        (Some(p), None) => format!("+{:.0}", p.round()),
        (None, Some(n)) => format!("{:.0}", n.round()),
        (None, None) => "0".to_string(),
    }
}

/// Display tier derived from current rating (matches frontend S / A / B / C badges).
pub fn rating_tier(rating: f64) -> &'static str {
    if rating >= 1400.0 {
        "S"
    } else if rating >= 1150.0 {
        "A"
    } else if rating >= 950.0 {
        "B"
    } else {
        "C"
    }
}

/// Format numeric streak (`3` -> `W3`, `-2` -> `L2`, `0` -> `-`).
pub fn format_streak(streak: i64) -> String {
    if streak > 0 {
        format!("W{streak}")
    } else if streak < 0 {
        format!("L{}", streak.abs())
    } else {
        "-".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_clan_players_defaults_and_rejects_invalid_values() {
        assert_eq!(sanitize_min_clan_players(None), 11);
        assert_eq!(sanitize_min_clan_players(Some(" 15 ".into())), 15);
        assert_eq!(sanitize_min_clan_players(Some("0".into())), 11);
        assert_eq!(sanitize_min_clan_players(Some("-3".into())), 11);
        assert_eq!(sanitize_min_clan_players(Some("abc".into())), 11);
        assert_eq!(EloConfig::default().min_clan_players, 11);
    }

    fn mk_stats(scale: f64) -> PlayerMatchStats {
        PlayerMatchStats {
            attacks_sent: 100_000.0 * scale,
            attacks_recv: 50_000.0 * scale,
            nations_conquered: 1.0 * scale,
            bots_conquered: 5.0 * scale,
            human_kills: 0.0,
            peak_tiles: 20_000.0 * scale,
            final_tiles: 15_000.0 * scale,
            peak_troops: 500_000.0 * scale,
            gold_earned: 1_000_000.0 * scale,
            units_built: 10.0 * scale,
            enemy_assets_destroyed: 8.0 * scale,
            killed_at: None,
            betrayals: 0.0,
            ..PlayerMatchStats::default()
        }
    }

    fn valid_ctx() -> MatchContext {
        MatchContext {
            duration_secs: 420,
            num_turns: 4000,
            is_modded_rules: false,
        }
    }

    #[test]
    fn teammate_duels_reward_higher_contributors_and_conserve_rating() {
        let cfg = EloConfig::default();
        let inputs: Vec<MatchParticipantInput> = [3.0, 1.5, 1.0, 0.7, 0.3]
            .into_iter()
            .enumerate()
            .map(|(i, scale)| MatchParticipantInput {
                state: PlayerRatingState::with_config(format!("p{i}"), &cfg),
                won: true,
                stats: Some(mk_stats(scale)),
            })
            .collect();

        let eval = evaluate_match_with_config(valid_ctx(), &inputs, &cfg);
        assert!(eval.rated);
        assert_eq!(eval.updates.len(), 5);
        assert!(eval.updates[0].delta > eval.updates[1].delta);
        assert!(eval.updates[1].delta > eval.updates[2].delta);
        assert!(eval.updates[2].delta > eval.updates[3].delta);
        assert!(eval.updates[3].delta > eval.updates[4].delta);
        assert!(eval.updates[0].delta > 0.0);
        assert!(eval.updates[4].delta < 0.0);

        // Equal starting ratings & equal K -> near-zero-sum conservation.
        let delta_sum: f64 = eval.updates.iter().map(|u| u.delta).sum();
        assert!(delta_sum.abs() < 0.05, "expected zero-sum, got {delta_sum}");
    }

    #[test]
    fn filters_skip_short_modded_and_underpopulated_matches() {
        let cfg = EloConfig::default();
        let make_five = || -> Vec<MatchParticipantInput> {
            (0..5)
                .map(|i| MatchParticipantInput {
                    state: PlayerRatingState::with_config(format!("p{i}"), &cfg),
                    won: true,
                    stats: Some(mk_stats(1.0 + i as f64 * 0.2)),
                })
                .collect()
        };

        // Short duration (< 120s)
        let short = evaluate_match_with_config(
            MatchContext {
                duration_secs: 60,
                num_turns: 600,
                is_modded_rules: false,
            },
            &make_five(),
            &cfg,
        );
        assert!(!short.rated);
        assert_eq!(format_rating_swing(&short), "Unrated");
        assert!(short.updates.iter().all(|u| u.delta == 0.0 && !u.rated));

        // Modded rules
        let modded = evaluate_match_with_config(
            MatchContext {
                duration_secs: 400,
                num_turns: 4000,
                is_modded_rules: true,
            },
            &make_five(),
            &cfg,
        );
        assert!(!modded.rated);

        // Fewer than 5 active humans (4 active + 2 AFK)
        let mut mixed = make_five();
        mixed.pop();
        mixed.push(MatchParticipantInput {
            state: PlayerRatingState::with_config("afk1", &cfg),
            won: false,
            stats: None,
        });
        let under = evaluate_match_with_config(valid_ctx(), &mixed, &cfg);
        assert!(!under.rated);
    }

    #[test]
    fn early_death_and_betrayal_penalties_reduce_score() {
        let cfg = EloConfig::default();
        let base = mk_stats(1.0);
        let mut early = mk_stats(1.0);
        early.killed_at = Some(500.0); // 500 / 4000 = 12.5% < 25%
        let mut betrayer = mk_stats(1.0);
        betrayer.betrayals = 3.0; // -15%

        let scores = score_team(&[&base, &early, &betrayer], 4000, &cfg);
        assert!((scores[0] - 1.0).abs() < 1e-6);
        assert!((scores[1] - 0.88).abs() < 1e-6);
        assert!((scores[2] - 0.85).abs() < 1e-6);
    }

    #[test]
    fn placement_player_uses_higher_k_factor_than_established_player() {
        let cfg = EloConfig::default();
        let mut prov = PlayerRatingState::with_config("prov", &cfg);
        prov.games_played = 5;
        let mut est = PlayerRatingState::with_config("est", &cfg);
        est.games_played = 25;

        let inputs = vec![
            MatchParticipantInput {
                state: prov,
                won: true,
                stats: Some(mk_stats(3.0)),
            },
            MatchParticipantInput {
                state: est,
                won: true,
                stats: Some(mk_stats(3.0)),
            },
            MatchParticipantInput {
                state: PlayerRatingState::with_config("p3", &cfg),
                won: true,
                stats: Some(mk_stats(0.5)),
            },
            MatchParticipantInput {
                state: PlayerRatingState::with_config("p4", &cfg),
                won: true,
                stats: Some(mk_stats(0.5)),
            },
            MatchParticipantInput {
                state: PlayerRatingState::with_config("p5", &cfg),
                won: true,
                stats: Some(mk_stats(0.5)),
            },
        ];

        let eval = evaluate_match_with_config(valid_ctx(), &inputs, &cfg);
        assert!(eval.rated);
        assert!(eval.updates[0].delta > eval.updates[1].delta);
    }

    #[test]
    fn rating_respects_floor_at_min_rating() {
        let cfg = EloConfig::default();
        let mut low = PlayerRatingState::with_config("floor", &cfg);
        low.rating = 101.0;

        let mut inputs = vec![MatchParticipantInput {
            state: low,
            won: false,
            stats: Some(mk_stats(0.05)),
        }];
        for i in 1..5 {
            let mut mate = PlayerRatingState::with_config(format!("m{i}"), &cfg);
            mate.rating = 101.0;
            inputs.push(MatchParticipantInput {
                state: mate,
                won: true,
                stats: Some(mk_stats(3.0)),
            });
        }

        let eval = evaluate_match_with_config(valid_ctx(), &inputs, &cfg);
        assert!(eval.rated);
        assert!(eval.updates[0].rating_after >= cfg.min_rating);
    }

    #[test]
    fn normalize_stat_caps_outliers_and_centers_average_at_one() {
        let vals = vec![10.0, 10.0, 10.0, 10.0, 10.0];
        let normed = normalize_stat(&vals, 4.0).unwrap();
        for v in normed {
            assert!((v - 1.0).abs() < 1e-9);
        }

        let empty = vec![0.0, 0.0, 0.0];
        assert!(normalize_stat(&empty, 4.0).is_none());

        // Huge outlier gets capped at max_stat_ratio = 4.0 -> ln(5)/ln(2).
        let outlier = normalize_stat(&[1000.0, 1.0, 1.0, 1.0, 1.0], 4.0).unwrap();
        let expected_cap = 5.0_f64.ln() / 2.0_f64.ln();
        assert!((outlier[0] - expected_cap).abs() < 1e-9);
    }

    #[test]
    fn nation_aggregation_averages_members() {
        let agg = aggregate_nation(&[(1600.0, 12.0, 10, 4), (1500.0, -4.0, 6, 8)]);
        assert_eq!(agg.avg_rating, 1550.0);
        assert_eq!(agg.last_delta, 4.0);
        assert_eq!(agg.active_players, 2);
        assert_eq!(agg.wins, 16);
        assert_eq!(agg.losses, 12);
    }

    #[test]
    fn elo_config_env_roundtrip_and_validation() {
        let orig = EloConfig {
            elo_version: "hvn-test-v2".to_string(),
            min_team_size: 6,
            weight_combat: 0.4,
            weight_conquests: 0.3,
            weight_territory: 0.1,
            weight_economy: 0.1,
            weight_assets: 0.1,
            k_placement: 42.0,
            k_normal: 24.0,
            min_clan_players: 8,
            clan_active_days: 14,
            ..EloConfig::default()
        };
        assert!(orig.validate().is_ok());
        let map: HashMap<String, String> = orig
            .to_env_pairs()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let parsed = EloConfig::from_map(&map);
        assert_eq!(parsed, orig);

        let zero_weights = EloConfig {
            weight_combat: 0.0,
            weight_conquests: 0.0,
            weight_territory: 0.0,
            weight_economy: 0.0,
            weight_assets: 0.0,
            ..EloConfig::default()
        };
        assert!(zero_weights.validate().is_err());

        let bad_floor = EloConfig {
            min_rating: 1200.0,
            initial_rating: 1000.0,
            ..EloConfig::default()
        };
        assert!(bad_floor.validate().is_err());
    }

    #[test]
    fn streak_and_tier_helpers_format_cleanly() {
        assert_eq!(format_streak(3), "W3");
        assert_eq!(format_streak(-2), "L2");
        assert_eq!(format_streak(0), "-");
        assert_eq!(rating_tier(1450.0), "S");
        assert_eq!(rating_tier(1200.0), "A");
        assert_eq!(rating_tier(1000.0), "B");
        assert_eq!(rating_tier(800.0), "C");
        assert!((duel_weight(5) - (5.0_f64.sqrt() / 4.0)).abs() < 1e-9);
    }
}

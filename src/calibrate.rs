//! Fits the `hvn-elo-v2.1` weights to recorded matches (`hvn-elo --calibrate`).
//!
//! The question a weight set has to answer: do the ratings it produces *before* a match say who
//! wins it? Matches are replayed in memory in time order. The oldest part only warms the ratings
//! up, the middle part chooses the weights, and the newest part, which the search never sees,
//! decides whether they are any better than the current ones. If they are not, nothing is written.
//!
//! This tunes the constants of a rating formula; it does not train a model on game data.

use std::collections::HashMap;

use rayon::prelude::*;

use crate::elo_v2::{
    Contribution, EloMode, LitePlayerStats, MatchMeta, PlayerFeatureRow, PlayerRatingState,
    RateMatchInput, WeightsConfig, compute_lite_contributions, compute_v2_contributions,
    rate_match,
};

/// One stored match with everything the rating formula reads.
pub struct CalibrationMatch {
    /// UTC day, used to resample whole days at a time.
    pub day: String,
    pub meta: MatchMeta,
    pub lobby_offset: f64,
    /// Empty when the match has no v3 features.
    pub features: Vec<PlayerFeatureRow>,
    pub lite: Vec<LitePlayerStats>,
}

const WARMUP: f64 = 0.20;
const HOLDOUT: f64 = 0.30;
/// Fewer full-telemetry matches than this cannot support ~30 weights.
pub const MIN_FULL_MATCHES: usize = 3_000;
/// Share of the resampled test periods in which the new weights must win.
const MIN_CONFIDENCE: f64 = 0.95;
/// Pull towards the current weights: moving one weight by a factor of e costs this much log-loss.
const REGULARIZATION: f64 = 0.000_2;

struct Param {
    name: &'static str,
    get: fn(&WeightsConfig) -> f64,
    set: fn(&mut WeightsConfig, f64),
    min: f64,
    max: f64,
}

macro_rules! params {
    ($($field:ident in $min:literal .. $max:literal),+ $(,)?) => {
        &[$(Param {
            name: stringify!($field),
            get: |w| w.$field,
            set: |w, v| w.$field = v,
            min: $min,
            max: $max,
        }),+]
    };
}

/// Weights the search may change. Benchmarks, eligibility rules and the lite formula stay fixed.
const PARAMS: &[Param] = params![
    k_normal in 10.0..80.0,
    alpha_full in 0.05..1.2,
    max_stat_ratio in 2.0..10.0,
    role_power_r in 1.0..8.0,
    weight_role in 0.05..2.0,
    weight_macro in 0.05..2.0,
    allied_rail_gold_weight in 0.05..2.0,
    allied_trade_gold_weight in 0.05..2.0,
    support_rate_weight in 0.05..2.0,
    support_volume_weight in 0.05..2.0,
    sup_troop_weight in 0.05..2.0,
    sup_eco_weight in 0.05..2.0,
    sup_sam_weight in 0.01..1.0,
    conquest_spawnkill_weight in 0.2..8.0,
    conquest_nation_kill_weight in 0.2..4.0,
    conquest_bot_kill_weight in 0.01..1.0,
    funnel_conquest_discount in 0.02..2.0,
    funnel_damage_discount in 0.05..2.0,
    slay_conq_weight in 0.05..2.0,
    slay_dmg_weight in 0.05..2.0,
    slay_tank_weight in 0.02..2.0,
    slay_asset_weight in 0.02..2.0,
    warship_effectiveness_weight in 0.1..4.0,
    macro_gold_weight in 0.05..2.0,
    macro_troop_weight in 0.05..2.0,
    macro_structures_weight in 0.02..2.0,
    macro_tiles_weight in 0.02..2.0,
    cap_waste_slope in 0.1..2.0,
    feed_ratio_slope in 0.05..1.0,
];

/// Weights that only matter relative to each other; scaled back to their original sum.
const GROUPS: &[&[&str]] = &[
    &["weight_role", "weight_macro"],
    &["support_rate_weight", "support_volume_weight"],
    &["sup_troop_weight", "sup_eco_weight", "sup_sam_weight"],
    &[
        "slay_conq_weight",
        "slay_dmg_weight",
        "slay_tank_weight",
        "slay_asset_weight",
    ],
    &[
        "macro_gold_weight",
        "macro_troop_weight",
        "macro_structures_weight",
        "macro_tiles_weight",
    ],
];

fn param(name: &str) -> &'static Param {
    PARAMS.iter().find(|p| p.name == name).expect("known param")
}

fn normalize_groups(w: &mut WeightsConfig, base: &WeightsConfig) {
    for group in GROUPS {
        let sum = |c: &WeightsConfig| group.iter().map(|n| (param(n).get)(c)).sum::<f64>();
        let scale = sum(base) / sum(w);
        for name in *group {
            let p = param(name);
            let v = (p.get)(w) * scale;
            (p.set)(w, v);
        }
    }
}

/// Small deterministic generator (SplitMix64), so a run can be repeated exactly.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn normal(&mut self) -> f64 {
        (-2.0 * (1.0 - self.unit()).ln()).sqrt() * (std::f64::consts::TAU * self.unit()).cos()
    }
}

/// What was known before a rated match, and how it ended.
#[derive(Clone, Copy)]
struct Observation {
    /// Position of the match in the time-ordered list.
    at: usize,
    x: [f64; FEATURES],
    won: bool,
}

/// Intercepts for the difficulties, lobby size, and the average rating edge.
const FEATURES: usize = 7;

struct Run {
    observations: Vec<Observation>,
    ratings: HashMap<String, PlayerRatingState>,
    repeatability: f64,
}

fn run(matches: &[CalibrationMatch], w: &WeightsConfig) -> Run {
    let mut ratings: HashMap<String, PlayerRatingState> = HashMap::new();
    let mut observations = Vec::with_capacity(matches.len());
    // Per player: games, and performance sums in even and odd games.
    let mut halves: HashMap<&str, [(f64, u32); 2]> = HashMap::new();
    for (at, m) in matches.iter().enumerate() {
        let (mode, contributions) = if m.features.is_empty() {
            (
                EloMode::Lite,
                compute_lite_contributions(&m.meta, &m.lite, w),
            )
        } else {
            let full = compute_v2_contributions(&m.meta, &m.features, w)
                .into_iter()
                .map(|b| Contribution {
                    external_id: b.external_id,
                    is_afk: b.is_afk,
                    survival_secs: b.survival_secs,
                    early_death_legit: b.early_death_legit,
                    contribution: b.contribution,
                })
                .collect();
            (EloMode::Full, full)
        };
        let current: HashMap<String, PlayerRatingState> = contributions
            .iter()
            .map(|c| {
                let state = ratings
                    .get(&c.external_id)
                    .cloned()
                    .unwrap_or_else(|| PlayerRatingState::with_config(&c.external_id, w));
                (c.external_id.clone(), state)
            })
            .collect();

        let input = RateMatchInput {
            meta: m.meta.clone(),
            mode,
            contributions,
        };
        let deltas = rate_match(&input, &current, m.lobby_offset, w);
        let rated: Vec<_> = deltas.iter().filter(|d| d.rated).collect();
        if rated.is_empty() {
            continue;
        }
        let n = rated.len() as f64;
        let edge = rated.iter().map(|d| d.rating_before).sum::<f64>() / n
            - w.difficulty_benchmark(&m.meta.difficulty)
            - m.lobby_offset;
        let mut x = [0.0; FEATURES];
        let difficulty = m.meta.difficulty.trim().to_ascii_lowercase();
        x[match difficulty.as_str() {
            "easy" => 0,
            "medium" => 1,
            "hard" => 2,
            "impossible" => 3,
            _ => 4,
        }] = 1.0;
        x[5] = (n / 20.0).ln();
        x[6] = edge / 200.0;
        observations.push(Observation {
            at,
            x,
            won: m.meta.humans_won,
        });

        if mode == EloMode::Full {
            let mean = rated.iter().map(|d| d.contribution).sum::<f64>() / n;
            let var = rated
                .iter()
                .map(|d| (d.contribution - mean).powi(2))
                .sum::<f64>()
                / n;
            for f in &m.features {
                if let Some(d) = rated.iter().find(|d| d.external_id == f.external_id) {
                    let h = halves.entry(f.external_id.as_str()).or_default();
                    let side = ((h[0].1 + h[1].1) % 2) as usize;
                    h[side].0 += (d.contribution - mean) / var.sqrt().max(0.05);
                    h[side].1 += 1;
                }
            }
        }
        for d in deltas {
            if !d.rated {
                continue;
            }
            let state = ratings
                .entry(d.external_id.clone())
                .or_insert_with(|| PlayerRatingState::with_config(&d.external_id, w));
            state.rating = d.rating_after;
            state.rd = d.rd_after;
            state.wins = d.wins_after;
            state.losses = d.losses_after;
            state.streak = d.streak_after;
            state.games_played = d.games_played_after;
        }
    }
    let pairs: Vec<(f64, f64)> = halves
        .values()
        .filter(|h| h[0].1 >= 5 && h[1].1 >= 5)
        .map(|h| (h[0].0 / f64::from(h[0].1), h[1].0 / f64::from(h[1].1)))
        .collect();
    Run {
        observations,
        ratings,
        repeatability: correlation(&pairs),
    }
}

fn correlation(pairs: &[(f64, f64)]) -> f64 {
    let n = pairs.len() as f64;
    if n < 3.0 {
        return 0.0;
    }
    let (mx, my) = (
        pairs.iter().map(|p| p.0).sum::<f64>() / n,
        pairs.iter().map(|p| p.1).sum::<f64>() / n,
    );
    let (mut xy, mut xx, mut yy) = (0.0, 0.0, 0.0);
    for (x, y) in pairs {
        xy += (x - mx) * (y - my);
        xx += (x - mx).powi(2);
        yy += (y - my).powi(2);
    }
    if xx > 0.0 && yy > 0.0 {
        xy / (xx * yy).sqrt()
    } else {
        0.0
    }
}

fn sigmoid(z: f64) -> f64 {
    1.0 / (1.0 + (-z).exp())
}

/// Logistic link from what is known before a match to the chance that the humans win, so weight
/// sets are compared on the information in their ratings, not on the scale of the numbers.
fn fit_link(train: &[&Observation]) -> [f64; FEATURES] {
    let mut beta = [0.0; FEATURES];
    for _ in 0..25 {
        let mut grad = [0.0; FEATURES];
        let mut hess = [[0.0; FEATURES]; FEATURES];
        for o in train {
            let p = predict(&beta, o);
            let err = f64::from(u8::from(o.won)) - p;
            let v = p * (1.0 - p);
            for i in 0..FEATURES {
                grad[i] += err * o.x[i];
                for (h, x) in hess[i].iter_mut().zip(o.x) {
                    *h += v * o.x[i] * x;
                }
            }
        }
        for i in 0..FEATURES {
            grad[i] -= beta[i]; // ridge, keeps unused difficulties at 0
            hess[i][i] += 1.0;
        }
        let step = solve(hess, grad);
        for i in 0..FEATURES {
            beta[i] += step[i];
        }
        if step.iter().all(|s| s.abs() < 1e-9) {
            break;
        }
    }
    beta
}

fn solve(mut a: [[f64; FEATURES]; FEATURES], mut b: [f64; FEATURES]) -> [f64; FEATURES] {
    // The matrix is positive definite, so no pivoting is needed.
    for i in 0..FEATURES {
        for r in i + 1..FEATURES {
            let f = a[r][i] / a[i][i];
            let pivot = a[i];
            for (cell, p) in a[r].iter_mut().zip(pivot).skip(i) {
                *cell -= f * p;
            }
            b[r] -= f * b[i];
        }
    }
    for i in (0..FEATURES).rev() {
        for c in i + 1..FEATURES {
            b[i] -= a[i][c] * b[c];
        }
        b[i] /= a[i][i];
    }
    b
}

fn predict(beta: &[f64; FEATURES], o: &Observation) -> f64 {
    sigmoid(beta.iter().zip(o.x).map(|(b, x)| b * x).sum())
}

fn log_loss(p: f64, won: bool) -> f64 {
    let p = p.clamp(1e-6, 1.0 - 1e-6);
    if won { -p.ln() } else { -(1.0 - p).ln() }
}

/// Prediction quality on the matches of one period.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Score {
    pub matches: usize,
    pub log_loss: f64,
    pub brier: f64,
    pub accuracy: f64,
    pub repeatability: f64,
}

struct Evaluated {
    run: Run,
    train: Score,
    test: Score,
    /// Log-loss of each test match, by match position.
    test_losses: Vec<(usize, f64)>,
}

struct Split {
    train_from: usize,
    test_from: usize,
}

impl Split {
    /// Cut points by number of matches with full telemetry, so every period has its share.
    fn new(matches: &[CalibrationMatch]) -> Self {
        let full: Vec<usize> = (0..matches.len())
            .filter(|&i| !matches[i].features.is_empty())
            .collect();
        let cut = |share: f64| {
            full.get((full.len() as f64 * share) as usize)
                .copied()
                .unwrap_or(0)
        };
        Self {
            train_from: cut(WARMUP),
            test_from: cut(1.0 - HOLDOUT),
        }
    }
}

fn score(observations: &[&Observation], beta: &[f64; FEATURES], repeatability: f64) -> Score {
    let n = observations.len().max(1) as f64;
    let mean = |f: &dyn Fn(f64, bool) -> f64| {
        observations
            .iter()
            .map(|o| f(predict(beta, o), o.won))
            .sum::<f64>()
            / n
    };
    Score {
        matches: observations.len(),
        log_loss: mean(&log_loss),
        brier: mean(&|p, won| (p - f64::from(u8::from(won))).powi(2)),
        accuracy: mean(&|p, won| f64::from(u8::from((p >= 0.5) == won))),
        repeatability,
    }
}

fn evaluate(matches: &[CalibrationMatch], split: &Split, w: &WeightsConfig) -> Evaluated {
    let run = run(matches, w);
    let train: Vec<&Observation> = run
        .observations
        .iter()
        .filter(|o| o.at >= split.train_from && o.at < split.test_from)
        .collect();
    let test: Vec<&Observation> = run
        .observations
        .iter()
        .filter(|o| o.at >= split.test_from)
        .collect();
    let beta = fit_link(&train);
    let (train_score, test_score) = (
        score(&train, &beta, run.repeatability),
        score(&test, &beta, run.repeatability),
    );
    let test_losses = test
        .iter()
        .map(|o| (o.at, log_loss(predict(&beta, o), o.won)))
        .collect();
    Evaluated {
        train: train_score,
        test: test_score,
        test_losses,
        run,
    }
}

/// Training log-loss plus the cost of moving away from the current weights. Never looks at the
/// test period.
fn objective(
    matches: &[CalibrationMatch],
    split: &Split,
    w: &WeightsConfig,
    base: &WeightsConfig,
) -> f64 {
    let seen = &matches[..split.test_from];
    let distance: f64 = PARAMS
        .iter()
        .map(|p| ((p.get)(w) / (p.get)(base)).ln().powi(2))
        .sum();
    evaluate(seen, split, w).train.log_loss + REGULARIZATION * distance
}

/// Share of resampled test periods (whole days, with replacement) in which `new` predicts better.
fn confidence(
    matches: &[CalibrationMatch],
    old: &[(usize, f64)],
    new: &[(usize, f64)],
    rng: &mut Rng,
) -> f64 {
    let mut by_day: HashMap<&str, f64> = HashMap::new();
    for ((at, a), (_, b)) in old.iter().zip(new) {
        *by_day.entry(matches[*at].day.as_str()).or_default() += a - b;
    }
    let mut days: Vec<(&str, f64)> = by_day.into_iter().collect();
    days.sort_unstable_by_key(|d| d.0);
    if days.is_empty() {
        return 0.0;
    }
    let rounds = 4_000;
    let wins = (0..rounds)
        .filter(|_| {
            (0..days.len())
                .map(|_| days[(rng.next() % days.len() as u64) as usize].1)
                .sum::<f64>()
                > 0.0
        })
        .count();
    wins as f64 / f64::from(rounds)
}

/// A player's place under the current and the new weights.
#[derive(Debug, Clone, PartialEq)]
pub struct RankChange {
    pub external_id: String,
    pub old_rank: usize,
    pub new_rank: usize,
    pub old_rating: f64,
    pub new_rating: f64,
}

pub struct Report {
    pub weights: WeightsConfig,
    pub accepted: bool,
    pub confidence: f64,
    pub old_test: Score,
    pub new_test: Score,
    pub old_train: Score,
    pub new_train: Score,
    /// `(name, old, new)` for every weight that was searched.
    pub changes: Vec<(&'static str, f64, f64)>,
    pub top: Vec<RankChange>,
}

fn ranked(run: &Run, min_games: i64) -> Vec<(&str, f64)> {
    let mut list: Vec<(&str, f64)> = run
        .ratings
        .values()
        .filter(|s| s.games_played >= min_games)
        .map(|s| (s.external_id.as_str(), s.rating))
        .collect();
    list.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
    list
}

/// Search for better weights, then judge them on the newest matches.
pub fn calibrate(
    matches: &[CalibrationMatch],
    base: &WeightsConfig,
    generations: usize,
    seed: u64,
    mut progress: impl FnMut(usize, f64),
) -> Result<Report, String> {
    let full = matches.iter().filter(|m| !m.features.is_empty()).count();
    if full < MIN_FULL_MATCHES {
        return Err(format!(
            "only {full} matches have v3 telemetry; at least {MIN_FULL_MATCHES} are needed for a fit worth trusting"
        ));
    }
    let split = Split::new(matches);
    let mut rng = Rng(seed);
    let batch = rayon::current_num_threads().max(4);

    let mut best = base.clone();
    let mut best_loss = objective(matches, &split, base, base);
    let mut step = 0.25_f64;
    for generation in 0..generations {
        let candidates: Vec<WeightsConfig> = (0..batch)
            .map(|_| {
                let mut w = best.clone();
                // A few weights at a time: most random directions in 29 dimensions are bad.
                for p in PARAMS {
                    if rng.unit() < 0.25 {
                        let v = (p.get)(&w) * (step * rng.normal()).exp();
                        (p.set)(&mut w, v);
                    }
                }
                normalize_groups(&mut w, base);
                for p in PARAMS {
                    let v = (p.get)(&w).clamp(p.min, p.max);
                    (p.set)(&mut w, v);
                }
                w
            })
            .collect();
        let losses: Vec<f64> = candidates
            .par_iter()
            .map(|w| objective(matches, &split, w, base))
            .collect();
        let (i, loss) = losses
            .iter()
            .copied()
            .enumerate()
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .expect("a batch is never empty");
        if loss < best_loss {
            best_loss = loss;
            best = candidates[i].clone();
            step = (step * 1.15).min(0.5);
        } else {
            step = (step * 0.93).max(0.03);
        }
        progress(generation + 1, best_loss);
    }
    for p in PARAMS {
        let v = ((p.get)(&best) * 10_000.0).round() / 10_000.0;
        (p.set)(&mut best, v);
    }

    let (old, new) = rayon::join(
        || evaluate(matches, &split, base),
        || evaluate(matches, &split, &best),
    );
    let confidence = confidence(matches, &old.test_losses, &new.test_losses, &mut rng);
    let accepted = new.test.log_loss < old.test.log_loss
        && new.test.brier <= old.test.brier
        && confidence >= MIN_CONFIDENCE
        // Better predictions must not come from noisier player scores.
        && new.test.repeatability >= old.test.repeatability - 0.02;

    let old_ranks: HashMap<&str, (usize, f64)> = ranked(&old.run, base.placement_games)
        .into_iter()
        .enumerate()
        .map(|(i, (id, r))| (id, (i + 1, r)))
        .collect();
    let top = ranked(&new.run, base.placement_games)
        .into_iter()
        .take(50)
        .enumerate()
        .map(|(i, (id, rating))| {
            let (old_rank, old_rating) = old_ranks.get(id).copied().unwrap_or_default();
            RankChange {
                external_id: id.to_string(),
                old_rank,
                new_rank: i + 1,
                old_rating,
                new_rating: rating,
            }
        })
        .collect();
    Ok(Report {
        accepted,
        confidence,
        old_test: old.test,
        new_test: new.test,
        old_train: old.train,
        new_train: new.train,
        changes: PARAMS
            .iter()
            .map(|p| (p.name, (p.get)(base), (p.get)(&best)))
            .collect(),
        weights: best,
        top,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up league: every player has a hidden skill that shows in `signal` and decides
    /// matches. Other counters are noise.
    fn league(
        matches: usize,
        signal: fn(&mut PlayerFeatureRow, f64),
        noise_only: bool,
    ) -> Vec<CalibrationMatch> {
        let mut rng = Rng(7);
        let skill: Vec<f64> = (0..150).map(|_| rng.normal()).collect();
        (0..matches)
            .map(|i| {
                let mut ids: Vec<usize> = Vec::new();
                while ids.len() < 8 {
                    let id = (rng.next() % skill.len() as u64) as usize;
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
                let strength = ids.iter().map(|&p| skill[p]).sum::<f64>() / 8.0_f64.sqrt();
                let chance = if noise_only {
                    0.5
                } else {
                    sigmoid(1.8 * strength)
                };
                let features = ids
                    .iter()
                    .map(|&p| {
                        let mut noise = || (1_000.0 * (0.8 * rng.normal()).exp()) as i64;
                        let mut f = PlayerFeatureRow {
                            external_id: format!("p{p}"),
                            survival_secs: 600,
                            troops_gen: noise(),
                            gold_gen: noise(),
                            units_built: noise(),
                            peak_tiles: noise(),
                            nation_troops_killed: noise(),
                            tank_score: noise(),
                            nation_kills_milli: noise(),
                            enemy_assets: noise(),
                            active_ticks: 1_000,
                            ..Default::default()
                        };
                        signal(&mut f, (0.9 * skill[p]).exp());
                        f
                    })
                    .collect();
                CalibrationMatch {
                    day: format!("d{:03}", i / 60),
                    meta: MatchMeta {
                        difficulty: "Hard".into(),
                        duration_secs: 600,
                        num_turns: 6_000,
                        is_modded_rules: false,
                        humans_won: rng.unit() < chance,
                    },
                    lobby_offset: 0.0,
                    features,
                    lite: Vec::new(),
                }
            })
            .collect()
    }

    #[test]
    fn finds_the_counter_that_wins_matches() {
        let data = league(
            3_200,
            |f, skill| f.tank_score = (1_000.0 * skill) as i64,
            false,
        );
        let base = WeightsConfig::default();
        let r = calibrate(&data, &base, 30, 1, |_, _| {}).unwrap();
        assert!(r.new_train.log_loss < r.old_train.log_loss);
        assert!(r.new_test.log_loss < r.old_test.log_loss);
        assert!(r.accepted, "confidence {}", r.confidence);
        assert!(r.weights.slay_tank_weight > base.slay_tank_weight);
        let slay = |w: &WeightsConfig| {
            w.slay_conq_weight + w.slay_dmg_weight + w.slay_tank_weight + w.slay_asset_weight
        };
        assert!((slay(&r.weights) - slay(&base)).abs() < 0.01);
        // The result survives the file format that the server loads.
        let toml = toml::to_string(&r.weights).unwrap();
        assert_eq!(WeightsConfig::from_toml_str(&toml).unwrap(), r.weights);
    }

    #[test]
    fn keeps_the_current_weights_when_there_is_nothing_to_learn() {
        let data = league(3_000, |_, _| {}, true);
        let r = calibrate(&data, &WeightsConfig::default(), 12, 1, |_, _| {}).unwrap();
        assert!(!r.accepted, "confidence {}", r.confidence);
    }

    #[test]
    fn refuses_to_fit_on_too_little_data() {
        let data = league(50, |_, _| {}, true);
        assert!(calibrate(&data, &WeightsConfig::default(), 1, 1, |_, _| {}).is_err());
    }

    #[test]
    fn the_search_never_sees_the_test_period() {
        let mut data = league(300, |_, _| {}, false);
        let split = Split::new(&data);
        let base = WeightsConfig::default();
        let before = objective(&data, &split, &base, &base);
        for m in &mut data[split.test_from..] {
            m.meta.humans_won = !m.meta.humans_won;
        }
        assert_eq!(before, objective(&data, &split, &base, &base));
    }
}

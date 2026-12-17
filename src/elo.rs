//! Temporary win-based Elo engine (`temp-win-v1`) for Phase 2 testing only.
//!
//! IMPORTANT: This is intentionally a simple, deterministic placeholder formula
//! so the ingestion pipeline, SQLite schema, and REST API can be exercised end-to-end.
//! Full raw OpenFront.io match JSON is stored in `matches.raw_json` so ratings can be
//! cleanly replayed once the finalized HvN formula is decided.

pub const ELO_VERSION: &str = "temp-win-v1";
pub const INITIAL_RATING: f64 = 1500.0;
pub const INITIAL_RD: f64 = 350.0;
pub const MIN_RATING: f64 = 100.0;
pub const PROVISIONAL_GAMES: i64 = 20;
pub const K_PROVISIONAL: f64 = 32.0;
pub const K_ESTABLISHED: f64 = 20.0;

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
        Self {
            external_id: external_id.into(),
            rating: INITIAL_RATING,
            rd: INITIAL_RD,
            wins: 0,
            losses: 0,
            streak: 0,
            games_played: 0,
        }
    }
}

/// Per-participant input to temporary win-based Elo scoring.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchParticipantInput {
    pub state: PlayerRatingState,
    pub won: bool,
}

/// Deterministic per-participant rating update produced by `evaluate_match`.
#[derive(Debug, Clone, PartialEq)]
pub struct RatingUpdate {
    pub external_id: String,
    pub won: bool,
    pub rating_before: f64,
    pub rating_after: f64,
    pub delta: f64,
    pub rd_after: f64,
    pub wins_after: i64,
    pub losses_after: i64,
    pub streak_after: i64,
    pub games_played_after: i64,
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

/// Benchmark rating representing the AI Nations side for each OpenFront difficulty.
pub fn difficulty_benchmark(difficulty: &str) -> f64 {
    match difficulty.trim().to_ascii_lowercase().as_str() {
        "easy" => 1250.0,
        "medium" => 1400.0,
        "hard" => 1550.0,
        "impossible" => 1700.0,
        _ => 1500.0,
    }
}

/// Standard Elo expected win probability against `opponent_rating`.
pub fn expected_score(player_rating: f64, opponent_rating: f64) -> f64 {
    1.0 / (1.0 + 10.0_f64.powf((opponent_rating - player_rating) / 400.0))
}

/// K-factor for the temporary win-based Elo.
pub fn k_factor(games_played: i64) -> f64 {
    if games_played < PROVISIONAL_GAMES {
        K_PROVISIONAL
    } else {
        K_ESTABLISHED
    }
}

/// Round to 2 decimal places to keep deterministic storage and diffs clean.
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Evaluate a single HvN match under the temporary win-based Elo (`temp-win-v1`).
pub fn evaluate_match(
    difficulty: &str,
    participants: &[MatchParticipantInput],
) -> Vec<RatingUpdate> {
    let opponent_rating = difficulty_benchmark(difficulty);

    participants
        .iter()
        .map(|p| {
            let before = p.state.rating;
            let expected = expected_score(before, opponent_rating);
            let actual = if p.won { 1.0 } else { 0.0 };
            let k = k_factor(p.state.games_played);
            let raw_after = (before + k * (actual - expected)).max(MIN_RATING);
            let after = round2(raw_after);
            let delta = round2(after - before);
            let rd_after = round2((p.state.rd * 0.96).max(60.0));

            let (wins_after, losses_after, streak_after) = if p.won {
                let next_streak = if p.state.streak >= 0 {
                    p.state.streak + 1
                } else {
                    1
                };
                (p.state.wins + 1, p.state.losses, next_streak)
            } else {
                let next_streak = if p.state.streak <= 0 {
                    p.state.streak - 1
                } else {
                    -1
                };
                (p.state.wins, p.state.losses + 1, next_streak)
            };

            RatingUpdate {
                external_id: p.state.external_id.clone(),
                won: p.won,
                rating_before: round2(before),
                rating_after: after,
                delta,
                rd_after,
                wins_after,
                losses_after,
                streak_after,
                games_played_after: p.state.games_played + 1,
            }
        })
        .collect()
}

/// Compute a nation/clan's aggregate standing from its members' `(rating, last_delta, wins, losses)`.
pub fn aggregate_nation(members: &[(f64, f64, i64, i64)]) -> NationAggregate {
    if members.is_empty() {
        return NationAggregate {
            avg_rating: INITIAL_RATING,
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

/// Format a human-readable rating swing summary for a match (e.g. `+18.3 / -13.7`).
pub fn format_rating_swing(updates: &[RatingUpdate]) -> String {
    let max_pos = updates
        .iter()
        .map(|u| u.delta)
        .filter(|d| *d > 0.0)
        .fold(None::<f64>, |acc, d| Some(acc.map_or(d, |a| a.max(d))));
    let min_neg = updates
        .iter()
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
    if rating >= 1900.0 {
        "S"
    } else if rating >= 1650.0 {
        "A"
    } else if rating >= 1450.0 {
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
    fn provisional_win_against_hard_gains_more_than_half_k() {
        let input = vec![MatchParticipantInput {
            state: PlayerRatingState::new("p1"),
            won: true,
        }];
        let updates = evaluate_match("Hard", &input);
        assert_eq!(updates.len(), 1);
        let u = &updates[0];
        assert!(
            u.delta > 16.0,
            "underdog win vs 1550 should gain > 16, got {}",
            u.delta
        );
        assert_eq!(u.wins_after, 1);
        assert_eq!(u.losses_after, 0);
        assert_eq!(u.streak_after, 1);
        assert_eq!(u.games_played_after, 1);
    }

    #[test]
    fn upset_win_against_impossible_rewards_more_than_easy() {
        let p = PlayerRatingState::new("p1");
        let easy = evaluate_match(
            "Easy",
            &[MatchParticipantInput {
                state: p.clone(),
                won: true,
            }],
        );
        let imp = evaluate_match(
            "Impossible",
            &[MatchParticipantInput {
                state: p,
                won: true,
            }],
        );
        assert!(imp[0].delta > easy[0].delta);
    }

    #[test]
    fn established_player_uses_lower_k_factor() {
        let mut prov = PlayerRatingState::new("prov");
        prov.games_played = 5;
        let mut est = PlayerRatingState::new("est");
        est.games_played = 25;

        let u = evaluate_match(
            "Hard",
            &[
                MatchParticipantInput {
                    state: prov,
                    won: true,
                },
                MatchParticipantInput {
                    state: est,
                    won: true,
                },
            ],
        );
        assert!(u[0].delta > u[1].delta);
    }

    #[test]
    fn surviving_and_eliminated_humans_receive_opposite_deltas() {
        let u = evaluate_match(
            "Hard",
            &[
                MatchParticipantInput {
                    state: PlayerRatingState::new("survivor"),
                    won: true,
                },
                MatchParticipantInput {
                    state: PlayerRatingState::new("eliminated"),
                    won: false,
                },
            ],
        );
        assert!(u[0].delta > 0.0);
        assert!(u[1].delta < 0.0);
        assert_eq!(u[0].streak_after, 1);
        assert_eq!(u[1].streak_after, -1);
    }

    #[test]
    fn rating_respects_floor_at_100() {
        let mut low = PlayerRatingState::new("floor");
        low.rating = 102.0;
        let u = evaluate_match(
            "Easy",
            &[MatchParticipantInput {
                state: low,
                won: false,
            }],
        );
        assert!(u[0].rating_after >= MIN_RATING);
    }

    #[test]
    fn replay_sequence_is_deterministic() {
        let run = || {
            let mut state = PlayerRatingState::new("p1");
            for (diff, won) in [
                ("Hard", true),
                ("Hard", false),
                ("Impossible", true),
                ("Medium", true),
            ] {
                let upd = &evaluate_match(
                    diff,
                    &[MatchParticipantInput {
                        state: state.clone(),
                        won,
                    }],
                )[0];
                state.rating = upd.rating_after;
                state.rd = upd.rd_after;
                state.wins = upd.wins_after;
                state.losses = upd.losses_after;
                state.streak = upd.streak_after;
                state.games_played = upd.games_played_after;
            }
            state
        };
        assert_eq!(run(), run());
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
    fn streak_and_tier_helpers_format_cleanly() {
        assert_eq!(format_streak(3), "W3");
        assert_eq!(format_streak(-2), "L2");
        assert_eq!(format_streak(0), "-");
        assert_eq!(rating_tier(1950.0), "S");
        assert_eq!(rating_tier(1700.0), "A");
        assert_eq!(rating_tier(1500.0), "B");
        assert_eq!(rating_tier(1300.0), "C");
    }
}

//! OpenFront.io public API models and pure match parser.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Deserializer, Serialize};

/// Summary row returned by `GET /public/games`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicGameListItem {
    pub id: Option<String>,
    pub game: String,
    pub start: String,
    pub end: Option<String>,
    #[serde(rename = "type")]
    pub game_type: Option<String>,
    pub mode: Option<String>,
    pub difficulty: Option<String>,
    pub num_players: Option<i64>,
    pub max_players: Option<i64>,
    pub player_teams: Option<String>,
}

/// Detail payload returned by `GET /public/game/{id}?turns=false`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicGameDetail {
    pub subdomain: Option<String>,
    pub info: PublicGameInfo,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicGameInfo {
    #[serde(rename = "gameID")]
    pub game_id: String,
    pub config: PublicGameConfig,
    #[serde(default)]
    pub players: Vec<PublicGamePlayer>,
    pub start: Option<i64>,
    pub end: Option<i64>,
    pub duration: Option<i64>,
    #[serde(default)]
    pub winner: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicGameConfig {
    pub game_map: Option<String>,
    pub difficulty: Option<String>,
    pub game_mode: Option<String>,
    pub max_players: Option<i64>,
    pub player_teams: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicGamePlayer {
    #[serde(rename = "clientID")]
    pub client_id: Option<String>,
    pub username: Option<String>,
    pub clan_tag: Option<String>,
    #[serde(rename = "publicID")]
    pub public_id: Option<String>,
    #[serde(rename = "persistentID")]
    pub persistent_id: Option<String>,
    pub stats: Option<PublicPlayerStats>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicPlayerStats {
    #[serde(default, deserialize_with = "deserialize_opt_i64_from_str_or_int")]
    pub final_tiles: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_opt_i64_from_str_or_int")]
    pub killed_at: Option<i64>,
}

fn deserialize_opt_i64_from_str_or_int<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    match opt {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Number(n)) => Ok(n.as_i64()),
        Some(serde_json::Value::String(s)) => Ok(s.trim().parse::<i64>().ok()),
        _ => Ok(None),
    }
}

/// Normalized participant extracted from raw OpenFront match JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedParticipant {
    pub external_id: String,
    pub client_id: String,
    pub handle: String,
    pub clan_tag: Option<String>,
    pub won: bool,
    pub placement: i64,
    pub final_tiles: Option<i64>,
    pub killed_at_tick: Option<i64>,
}

/// Normalized match ready for Elo calculation and SQLite persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMatch {
    pub external_id: String,
    pub openfront_numeric_id: Option<String>,
    pub map: String,
    pub mode: String,
    pub difficulty: String,
    pub num_players: i64,
    pub max_players: i64,
    pub humans_won: bool,
    pub winner_label: String,
    pub runner_up_label: String,
    pub started_at: String,
    pub ended_at: String,
    pub duration_secs: i64,
    pub participants: Vec<ParsedParticipant>,
    pub raw_json: String,
}

fn ms_to_rfc3339(ms: i64) -> Option<String> {
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

fn normalize_rfc3339(raw: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(raw).ok().map(|dt| {
        dt.with_timezone(&Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    })
}

fn normalize_clan_tag(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(16)
        .collect();
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_ascii_uppercase())
    }
}

fn normalize_handle(raw: Option<&str>, fallback_id: &str) -> String {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() {
        format!("Player-{}", &fallback_id[..fallback_id.len().min(8)])
    } else {
        trimmed.chars().take(64).collect()
    }
}

/// Parse raw `/public/game/{id}?turns=false` JSON into a normalized `ParsedMatch`.
///
/// `list_meta` is optional (provided during live/backfill ingestion, omitted during
/// offline replay from `matches.raw_json`).
pub fn parse_game_detail(
    raw_json: &str,
    list_meta: Option<&PublicGameListItem>,
) -> Result<ParsedMatch, String> {
    let detail: PublicGameDetail =
        serde_json::from_str(raw_json).map_err(|e| format!("invalid OpenFront game JSON: {e}"))?;
    let info = detail.info;
    let external_id = if !info.game_id.trim().is_empty() {
        info.game_id.trim().to_string()
    } else if let Some(meta) = list_meta {
        meta.game.trim().to_string()
    } else {
        return Err("missing gameID in OpenFront payload".to_string());
    };

    let started_at = info
        .start
        .and_then(ms_to_rfc3339)
        .or_else(|| list_meta.and_then(|m| normalize_rfc3339(&m.start)))
        .unwrap_or_else(|| Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));

    let ended_at = info
        .end
        .and_then(ms_to_rfc3339)
        .or_else(|| {
            list_meta
                .and_then(|m| m.end.as_deref())
                .and_then(normalize_rfc3339)
        })
        .unwrap_or_else(|| started_at.clone());

    let duration_secs = info
        .duration
        .unwrap_or_else(|| match (info.start, info.end) {
            (Some(s), Some(e)) if e >= s => (e - s) / 1000,
            _ => 0,
        });

    let difficulty = info
        .config
        .difficulty
        .as_deref()
        .or_else(|| list_meta.and_then(|m| m.difficulty.as_deref()))
        .unwrap_or("Unknown")
        .trim()
        .to_string();

    let map = info
        .config
        .game_map
        .as_deref()
        .unwrap_or("Unknown Map")
        .trim()
        .to_string();

    let max_players = info
        .config
        .max_players
        .or_else(|| list_meta.and_then(|m| m.max_players))
        .unwrap_or(info.players.len() as i64);

    let mode = format!("HvN {}p", max_players.max(info.players.len() as i64));

    let winner_vec = info.winner.as_deref().unwrap_or(&[]);
    let humans_won = winner_vec.len() >= 2
        && winner_vec[0].eq_ignore_ascii_case("team")
        && winner_vec[1].eq_ignore_ascii_case("Humans");
    let explicit_winner_clients: HashSet<&str> = if humans_won && winner_vec.len() > 2 {
        winner_vec[2..].iter().map(String::as_str).collect()
    } else {
        HashSet::new()
    };

    // Deduplicate by resolved player external_id (in case a player reconnected or duplicated).
    let mut deduped: HashMap<String, ParsedParticipant> = HashMap::new();
    for p in &info.players {
        let client_id = p.client_id.clone().unwrap_or_default();
        let external_id = p
            .public_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                p.persistent_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                if client_id.is_empty() {
                    format!("anon:{external_id}:{}", deduped.len())
                } else {
                    format!("client:{client_id}")
                }
            });

        let won = if !humans_won {
            false
        } else if explicit_winner_clients.is_empty() {
            true
        } else {
            explicit_winner_clients.contains(client_id.as_str())
        };

        let final_tiles = p.stats.as_ref().and_then(|s| s.final_tiles);
        let killed_at_tick = p.stats.as_ref().and_then(|s| s.killed_at);
        let clan_tag = normalize_clan_tag(p.clan_tag.as_deref());
        let handle = normalize_handle(p.username.as_deref(), &external_id);

        let candidate = ParsedParticipant {
            external_id: external_id.clone(),
            client_id,
            handle,
            clan_tag,
            won,
            placement: 0,
            final_tiles,
            killed_at_tick,
        };

        // Prefer the winning entry or higher final_tiles if duplicated.
        match deduped.get(&external_id) {
            Some(existing) if existing.won && !candidate.won => {}
            Some(existing)
                if existing.won == candidate.won
                    && existing.final_tiles.unwrap_or(-1)
                        >= candidate.final_tiles.unwrap_or(-1) => {}
            _ => {
                deduped.insert(external_id, candidate);
            }
        }
    }

    let mut participants: Vec<ParsedParticipant> = deduped.into_values().collect();
    participants.sort_by(|a, b| {
        b.won
            .cmp(&a.won)
            .then_with(|| {
                b.final_tiles
                    .unwrap_or(-1)
                    .cmp(&a.final_tiles.unwrap_or(-1))
            })
            .then_with(|| {
                b.killed_at_tick
                    .unwrap_or(-1)
                    .cmp(&a.killed_at_tick.unwrap_or(-1))
            })
            .then_with(|| a.external_id.cmp(&b.external_id))
    });
    for (idx, p) in participants.iter_mut().enumerate() {
        p.placement = (idx + 1) as i64;
    }

    let format_player_label = |p: &ParsedParticipant| -> String {
        match &p.clan_tag {
            Some(tag) => format!("{} [{}]", p.handle, tag),
            None => p.handle.clone(),
        }
    };

    let (winner_label, runner_up_label) = if humans_won {
        let winner_count = participants.iter().filter(|p| p.won).count();
        let top_human = participants
            .first()
            .map(format_player_label)
            .unwrap_or_else(|| "Humans".to_string());
        let winner = if winner_count > 1 {
            format!("Humans ({winner_count}) · {top_human}")
        } else {
            top_human
        };
        let runner_up = format!("AI Nations ({difficulty})");
        (winner, runner_up)
    } else {
        let winner = format!("AI Nations ({difficulty})");
        let top_human = participants
            .first()
            .map(format_player_label)
            .unwrap_or_else(|| "Humans".to_string());
        (winner, format!("Humans · {top_human}"))
    };

    let num_players = list_meta
        .and_then(|m| m.num_players)
        .unwrap_or(participants.len() as i64);

    Ok(ParsedMatch {
        external_id,
        openfront_numeric_id: list_meta.and_then(|m| m.id.clone()),
        map,
        mode,
        difficulty,
        num_players,
        max_players,
        humans_won,
        winner_label,
        runner_up_label,
        started_at,
        ended_at,
        duration_secs,
        participants,
        raw_json: raw_json.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_humans_victory_with_surviving_and_eliminated_players() {
        let sample = r#"{
            "version": "v0.0.2",
            "subdomain": "green",
            "info": {
                "gameID": "fwWHYiLs2T",
                "config": {
                    "gameMap": "White Sea",
                    "difficulty": "Hard",
                    "gameMode": "Team",
                    "maxPlayers": 12,
                    "playerTeams": "Humans Vs Nations"
                },
                "players": [
                    {
                        "clientID": "T4uhjPpS",
                        "username": "Galway",
                        "clanTag": "JK",
                        "publicID": "HKESD3jT",
                        "persistentID": null,
                        "stats": { "finalTiles": "80893" }
                    },
                    {
                        "clientID": "w7D5PLTS",
                        "username": "Prussia",
                        "clanTag": null,
                        "publicID": "aILk7XPE",
                        "persistentID": null,
                        "stats": { "killedAt": "1348" }
                    }
                ],
                "start": 1797293031863,
                "end": 1797293570528,
                "duration": 538,
                "winner": ["team", "Humans", "T4uhjPpS"]
            }
        }"#;

        let parsed = parse_game_detail(sample, None).unwrap();
        assert_eq!(parsed.external_id, "fwWHYiLs2T");
        assert_eq!(parsed.map, "White Sea");
        assert_eq!(parsed.difficulty, "Hard");
        assert!(parsed.humans_won);
        assert_eq!(parsed.duration_secs, 538);
        assert_eq!(parsed.participants.len(), 2);
        assert_eq!(parsed.participants[0].external_id, "HKESD3jT");
        assert!(parsed.participants[0].won);
        assert_eq!(parsed.participants[0].placement, 1);
        assert_eq!(parsed.participants[0].clan_tag.as_deref(), Some("JK"));
        assert_eq!(parsed.participants[1].external_id, "aILk7XPE");
        assert!(!parsed.participants[1].won);
        assert_eq!(parsed.participants[1].killed_at_tick, Some(1348));
    }

    #[test]
    fn parses_nations_victory() {
        let sample = r#"{
            "info": {
                "gameID": "cGZ9kYg2BK",
                "config": {
                    "gameMap": "World Inverted",
                    "difficulty": "Hard",
                    "maxPlayers": 10
                },
                "players": [
                    {
                        "clientID": "S6djoXTs",
                        "username": "AnonIvory",
                        "clanTag": "  marx ",
                        "publicID": "MOIkPGyj",
                        "stats": { "killedAt": "3829" }
                    }
                ],
                "start": 1793491270407,
                "end": 1793491695069,
                "duration": 424,
                "winner": ["team", "Nations"]
            }
        }"#;

        let parsed = parse_game_detail(sample, None).unwrap();
        assert!(!parsed.humans_won);
        assert_eq!(parsed.participants.len(), 1);
        assert!(!parsed.participants[0].won);
        assert_eq!(parsed.participants[0].clan_tag.as_deref(), Some("MARX"));
        assert!(parsed.winner_label.contains("AI Nations"));
    }
}

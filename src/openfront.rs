//! OpenFront.io public API models and pure match parser.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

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
    pub git_commit: Option<String>,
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
    #[serde(default)]
    pub tribes: Vec<PublicGameTribe>,
    pub start: Option<i64>,
    pub end: Option<i64>,
    pub duration: Option<i64>,
    #[serde(
        rename = "num_turns",
        default,
        deserialize_with = "deserialize_opt_i64_from_str_or_int"
    )]
    pub num_turns: Option<i64>,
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
    #[serde(default)]
    pub infinite_gold: bool,
    #[serde(default)]
    pub infinite_troops: bool,
    #[serde(default)]
    pub instant_build: bool,
    #[serde(rename = "disableNPCs", default)]
    pub disable_npcs: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicGamePlayer {
    #[serde(rename = "clientID")]
    pub client_id: Option<String>,
    pub username: Option<String>,
    pub clan_tag: Option<String>,
    pub team: Option<String>,
    #[serde(rename = "publicID")]
    pub public_id: Option<String>,
    #[serde(rename = "persistentID")]
    pub persistent_id: Option<String>,
    pub stats: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicGameTribe {
    pub name: Option<String>,
}

/// Normalized AI Nation entry extracted from `info.tribes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAiNation {
    pub name: String,
    pub won: bool,
    pub difficulty: String,
}

/// Extracted per-player performance metrics from `?turns=false` stats.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerMatchStats {
    pub attacks_sent: f64,
    pub attacks_recv: f64,
    pub nations_conquered: f64,
    pub bots_conquered: f64,
    pub human_kills: f64,
    pub peak_tiles: f64,
    pub final_tiles: f64,
    pub peak_troops: f64,
    pub gold_earned: f64,
    pub units_built: f64,
    pub enemy_assets_destroyed: f64,
    pub warships_built: f64,
    pub warships_destroyed: f64,
    pub warships_lost: f64,
    pub enemy_transports_destroyed: f64,
    pub enemy_trades_raided: f64,
    pub killed_at: Option<f64>,
    pub betrayals: f64,
}

fn deserialize_opt_i64_from_str_or_int<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<Value>::deserialize(deserializer)?;
    Ok(opt.as_ref().and_then(val_to_i64))
}

fn val_to_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn val_to_f64(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|f| f.is_finite()).unwrap_or(0.0),
        Some(Value::String(s)) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .unwrap_or(0.0),
        _ => 0.0,
    }
}

fn arr_at(val: Option<&Value>, idx: usize) -> f64 {
    match val {
        Some(Value::Array(arr)) => val_to_f64(arr.get(idx)),
        _ => 0.0,
    }
}

/// Extract active spawned player stats from raw `?turns=false` `player.stats` JSON.
///
/// Returns `None` if the player never spawned (empty/missing stats) or was AFK
/// across attacks, peak tiles, earned gold, and units built.
pub fn extract_player_stats(stats_val: Option<&Value>) -> Option<PlayerMatchStats> {
    let obj = stats_val?.as_object()?;
    if obj.is_empty() {
        return None;
    }

    let attacks_val = obj.get("attacks");
    let attacks_sent = (arr_at(attacks_val, 0) - arr_at(attacks_val, 2)).max(0.0);
    let attacks_recv = arr_at(attacks_val, 1);

    let kills_len = obj
        .get("kills")
        .and_then(Value::as_array)
        .map(|a| a.len() as f64)
        .unwrap_or(0.0);

    let (humans_conquered, nations_conquered, bots_conquered) = match obj.get("conquests") {
        Some(Value::Array(arr)) => (
            val_to_f64(arr.first()),
            val_to_f64(arr.get(1)),
            val_to_f64(arr.get(2)),
        ),
        Some(v) if !v.is_null() => (val_to_f64(Some(v)), 0.0, 0.0),
        _ => (0.0, 0.0, 0.0),
    };

    let final_tiles = val_to_f64(obj.get("finalTiles"));
    let tiles_peak = arr_at(obj.get("tiles"), 0);
    let peak_tiles = if tiles_peak > 0.0 {
        tiles_peak
    } else {
        final_tiles
    };
    let peak_troops = val_to_f64(obj.get("peakTroops"));

    // Earned gold: work + war + trade + steal + ownTrains + otherTrains
    // (excludes index 6 donateRecv).
    let gold_val = obj.get("gold");
    let gold_earned = (0..=5).map(|i| arr_at(gold_val, i)).sum::<f64>();

    let mut units_built = 0.0;
    let mut units_destroyed_or_captured = 0.0;
    let mut warships_built = 0.0;
    let mut warships_destroyed = 0.0;
    let mut warships_lost = 0.0;
    if let Some(units_obj) = obj.get("units").and_then(Value::as_object) {
        for (unit_key, u) in units_obj {
            units_built += arr_at(Some(u), 0);
            units_destroyed_or_captured += arr_at(Some(u), 1) + arr_at(Some(u), 2);
            if unit_key == "wshp" {
                warships_built = arr_at(Some(u), 0);
                warships_destroyed = arr_at(Some(u), 1);
                warships_lost = arr_at(Some(u), 3);
            }
        }
    }

    let mut boats_destroyed_or_captured = 0.0;
    let mut enemy_transports_destroyed = 0.0;
    let mut enemy_trades_raided = 0.0;
    if let Some(boats_obj) = obj.get("boats").and_then(Value::as_object) {
        for (boat_key, b) in boats_obj {
            boats_destroyed_or_captured += arr_at(Some(b), 2) + arr_at(Some(b), 3);
            if boat_key == "trans" {
                enemy_transports_destroyed = arr_at(Some(b), 3);
            } else if boat_key == "trade" {
                enemy_trades_raided = arr_at(Some(b), 2) + arr_at(Some(b), 3);
            }
        }
    }

    let mut bombs_landed_or_intercepted = 0.0;
    if let Some(bombs_obj) = obj.get("bombs").and_then(Value::as_object) {
        for b in bombs_obj.values() {
            bombs_landed_or_intercepted += arr_at(Some(b), 1) + arr_at(Some(b), 2);
        }
    }

    // Filter AFK players who spawned and did nothing.
    if attacks_sent == 0.0 && peak_tiles == 0.0 && gold_earned == 0.0 && units_built == 0.0 {
        return None;
    }

    let killed_at = obj
        .get("killedAt")
        .filter(|v| !v.is_null())
        .map(|v| val_to_f64(Some(v)));
    let betrayals = val_to_f64(obj.get("betrayals"));

    Some(PlayerMatchStats {
        attacks_sent,
        attacks_recv,
        nations_conquered,
        bots_conquered,
        human_kills: kills_len.max(humans_conquered),
        peak_tiles,
        final_tiles,
        peak_troops,
        gold_earned,
        units_built,
        enemy_assets_destroyed: units_destroyed_or_captured
            + boats_destroyed_or_captured
            + bombs_landed_or_intercepted,
        warships_built,
        warships_destroyed,
        warships_lost,
        enemy_transports_destroyed,
        enemy_trades_raided,
        killed_at,
        betrayals,
    })
}

/// Normalized participant extracted from raw OpenFront match JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedParticipant {
    pub external_id: String,
    pub client_id: String,
    pub handle: String,
    pub clan_tag: Option<String>,
    pub won: bool,
    pub placement: i64,
    pub final_tiles: Option<i64>,
    pub killed_at_tick: Option<i64>,
    /// Non-empty when this participant is an eligible active spawned human teammate
    /// (valid non-REDACTED `publicID`, on team `Humans` or unspecified, and non-AFK stats).
    pub active_stats: Option<PlayerMatchStats>,
}

/// Normalized match ready for Elo calculation and SQLite persistence.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedMatch {
    pub external_id: String,
    pub openfront_numeric_id: Option<String>,
    pub git_commit: Option<String>,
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
    pub num_turns: i64,
    pub is_modded_rules: bool,
    pub participants: Vec<ParsedParticipant>,
    pub ai_nations: Vec<ParsedAiNation>,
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
        format!("Player-{}", fallback_id.chars().take(8).collect::<String>())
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

    let num_turns = info.num_turns.unwrap_or(0);
    let is_modded_rules = info.config.infinite_gold
        || info.config.infinite_troops
        || info.config.instant_build
        || info.config.disable_npcs;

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
        let valid_public_id = p
            .public_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("REDACTED"));

        let has_valid_public_id = valid_public_id.is_some();
        let player_external_id = valid_public_id
            .or_else(|| {
                p.persistent_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("REDACTED"))
            })
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                if client_id.is_empty() {
                    format!("anon:{external_id}:{}", deduped.len())
                } else {
                    format!("client:{client_id}")
                }
            });

        let is_human_team = p
            .team
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .is_none_or(|t| t.eq_ignore_ascii_case("Humans"));

        let active_stats = if has_valid_public_id && is_human_team {
            extract_player_stats(p.stats.as_ref())
        } else {
            None
        };

        let won = if !humans_won {
            false
        } else if explicit_winner_clients.is_empty() {
            true
        } else {
            explicit_winner_clients.contains(client_id.as_str())
        };

        let final_tiles = p
            .stats
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|o| o.get("finalTiles"))
            .and_then(val_to_i64);
        let killed_at_tick = p
            .stats
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|o| o.get("killedAt"))
            .and_then(val_to_i64);
        let clan_tag = normalize_clan_tag(p.clan_tag.as_deref());
        let handle = normalize_handle(p.username.as_deref(), &player_external_id);

        let candidate = ParsedParticipant {
            external_id: player_external_id.clone(),
            client_id,
            handle,
            clan_tag,
            won,
            placement: 0,
            final_tiles,
            killed_at_tick,
            active_stats,
        };

        // Prefer active stats, then winning entry, then higher final_tiles if duplicated.
        match deduped.get(&player_external_id) {
            Some(existing)
                if existing.active_stats.is_some() && candidate.active_stats.is_none() => {}
            Some(existing)
                if existing.active_stats.is_some() == candidate.active_stats.is_some()
                    && existing.won
                    && !candidate.won => {}
            Some(existing)
                if existing.active_stats.is_some() == candidate.active_stats.is_some()
                    && existing.won == candidate.won
                    && existing.final_tiles.unwrap_or(-1)
                        >= candidate.final_tiles.unwrap_or(-1) => {}
            _ => {
                deduped.insert(player_external_id, candidate);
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

    // Extract deduplicated named AI Nations from `info.tribes`.
    let mut seen_tribes: HashSet<String> = HashSet::new();
    let mut ai_nations: Vec<ParsedAiNation> = Vec::new();
    for tribe in &info.tribes {
        let Some(raw_name) = tribe.name.as_deref() else {
            continue;
        };
        let clean = raw_name.trim();
        if clean.is_empty() {
            continue;
        }
        let key = clean.to_ascii_lowercase();
        if seen_tribes.insert(key) {
            ai_nations.push(ParsedAiNation {
                name: clean.chars().take(80).collect(),
                won: !humans_won,
                difficulty: difficulty.clone(),
            });
        }
    }

    let git_commit = detail
        .git_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    Ok(ParsedMatch {
        external_id,
        openfront_numeric_id: list_meta.and_then(|m| m.id.clone()),
        git_commit,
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
        num_turns,
        is_modded_rules,
        participants,
        ai_nations,
        raw_json: raw_json.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_handle_does_not_split_multibyte_ids() {
        assert_eq!(normalize_handle(None, "żółćżółćżółć"), "Player-żółćżółć");
        assert_eq!(normalize_handle(Some("  "), "abc"), "Player-abc");
        assert_eq!(normalize_handle(Some(" Bob "), "abc"), "Bob");
    }

    #[test]
    fn parses_humans_victory_with_surviving_and_eliminated_players() {
        let sample = r#"{
            "version": "v0.0.2",
            "subdomain": "green",
            "info": {
                "gameID": "fwWHYiLs2T",
                "num_turns": 6162,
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
                        "team": "Humans",
                        "publicID": "HKESD3jT",
                        "persistentID": null,
                        "stats": {
                            "attacks": ["13715450", "10430631", "715450", "1342790"],
                            "conquests": ["1", "2", "10"],
                            "kills": ["a", "b", "c"],
                            "tiles": ["90000", "85000"],
                            "finalTiles": "80893",
                            "peakTroops": "1606628",
                            "gold": ["100", "200", "300", "400", "500", "600", "999999"],
                            "units": { "city": ["4", "1", "2", "1"] },
                            "boats": { "trans": ["10", "9", "3", "5", "1"] },
                            "bombs": { "abomb": ["3", "2", "1"] },
                            "betrayals": "1"
                        }
                    },
                    {
                        "clientID": "w7D5PLTS",
                        "username": "Prussia",
                        "clanTag": null,
                        "team": "Humans",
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
        assert_eq!(parsed.num_turns, 6162);
        assert!(!parsed.is_modded_rules);
        assert_eq!(parsed.participants.len(), 2);
        assert_eq!(parsed.participants[0].external_id, "HKESD3jT");
        assert!(parsed.participants[0].won);
        assert_eq!(parsed.participants[0].placement, 1);
        assert_eq!(parsed.participants[0].clan_tag.as_deref(), Some("JK"));

        let st = parsed.participants[0].active_stats.as_ref().unwrap();
        assert_eq!(st.attacks_sent, 13_000_000.0);
        assert_eq!(st.attacks_recv, 10_430_631.0);
        assert_eq!(st.nations_conquered, 2.0);
        assert_eq!(st.bots_conquered, 10.0);
        assert_eq!(st.human_kills, 3.0);
        assert_eq!(st.peak_tiles, 90_000.0);
        assert_eq!(st.final_tiles, 80_893.0);
        assert_eq!(st.peak_troops, 1_606_628.0);
        // Excludes gold[6] (999999 donation received).
        assert_eq!(st.gold_earned, 2100.0);
        assert_eq!(st.units_built, 4.0);
        // units(1+2=3) + boats(3+5=8) + bombs(2+1=3) = 14
        assert_eq!(st.enemy_assets_destroyed, 14.0);
        assert_eq!(st.betrayals, 1.0);

        // Prussia had only killedAt (0 attacks/tiles/gold/units) -> filtered as AFK.
        assert_eq!(parsed.participants[1].external_id, "aILk7XPE");
        assert!(!parsed.participants[1].won);
        assert_eq!(parsed.participants[1].killed_at_tick, Some(1348));
        assert!(parsed.participants[1].active_stats.is_none());
    }

    #[test]
    fn parses_nations_victory_and_modded_rules() {
        let sample = r#"{
            "info": {
                "gameID": "cGZ9kYg2BK",
                "config": {
                    "gameMap": "World Inverted",
                    "difficulty": "Hard",
                    "maxPlayers": 10,
                    "infiniteGold": true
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
        assert!(parsed.is_modded_rules);
        assert_eq!(parsed.participants.len(), 1);
        assert!(!parsed.participants[0].won);
        assert_eq!(parsed.participants[0].clan_tag.as_deref(), Some("MARX"));
        assert!(parsed.winner_label.contains("AI Nations"));
    }
}

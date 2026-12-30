//! SQLite persistence, migrations, idempotent match ingestion, replay, and read queries.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool, Transaction};

use crate::accounts;
use crate::calibrate::CalibrationMatch;
use crate::elo::{self, MatchContext, MatchParticipantInput, PlayerRatingState};
use crate::elo_v2::{
    self, Contribution, EloMode, LitePlayerStats, MatchMeta, PlayerFeatureRow,
    PlayerRatingState as V2PlayerRatingState, RateMatchInput, RoleMatchPlayer, RoleWindowMatch,
    WeightsConfig,
};
use crate::openfront::{self, ParsedMatch};
use crate::replay_facts::{self, Derived, MatchFacts, PlayerFacts, TELEMETRY_VERSION};

/// Initialize the SQLite connection pool, configure pragmas, and run embedded migrations.
pub async fn init_pool(database_url: &str) -> Result<SqlitePool, sqlx::Error> {
    let is_memory = database_url.contains(":memory:");
    if !is_memory {
        ensure_parent_dir(database_url);
    }

    let mut opts = SqliteConnectOptions::from_str(database_url)?
        .create_if_missing(true)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));

    if !is_memory {
        opts = opts
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal);
    }

    let max_conns = if is_memory { 1 } else { 5 };
    let facts_path = facts_db_path(database_url);
    let pool = SqlitePoolOptions::new()
        .max_connections(max_conns)
        .after_connect(move |conn, _| {
            let path = facts_path.clone();
            Box::pin(async move { attach_facts_db(conn, &path).await })
        })
        .connect_with(opts)
        .await?;

    sqlx::migrate!("./migrations").run(&pool).await?;
    Ok(pool)
}

/// Start a transaction that will write. It takes the write lock up front: a transaction that reads
/// first and writes later fails at once, without waiting, when another one committed in between.
pub(crate) async fn begin_write(
    pool: &SqlitePool,
) -> Result<Transaction<'static, Sqlite>, sqlx::Error> {
    pool.begin_with("BEGIN IMMEDIATE").await
}

fn sqlite_file_path(database_url: &str) -> &str {
    let without_scheme = database_url
        .strip_prefix("sqlite://")
        .or_else(|| database_url.strip_prefix("sqlite:"))
        .unwrap_or(database_url);
    without_scheme.split('?').next().unwrap_or(without_scheme)
}

/// Raw replay facts live beside the main database (`hvn-elo.db` -> `hvn-elo-facts.db`), so the
/// nightly backup of the main file stays small. They can be rebuilt by re-simulating.
fn facts_db_path(database_url: &str) -> String {
    let path = sqlite_file_path(database_url);
    if path.is_empty() || path.contains(":memory:") {
        return ":memory:".to_string();
    }
    let stem = path.strip_suffix(".db").unwrap_or(path);
    format!("{stem}-facts.db")
}

async fn attach_facts_db(conn: &mut sqlx::SqliteConnection, path: &str) -> Result<(), sqlx::Error> {
    sqlx::query("ATTACH DATABASE ?1 AS facts")
        .bind(path)
        .execute(&mut *conn)
        .await?;
    if path != ":memory:" {
        sqlx::query("PRAGMA facts.journal_mode = WAL")
            .execute(&mut *conn)
            .await?;
        sqlx::query("PRAGMA facts.synchronous = NORMAL")
            .execute(&mut *conn)
            .await?;
    }
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS facts.match_facts (
            game_id TEXT PRIMARY KEY, version INTEGER NOT NULL, data BLOB NOT NULL
         )",
    )
    .execute(&mut *conn)
    .await?;
    // One row per player, so deleting an account removes exactly that player's facts.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS facts.player_facts (
            game_id TEXT NOT NULL, public_id TEXT NOT NULL, data BLOB NOT NULL,
            PRIMARY KEY (game_id, public_id)
         )",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS facts.idx_player_facts_public ON player_facts (public_id)",
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

fn ensure_parent_dir(database_url: &str) {
    let path_part = sqlite_file_path(database_url);
    if path_part.is_empty() || path_part == ":memory:" {
        return;
    }
    if let Some(parent) = Path::new(path_part).parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
}

/// Pre-filter a batch of OpenFront game IDs against SQLite so the poller
/// never re-fetches `/public/game/{id}?turns=false` for already ingested matches.
pub async fn known_external_ids(
    pool: &SqlitePool,
    ids: &[String],
) -> Result<HashSet<String>, sqlx::Error> {
    let mut known = HashSet::new();
    if ids.is_empty() {
        return Ok(known);
    }

    for chunk in ids.chunks(400) {
        let mut qb =
            QueryBuilder::<Sqlite>::new("SELECT external_id FROM matches WHERE external_id IN (");
        let mut separated = qb.separated(", ");
        for id in chunk {
            separated.push_bind(id);
        }
        separated.push_unseparated(")");

        let rows = qb.build().fetch_all(pool).await?;
        for row in rows {
            let ext: String = row.get(0);
            known.insert(ext);
        }
    }

    Ok(known)
}

/// Fetch a key from `sync_state`.
pub async fn get_sync_state(pool: &SqlitePool, key: &str) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>("SELECT value FROM sync_state WHERE key = ?1")
        .bind(key)
        .fetch_optional(pool)
        .await
}

/// Upsert a key/value pair into `sync_state`.
pub async fn set_sync_state(pool: &SqlitePool, key: &str, value: &str) -> Result<(), sqlx::Error> {
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    sqlx::query(
        "INSERT INTO sync_state (key, value, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(key)
    .bind(value)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Ingest a single parsed OpenFront match idempotently inside a SQLite transaction.
///
/// Returns `Ok(true)` if the match was newly inserted and Elo was applied,
/// or `Ok(false)` if `parsed.external_id` was already present.
pub async fn ingest_match(pool: &SqlitePool, parsed: &ParsedMatch) -> Result<bool, sqlx::Error> {
    let mut tx = begin_write(pool).await?;

    let exists: Option<i64> = sqlx::query_scalar("SELECT id FROM matches WHERE external_id = ?1")
        .bind(&parsed.external_id)
        .fetch_optional(&mut *tx)
        .await?;

    if exists.is_some() {
        tx.commit().await?;
        return Ok(false);
    }

    apply_match_in_tx(&mut tx, parsed, None, elo_v2::active_config()).await?;
    tx.commit().await?;
    Ok(true)
}

fn utc_day_str(iso: &str) -> String {
    if iso.len() >= 10 {
        iso[..10].to_string()
    } else {
        Utc::now().format("%Y-%m-%d").to_string()
    }
}

fn day_minus(day: &str, days: i64) -> String {
    NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .map(|d| {
            (d - ChronoDuration::days(days))
                .format("%Y-%m-%d")
                .to_string()
        })
        .unwrap_or_else(|_| day.to_string())
}

async fn load_batch_match_features(
    tx: &mut Transaction<'_, Sqlite>,
    game_ids: &[&str],
    id_to_ext: &HashMap<i64, String>,
) -> Result<HashMap<String, Vec<PlayerFeatureRow>>, sqlx::Error> {
    let mut out: HashMap<String, Vec<PlayerFeatureRow>> = HashMap::new();
    if game_ids.is_empty() {
        return Ok(out);
    }
    for chunk in game_ids.chunks(200) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT pf.game_id, pf.player_id, pf.public_id,
                    pf.is_afk, pf.survival_secs, pf.early_death_legit,
                    pf.troops_gen, pf.troops_sent_net, pf.troops_sent_qual, pf.troops_recv,
                    pf.gold_gen, pf.gold_sent_net, pf.gold_sent_qual, pf.gold_recv,
                    pf.allied_rail_gold, pf.allied_trade_gold,
                    pf.nation_kills_milli, pf.nation_spawnkills_milli, pf.bot_kills,
                    pf.nation_troops_killed, pf.tank_score, pf.enemy_assets, pf.naval_denial,
                    pf.warships_built, pf.warship_effectiveness,
                    pf.net_enemy_nuke_dmg, pf.sams_teammate, pf.units_built,
                    pf.structures_fed_milli, pf.peak_tiles, pf.active_ticks,
                    pf.unbordered_cap_ticks, pf.unbordered_regen_waste,
                    pf.killed_at, pf.betrayals
             FROM player_features pf
             WHERE pf.telemetry_ver >= 3 AND pf.game_id IN (",
        );
        let mut sep = qb.separated(", ");
        for gid in chunk {
            sep.push_bind(*gid);
        }
        sep.push_unseparated(")");
        let rows = qb.build().fetch_all(&mut **tx).await?;
        for r in rows {
            let game_id: String = r.get("game_id");
            let player_id: i64 = r.get("player_id");
            let external_id = r
                .get::<Option<String>, _>("public_id")
                .or_else(|| id_to_ext.get(&player_id).cloned())
                .unwrap_or_else(|| player_id.to_string());
            out.entry(game_id).or_default().push(PlayerFeatureRow {
                external_id,
                player_id,
                is_afk: r.get::<i64, _>("is_afk") != 0,
                survival_secs: r.get("survival_secs"),
                early_death_legit: r.get::<i64, _>("early_death_legit") != 0,
                troops_gen: r.get("troops_gen"),
                troops_sent_net: r.get("troops_sent_net"),
                troops_sent_qual: r.get("troops_sent_qual"),
                troops_recv: r.get("troops_recv"),
                gold_gen: r.get("gold_gen"),
                gold_sent_net: r.get("gold_sent_net"),
                gold_sent_qual: r.get("gold_sent_qual"),
                gold_recv: r.get("gold_recv"),
                allied_rail_gold: r.get("allied_rail_gold"),
                allied_trade_gold: r.get("allied_trade_gold"),
                nation_kills_milli: r.get("nation_kills_milli"),
                nation_spawnkills_milli: r.get("nation_spawnkills_milli"),
                bot_kills: r.get("bot_kills"),
                nation_troops_killed: r.get("nation_troops_killed"),
                tank_score: r.get("tank_score"),
                enemy_assets: r.get("enemy_assets"),
                naval_denial: r.get("naval_denial"),
                warships_built: r.get("warships_built"),
                warship_effectiveness: r.get("warship_effectiveness"),
                net_enemy_nuke_dmg: r.get("net_enemy_nuke_dmg"),
                sams_teammate: r.get("sams_teammate"),
                units_built: r.get("units_built"),
                structures_fed_milli: r.get("structures_fed_milli"),
                peak_tiles: r.get("peak_tiles"),
                active_ticks: r.get("active_ticks"),
                unbordered_cap_ticks: r.get("unbordered_cap_ticks"),
                unbordered_regen_waste: r.get("unbordered_regen_waste"),
                killed_at: r.get("killed_at"),
                betrayals: r.get("betrayals"),
            });
        }
    }
    Ok(out)
}

async fn load_match_features(
    tx: &mut Transaction<'_, Sqlite>,
    game_id: &str,
) -> Result<Vec<PlayerFeatureRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT pf.player_id, COALESCE(pf.public_id, p.external_id, CAST(pf.player_id AS TEXT)) AS external_id,
                pf.is_afk, pf.survival_secs, pf.early_death_legit,
                pf.troops_gen, pf.troops_sent_net, pf.troops_sent_qual, pf.troops_recv,
                pf.gold_gen, pf.gold_sent_net, pf.gold_sent_qual, pf.gold_recv,
                pf.allied_rail_gold, pf.allied_trade_gold,
                pf.nation_kills_milli, pf.nation_spawnkills_milli, pf.bot_kills,
                pf.nation_troops_killed, pf.tank_score, pf.enemy_assets, pf.naval_denial,
                pf.warships_built, pf.warship_effectiveness,
                pf.net_enemy_nuke_dmg, pf.sams_teammate, pf.units_built,
                pf.structures_fed_milli, pf.peak_tiles, pf.active_ticks,
                pf.unbordered_cap_ticks, pf.unbordered_regen_waste,
                pf.killed_at, pf.betrayals
         FROM player_features pf
         LEFT JOIN players p ON p.id = pf.player_id
         WHERE pf.telemetry_ver >= 3 AND pf.game_id = ?1",
    )
    .bind(game_id)
    .fetch_all(&mut **tx)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| PlayerFeatureRow {
            external_id: r.get("external_id"),
            player_id: r.get("player_id"),
            is_afk: r.get::<i64, _>("is_afk") != 0,
            survival_secs: r.get("survival_secs"),
            early_death_legit: r.get::<i64, _>("early_death_legit") != 0,
            troops_gen: r.get("troops_gen"),
            troops_sent_net: r.get("troops_sent_net"),
            troops_sent_qual: r.get("troops_sent_qual"),
            troops_recv: r.get("troops_recv"),
            gold_gen: r.get("gold_gen"),
            gold_sent_net: r.get("gold_sent_net"),
            gold_sent_qual: r.get("gold_sent_qual"),
            gold_recv: r.get("gold_recv"),
            allied_rail_gold: r.get("allied_rail_gold"),
            allied_trade_gold: r.get("allied_trade_gold"),
            nation_kills_milli: r.get("nation_kills_milli"),
            nation_spawnkills_milli: r.get("nation_spawnkills_milli"),
            bot_kills: r.get("bot_kills"),
            nation_troops_killed: r.get("nation_troops_killed"),
            tank_score: r.get("tank_score"),
            enemy_assets: r.get("enemy_assets"),
            naval_denial: r.get("naval_denial"),
            warships_built: r.get("warships_built"),
            warship_effectiveness: r.get("warship_effectiveness"),
            net_enemy_nuke_dmg: r.get("net_enemy_nuke_dmg"),
            sams_teammate: r.get("sams_teammate"),
            units_built: r.get("units_built"),
            structures_fed_milli: r.get("structures_fed_milli"),
            peak_tiles: r.get("peak_tiles"),
            active_ticks: r.get("active_ticks"),
            unbordered_cap_ticks: r.get("unbordered_cap_ticks"),
            unbordered_regen_waste: r.get("unbordered_regen_waste"),
            killed_at: r.get("killed_at"),
            betrayals: r.get("betrayals"),
        })
        .collect())
}

/// Forward-only daily winrate-adaptive lobby difficulty freeze (Section 1.2).
/// Once a `(match_day, difficulty, size_bucket)` row exists in `lobby_difficulty_daily`,
/// it is never mutated.
async fn get_or_freeze_daily_offset(
    tx: &mut Transaction<'_, Sqlite>,
    match_day: &str,
    difficulty: &str,
    size_bucket: &str,
    cfg: &WeightsConfig,
) -> Result<f64, sqlx::Error> {
    if let Some(existing) = sqlx::query_scalar::<_, f64>(
        "SELECT offset FROM lobby_difficulty_daily
         WHERE match_day = ?1 AND difficulty = ?2 AND size_bucket = ?3",
    )
    .bind(match_day)
    .bind(difficulty)
    .bind(size_bucket)
    .fetch_optional(&mut **tx)
    .await?
    {
        return Ok(existing);
    }

    let prev_offset: f64 = sqlx::query_scalar::<_, f64>(
        "SELECT offset FROM lobby_difficulty_daily
         WHERE difficulty = ?1 AND size_bucket = ?2 AND match_day < ?3
         ORDER BY match_day DESC LIMIT 1",
    )
    .bind(difficulty)
    .bind(size_bucket)
    .bind(match_day)
    .fetch_optional(&mut **tx)
    .await?
    .unwrap_or(0.0);

    let window_start = day_minus(match_day, cfg.daily_lookback_days);
    let stats_rows = sqlx::query(
        "SELECT num_players, humans_won
         FROM matches
         WHERE difficulty = ?1
           AND rating_swing != 'Unrated'
           AND substr(started_at, 1, 10) >= ?2
           AND substr(started_at, 1, 10) < ?3",
    )
    .bind(difficulty)
    .bind(&window_start)
    .bind(match_day)
    .fetch_all(&mut **tx)
    .await?;

    let mut diff_games = 0_i64;
    let mut diff_wins = 0_i64;
    let mut bucket_games = 0_i64;
    let mut bucket_wins = 0_i64;
    for r in stats_rows {
        let np: i64 = r.get("num_players");
        let won = r.get::<i64, _>("humans_won") != 0;
        diff_games += 1;
        if won {
            diff_wins += 1;
        }
        if elo_v2::lobby_size_bucket(np.max(0) as usize) == size_bucket {
            bucket_games += 1;
            if won {
                bucket_wins += 1;
            }
        }
    }

    let res = elo_v2::compute_next_day_offset(
        prev_offset,
        bucket_wins,
        bucket_games,
        diff_wins,
        diff_games,
        cfg,
    );
    let frozen_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    sqlx::query(
        "INSERT OR IGNORE INTO lobby_difficulty_daily
         (match_day, difficulty, size_bucket, offset, sample_games, win_rate, frozen_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )
    .bind(match_day)
    .bind(difficulty)
    .bind(size_bucket)
    .bind(res.offset)
    .bind(bucket_games)
    .bind(res.shrunk_win_rate)
    .bind(&frozen_at)
    .execute(&mut **tx)
    .await?;

    let final_offset = sqlx::query_scalar::<_, f64>(
        "SELECT offset FROM lobby_difficulty_daily
         WHERE match_day = ?1 AND difficulty = ?2 AND size_bucket = ?3",
    )
    .bind(match_day)
    .bind(difficulty)
    .bind(size_bucket)
    .fetch_one(&mut **tx)
    .await?;
    Ok(final_offset)
}

fn build_lite_players(parsed: &ParsedMatch) -> Vec<LitePlayerStats> {
    parsed
        .participants
        .iter()
        .map(|p| {
            let survival_secs = match (p.killed_at_tick, parsed.num_turns) {
                (Some(k), nt) if nt > 0 && parsed.duration_secs > 0 => {
                    ((k.max(0) as f64 / nt as f64) * parsed.duration_secs as f64).round() as i64
                }
                _ => parsed.duration_secs,
            };
            LitePlayerStats {
                external_id: p.external_id.clone(),
                is_afk: p.active_stats.is_none(),
                survival_secs,
                early_death_legit: false,
                stats: p.active_stats.clone(),
            }
        })
        .collect()
}

/// Persist solved 30-day Bradley-Terry role sub-ladders (`slayer`, `feeder`, `rail-eco`).
async fn persist_role_ladders(
    tx: &mut Transaction<'_, Sqlite>,
    window_matches: &[RoleWindowMatch],
    cfg: &WeightsConfig,
    now: &str,
) -> Result<(), sqlx::Error> {
    let warm_rows = sqlx::query("SELECT role, player_id, theta FROM role_ladders")
        .fetch_all(&mut **tx)
        .await?;
    let mut warm_thetas: HashMap<String, HashMap<i64, f64>> = HashMap::new();
    for r in warm_rows {
        let role: String = r.get("role");
        let pid: i64 = r.get("player_id");
        let theta: f64 = r.get("theta");
        warm_thetas.entry(role).or_default().insert(pid, theta);
    }

    let ladders = elo_v2::solve_role_subladders_parallel(window_matches, &warm_thetas, cfg);

    sqlx::query("DELETE FROM role_ladders")
        .execute(&mut **tx)
        .await?;

    let all_roles = [
        ("slayer", &ladders.slayer),
        ("feeder", &ladders.feeder),
        ("rail-eco", &ladders.rail_eco),
    ];
    for (role_name, entries) in all_roles {
        for batch in entries.chunks(150) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "INSERT INTO role_ladders (role, player_id, rating, theta, games_played, avg_role_score, updated_at) ",
            );
            qb.push_values(batch, |mut b, e| {
                b.push_bind(role_name)
                    .push_bind(e.player_id)
                    .push_bind(e.rating)
                    .push_bind(e.theta)
                    .push_bind(e.games_played)
                    .push_bind(e.avg_role_score)
                    .push_bind(now);
            });
            qb.build().execute(&mut **tx).await?;
        }
    }
    Ok(())
}

/// Summary returned by `replay_all_matches`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplaySummary {
    pub total_matches: usize,
    pub rated_matches: usize,
    pub unrated_matches: usize,
    pub players: usize,
    pub nations: usize,
    pub ai_nations: usize,
}

struct ReplayAiNation {
    id: i64,
    name: String,
    rating: f64,
    last_delta: f64,
    wins: i64,
    losses: i64,
    games_played: i64,
    updated_at: String,
}

struct PendingAiNationMatchRow {
    match_id: i64,
    ai_nation_id: i64,
    difficulty: String,
    won: i64,
    rating_before: f64,
    rating_after: f64,
    delta: f64,
}

struct ReplayV2Player {
    id: i64,
    handle: String,
    clan_tag: Option<String>,
    nation_id: Option<i64>,
    state: V2PlayerRatingState,
    last_delta: f64,
    updated_at: String,
}

struct ReplayPlayer {
    id: i64,
    handle: String,
    clan_tag: Option<String>,
    nation_id: Option<i64>,
    state: PlayerRatingState,
    last_delta: f64,
    updated_at: String,
}

struct PendingNewPlayer {
    id: i64,
    external_id: String,
    handle: String,
    clan_tag: Option<String>,
    nation_id: Option<i64>,
    updated_at: String,
}

struct PendingParticipantRow {
    match_id: i64,
    player_id: i64,
    nation_id: Option<i64>,
    client_id: String,
    won: i64,
    placement: i64,
    final_tiles: Option<i64>,
    killed_at_tick: Option<i64>,
    rating_before: f64,
    rating_after: f64,
    delta: f64,
}

struct PendingHistoryRow {
    player_id: i64,
    match_id: i64,
    rating: f64,
    delta: f64,
    recorded_at: String,
}

/// Deterministically wipe derived ratings/tables and replay all stored `matches.raw_json`
/// in strict chronological order `(started_at ASC, external_id ASC)` using the `hvn-elo-v2.1` engine.
/// Every stored match in rating order, with the inputs of the v2 formula. Only reads.
pub async fn load_calibration_matches(
    pool: &SqlitePool,
) -> Result<Vec<CalibrationMatch>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let id_to_ext: HashMap<i64, String> =
        sqlx::query_as::<_, (i64, String)>("SELECT id, external_id FROM players")
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM matches ORDER BY started_at ASC, external_id ASC")
            .fetch_all(&mut *tx)
            .await?;
    let mut out = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(200) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT id, external_id, raw_json, telemetry_status, COALESCE(lobby_offset, 0.0) AS lobby_offset
             FROM matches WHERE id IN (",
        );
        let mut sep = qb.separated(", ");
        for id in chunk {
            sep.push_bind(*id);
        }
        sep.push_unseparated(")");
        let rows = qb.build().fetch_all(&mut *tx).await?;
        let verified: Vec<&str> = rows
            .iter()
            .filter(|r| r.get::<&str, _>("telemetry_status") == "verified")
            .map(|r| r.get("external_id"))
            .collect();
        let mut features = load_batch_match_features(&mut tx, &verified, &id_to_ext).await?;
        let by_id: HashMap<i64, _> = rows.iter().map(|r| (r.get::<i64, _>("id"), r)).collect();
        for id in chunk {
            let Some(row) = by_id.get(id) else { continue };
            let Ok(parsed) = openfront::parse_game_detail(row.get("raw_json"), None) else {
                continue;
            };
            out.push(CalibrationMatch {
                day: utc_day_str(&parsed.started_at),
                meta: MatchMeta {
                    difficulty: parsed.difficulty.clone(),
                    duration_secs: parsed.duration_secs,
                    num_turns: parsed.num_turns,
                    is_modded_rules: parsed.is_modded_rules,
                    humans_won: parsed.humans_won,
                },
                lobby_offset: row.get("lobby_offset"),
                features: features
                    .remove(row.get::<&str, _>("external_id"))
                    .unwrap_or_default(),
                lite: build_lite_players(&parsed),
            });
        }
    }
    Ok(out)
}

pub async fn player_handles(
    pool: &SqlitePool,
    external_ids: impl Iterator<Item = &str>,
) -> Result<HashMap<String, String>, sqlx::Error> {
    let mut out = HashMap::new();
    for id in external_ids {
        let handle: Option<String> =
            sqlx::query_scalar("SELECT handle FROM players WHERE external_id = ?1")
                .bind(id)
                .fetch_optional(pool)
                .await?;
        if let Some(handle) = handle {
            out.insert(id.to_string(), handle);
        }
    }
    Ok(out)
}

pub async fn replay_all_matches(pool: &SqlitePool) -> Result<ReplaySummary, sqlx::Error> {
    replay_all_matches_v2(pool, elo_v2::active_config()).await
}

async fn replay_all_matches_v2(
    pool: &SqlitePool,
    cfg: &WeightsConfig,
) -> Result<ReplaySummary, sqlx::Error> {
    let mut tx = begin_write(pool).await?;
    let elo_version = cfg.elo_version.as_str();
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    let match_order = sqlx::query(
        "SELECT id, openfront_numeric_id FROM matches ORDER BY started_at ASC, external_id ASC",
    )
    .fetch_all(&mut *tx)
    .await?;

    let ordered_ids: Vec<(i64, Option<String>)> = match_order
        .into_iter()
        .map(|r| (r.get("id"), r.get("openfront_numeric_id")))
        .collect();

    // Snapshot existing player_id <-> external_id mapping BEFORE wiping `players` so:
    // 1. `player_features` rows resolve accurately to each player's immutable `external_id`.
    // 2. Existing `players.id` values remain stable across `--replay`, keeping `player_features.player_id` valid.
    let existing_player_rows = sqlx::query("SELECT id, external_id FROM players")
        .fetch_all(&mut *tx)
        .await?;
    let mut old_id_to_ext: HashMap<i64, String> =
        HashMap::with_capacity(existing_player_rows.len());
    let mut ext_to_stable_id: HashMap<String, i64> =
        HashMap::with_capacity(existing_player_rows.len());
    let mut max_existing_player_id: i64 = 0;
    for r in existing_player_rows {
        let pid: i64 = r.get("id");
        let ext: String = r.get("external_id");
        if pid > max_existing_player_id {
            max_existing_player_id = pid;
        }
        old_id_to_ext.insert(pid, ext.clone());
        ext_to_stable_id.insert(ext, pid);
    }

    sqlx::query("DELETE FROM rating_history")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM match_participants")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM ai_nation_matches")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM players").execute(&mut *tx).await?;
    sqlx::query("DELETE FROM nations").execute(&mut *tx).await?;
    sqlx::query("DELETE FROM ai_nations")
        .execute(&mut *tx)
        .await?;

    // A player whose matches are not verified yet has no row, but may still own feature rows: their
    // id must never go to someone else.
    let used_ids: i64 = sqlx::query_scalar(
        "SELECT MAX(COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'players'), 0),
                    COALESCE((SELECT MAX(player_id) FROM player_features), 0))",
    )
    .fetch_one(&mut *tx)
    .await?;
    max_existing_player_id = max_existing_player_id.max(used_ids);

    let mut nations_by_tag: HashMap<String, i64> = HashMap::new();
    let mut players_by_ext: HashMap<String, ReplayV2Player> = HashMap::new();
    let mut ai_nations_by_key: HashMap<String, ReplayAiNation> = HashMap::new();
    let mut next_nation_id: i64 = 1;
    let mut next_player_id: i64 = max_existing_player_id + 1;
    let mut next_ai_nation_id: i64 = 1;
    let mut daily_offset_cache: HashMap<(String, String, &'static str), f64> = HashMap::new();

    let mut total_matches = 0usize;
    let mut rated_matches = 0usize;
    let mut unrated_matches = 0usize;

    let subladder_cutoff = (Utc::now() - ChronoDuration::days(cfg.subladder_window_days))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    type MatchRoleScores = Vec<(String, f64, f64, f64)>;
    let mut role_window_matches: Vec<(String, MatchRoleScores)> = Vec::new();

    for chunk in ordered_ids.chunks(200) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT id, external_id, raw_json, COALESCE(telemetry_status, 'pending') AS telemetry_status FROM matches WHERE id IN (",
        );
        let mut sep = qb.separated(", ");
        for (mid, _) in chunk {
            sep.push_bind(*mid);
        }
        sep.push_unseparated(")");
        let rows = qb.build().fetch_all(&mut *tx).await?;
        let mut raw_by_id: HashMap<i64, (String, String, String)> =
            HashMap::with_capacity(rows.len());
        for row in rows {
            raw_by_id.insert(
                row.get("id"),
                (
                    row.get("external_id"),
                    row.get("raw_json"),
                    row.get("telemetry_status"),
                ),
            );
        }

        let verified_ext_ids: Vec<&str> = raw_by_id
            .values()
            .filter(|(_, _, status)| status == "verified")
            .map(|(ext_id, _, _)| ext_id.as_str())
            .collect();
        let mut features_by_game =
            load_batch_match_features(&mut tx, &verified_ext_ids, &old_id_to_ext).await?;

        let mut new_nations: Vec<(i64, String)> = Vec::new();
        let mut new_players: Vec<PendingNewPlayer> = Vec::new();
        let mut participant_rows: Vec<PendingParticipantRow> = Vec::new();
        let mut history_rows: Vec<PendingHistoryRow> = Vec::new();
        let mut new_ai_nations: Vec<(i64, String)> = Vec::new();
        let mut ai_nation_match_rows: Vec<PendingAiNationMatchRow> = Vec::new();

        for (match_id, numeric_id) in chunk {
            let Some((ext_id, raw_json, telemetry_status)) = raw_by_id.remove(match_id) else {
                continue;
            };
            let Ok(mut parsed) = openfront::parse_game_detail(&raw_json, None) else {
                continue;
            };
            parsed.openfront_numeric_id = numeric_id.clone();
            total_matches += 1;

            let meta = MatchMeta {
                difficulty: parsed.difficulty.clone(),
                duration_secs: parsed.duration_secs,
                num_turns: parsed.num_turns,
                is_modded_rules: parsed.is_modded_rules,
                humans_won: parsed.humans_won,
            };

            let full_features = if telemetry_status == "verified" {
                features_by_game.remove(&ext_id).unwrap_or_default()
            } else {
                Vec::new()
            };

            let (elo_mode, contributions, role_scores_opt) = if !full_features.is_empty() {
                let breakdowns = elo_v2::compute_v2_contributions(&meta, &full_features, cfg);
                let role_scores: Vec<(String, f64, f64, f64)> = breakdowns
                    .iter()
                    .filter(|b| !b.is_afk)
                    .map(|b| (b.external_id.clone(), b.s_slay, b.s_sup, b.s_eco))
                    .collect();
                let contribs: Vec<Contribution> = breakdowns
                    .into_iter()
                    .map(|b| Contribution {
                        external_id: b.external_id,
                        is_afk: b.is_afk,
                        survival_secs: b.survival_secs,
                        early_death_legit: b.early_death_legit,
                        contribution: b.contribution,
                    })
                    .collect();
                (EloMode::Full, contribs, Some(role_scores))
            } else {
                let lite_players = build_lite_players(&parsed);
                let contribs = elo_v2::compute_lite_contributions(&meta, &lite_players, cfg);
                (EloMode::Lite, contribs, None)
            };

            let active_humans = contributions.iter().filter(|c| !c.is_afk).count();
            // Counts once its replay is verified; until then it changes no rating.
            let waiting = elo_mode == EloMode::Lite
                && !cfg.rate_unverified
                && elo_v2::is_eligible(&meta, active_humans, cfg);
            let match_day = utc_day_str(&parsed.started_at);
            let size_bucket = elo_v2::lobby_size_bucket(active_humans);
            let offset_key = (match_day.clone(), parsed.difficulty.clone(), size_bucket);
            let lobby_offset = if let Some(&cached) = daily_offset_cache.get(&offset_key) {
                cached
            } else {
                let computed = get_or_freeze_daily_offset(
                    &mut tx,
                    &match_day,
                    &parsed.difficulty,
                    size_bucket,
                    cfg,
                )
                .await?;
                daily_offset_cache.insert(offset_key, computed);
                computed
            };

            let mut current_ratings: HashMap<String, V2PlayerRatingState> =
                HashMap::with_capacity(contributions.len());
            for c in &contributions {
                let st = players_by_ext
                    .get(&c.external_id)
                    .map(|rp| rp.state.clone())
                    .unwrap_or_else(|| V2PlayerRatingState::with_config(&c.external_id, cfg));
                current_ratings.insert(c.external_id.clone(), st);
            }

            let rate_input = RateMatchInput {
                meta,
                mode: elo_mode,
                contributions,
            };
            let deltas = elo_v2::rate_match(&rate_input, &current_ratings, lobby_offset, cfg);
            let rating_swing = if waiting {
                elo_v2::PENDING_SWING.to_string()
            } else {
                elo_v2::format_rating_swing(&deltas)
            };
            let any_rated = deltas.iter().any(|d| d.rated);

            sqlx::query(
                "UPDATE matches
                 SET map = ?1, mode = ?2, difficulty = ?3, num_players = ?4, max_players = ?5,
                     humans_won = ?6, winner_label = ?7, runner_up_label = ?8, rating_swing = ?9,
                     elo_version = ?10, elo_mode = ?11, lobby_offset = ?12, git_commit = COALESCE(?13, git_commit)
                 WHERE id = ?14",
            )
            .bind(&parsed.map)
            .bind(&parsed.mode)
            .bind(&parsed.difficulty)
            .bind(parsed.num_players)
            .bind(parsed.max_players)
            .bind(if parsed.humans_won { 1_i64 } else { 0_i64 })
            .bind(&parsed.winner_label)
            .bind(&parsed.runner_up_label)
            .bind(&rating_swing)
            .bind(elo_version)
            .bind(elo_mode.as_str())
            .bind(lobby_offset)
            .bind(&parsed.git_commit)
            .bind(*match_id)
            .execute(&mut *tx)
            .await?;

            if waiting {
                unrated_matches += 1;
                continue;
            }

            let human_avg_rating = if current_ratings.is_empty() {
                cfg.initial_rating
            } else {
                current_ratings.values().map(|s| s.rating).sum::<f64>()
                    / current_ratings.len() as f64
            };
            for ai in &parsed.ai_nations {
                let key = ai.name.to_ascii_lowercase();
                let entry = ai_nations_by_key.entry(key).or_insert_with(|| {
                    let id = next_ai_nation_id;
                    next_ai_nation_id += 1;
                    new_ai_nations.push((id, ai.name.clone()));
                    ReplayAiNation {
                        id,
                        name: ai.name.clone(),
                        rating: cfg.initial_rating,
                        last_delta: 0.0,
                        wins: 0,
                        losses: 0,
                        games_played: 0,
                        updated_at: parsed.ended_at.clone(),
                    }
                });
                let before = entry.rating;
                let (after, delta) = elo_v2::evaluate_ai_nation_outcome(
                    before,
                    entry.games_played,
                    human_avg_rating,
                    ai.won,
                    cfg,
                );
                entry.rating = after;
                entry.last_delta = delta;
                if ai.won {
                    entry.wins += 1;
                } else {
                    entry.losses += 1;
                }
                entry.games_played += 1;
                entry.updated_at = parsed.ended_at.clone();

                ai_nation_match_rows.push(PendingAiNationMatchRow {
                    match_id: *match_id,
                    ai_nation_id: entry.id,
                    difficulty: ai.difficulty.clone(),
                    won: if ai.won { 1 } else { 0 },
                    rating_before: before,
                    rating_after: after,
                    delta,
                });
            }

            if !any_rated {
                unrated_matches += 1;
                continue;
            }
            rated_matches += 1;

            if let Some(scores) = role_scores_opt
                && parsed.started_at >= subladder_cutoff
                && scores.len() >= cfg.subladder_min_humans
            {
                role_window_matches.push((parsed.started_at.clone(), scores));
            }

            let participants_by_ext: HashMap<&str, &openfront::ParsedParticipant> = parsed
                .participants
                .iter()
                .map(|p| (p.external_id.as_str(), p))
                .collect();

            for upd in &deltas {
                if !upd.rated {
                    continue;
                }
                let Some(p) = participants_by_ext.get(upd.external_id.as_str()).copied() else {
                    continue;
                };

                let match_nation_id = p.clan_tag.as_ref().map(|tag| {
                    if let Some(&nid) = nations_by_tag.get(tag) {
                        nid
                    } else {
                        let nid = next_nation_id;
                        next_nation_id += 1;
                        nations_by_tag.insert(tag.clone(), nid);
                        new_nations.push((nid, tag.clone()));
                        nid
                    }
                });

                let player_id = if let Some(existing) = players_by_ext.get_mut(&p.external_id) {
                    existing.handle = p.handle.clone();
                    if p.clan_tag.is_some() {
                        existing.clan_tag = p.clan_tag.clone();
                    }
                    if match_nation_id.is_some() {
                        existing.nation_id = match_nation_id;
                    }
                    existing.state.rating = upd.rating_after;
                    existing.state.rd = upd.rd_after;
                    existing.state.wins = upd.wins_after;
                    existing.state.losses = upd.losses_after;
                    existing.state.streak = upd.streak_after;
                    existing.state.games_played = upd.games_played_after;
                    existing.last_delta = upd.delta;
                    existing.updated_at = parsed.ended_at.clone();
                    existing.id
                } else {
                    let pid = if let Some(&stable) = ext_to_stable_id.get(&p.external_id) {
                        stable
                    } else {
                        let id = next_player_id;
                        next_player_id += 1;
                        id
                    };
                    let mut st = V2PlayerRatingState::with_config(&p.external_id, cfg);
                    st.rating = upd.rating_after;
                    st.rd = upd.rd_after;
                    st.wins = upd.wins_after;
                    st.losses = upd.losses_after;
                    st.streak = upd.streak_after;
                    st.games_played = upd.games_played_after;
                    new_players.push(PendingNewPlayer {
                        id: pid,
                        external_id: p.external_id.clone(),
                        handle: p.handle.clone(),
                        clan_tag: p.clan_tag.clone(),
                        nation_id: match_nation_id,
                        updated_at: parsed.ended_at.clone(),
                    });
                    players_by_ext.insert(
                        p.external_id.clone(),
                        ReplayV2Player {
                            id: pid,
                            handle: p.handle.clone(),
                            clan_tag: p.clan_tag.clone(),
                            nation_id: match_nation_id,
                            state: st,
                            last_delta: upd.delta,
                            updated_at: parsed.ended_at.clone(),
                        },
                    );
                    pid
                };

                participant_rows.push(PendingParticipantRow {
                    match_id: *match_id,
                    player_id,
                    nation_id: match_nation_id,
                    client_id: p.client_id.clone(),
                    won: if p.won { 1 } else { 0 },
                    placement: p.placement,
                    final_tiles: p.final_tiles,
                    killed_at_tick: p.killed_at_tick,
                    rating_before: upd.rating_before,
                    rating_after: upd.rating_after,
                    delta: upd.delta,
                });
                history_rows.push(PendingHistoryRow {
                    player_id,
                    match_id: *match_id,
                    rating: upd.rating_after,
                    delta: upd.delta,
                    recorded_at: parsed.ended_at.clone(),
                });
            }
        }

        for batch in new_nations.chunks(100) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "INSERT INTO nations (id, name, tag, avg_rating, last_delta, active_players, wins, losses, updated_at) ",
            );
            qb.push_values(batch, |mut b, (nid, tag)| {
                b.push_bind(*nid)
                    .push_bind(tag)
                    .push_bind(tag)
                    .push_bind(cfg.initial_rating)
                    .push_bind(0.0_f64)
                    .push_bind(0_i64)
                    .push_bind(0_i64)
                    .push_bind(0_i64)
                    .push_bind(&now);
            });
            qb.build().execute(&mut *tx).await?;
        }

        for batch in new_players.chunks(80) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "INSERT INTO players (id, external_id, handle, clan_tag, nation_id, region, rating, rd, last_delta, wins, losses, streak, games_played, updated_at) ",
            );
            qb.push_values(batch, |mut b, p| {
                b.push_bind(p.id)
                    .push_bind(&p.external_id)
                    .push_bind(&p.handle)
                    .push_bind(&p.clan_tag)
                    .push_bind(p.nation_id)
                    .push_bind("GLOBAL")
                    .push_bind(cfg.initial_rating)
                    .push_bind(cfg.initial_rd)
                    .push_bind(0.0_f64)
                    .push_bind(0_i64)
                    .push_bind(0_i64)
                    .push_bind(0_i64)
                    .push_bind(0_i64)
                    .push_bind(&p.updated_at);
            });
            qb.build().execute(&mut *tx).await?;
        }

        for batch in participant_rows.chunks(80) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "INSERT INTO match_participants (match_id, player_id, nation_id, client_id, won, placement, final_tiles, killed_at_tick, rating_before, rating_after, delta) ",
            );
            qb.push_values(batch, |mut b, r| {
                b.push_bind(r.match_id)
                    .push_bind(r.player_id)
                    .push_bind(r.nation_id)
                    .push_bind(&r.client_id)
                    .push_bind(r.won)
                    .push_bind(r.placement)
                    .push_bind(r.final_tiles)
                    .push_bind(r.killed_at_tick)
                    .push_bind(r.rating_before)
                    .push_bind(r.rating_after)
                    .push_bind(r.delta);
            });
            qb.build().execute(&mut *tx).await?;
        }

        for batch in history_rows.chunks(150) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "INSERT INTO rating_history (player_id, match_id, rating, delta, recorded_at) ",
            );
            qb.push_values(batch, |mut b, r| {
                b.push_bind(r.player_id)
                    .push_bind(r.match_id)
                    .push_bind(r.rating)
                    .push_bind(r.delta)
                    .push_bind(&r.recorded_at);
            });
            qb.build().execute(&mut *tx).await?;
        }

        for batch in new_ai_nations.chunks(150) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "INSERT INTO ai_nations (id, name, rating, last_delta, wins, losses, games_played, updated_at) ",
            );
            qb.push_values(batch, |mut b, (id, name)| {
                b.push_bind(*id)
                    .push_bind(name)
                    .push_bind(cfg.initial_rating)
                    .push_bind(0.0_f64)
                    .push_bind(0_i64)
                    .push_bind(0_i64)
                    .push_bind(0_i64)
                    .push_bind(&now);
            });
            qb.build().execute(&mut *tx).await?;
        }

        for batch in ai_nation_match_rows.chunks(120) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "INSERT INTO ai_nation_matches (match_id, ai_nation_id, difficulty, won, rating_before, rating_after, delta) ",
            );
            qb.push_values(batch, |mut b, r| {
                b.push_bind(r.match_id)
                    .push_bind(r.ai_nation_id)
                    .push_bind(&r.difficulty)
                    .push_bind(r.won)
                    .push_bind(r.rating_before)
                    .push_bind(r.rating_after)
                    .push_bind(r.delta);
            });
            qb.build().execute(&mut *tx).await?;
        }
    }

    let mut nation_members: HashMap<i64, Vec<(f64, f64, i64, i64)>> = HashMap::new();
    let mut nation_updated: HashMap<i64, String> = HashMap::new();
    let final_players: Vec<_> = players_by_ext.iter().collect();
    for batch in final_players.chunks(70) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT INTO players (id, external_id, handle, clan_tag, nation_id, region, rating, rd, last_delta, wins, losses, streak, games_played, updated_at) ",
        );
        qb.push_values(batch, |mut b, (ext_id, rp)| {
            b.push_bind(rp.id)
                .push_bind(*ext_id)
                .push_bind(&rp.handle)
                .push_bind(&rp.clan_tag)
                .push_bind(rp.nation_id)
                .push_bind("GLOBAL")
                .push_bind(rp.state.rating)
                .push_bind(rp.state.rd)
                .push_bind(rp.last_delta)
                .push_bind(rp.state.wins)
                .push_bind(rp.state.losses)
                .push_bind(rp.state.streak)
                .push_bind(rp.state.games_played)
                .push_bind(&rp.updated_at);
        });
        qb.push(
            " ON CONFLICT(id) DO UPDATE SET
                handle = excluded.handle,
                clan_tag = excluded.clan_tag,
                nation_id = excluded.nation_id,
                rating = excluded.rating,
                rd = excluded.rd,
                last_delta = excluded.last_delta,
                wins = excluded.wins,
                losses = excluded.losses,
                streak = excluded.streak,
                games_played = excluded.games_played,
                updated_at = excluded.updated_at",
        );
        qb.build().execute(&mut *tx).await?;
    }
    for rp in players_by_ext.values() {
        if let Some(nid) = rp.nation_id {
            nation_members.entry(nid).or_default().push((
                rp.state.rating,
                rp.last_delta,
                rp.state.wins,
                rp.state.losses,
            ));
            let entry = nation_updated
                .entry(nid)
                .or_insert_with(|| rp.updated_at.clone());
            if rp.updated_at > *entry {
                *entry = rp.updated_at.clone();
            }
        }
    }

    for (&nid, members) in &nation_members {
        let agg = elo_v2::aggregate_nation(members);
        let updated_at = nation_updated.get(&nid).map(String::as_str).unwrap_or(&now);
        sqlx::query(
            "UPDATE nations
             SET avg_rating = ?1, last_delta = ?2, active_players = ?3, wins = ?4, losses = ?5, updated_at = ?6
             WHERE id = ?7",
        )
        .bind(agg.avg_rating)
        .bind(agg.last_delta)
        .bind(agg.active_players)
        .bind(agg.wins)
        .bind(agg.losses)
        .bind(updated_at)
        .bind(nid)
        .execute(&mut *tx)
        .await?;
    }

    for ai in ai_nations_by_key.values() {
        sqlx::query(
            "UPDATE ai_nations
             SET name = ?1, rating = ?2, last_delta = ?3, wins = ?4, losses = ?5, games_played = ?6, updated_at = ?7
             WHERE id = ?8",
        )
        .bind(&ai.name)
        .bind(ai.rating)
        .bind(ai.last_delta)
        .bind(ai.wins)
        .bind(ai.losses)
        .bind(ai.games_played)
        .bind(&ai.updated_at)
        .bind(ai.id)
        .execute(&mut *tx)
        .await?;
    }

    let resolved_window: Vec<RoleWindowMatch> = role_window_matches
        .into_iter()
        .map(|(_, scores)| RoleWindowMatch {
            players: scores
                .into_iter()
                .filter_map(|(ext, s_slay, s_sup, s_eco)| {
                    players_by_ext.get(&ext).map(|rp| RoleMatchPlayer {
                        player_id: rp.id,
                        s_slay,
                        s_sup,
                        s_eco,
                    })
                })
                .collect(),
        })
        .collect();
    persist_role_ladders(&mut tx, &resolved_window, cfg, &now).await?;

    tx.commit().await?;
    Ok(ReplaySummary {
        total_matches,
        rated_matches,
        unrated_matches,
        players: players_by_ext.len(),
        nations: nation_members.len(),
        ai_nations: ai_nations_by_key.len(),
    })
}

/// Replay using an explicit legacy [`EloConfig`] (used by the local tuner).
pub async fn replay_all_matches_with_config(
    pool: &SqlitePool,
    cfg: &elo::EloConfig,
) -> Result<ReplaySummary, sqlx::Error> {
    let mut tx = begin_write(pool).await?;
    let elo_version = cfg.elo_version.as_str();
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    let match_order = sqlx::query(
        "SELECT id, openfront_numeric_id FROM matches ORDER BY started_at ASC, external_id ASC",
    )
    .fetch_all(&mut *tx)
    .await?;

    let ordered_ids: Vec<(i64, Option<String>)> = match_order
        .into_iter()
        .map(|r| (r.get("id"), r.get("openfront_numeric_id")))
        .collect();

    // Preserve existing `players.id` values across legacy tuner replays too so `player_features.player_id` stays valid.
    let existing_player_rows = sqlx::query("SELECT id, external_id FROM players")
        .fetch_all(&mut *tx)
        .await?;
    let mut ext_to_stable_id: HashMap<String, i64> =
        HashMap::with_capacity(existing_player_rows.len());
    let mut max_existing_player_id: i64 = 0;
    for r in existing_player_rows {
        let pid: i64 = r.get("id");
        if pid > max_existing_player_id {
            max_existing_player_id = pid;
        }
        ext_to_stable_id.insert(r.get("external_id"), pid);
    }

    sqlx::query("DELETE FROM rating_history")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM match_participants")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM players").execute(&mut *tx).await?;
    sqlx::query("DELETE FROM nations").execute(&mut *tx).await?;

    let mut nations_by_tag: HashMap<String, i64> = HashMap::new();
    let mut players_by_ext: HashMap<String, ReplayPlayer> = HashMap::new();
    let mut next_nation_id: i64 = 1;
    let mut next_player_id: i64 = max_existing_player_id + 1;

    let mut total_matches = 0usize;
    let mut rated_matches = 0usize;
    let mut unrated_matches = 0usize;

    for chunk in ordered_ids.chunks(200) {
        let mut qb = QueryBuilder::<Sqlite>::new("SELECT id, raw_json FROM matches WHERE id IN (");
        let mut sep = qb.separated(", ");
        for (mid, _) in chunk {
            sep.push_bind(*mid);
        }
        sep.push_unseparated(")");
        let rows = qb.build().fetch_all(&mut *tx).await?;
        let mut raw_by_id: HashMap<i64, String> = HashMap::with_capacity(rows.len());
        for row in rows {
            raw_by_id.insert(row.get("id"), row.get("raw_json"));
        }

        let mut new_nations: Vec<(i64, String)> = Vec::new();
        let mut new_players: Vec<PendingNewPlayer> = Vec::new();
        let mut participant_rows: Vec<PendingParticipantRow> = Vec::new();
        let mut history_rows: Vec<PendingHistoryRow> = Vec::new();

        for (match_id, numeric_id) in chunk {
            let Some(raw_json) = raw_by_id.remove(match_id) else {
                continue;
            };
            let Ok(mut parsed) = openfront::parse_game_detail(&raw_json, None) else {
                continue;
            };
            parsed.openfront_numeric_id = numeric_id.clone();
            total_matches += 1;

            let elo_inputs: Vec<MatchParticipantInput> = parsed
                .participants
                .iter()
                .map(|p| {
                    let state = players_by_ext
                        .get(&p.external_id)
                        .map(|rp| rp.state.clone())
                        .unwrap_or_else(|| PlayerRatingState::with_config(&p.external_id, cfg));
                    MatchParticipantInput {
                        state,
                        won: p.won,
                        stats: p.active_stats.clone(),
                    }
                })
                .collect();

            let ctx = MatchContext {
                duration_secs: parsed.duration_secs,
                num_turns: parsed.num_turns,
                is_modded_rules: parsed.is_modded_rules,
            };
            let eval = elo::evaluate_match_with_config(ctx, &elo_inputs, cfg);
            let rating_swing = elo::format_rating_swing(&eval);

            sqlx::query(
                "UPDATE matches
                 SET map = ?1, mode = ?2, difficulty = ?3, num_players = ?4, max_players = ?5,
                     humans_won = ?6, winner_label = ?7, runner_up_label = ?8, rating_swing = ?9,
                     elo_version = ?10
                 WHERE id = ?11",
            )
            .bind(&parsed.map)
            .bind(&parsed.mode)
            .bind(&parsed.difficulty)
            .bind(parsed.num_players)
            .bind(parsed.max_players)
            .bind(if parsed.humans_won { 1_i64 } else { 0_i64 })
            .bind(&parsed.winner_label)
            .bind(&parsed.runner_up_label)
            .bind(&rating_swing)
            .bind(elo_version)
            .bind(*match_id)
            .execute(&mut *tx)
            .await?;

            if !eval.rated {
                unrated_matches += 1;
                continue;
            }
            rated_matches += 1;

            for (p, upd) in parsed.participants.iter().zip(eval.updates.iter()) {
                if !upd.rated {
                    continue;
                }

                let match_nation_id = p.clan_tag.as_ref().map(|tag| {
                    if let Some(&nid) = nations_by_tag.get(tag) {
                        nid
                    } else {
                        let nid = next_nation_id;
                        next_nation_id += 1;
                        nations_by_tag.insert(tag.clone(), nid);
                        new_nations.push((nid, tag.clone()));
                        nid
                    }
                });

                let player_id = if let Some(existing) = players_by_ext.get_mut(&p.external_id) {
                    existing.handle = p.handle.clone();
                    if p.clan_tag.is_some() {
                        existing.clan_tag = p.clan_tag.clone();
                    }
                    if match_nation_id.is_some() {
                        existing.nation_id = match_nation_id;
                    }
                    existing.state.rating = upd.rating_after;
                    existing.state.rd = upd.rd_after;
                    existing.state.wins = upd.wins_after;
                    existing.state.losses = upd.losses_after;
                    existing.state.streak = upd.streak_after;
                    existing.state.games_played = upd.games_played_after;
                    existing.last_delta = upd.delta;
                    existing.updated_at = parsed.ended_at.clone();
                    existing.id
                } else {
                    let pid = if let Some(&stable) = ext_to_stable_id.get(&p.external_id) {
                        stable
                    } else {
                        let id = next_player_id;
                        next_player_id += 1;
                        id
                    };
                    let mut st = PlayerRatingState::with_config(&p.external_id, cfg);
                    st.rating = upd.rating_after;
                    st.rd = upd.rd_after;
                    st.wins = upd.wins_after;
                    st.losses = upd.losses_after;
                    st.streak = upd.streak_after;
                    st.games_played = upd.games_played_after;
                    new_players.push(PendingNewPlayer {
                        id: pid,
                        external_id: p.external_id.clone(),
                        handle: p.handle.clone(),
                        clan_tag: p.clan_tag.clone(),
                        nation_id: match_nation_id,
                        updated_at: parsed.ended_at.clone(),
                    });
                    players_by_ext.insert(
                        p.external_id.clone(),
                        ReplayPlayer {
                            id: pid,
                            handle: p.handle.clone(),
                            clan_tag: p.clan_tag.clone(),
                            nation_id: match_nation_id,
                            state: st,
                            last_delta: upd.delta,
                            updated_at: parsed.ended_at.clone(),
                        },
                    );
                    pid
                };

                participant_rows.push(PendingParticipantRow {
                    match_id: *match_id,
                    player_id,
                    nation_id: match_nation_id,
                    client_id: p.client_id.clone(),
                    won: if p.won { 1 } else { 0 },
                    placement: p.placement,
                    final_tiles: p.final_tiles,
                    killed_at_tick: p.killed_at_tick,
                    rating_before: upd.rating_before,
                    rating_after: upd.rating_after,
                    delta: upd.delta,
                });
                history_rows.push(PendingHistoryRow {
                    player_id,
                    match_id: *match_id,
                    rating: upd.rating_after,
                    delta: upd.delta,
                    recorded_at: parsed.ended_at.clone(),
                });
            }
        }

        // Flush newly discovered nations and players before referencing them via FKs.
        for batch in new_nations.chunks(100) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "INSERT INTO nations (id, name, tag, avg_rating, last_delta, active_players, wins, losses, updated_at) ",
            );
            qb.push_values(batch, |mut b, (nid, tag)| {
                b.push_bind(*nid)
                    .push_bind(tag)
                    .push_bind(tag)
                    .push_bind(cfg.initial_rating)
                    .push_bind(0.0_f64)
                    .push_bind(0_i64)
                    .push_bind(0_i64)
                    .push_bind(0_i64)
                    .push_bind(&now);
            });
            qb.build().execute(&mut *tx).await?;
        }

        for batch in new_players.chunks(80) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "INSERT INTO players (id, external_id, handle, clan_tag, nation_id, region, rating, rd, last_delta, wins, losses, streak, games_played, updated_at) ",
            );
            qb.push_values(batch, |mut b, p| {
                b.push_bind(p.id)
                    .push_bind(&p.external_id)
                    .push_bind(&p.handle)
                    .push_bind(&p.clan_tag)
                    .push_bind(p.nation_id)
                    .push_bind("GLOBAL")
                    .push_bind(cfg.initial_rating)
                    .push_bind(cfg.initial_rd)
                    .push_bind(0.0_f64)
                    .push_bind(0_i64)
                    .push_bind(0_i64)
                    .push_bind(0_i64)
                    .push_bind(0_i64)
                    .push_bind(&p.updated_at);
            });
            qb.build().execute(&mut *tx).await?;
        }

        for batch in participant_rows.chunks(80) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "INSERT INTO match_participants (match_id, player_id, nation_id, client_id, won, placement, final_tiles, killed_at_tick, rating_before, rating_after, delta) ",
            );
            qb.push_values(batch, |mut b, r| {
                b.push_bind(r.match_id)
                    .push_bind(r.player_id)
                    .push_bind(r.nation_id)
                    .push_bind(&r.client_id)
                    .push_bind(r.won)
                    .push_bind(r.placement)
                    .push_bind(r.final_tiles)
                    .push_bind(r.killed_at_tick)
                    .push_bind(r.rating_before)
                    .push_bind(r.rating_after)
                    .push_bind(r.delta);
            });
            qb.build().execute(&mut *tx).await?;
        }

        for batch in history_rows.chunks(150) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "INSERT INTO rating_history (player_id, match_id, rating, delta, recorded_at) ",
            );
            qb.push_values(batch, |mut b, r| {
                b.push_bind(r.player_id)
                    .push_bind(r.match_id)
                    .push_bind(r.rating)
                    .push_bind(r.delta)
                    .push_bind(&r.recorded_at);
            });
            qb.build().execute(&mut *tx).await?;
        }
    }

    // Finalize all player standings in SQLite.
    let mut nation_members: HashMap<i64, Vec<(f64, f64, i64, i64)>> = HashMap::new();
    let mut nation_updated: HashMap<i64, String> = HashMap::new();
    let final_players: Vec<_> = players_by_ext.iter().collect();
    for batch in final_players.chunks(70) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT INTO players (id, external_id, handle, clan_tag, nation_id, region, rating, rd, last_delta, wins, losses, streak, games_played, updated_at) ",
        );
        qb.push_values(batch, |mut b, (ext_id, rp)| {
            b.push_bind(rp.id)
                .push_bind(*ext_id)
                .push_bind(&rp.handle)
                .push_bind(&rp.clan_tag)
                .push_bind(rp.nation_id)
                .push_bind("GLOBAL")
                .push_bind(rp.state.rating)
                .push_bind(rp.state.rd)
                .push_bind(rp.last_delta)
                .push_bind(rp.state.wins)
                .push_bind(rp.state.losses)
                .push_bind(rp.state.streak)
                .push_bind(rp.state.games_played)
                .push_bind(&rp.updated_at);
        });
        qb.push(
            " ON CONFLICT(id) DO UPDATE SET
                handle = excluded.handle,
                clan_tag = excluded.clan_tag,
                nation_id = excluded.nation_id,
                rating = excluded.rating,
                rd = excluded.rd,
                last_delta = excluded.last_delta,
                wins = excluded.wins,
                losses = excluded.losses,
                streak = excluded.streak,
                games_played = excluded.games_played,
                updated_at = excluded.updated_at",
        );
        qb.build().execute(&mut *tx).await?;
    }
    for rp in players_by_ext.values() {
        if let Some(nid) = rp.nation_id {
            nation_members.entry(nid).or_default().push((
                rp.state.rating,
                rp.last_delta,
                rp.state.wins,
                rp.state.losses,
            ));
            let entry = nation_updated
                .entry(nid)
                .or_insert_with(|| rp.updated_at.clone());
            if rp.updated_at > *entry {
                *entry = rp.updated_at.clone();
            }
        }
    }

    // Finalize all nation aggregates once.
    for (&nid, members) in &nation_members {
        let agg = elo::aggregate_nation(members);
        let updated_at = nation_updated.get(&nid).map(String::as_str).unwrap_or(&now);
        sqlx::query(
            "UPDATE nations
             SET avg_rating = ?1, last_delta = ?2, active_players = ?3, wins = ?4, losses = ?5, updated_at = ?6
             WHERE id = ?7",
        )
        .bind(agg.avg_rating)
        .bind(agg.last_delta)
        .bind(agg.active_players)
        .bind(agg.wins)
        .bind(agg.losses)
        .bind(updated_at)
        .bind(nid)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(ReplaySummary {
        total_matches,
        rated_matches,
        unrated_matches,
        players: players_by_ext.len(),
        nations: nation_members.len(),
        ai_nations: 0,
    })
}

/// Pre-parsed match loaded from SQLite in strict chronological order for read-only simulation.
pub struct CachedMatch {
    pub id: i64,
    pub external_id: String,
    pub started_at: String,
    pub ended_at: String,
    pub parsed: ParsedMatch,
}

/// Summary metadata for a match shown in the local tuner's Single-Match Lab picker.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchPickerItem {
    pub external_id: String,
    pub map: String,
    pub difficulty: String,
    pub duration_secs: i64,
    pub num_players: i64,
    pub humans_won: bool,
    pub ended_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TierCounts {
    pub s: usize,
    pub a: usize,
    pub b: usize,
    pub c: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SimPlayerStanding {
    pub rank: usize,
    pub external_id: String,
    pub handle: String,
    pub clan_tag: Option<String>,
    pub rating: f64,
    pub wins: i64,
    pub losses: i64,
    pub games_played: i64,
    pub streak: i64,
    pub tier: String,
    pub last_played_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SimClanStanding {
    pub rank: usize,
    pub tag: String,
    pub avg_rating: f64,
    pub active_players: i64,
    pub members: i64,
    pub wins: i64,
    pub losses: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaySimulation {
    pub total_matches: usize,
    pub rated_matches: usize,
    pub unrated_matches: usize,
    pub total_players: usize,
    pub total_clans: usize,
    pub ranked_clans_count: usize,
    pub mean_rating: f64,
    pub median_rating: f64,
    pub min_rating: f64,
    pub max_rating: f64,
    pub std_dev: f64,
    pub tiers: TierCounts,
    pub histogram: Vec<usize>,
    pub players: Vec<SimPlayerStanding>,
    pub ranked_clans: Vec<SimClanStanding>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerDiffRow {
    pub external_id: String,
    pub handle: String,
    pub clan_tag: Option<String>,
    pub baseline_rank: Option<usize>,
    pub candidate_rank: Option<usize>,
    pub rank_change: Option<i64>,
    pub baseline_rating: Option<f64>,
    pub candidate_rating: Option<f64>,
    pub rating_diff: f64,
    pub games_played: i64,
    pub tier: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClanDiffRow {
    pub tag: String,
    pub baseline_rank: Option<usize>,
    pub candidate_rank: Option<usize>,
    pub rank_change: Option<i64>,
    pub baseline_avg: Option<f64>,
    pub candidate_avg: Option<f64>,
    pub rating_diff: f64,
    pub baseline_active: i64,
    pub candidate_active: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulationSummary {
    pub total_matches: usize,
    pub rated_matches: usize,
    pub unrated_matches: usize,
    pub total_players: usize,
    pub ranked_clans_count: usize,
    pub mean_rating: f64,
    pub median_rating: f64,
    pub min_rating: f64,
    pub max_rating: f64,
    pub std_dev: f64,
    pub tiers: TierCounts,
    pub histogram: Vec<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulationDiff {
    pub baseline: SimulationSummary,
    pub candidate: SimulationSummary,
    pub top_players: Vec<PlayerDiffRow>,
    pub climbers: Vec<PlayerDiffRow>,
    pub fallers: Vec<PlayerDiffRow>,
    pub top_clans: Vec<ClanDiffRow>,
    pub elapsed_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SingleMatchPlayerDiff {
    pub external_id: String,
    pub handle: String,
    pub clan_tag: Option<String>,
    pub won: bool,
    pub active: bool,
    pub baseline_score: Option<f64>,
    pub candidate_score: Option<f64>,
    pub baseline_before: f64,
    pub baseline_delta: f64,
    pub baseline_after: f64,
    pub candidate_before: f64,
    pub candidate_delta: f64,
    pub candidate_after: f64,
    pub delta_diff: f64,
    pub baseline_games: i64,
    pub candidate_games: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SingleMatchComparison {
    pub external_id: String,
    pub map: String,
    pub difficulty: String,
    pub duration_secs: i64,
    pub num_turns: i64,
    pub is_modded_rules: bool,
    pub humans_won: bool,
    pub ended_at: String,
    pub baseline_rated: bool,
    pub candidate_rated: bool,
    pub baseline_swing: String,
    pub candidate_swing: String,
    pub players: Vec<SingleMatchPlayerDiff>,
    pub elapsed_ms: f64,
}

/// Load and parse all matches chronologically once (strictly read-only).
pub async fn load_chronological_matches(
    pool: &SqlitePool,
) -> Result<Vec<CachedMatch>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, external_id, started_at, ended_at, openfront_numeric_id, raw_json
         FROM matches
         ORDER BY started_at ASC, external_id ASC",
    )
    .fetch_all(pool)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let id: i64 = row.get("id");
        let external_id: String = row.get("external_id");
        let started_at: String = row.get("started_at");
        let ended_at: String = row.get("ended_at");
        let numeric_id: Option<String> = row.get("openfront_numeric_id");
        let raw_json: String = row.get("raw_json");
        if let Ok(mut parsed) = openfront::parse_game_detail(&raw_json, None) {
            parsed.openfront_numeric_id = numeric_id;
            out.push(CachedMatch {
                id,
                external_id,
                started_at,
                ended_at,
                parsed,
            });
        }
    }
    Ok(out)
}

/// Build a read-only in-memory replay matching `replay_all_matches_with_config` deterministically.
pub fn simulate_replay_in_memory(
    matches: &[CachedMatch],
    cfg: &elo::EloConfig,
) -> ReplaySimulation {
    struct SimPlayer {
        handle: String,
        clan_tag: Option<String>,
        state: PlayerRatingState,
        last_played_at: String,
    }

    let mut players_map: HashMap<String, SimPlayer> = HashMap::new();
    let mut rated_matches = 0usize;
    let mut unrated_matches = 0usize;
    let mut latest_ended: Option<&str> = None;

    for m in matches {
        let elo_inputs: Vec<MatchParticipantInput> = m
            .parsed
            .participants
            .iter()
            .map(|p| {
                let state = players_map
                    .get(&p.external_id)
                    .map(|sp| sp.state.clone())
                    .unwrap_or_else(|| PlayerRatingState::with_config(&p.external_id, cfg));
                MatchParticipantInput {
                    state,
                    won: p.won,
                    stats: p.active_stats.clone(),
                }
            })
            .collect();

        let ctx = MatchContext {
            duration_secs: m.parsed.duration_secs,
            num_turns: m.parsed.num_turns,
            is_modded_rules: m.parsed.is_modded_rules,
        };
        let eval = elo::evaluate_match_with_config(ctx, &elo_inputs, cfg);
        if !eval.rated {
            unrated_matches += 1;
            continue;
        }
        rated_matches += 1;

        if latest_ended.is_none_or(|cur| m.parsed.ended_at.as_str() > cur) {
            latest_ended = Some(&m.parsed.ended_at);
        }

        for (p, upd) in m.parsed.participants.iter().zip(eval.updates.iter()) {
            if !upd.rated {
                continue;
            }
            let entry = players_map
                .entry(p.external_id.clone())
                .or_insert_with(|| SimPlayer {
                    handle: p.handle.clone(),
                    clan_tag: p.clan_tag.clone(),
                    state: PlayerRatingState::with_config(&p.external_id, cfg),
                    last_played_at: m.parsed.ended_at.clone(),
                });
            entry.handle = p.handle.clone();
            if p.clan_tag.is_some() {
                entry.clan_tag = p.clan_tag.clone();
            }
            entry.state.rating = upd.rating_after;
            entry.state.rd = upd.rd_after;
            entry.state.wins = upd.wins_after;
            entry.state.losses = upd.losses_after;
            entry.state.streak = upd.streak_after;
            entry.state.games_played = upd.games_played_after;
            entry.last_played_at = m.parsed.ended_at.clone();
        }
    }

    let round2 = |v: f64| (v * 100.0).round() / 100.0;
    let mut ratings: Vec<f64> = Vec::with_capacity(players_map.len());
    let mut tiers = TierCounts {
        s: 0,
        a: 0,
        b: 0,
        c: 0,
    };

    let cutoff = if cfg.clan_active_days > 0 {
        let anchor = latest_ended
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(Utc::now);
        Some(
            (anchor - chrono::Duration::days(cfg.clan_active_days))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        )
    } else {
        None
    };

    struct ClanAccum {
        members: i64,
        active_players: i64,
        rating_sum: f64,
        wins: i64,
        losses: i64,
    }
    let mut clans_map: HashMap<String, ClanAccum> = HashMap::new();

    let mut players: Vec<SimPlayerStanding> = players_map
        .into_iter()
        .map(|(ext_id, sp)| {
            let r = sp.state.rating;
            ratings.push(r);
            let tier = elo::rating_tier(r);
            match tier {
                "S" => tiers.s += 1,
                "A" => tiers.a += 1,
                "B" => tiers.b += 1,
                _ => tiers.c += 1,
            }
            if let Some(tag) = sp.clan_tag.as_deref() {
                let c = clans_map.entry(tag.to_string()).or_insert(ClanAccum {
                    members: 0,
                    active_players: 0,
                    rating_sum: 0.0,
                    wins: 0,
                    losses: 0,
                });
                c.members += 1;
                let is_active = cutoff
                    .as_deref()
                    .is_none_or(|cut| sp.last_played_at.as_str() >= cut);
                if is_active {
                    c.active_players += 1;
                    c.rating_sum += r;
                    c.wins += sp.state.wins;
                    c.losses += sp.state.losses;
                }
            }
            SimPlayerStanding {
                rank: 0,
                external_id: ext_id,
                handle: sp.handle,
                clan_tag: sp.clan_tag,
                rating: round2(r),
                wins: sp.state.wins,
                losses: sp.state.losses,
                games_played: sp.state.games_played,
                streak: sp.state.streak,
                tier: tier.to_string(),
                last_played_at: sp.last_played_at,
            }
        })
        .collect();

    players.sort_by(|a, b| {
        b.rating
            .total_cmp(&a.rating)
            .then_with(|| b.wins.cmp(&a.wins))
            .then_with(|| a.external_id.cmp(&b.external_id))
    });
    for (i, p) in players.iter_mut().enumerate() {
        p.rank = i + 1;
    }

    let total_clans = clans_map.len();
    let min_p = cfg.min_clan_players.max(1);
    let mut ranked_clans: Vec<SimClanStanding> = clans_map
        .into_iter()
        .filter(|(_, c)| c.active_players >= min_p)
        .map(|(tag, c)| SimClanStanding {
            rank: 0,
            tag,
            avg_rating: round2(c.rating_sum / c.active_players as f64),
            active_players: c.active_players,
            members: c.members,
            wins: c.wins,
            losses: c.losses,
        })
        .collect();
    ranked_clans.sort_by(|a, b| {
        b.avg_rating
            .total_cmp(&a.avg_rating)
            .then_with(|| b.active_players.cmp(&a.active_players))
            .then_with(|| a.tag.cmp(&b.tag))
    });
    for (i, c) in ranked_clans.iter_mut().enumerate() {
        c.rank = i + 1;
    }

    let (mean_rating, median_rating, min_rating, max_rating, std_dev) = if ratings.is_empty() {
        (
            cfg.initial_rating,
            cfg.initial_rating,
            cfg.initial_rating,
            cfg.initial_rating,
            0.0,
        )
    } else {
        ratings.sort_by(|a, b| a.total_cmp(b));
        let n = ratings.len() as f64;
        let mean = ratings.iter().sum::<f64>() / n;
        let mid = ratings.len() / 2;
        let median = if ratings.len().is_multiple_of(2) {
            (ratings[mid - 1] + ratings[mid]) / 2.0
        } else {
            ratings[mid]
        };
        let var = ratings.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / n;
        (
            round2(mean),
            round2(median),
            round2(*ratings.first().unwrap_or(&cfg.initial_rating)),
            round2(*ratings.last().unwrap_or(&cfg.initial_rating)),
            round2(var.sqrt()),
        )
    };

    let mut histogram = vec![0usize; 16];
    for &r in &ratings {
        let idx = if r < 1100.0 {
            0
        } else {
            (((r - 1100.0) / 75.0).floor() as usize + 1).min(15)
        };
        histogram[idx] += 1;
    }

    ReplaySimulation {
        total_matches: matches.len(),
        rated_matches,
        unrated_matches,
        total_players: players.len(),
        total_clans,
        ranked_clans_count: ranked_clans.len(),
        mean_rating,
        median_rating,
        min_rating,
        max_rating,
        std_dev,
        tiers,
        histogram,
        players,
        ranked_clans,
    }
}

fn summarize_sim(sim: &ReplaySimulation) -> SimulationSummary {
    SimulationSummary {
        total_matches: sim.total_matches,
        rated_matches: sim.rated_matches,
        unrated_matches: sim.unrated_matches,
        total_players: sim.total_players,
        ranked_clans_count: sim.ranked_clans_count,
        mean_rating: sim.mean_rating,
        median_rating: sim.median_rating,
        min_rating: sim.min_rating,
        max_rating: sim.max_rating,
        std_dev: sim.std_dev,
        tiers: sim.tiers.clone(),
        histogram: sim.histogram.clone(),
    }
}

/// Compare two in-memory replay simulations and return leaderboard/clan diffs.
pub fn diff_simulations(
    baseline: &ReplaySimulation,
    candidate: &ReplaySimulation,
    top_players: usize,
    top_clans: usize,
    elapsed_ms: f64,
) -> SimulationDiff {
    let round2 = |v: f64| (v * 100.0).round() / 100.0;
    let base_players: HashMap<&str, &SimPlayerStanding> = baseline
        .players
        .iter()
        .map(|p| (p.external_id.as_str(), p))
        .collect();

    let mut all_diffs: Vec<PlayerDiffRow> = candidate
        .players
        .iter()
        .map(|cp| {
            let bp = base_players.get(cp.external_id.as_str()).copied();
            let b_rank = bp.map(|p| p.rank);
            let b_rat = bp.map(|p| p.rating);
            PlayerDiffRow {
                external_id: cp.external_id.clone(),
                handle: cp.handle.clone(),
                clan_tag: cp.clan_tag.clone(),
                baseline_rank: b_rank,
                candidate_rank: Some(cp.rank),
                rank_change: b_rank.map(|br| br as i64 - cp.rank as i64),
                baseline_rating: b_rat,
                candidate_rating: Some(cp.rating),
                rating_diff: round2(cp.rating - b_rat.unwrap_or(cp.rating)),
                games_played: cp.games_played,
                tier: cp.tier.clone(),
            }
        })
        .collect();

    let top_p = all_diffs.iter().take(top_players).cloned().collect();

    all_diffs.sort_by(|a, b| {
        b.rating_diff
            .total_cmp(&a.rating_diff)
            .then_with(|| a.external_id.cmp(&b.external_id))
    });
    let climbers: Vec<PlayerDiffRow> = all_diffs
        .iter()
        .filter(|r| r.rating_diff > 0.0)
        .take(15)
        .cloned()
        .collect();

    all_diffs.sort_by(|a, b| {
        a.rating_diff
            .total_cmp(&b.rating_diff)
            .then_with(|| a.external_id.cmp(&b.external_id))
    });
    let fallers: Vec<PlayerDiffRow> = all_diffs
        .iter()
        .filter(|r| r.rating_diff < 0.0)
        .take(15)
        .cloned()
        .collect();

    let base_clans: HashMap<&str, &SimClanStanding> = baseline
        .ranked_clans
        .iter()
        .map(|c| (c.tag.as_str(), c))
        .collect();
    let top_c: Vec<ClanDiffRow> = candidate
        .ranked_clans
        .iter()
        .take(top_clans)
        .map(|cc| {
            let bc = base_clans.get(cc.tag.as_str()).copied();
            ClanDiffRow {
                tag: cc.tag.clone(),
                baseline_rank: bc.map(|c| c.rank),
                candidate_rank: Some(cc.rank),
                rank_change: bc.map(|c| c.rank as i64 - cc.rank as i64),
                baseline_avg: bc.map(|c| c.avg_rating),
                candidate_avg: Some(cc.avg_rating),
                rating_diff: round2(cc.avg_rating - bc.map_or(cc.avg_rating, |c| c.avg_rating)),
                baseline_active: bc.map_or(0, |c| c.active_players),
                candidate_active: cc.active_players,
            }
        })
        .collect();

    SimulationDiff {
        baseline: summarize_sim(baseline),
        candidate: summarize_sim(candidate),
        top_players: top_p,
        climbers,
        fallers,
        top_clans: top_c,
        elapsed_ms: round2(elapsed_ms),
    }
}

/// Replay chronologically up to `match_external_id` under both configs and compare that match.
pub fn simulate_single_match(
    matches: &[CachedMatch],
    match_external_id: &str,
    baseline_cfg: &elo::EloConfig,
    candidate_cfg: &elo::EloConfig,
) -> Option<SingleMatchComparison> {
    let started = std::time::Instant::now();
    let target_idx = matches
        .iter()
        .position(|m| m.external_id == match_external_id)?;

    let run_until = |cfg: &elo::EloConfig| -> (elo::MatchEvaluation, Vec<i64>) {
        let mut states: HashMap<&str, PlayerRatingState> = HashMap::new();
        for m in &matches[..target_idx] {
            let inputs: Vec<MatchParticipantInput> = m
                .parsed
                .participants
                .iter()
                .map(|p| {
                    let st = states
                        .get(p.external_id.as_str())
                        .cloned()
                        .unwrap_or_else(|| PlayerRatingState::with_config(&p.external_id, cfg));
                    MatchParticipantInput {
                        state: st,
                        won: p.won,
                        stats: p.active_stats.clone(),
                    }
                })
                .collect();
            let ctx = MatchContext {
                duration_secs: m.parsed.duration_secs,
                num_turns: m.parsed.num_turns,
                is_modded_rules: m.parsed.is_modded_rules,
            };
            let eval = elo::evaluate_match_with_config(ctx, &inputs, cfg);
            if eval.rated {
                for (p, upd) in m.parsed.participants.iter().zip(eval.updates.iter()) {
                    if !upd.rated {
                        continue;
                    }
                    let entry = states
                        .entry(p.external_id.as_str())
                        .or_insert_with(|| PlayerRatingState::with_config(&p.external_id, cfg));
                    entry.rating = upd.rating_after;
                    entry.rd = upd.rd_after;
                    entry.wins = upd.wins_after;
                    entry.losses = upd.losses_after;
                    entry.streak = upd.streak_after;
                    entry.games_played = upd.games_played_after;
                }
            }
        }

        let target = &matches[target_idx];
        let mut games_before = Vec::with_capacity(target.parsed.participants.len());
        let inputs: Vec<MatchParticipantInput> = target
            .parsed
            .participants
            .iter()
            .map(|p| {
                let st = states
                    .get(p.external_id.as_str())
                    .cloned()
                    .unwrap_or_else(|| PlayerRatingState::with_config(&p.external_id, cfg));
                games_before.push(st.games_played);
                MatchParticipantInput {
                    state: st,
                    won: p.won,
                    stats: p.active_stats.clone(),
                }
            })
            .collect();
        let ctx = MatchContext {
            duration_secs: target.parsed.duration_secs,
            num_turns: target.parsed.num_turns,
            is_modded_rules: target.parsed.is_modded_rules,
        };
        (
            elo::evaluate_match_with_config(ctx, &inputs, cfg),
            games_before,
        )
    };

    let (base_eval, base_games) = run_until(baseline_cfg);
    let (cand_eval, cand_games) = run_until(candidate_cfg);
    let target = &matches[target_idx];
    let round2 = |v: f64| (v * 100.0).round() / 100.0;

    let mut players: Vec<SingleMatchPlayerDiff> = target
        .parsed
        .participants
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let bu = &base_eval.updates[i];
            let cu = &cand_eval.updates[i];
            SingleMatchPlayerDiff {
                external_id: p.external_id.clone(),
                handle: p.handle.clone(),
                clan_tag: p.clan_tag.clone(),
                won: p.won,
                active: p.active_stats.is_some(),
                baseline_score: bu.performance_score,
                candidate_score: cu.performance_score,
                baseline_before: bu.rating_before,
                baseline_delta: bu.delta,
                baseline_after: bu.rating_after,
                candidate_before: cu.rating_before,
                candidate_delta: cu.delta,
                candidate_after: cu.rating_after,
                delta_diff: round2(cu.delta - bu.delta),
                baseline_games: base_games[i],
                candidate_games: cand_games[i],
            }
        })
        .collect();
    players.sort_by(|a, b| {
        b.candidate_delta
            .total_cmp(&a.candidate_delta)
            .then_with(|| a.external_id.cmp(&b.external_id))
    });

    Some(SingleMatchComparison {
        external_id: target.external_id.clone(),
        map: target.parsed.map.clone(),
        difficulty: target.parsed.difficulty.clone(),
        duration_secs: target.parsed.duration_secs,
        num_turns: target.parsed.num_turns,
        is_modded_rules: target.parsed.is_modded_rules,
        humans_won: target.parsed.humans_won,
        ended_at: target.ended_at.clone(),
        baseline_rated: base_eval.rated,
        candidate_rated: cand_eval.rated,
        baseline_swing: elo::format_rating_swing(&base_eval),
        candidate_swing: elo::format_rating_swing(&cand_eval),
        players,
        elapsed_ms: round2(started.elapsed().as_secs_f64() * 1000.0),
    })
}

async fn apply_match_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    parsed: &ParsedMatch,
    existing_match_id: Option<i64>,
    cfg: &WeightsConfig,
) -> Result<(), sqlx::Error> {
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut touched_nations: HashSet<i64> = HashSet::new();
    let elo_version = cfg.elo_version.as_str();

    // 1. Load existing player state for participants.
    let mut existing_ids: HashMap<String, (Option<i64>, Option<i64>, V2PlayerRatingState)> =
        HashMap::new();
    let mut current_ratings: HashMap<String, V2PlayerRatingState> =
        HashMap::with_capacity(parsed.participants.len());

    for p in &parsed.participants {
        let row = sqlx::query(
            "SELECT id, nation_id, rating, rd, wins, losses, streak, games_played
             FROM players WHERE external_id = ?1",
        )
        .bind(&p.external_id)
        .fetch_optional(&mut **tx)
        .await?;

        let (player_id_opt, prev_nation_opt, state) = if let Some(r) = row {
            let pid: i64 = r.get("id");
            let prev_nation: Option<i64> = r.get("nation_id");
            let st = V2PlayerRatingState {
                external_id: p.external_id.clone(),
                rating: r.get("rating"),
                rd: r.get("rd"),
                wins: r.get("wins"),
                losses: r.get("losses"),
                streak: r.get("streak"),
                games_played: r.get("games_played"),
            };
            (Some(pid), prev_nation, st)
        } else {
            (
                None,
                None,
                V2PlayerRatingState::with_config(&p.external_id, cfg),
            )
        };

        current_ratings.insert(p.external_id.clone(), state.clone());
        existing_ids.insert(
            p.external_id.clone(),
            (player_id_opt, prev_nation_opt, state),
        );
    }

    // 2. Run hvn-elo-v2.1 calculation (full telemetry if verified features exist, else lite).
    let meta = MatchMeta {
        difficulty: parsed.difficulty.clone(),
        duration_secs: parsed.duration_secs,
        num_turns: parsed.num_turns,
        is_modded_rules: parsed.is_modded_rules,
        humans_won: parsed.humans_won,
    };
    let telemetry_status: String = if let Some(mid) = existing_match_id {
        sqlx::query_scalar(
            "SELECT COALESCE(telemetry_status, 'pending') FROM matches WHERE id = ?1",
        )
        .bind(mid)
        .fetch_optional(&mut **tx)
        .await?
        .unwrap_or_else(|| "pending".to_string())
    } else {
        "pending".to_string()
    };
    let full_features = if telemetry_status == "verified" {
        load_match_features(tx, &parsed.external_id).await?
    } else {
        Vec::new()
    };

    let (elo_mode, contributions) = if !full_features.is_empty() {
        let breakdowns = elo_v2::compute_v2_contributions(&meta, &full_features, cfg);
        let contribs = breakdowns
            .into_iter()
            .map(|b| Contribution {
                external_id: b.external_id,
                is_afk: b.is_afk,
                survival_secs: b.survival_secs,
                early_death_legit: b.early_death_legit,
                contribution: b.contribution,
            })
            .collect();
        (EloMode::Full, contribs)
    } else {
        let lite_players = build_lite_players(parsed);
        let contribs = elo_v2::compute_lite_contributions(&meta, &lite_players, cfg);
        (EloMode::Lite, contribs)
    };

    let active_humans = contributions.iter().filter(|c| !c.is_afk).count();
    // Counts once its replay is verified; until then it changes no rating.
    let waiting = elo_mode == EloMode::Lite
        && !cfg.rate_unverified
        && elo_v2::is_eligible(&meta, active_humans, cfg);
    let match_day = utc_day_str(&parsed.started_at);
    let size_bucket = elo_v2::lobby_size_bucket(active_humans);
    let lobby_offset =
        get_or_freeze_daily_offset(tx, &match_day, &parsed.difficulty, size_bucket, cfg).await?;

    let rate_input = RateMatchInput {
        meta,
        mode: elo_mode,
        contributions,
    };
    let deltas = elo_v2::rate_match(&rate_input, &current_ratings, lobby_offset, cfg);
    let rating_swing = if waiting {
        elo_v2::PENDING_SWING.to_string()
    } else {
        elo_v2::format_rating_swing(&deltas)
    };
    let any_rated = deltas.iter().any(|d| d.rated);

    // 3. Insert or update `matches` row (always persisted with full raw_json for replay).
    let match_id = if let Some(mid) = existing_match_id {
        sqlx::query(
            "UPDATE matches
             SET map = ?1, mode = ?2, difficulty = ?3, num_players = ?4, max_players = ?5,
                 humans_won = ?6, winner_label = ?7, runner_up_label = ?8, rating_swing = ?9,
                 elo_version = ?10, elo_mode = ?11, lobby_offset = ?12, git_commit = COALESCE(?13, git_commit)
             WHERE id = ?14",
        )
        .bind(&parsed.map)
        .bind(&parsed.mode)
        .bind(&parsed.difficulty)
        .bind(parsed.num_players)
        .bind(parsed.max_players)
        .bind(if parsed.humans_won { 1_i64 } else { 0_i64 })
        .bind(&parsed.winner_label)
        .bind(&parsed.runner_up_label)
        .bind(&rating_swing)
        .bind(elo_version)
        .bind(elo_mode.as_str())
        .bind(lobby_offset)
        .bind(&parsed.git_commit)
        .bind(mid)
        .execute(&mut **tx)
        .await?;
        mid
    } else {
        let res = sqlx::query(
            "INSERT INTO matches (
                external_id, openfront_numeric_id, map, mode, difficulty,
                num_players, max_players, humans_won, winner_label, runner_up_label,
                rating_swing, started_at, ended_at, duration_secs, raw_json, elo_version, ingested_at,
                telemetry_status, git_commit, elo_mode, lobby_offset, schema_ver
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, 'pending', ?18, ?19, ?20, 2)",
        )
        .bind(&parsed.external_id)
        .bind(&parsed.openfront_numeric_id)
        .bind(&parsed.map)
        .bind(&parsed.mode)
        .bind(&parsed.difficulty)
        .bind(parsed.num_players)
        .bind(parsed.max_players)
        .bind(if parsed.humans_won { 1_i64 } else { 0_i64 })
        .bind(&parsed.winner_label)
        .bind(&parsed.runner_up_label)
        .bind(&rating_swing)
        .bind(&parsed.started_at)
        .bind(&parsed.ended_at)
        .bind(parsed.duration_secs)
        .bind(&parsed.raw_json)
        .bind(elo_version)
        .bind(&now)
        .bind(&parsed.git_commit)
        .bind(elo_mode.as_str())
        .bind(lobby_offset)
        .execute(&mut **tx)
        .await?;
        res.last_insert_rowid()
    };
    accounts::refresh_match_label(tx, parsed).await?;

    if waiting {
        return Ok(());
    }

    // 3b. Persist per-name AI Nation standings and match history when `info.tribes` is present.
    if !parsed.ai_nations.is_empty() {
        let human_avg_rating = if current_ratings.is_empty() {
            cfg.initial_rating
        } else {
            current_ratings.values().map(|s| s.rating).sum::<f64>() / current_ratings.len() as f64
        };
        for ai in &parsed.ai_nations {
            let existing = sqlx::query(
                "SELECT id, rating, wins, losses, games_played
                 FROM ai_nations WHERE name = ?1 COLLATE NOCASE LIMIT 1",
            )
            .bind(&ai.name)
            .fetch_optional(&mut **tx)
            .await?;

            let (ai_nation_id, before, wins, losses, games_played) = if let Some(r) = existing {
                (
                    r.get::<i64, _>("id"),
                    r.get::<f64, _>("rating"),
                    r.get::<i64, _>("wins"),
                    r.get::<i64, _>("losses"),
                    r.get::<i64, _>("games_played"),
                )
            } else {
                let res = sqlx::query(
                    "INSERT INTO ai_nations (name, rating, last_delta, wins, losses, games_played, updated_at)
                     VALUES (?1, ?2, 0.0, 0, 0, 0, ?3)",
                )
                .bind(&ai.name)
                .bind(cfg.initial_rating)
                .bind(&parsed.ended_at)
                .execute(&mut **tx)
                .await?;
                (res.last_insert_rowid(), cfg.initial_rating, 0, 0, 0)
            };

            let (after, delta) = elo_v2::evaluate_ai_nation_outcome(
                before,
                games_played,
                human_avg_rating,
                ai.won,
                cfg,
            );
            let next_wins = wins + i64::from(ai.won);
            let next_losses = losses + i64::from(!ai.won);
            let next_games = games_played + 1;

            sqlx::query(
                "UPDATE ai_nations
                 SET rating = ?1, last_delta = ?2, wins = ?3, losses = ?4, games_played = ?5, updated_at = ?6
                 WHERE id = ?7",
            )
            .bind(after)
            .bind(delta)
            .bind(next_wins)
            .bind(next_losses)
            .bind(next_games)
            .bind(&parsed.ended_at)
            .bind(ai_nation_id)
            .execute(&mut **tx)
            .await?;

            sqlx::query(
                "INSERT OR REPLACE INTO ai_nation_matches (match_id, ai_nation_id, difficulty, won, rating_before, rating_after, delta)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .bind(match_id)
            .bind(ai_nation_id)
            .bind(&ai.difficulty)
            .bind(if ai.won { 1_i64 } else { 0_i64 })
            .bind(before)
            .bind(after)
            .bind(delta)
            .execute(&mut **tx)
            .await?;
        }
    }

    if !any_rated {
        return Ok(());
    }

    // 4. Upsert rated players, nations, match_participants, and rating_history.
    let mut resolved_nations: HashMap<String, i64> = HashMap::new();
    let participants_by_ext: HashMap<&str, &openfront::ParsedParticipant> = parsed
        .participants
        .iter()
        .map(|p| (p.external_id.as_str(), p))
        .collect();
    for upd in &deltas {
        if !upd.rated {
            continue;
        }
        let Some(p) = participants_by_ext.get(upd.external_id.as_str()).copied() else {
            continue;
        };
        if let Some(tag) = &p.clan_tag
            && !resolved_nations.contains_key(tag)
        {
            let nid = ensure_nation(tx, tag, &now).await?;
            resolved_nations.insert(tag.clone(), nid);
            touched_nations.insert(nid);
        }

        let (player_id_opt, prev_nation_opt, _) = existing_ids
            .get(&p.external_id)
            .cloned()
            .unwrap_or((None, None, V2PlayerRatingState::new(&p.external_id)));
        if let Some(pn) = prev_nation_opt {
            touched_nations.insert(pn);
        }

        let match_nation_id = p
            .clan_tag
            .as_ref()
            .and_then(|t| resolved_nations.get(t).copied());
        let effective_nation_id = match_nation_id.or(prev_nation_opt);

        let player_id = if let Some(pid) = player_id_opt {
            sqlx::query(
                "UPDATE players
                 SET handle = ?1, clan_tag = COALESCE(?2, clan_tag), nation_id = ?3,
                     rating = ?4, rd = ?5, last_delta = ?6, wins = ?7, losses = ?8,
                     streak = ?9, games_played = ?10, updated_at = ?11
                 WHERE id = ?12",
            )
            .bind(&p.handle)
            .bind(&p.clan_tag)
            .bind(effective_nation_id)
            .bind(upd.rating_after)
            .bind(upd.rd_after)
            .bind(upd.delta)
            .bind(upd.wins_after)
            .bind(upd.losses_after)
            .bind(upd.streak_after)
            .bind(upd.games_played_after)
            .bind(&parsed.ended_at)
            .bind(pid)
            .execute(&mut **tx)
            .await?;
            pid
        } else {
            let res = sqlx::query(
                "INSERT INTO players (
                    external_id, handle, clan_tag, nation_id, region,
                    rating, rd, last_delta, wins, losses, streak, games_played, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, 'GLOBAL', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )
            .bind(&p.external_id)
            .bind(&p.handle)
            .bind(&p.clan_tag)
            .bind(effective_nation_id)
            .bind(upd.rating_after)
            .bind(upd.rd_after)
            .bind(upd.delta)
            .bind(upd.wins_after)
            .bind(upd.losses_after)
            .bind(upd.streak_after)
            .bind(upd.games_played_after)
            .bind(&parsed.ended_at)
            .execute(&mut **tx)
            .await?;
            res.last_insert_rowid()
        };

        sqlx::query(
            "INSERT INTO match_participants (
                match_id, player_id, nation_id, client_id, won, placement,
                final_tiles, killed_at_tick, rating_before, rating_after, delta
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )
        .bind(match_id)
        .bind(player_id)
        .bind(match_nation_id)
        .bind(&p.client_id)
        .bind(if p.won { 1_i64 } else { 0_i64 })
        .bind(p.placement)
        .bind(p.final_tiles)
        .bind(p.killed_at_tick)
        .bind(upd.rating_before)
        .bind(upd.rating_after)
        .bind(upd.delta)
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO rating_history (player_id, match_id, rating, delta, recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(player_id)
        .bind(match_id)
        .bind(upd.rating_after)
        .bind(upd.delta)
        .bind(&parsed.ended_at)
        .execute(&mut **tx)
        .await?;
    }

    // 5. Recompute aggregate standings for all touched nations/clans.
    for nation_id in touched_nations {
        recompute_nation(tx, nation_id, &parsed.ended_at).await?;
    }

    Ok(())
}

async fn ensure_nation(
    tx: &mut Transaction<'_, Sqlite>,
    tag: &str,
    now: &str,
) -> Result<i64, sqlx::Error> {
    if let Some(id) = sqlx::query_scalar::<_, i64>("SELECT id FROM nations WHERE tag = ?1")
        .bind(tag)
        .fetch_optional(&mut **tx)
        .await?
    {
        return Ok(id);
    }

    let res = sqlx::query(
        "INSERT INTO nations (name, tag, avg_rating, last_delta, active_players, wins, losses, updated_at)
         VALUES (?1, ?2, ?3, 0.0, 0, 0, 0, ?4)",
    )
    .bind(tag)
    .bind(tag)
    .bind(elo::active_config().initial_rating)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(res.last_insert_rowid())
}

async fn recompute_nation(
    tx: &mut Transaction<'_, Sqlite>,
    nation_id: i64,
    updated_at: &str,
) -> Result<(), sqlx::Error> {
    let rows =
        sqlx::query("SELECT rating, last_delta, wins, losses FROM players WHERE nation_id = ?1")
            .bind(nation_id)
            .fetch_all(&mut **tx)
            .await?;

    let members: Vec<(f64, f64, i64, i64)> = rows
        .into_iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    let agg = elo::aggregate_nation(&members);

    sqlx::query(
        "UPDATE nations
         SET avg_rating = ?1, last_delta = ?2, active_players = ?3, wins = ?4, losses = ?5, updated_at = ?6
         WHERE id = ?7",
    )
    .bind(agg.avg_rating)
    .bind(agg.last_delta)
    .bind(agg.active_players)
    .bind(agg.wins)
    .bind(agg.losses)
    .bind(updated_at)
    .bind(nation_id)
    .execute(&mut **tx)
    .await?;

    Ok(())
}

/// Summary returned by [`purge_deleted_players`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurgeSummary {
    pub requested: usize,
    pub players_deleted: usize,
    pub matches_scrubbed: usize,
    pub nations_updated: usize,
    pub accounts_deleted: u64,
}

/// Redact matching `publicID`/`persistentID` entries inside raw OpenFront match JSON.
/// Returns `Some(new_json)` if any player entry was modified.
fn scrub_match_raw_json(raw_json: &str, target_ids: &HashSet<String>) -> Option<String> {
    let mut val: serde_json::Value = serde_json::from_str(raw_json).ok()?;
    let players = val
        .get_mut("info")
        .and_then(|i| i.get_mut("players"))
        .and_then(serde_json::Value::as_array_mut)?;

    let mut changed = false;
    for p in players.iter_mut() {
        let Some(obj) = p.as_object_mut() else {
            continue;
        };
        let matches_public = obj
            .get("publicID")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| target_ids.contains(s.trim()));
        let matches_persistent = obj
            .get("persistentID")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| target_ids.contains(s.trim()));

        if matches_public || matches_persistent {
            obj.insert(
                "publicID".to_string(),
                serde_json::Value::String("REDACTED".to_string()),
            );
            obj.insert(
                "username".to_string(),
                serde_json::Value::String("REDACTED".to_string()),
            );
            obj.insert("clanTag".to_string(), serde_json::Value::Null);
            if obj.get("persistentID").is_some_and(|v| !v.is_null()) {
                obj.insert("persistentID".to_string(), serde_json::Value::Null);
            }
            changed = true;
        }
    }

    if changed {
        serde_json::to_string(&val).ok()
    } else {
        None
    }
}

/// Matches with an id in `after+1..=up_to` whose raw JSON names one of the players. This also finds
/// unrated lobbies, which have no participant rows.
pub(crate) async fn matches_naming_players<'e>(
    db: impl sqlx::Executor<'e, Database = Sqlite>,
    public_ids: &[String],
    after: i64,
    up_to: i64,
) -> Result<Vec<i64>, sqlx::Error> {
    let mut qb = QueryBuilder::<Sqlite>::new("SELECT id FROM matches WHERE id > ");
    qb.push_bind(after).push(" AND id <= ").push_bind(up_to);
    qb.push(" AND (");
    for (idx, id) in public_ids.iter().enumerate() {
        if idx > 0 {
            qb.push(" OR ");
        }
        qb.push("INSTR(raw_json, ").push_bind(id).push(") > 0");
    }
    qb.push(")");
    qb.build_query_scalar().fetch_all(db).await
}

/// Permanently purge deleted OpenFront players from SQLite in compliance with the
/// OpenFront.io data-deletion policy:
/// - Removes rows from `players` (FK cascade removes `match_participants` & `rating_history`).
/// - Scrubs matching `publicID`, `persistentID`, `username`, and `clanTag` entries in
///   `matches.raw_json` (including unrated matches) and refreshes match labels so
///   `--replay` and `/api/matches/:id` never resurrect deleted accounts.
/// - Recomputes affected clan aggregates and removes empty clan rows.
pub async fn purge_deleted_players(
    pool: &SqlitePool,
    public_ids: &[String],
) -> Result<PurgeSummary, sqlx::Error> {
    let target_ids: HashSet<String> = public_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("REDACTED"))
        .map(ToOwned::to_owned)
        .collect();

    if target_ids.is_empty() {
        return Ok(PurgeSummary::default());
    }

    let ordered_ids: Vec<String> = target_ids.iter().cloned().collect();
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    // Searching every stored match takes seconds, so it happens before taking the write lock.
    let newest: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM matches")
        .fetch_one(pool)
        .await?;
    let mut match_ids: HashSet<i64> = HashSet::new();
    for chunk in ordered_ids.chunks(40) {
        match_ids.extend(matches_naming_players(pool, chunk, 0, newest).await?);
    }

    let mut tx = begin_write(pool).await?;

    // 1. Find matching player rows and touched clans.
    let mut player_ids: Vec<i64> = Vec::new();
    let mut touched_nations: HashSet<i64> = HashSet::new();
    for chunk in ordered_ids.chunks(400) {
        let mut qb =
            QueryBuilder::<Sqlite>::new("SELECT id, nation_id FROM players WHERE external_id IN (");
        let mut sep = qb.separated(", ");
        for id in chunk {
            sep.push_bind(id);
        }
        sep.push_unseparated(")");
        let rows = qb.build().fetch_all(&mut *tx).await?;
        for r in rows {
            player_ids.push(r.get("id"));
            if let Some(nid) = r.get::<Option<i64>, _>("nation_id") {
                touched_nations.insert(nid);
            }
        }
    }

    // 2. Collect affected match IDs from `match_participants` (rated matches).
    for chunk in player_ids.chunks(400) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT DISTINCT match_id FROM match_participants WHERE player_id IN (",
        );
        let mut sep = qb.separated(", ");
        for pid in chunk {
            sep.push_bind(*pid);
        }
        sep.push_unseparated(")");
        let rows = qb.build().fetch_all(&mut *tx).await?;
        for r in rows {
            match_ids.insert(r.get("match_id"));
        }
    }

    // Matches stored since the search above.
    for chunk in ordered_ids.chunks(40) {
        match_ids.extend(matches_naming_players(&mut *tx, chunk, newest, i64::MAX).await?);
    }

    // 3. Scrub `matches.raw_json` and refresh winner/runner-up labels when modified.
    let mut matches_scrubbed = 0usize;
    let sorted_match_ids: Vec<i64> = match_ids.into_iter().collect();
    for chunk in sorted_match_ids.chunks(200) {
        let mut qb = QueryBuilder::<Sqlite>::new("SELECT id, raw_json FROM matches WHERE id IN (");
        let mut sep = qb.separated(", ");
        for mid in chunk {
            sep.push_bind(*mid);
        }
        sep.push_unseparated(")");
        let rows = qb.build().fetch_all(&mut *tx).await?;
        for r in rows {
            let mid: i64 = r.get("id");
            let raw_json: String = r.get("raw_json");
            let Some(scrubbed) = scrub_match_raw_json(&raw_json, &target_ids) else {
                continue;
            };
            if let Ok(parsed) = openfront::parse_game_detail(&scrubbed, None) {
                sqlx::query(
                    "UPDATE matches
                     SET raw_json = ?1, winner_label = ?2, runner_up_label = ?3
                     WHERE id = ?4",
                )
                .bind(&scrubbed)
                .bind(&parsed.winner_label)
                .bind(&parsed.runner_up_label)
                .bind(mid)
                .execute(&mut *tx)
                .await?;
                // Another player in this match may be hidden.
                accounts::refresh_match_label(&mut tx, &parsed).await?;
            } else {
                sqlx::query("UPDATE matches SET raw_json = ?1 WHERE id = ?2")
                    .bind(&scrubbed)
                    .bind(mid)
                    .execute(&mut *tx)
                    .await?;
            }
            matches_scrubbed += 1;
        }
    }

    // Accounts, aliases, stars, follows and notifications.
    let accounts_deleted = accounts::purge_players(&mut tx, &ordered_ids).await?;

    // 4. Delete player_features & player rows (FK cascade removes `match_participants`, `rating_history`, `role_ladders`).
    for chunk in player_ids.chunks(400) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "DELETE FROM player_features WHERE public_id IS NULL AND player_id IN (",
        );
        let mut sep = qb.separated(", ");
        for pid in chunk {
            sep.push_bind(*pid);
        }
        sep.push_unseparated(")");
        qb.build().execute(&mut *tx).await?;
    }

    let mut players_deleted = 0usize;
    for chunk in player_ids.chunks(400) {
        let mut qb = QueryBuilder::<Sqlite>::new("DELETE FROM players WHERE id IN (");
        let mut sep = qb.separated(", ");
        for pid in chunk {
            sep.push_bind(*pid);
        }
        sep.push_unseparated(")");
        let res = qb.build().execute(&mut *tx).await?;
        players_deleted += res.rows_affected() as usize;
    }

    for table in ["player_features", "facts.player_facts"] {
        for chunk in ordered_ids.chunks(400) {
            let mut qb =
                QueryBuilder::<Sqlite>::new(format!("DELETE FROM {table} WHERE public_id IN ("));
            let mut sep = qb.separated(", ");
            for id in chunk {
                sep.push_bind(id);
            }
            sep.push_unseparated(")");
            qb.build().execute(&mut *tx).await?;
        }
    }

    // 5. Recompute affected clan aggregates and drop empty clans.
    let mut nations_updated = 0usize;
    for nid in touched_nations {
        let remaining: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM players WHERE nation_id = ?1")
                .bind(nid)
                .fetch_one(&mut *tx)
                .await?;
        if remaining == 0 {
            sqlx::query("DELETE FROM nations WHERE id = ?1")
                .bind(nid)
                .execute(&mut *tx)
                .await?;
        } else {
            recompute_nation(&mut tx, nid, &now).await?;
        }
        nations_updated += 1;
    }

    tx.commit().await?;
    Ok(PurgeSummary {
        requested: target_ids.len(),
        players_deleted,
        matches_scrubbed,
        nations_updated,
        accounts_deleted,
    })
}

// ---------------------------------------------------------------------------
// Read-only query models & helpers for src/api.rs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineCommitStatus {
    pub git_commit: String,
    pub status: String,
    pub built_at: Option<String>,
    pub last_used: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyLobbyOffsetRow {
    pub match_day: String,
    pub difficulty: String,
    pub size_bucket: String,
    pub offset: f64,
    pub sample_games: i64,
    pub win_rate: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HealthStats {
    pub db_ok: bool,
    pub ingest_mode: String,
    pub last_sync_at: Option<String>,
    pub backfill_cursor: Option<String>,
    pub tracked_players: i64,
    pub tracked_nations: i64,
    pub tracked_ai_nations: i64,
    pub tracked_matches: i64,
    pub telemetry_coverage_pct: f64,
    pub desync_rate_pct: f64,
    pub engine_commits: Vec<EngineCommitStatus>,
    pub lobby_difficulty_daily: Vec<DailyLobbyOffsetRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayEngineCommitRow {
    pub git_commit: String,
    pub status: String,
    pub built_at: Option<String>,
    pub last_used: Option<String>,
    pub total_matches: i64,
    pub verified_matches: i64,
    pub pending_matches: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayRecentMatchRow {
    pub external_id: String,
    pub map: String,
    pub difficulty: String,
    pub git_commit: Option<String>,
    pub telemetry_status: String,
    pub elo_mode: String,
    pub spawn_phase_end: Option<i64>,
    pub garbage_time_tick: Option<i64>,
    pub ended_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayWorkerSummary {
    pub label: String,
    pub platform: String,
    pub mode: String,
    pub concurrency: i64,
    pub current_commit: Option<String>,
    pub current_map: Option<String>,
    pub status: String,
    pub active_leases: i64,
    pub verified_count: i64,
    pub desync_count: i64,
    pub failed_count: i64,
    pub matches_per_min: f64,
    pub openfront_req_budget: i64,
    pub last_heartbeat_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayEngineStatus {
    pub server_time: String,
    pub total_matches: i64,
    pub pending: i64,
    pub verified: i64,
    pub desync: i64,
    pub unsupported: i64,
    pub failed: i64,
    pub leased_count: i64,
    pub full_mode_matches: i64,
    pub lite_mode_matches: i64,
    pub player_features_rows: i64,
    pub telemetry_coverage_pct: f64,
    pub desync_rate_pct: f64,
    pub aggregate_matches_per_min: f64,
    pub active_workers: Vec<ReplayWorkerSummary>,
    pub commits: Vec<ReplayEngineCommitRow>,
    pub recent_processed: Vec<ReplayRecentMatchRow>,
}

pub async fn get_replay_engine_status(
    pool: &SqlitePool,
) -> Result<ReplayEngineStatus, sqlx::Error> {
    let now_iso = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let active_cutoff = (Utc::now() - ChronoDuration::seconds(180))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    let counts = sqlx::query(
        "SELECT
            (SELECT COUNT(*) FROM matches) AS total_matches,
            (SELECT COUNT(*) FROM matches WHERE telemetry_status = 'pending') AS pending_cnt,
            (SELECT COUNT(*) FROM matches WHERE telemetry_status = 'verified') AS verified_cnt,
            (SELECT COUNT(*) FROM matches WHERE telemetry_status = 'desync') AS desync_cnt,
            (SELECT COUNT(*) FROM matches WHERE telemetry_status = 'unsupported') AS unsupported_cnt,
            (SELECT COUNT(*) FROM matches WHERE telemetry_status = 'failed') AS failed_cnt,
            (SELECT COUNT(*) FROM replay_leases WHERE lease_expires_at > ?1) AS leased_cnt,
            (SELECT COUNT(*) FROM matches WHERE elo_mode = 'full') AS full_cnt,
            (SELECT COUNT(*) FROM matches WHERE elo_mode != 'full') AS lite_cnt,
            (SELECT COUNT(*) FROM player_features) AS features_cnt",
    )
    .bind(&now_iso)
    .fetch_one(pool)
    .await?;

    let total_matches: i64 = counts.get("total_matches");
    let pending: i64 = counts.get("pending_cnt");
    let verified: i64 = counts.get("verified_cnt");
    let desync: i64 = counts.get("desync_cnt");
    let unsupported: i64 = counts.get("unsupported_cnt");
    let failed: i64 = counts.get("failed_cnt");
    let leased_count: i64 = counts.get("leased_cnt");
    let processed = verified + desync + failed;

    let telemetry_coverage_pct = if total_matches > 0 {
        elo_v2::round2(verified as f64 * 100.0 / total_matches as f64)
    } else {
        0.0
    };
    let desync_rate_pct = if processed > 0 {
        elo_v2::round2(desync as f64 * 100.0 / processed as f64)
    } else {
        0.0
    };

    let worker_rows = sqlx::query(
        "SELECT
            rw.label, rw.platform, rw.mode, rw.concurrency,
            rw.current_commit, rw.current_map, rw.status,
            (SELECT COUNT(*) FROM replay_leases rl WHERE rl.worker_id = rw.worker_id AND rl.lease_expires_at > ?1) AS live_leases,
            rw.verified_count, rw.desync_count, rw.failed_count,
            rw.matches_per_min, rw.openfront_req_budget, rw.last_heartbeat_at
         FROM replay_workers rw
         WHERE rw.last_heartbeat_at >= ?2 OR rw.status = 'active'
         ORDER BY CASE WHEN rw.last_heartbeat_at >= ?2 AND rw.status = 'active' THEN 0 ELSE 1 END,
                  rw.matches_per_min DESC, rw.last_heartbeat_at DESC
         LIMIT 32",
    )
    .bind(&now_iso)
    .bind(&active_cutoff)
    .fetch_all(pool)
    .await?;

    let mut aggregate_matches_per_min = 0.0_f64;
    let active_workers: Vec<ReplayWorkerSummary> = worker_rows
        .into_iter()
        .map(|r| {
            let last_hb: String = r.get("last_heartbeat_at");
            let raw_status: String = r.get("status");
            let is_live = raw_status == "active" && last_hb >= active_cutoff;
            let status = if is_live {
                "active".to_string()
            } else if raw_status == "paused" && last_hb >= active_cutoff {
                "paused".to_string()
            } else {
                "offline".to_string()
            };
            let rate: f64 = r.get("matches_per_min");
            if is_live && rate.is_finite() && rate > 0.0 {
                aggregate_matches_per_min += rate;
            }
            ReplayWorkerSummary {
                label: r.get("label"),
                platform: r.get("platform"),
                mode: r.get("mode"),
                concurrency: r.get("concurrency"),
                current_commit: r.get("current_commit"),
                current_map: r.get("current_map"),
                status,
                active_leases: r.get("live_leases"),
                verified_count: r.get("verified_count"),
                desync_count: r.get("desync_count"),
                failed_count: r.get("failed_count"),
                matches_per_min: elo_v2::round2(rate.max(0.0)),
                openfront_req_budget: r.get("openfront_req_budget"),
                last_heartbeat_at: last_hb,
            }
        })
        .collect();

    let commit_rows = sqlx::query(
        "SELECT
            m.git_commit AS git_commit,
            COALESCE(ec.status, 'PENDING') AS status,
            ec.built_at AS built_at,
            ec.last_used AS last_used,
            COUNT(*) AS total_matches,
            SUM(CASE WHEN m.telemetry_status = 'verified' THEN 1 ELSE 0 END) AS verified_matches,
            SUM(CASE WHEN m.telemetry_status = 'pending' THEN 1 ELSE 0 END) AS pending_matches
         FROM matches m
         LEFT JOIN engine_commits ec ON ec.git_commit = m.git_commit
         WHERE m.git_commit IS NOT NULL AND m.git_commit != ''
         GROUP BY m.git_commit
         ORDER BY total_matches DESC
         LIMIT 25",
    )
    .fetch_all(pool)
    .await?;

    let commits = commit_rows
        .into_iter()
        .map(|r| ReplayEngineCommitRow {
            git_commit: r.get("git_commit"),
            status: r.get("status"),
            built_at: r.get("built_at"),
            last_used: r.get("last_used"),
            total_matches: r.get("total_matches"),
            verified_matches: r.get("verified_matches"),
            pending_matches: r.get("pending_matches"),
        })
        .collect();

    let recent_rows = sqlx::query(
        "SELECT external_id, map, difficulty, git_commit, telemetry_status, elo_mode,
                spawn_phase_end, garbage_time_tick, ended_at
         FROM matches
         WHERE telemetry_status != 'pending'
         ORDER BY ended_at DESC, id DESC
         LIMIT 25",
    )
    .fetch_all(pool)
    .await?;

    let recent_processed = recent_rows
        .into_iter()
        .map(|r| ReplayRecentMatchRow {
            external_id: r.get("external_id"),
            map: r.get("map"),
            difficulty: r.get("difficulty"),
            git_commit: r.get("git_commit"),
            telemetry_status: r.get("telemetry_status"),
            elo_mode: r.get("elo_mode"),
            spawn_phase_end: r.get("spawn_phase_end"),
            garbage_time_tick: r.get("garbage_time_tick"),
            ended_at: r.get("ended_at"),
        })
        .collect();

    Ok(ReplayEngineStatus {
        server_time: now_iso,
        total_matches,
        pending,
        verified,
        desync,
        unsupported,
        failed,
        leased_count,
        full_mode_matches: counts.get("full_cnt"),
        lite_mode_matches: counts.get("lite_cnt"),
        player_features_rows: counts.get("features_cnt"),
        telemetry_coverage_pct,
        desync_rate_pct,
        aggregate_matches_per_min: elo_v2::round2(aggregate_matches_per_min),
        active_workers,
        commits,
        recent_processed,
    })
}

// ---------------------------------------------------------------------------
// Distributed Multi-Server Replay Coordinator (Lease Queue & Heartbeats)
// ---------------------------------------------------------------------------

const LEASE_TTL_SECS: i64 = 600;
const WORKER_ACTIVE_WINDOW_SECS: i64 = 150;
const MIN_SHARED_WORKER_BUDGET: i64 = 4;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerClaimRequest {
    pub worker_id: String,
    /// Telemetry version the worker records; workers before v3 do not send it.
    #[serde(default)]
    pub telemetry_version: i64,
    /// The worker ships prebuilt engines and cannot build others.
    #[serde(default)]
    pub only_ready_commits: bool,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub transport: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default = "default_one_i64")]
    pub concurrency: i64,
    #[serde(default = "default_true_bool")]
    pub shared_api_key: bool,
    #[serde(default)]
    pub max_req_per_10s: Option<i64>,
    #[serde(default)]
    pub preferred_commit: Option<String>,
    #[serde(default)]
    pub preferred_map: Option<String>,
    #[serde(default)]
    pub ready_commits: Vec<String>,
    #[serde(default)]
    pub skip_commits: Vec<String>,
    #[serde(default)]
    pub batch_size: Option<i64>,
    #[serde(default)]
    pub matches_per_min: Option<f64>,
}

fn default_one_i64() -> i64 {
    1
}
fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimedMatchItem {
    pub game_id: String,
    pub map: String,
    pub started_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerClaimResponse {
    pub lease_expires_at: String,
    pub commit: Option<String>,
    pub next_commit_hint: Option<String>,
    pub matches: Vec<ClaimedMatchItem>,
    pub openfront_req_per_10s: i64,
    pub cooldown_ms: i64,
    pub pending_total: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerHeartbeatRequest {
    pub worker_id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub concurrency: Option<i64>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub current_commit: Option<String>,
    #[serde(default)]
    pub current_map: Option<String>,
    #[serde(default)]
    pub active_game_ids: Vec<String>,
    #[serde(default)]
    pub matches_per_min: Option<f64>,
    #[serde(default)]
    pub rate_limit_cooldown_ms: Option<i64>,
    #[serde(default)]
    pub shared_api_key: Option<bool>,
    #[serde(default)]
    pub max_req_per_10s: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerHeartbeatResponse {
    pub ok: bool,
    pub lease_expires_at: String,
    pub extended_leases: i64,
    pub openfront_req_per_10s: i64,
    pub cooldown_ms: i64,
    pub pending_total: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmittedMatchResult {
    pub game_id: String,
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
    /// Raw facts, required for `verified`. Rating features are derived here, never sent.
    #[serde(default)]
    pub facts: Option<Box<MatchFacts>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerSubmitRequest {
    pub worker_id: String,
    #[serde(default)]
    pub telemetry_version: i64,
    #[serde(default)]
    pub matches_per_min: Option<f64>,
    pub results: Vec<SubmittedMatchResult>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerSubmitResponse {
    pub accepted: usize,
    pub skipped: usize,
    pub feature_rows: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerReleaseRequest {
    pub worker_id: String,
    #[serde(default)]
    pub game_ids: Vec<String>,
    #[serde(default)]
    pub mark_offline: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerReleaseResponse {
    pub released: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerCommitStatusRequest {
    pub worker_id: String,
    pub git_commit: String,
    pub status: String,
    #[serde(default)]
    pub is_local_vm: bool,
    #[serde(default)]
    pub worktree_path: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub permanent: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerRequeueRequest {
    #[serde(default)]
    pub statuses: Vec<String>,
    #[serde(default)]
    pub git_commit: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerRequeueResponse {
    pub requeued: i64,
}

fn sanitize_label(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
        .take(40)
        .collect();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

struct WorkerBudgetParams<'a> {
    worker_id: &'a str,
    shared_api_key: bool,
    concurrency: i64,
    local_cap: Option<i64>,
    global_max_req_per_10s: i64,
    active_cutoff: &'a str,
    now: DateTime<Utc>,
}

async fn compute_worker_budget_tx(
    tx: &mut Transaction<'_, Sqlite>,
    params: &WorkerBudgetParams<'_>,
) -> Result<(i64, i64), sqlx::Error> {
    let cap = params.local_cap.unwrap_or(180).clamp(1, 180);
    if !params.shared_api_key {
        return Ok((cap, 0));
    }

    let rows = sqlx::query(
        "SELECT worker_id, concurrency, rate_limit_until
         FROM replay_workers
         WHERE shared_api_key = 1 AND status = 'active' AND last_heartbeat_at >= ?1",
    )
    .bind(params.active_cutoff)
    .fetch_all(&mut **tx)
    .await?;

    let mut total_weight: i64 = 0;
    let mut self_seen = false;
    let mut max_cooldown_ms: i64 = 0;
    for r in rows {
        let wid: String = r.get("worker_id");
        let conc: i64 = r.get::<i64, _>("concurrency").max(1);
        total_weight += conc;
        if wid == params.worker_id {
            self_seen = true;
        }
        if let Some(until_str) = r.get::<Option<String>, _>("rate_limit_until")
            && let Ok(dt) = DateTime::parse_from_rfc3339(&until_str)
        {
            let diff_ms = (dt.with_timezone(&Utc) - params.now).num_milliseconds();
            if diff_ms > max_cooldown_ms {
                max_cooldown_ms = diff_ms;
            }
        }
    }
    if !self_seen {
        total_weight += params.concurrency.max(1);
    }
    let share = ((params.global_max_req_per_10s.max(MIN_SHARED_WORKER_BUDGET) as f64)
        * (params.concurrency.max(1) as f64 / total_weight.max(1) as f64))
        .floor() as i64;
    let budget = share.max(MIN_SHARED_WORKER_BUDGET).min(cap);
    Ok((budget, max_cooldown_ms.max(0)))
}

pub async fn claim_replay_batch(
    pool: &SqlitePool,
    req: &WorkerClaimRequest,
    global_max_req_per_10s: i64,
) -> Result<WorkerClaimResponse, sqlx::Error> {
    let now = Utc::now();
    let now_iso = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let expires_iso = (now + ChronoDuration::seconds(LEASE_TTL_SECS))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let active_cutoff = (now - ChronoDuration::seconds(WORKER_ACTIVE_WINDOW_SECS))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    let worker_id = sanitize_label(&req.worker_id, "worker");
    let label = sanitize_label(&req.label, &worker_id);
    let platform = sanitize_label(&req.platform, "unknown");
    let transport = sanitize_label(&req.transport, "http");
    let mode = if req.mode.eq_ignore_ascii_case("live-edge") {
        "live-edge"
    } else {
        "backfill"
    };
    let concurrency = req.concurrency.clamp(1, 64);

    let mut tx = begin_write(pool).await?;

    // 1. Reclaim expired leases and mark stale workers offline.
    sqlx::query("DELETE FROM replay_leases WHERE lease_expires_at <= ?1")
        .bind(&now_iso)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE replay_workers
         SET status = 'offline', active_leases = 0
         WHERE status = 'active' AND last_heartbeat_at < ?1 AND worker_id != ?2",
    )
    .bind(&active_cutoff)
    .bind(&worker_id)
    .execute(&mut *tx)
    .await?;

    // 2. Summarize unclaimed pending matches per commit (excluding permanently NEEDS_ADAPTER commits).
    let commit_rows = sqlx::query(
        "SELECT
            m.git_commit AS git_commit,
            COUNT(*) AS unclaimed_cnt,
            MAX(m.started_at) AS latest_started_at,
            (SELECT COUNT(DISTINCT rl2.worker_id)
             FROM replay_leases rl2
             WHERE rl2.git_commit = m.git_commit AND rl2.worker_id != ?1) AS other_workers
         FROM matches m
         LEFT JOIN replay_leases rl ON rl.game_id = m.external_id
         LEFT JOIN engine_commits ec ON ec.git_commit = m.git_commit
         WHERE m.telemetry_status = 'pending'
           AND m.git_commit IS NOT NULL AND m.git_commit != ''
           AND rl.game_id IS NULL
           AND COALESCE(ec.status, 'PENDING') != 'NEEDS_ADAPTER'
         GROUP BY m.git_commit
         ORDER BY latest_started_at DESC, unclaimed_cnt DESC",
    )
    .bind(&worker_id)
    .fetch_all(&mut *tx)
    .await?;

    let skip_set: HashSet<&str> = req.skip_commits.iter().map(String::as_str).collect();
    let ready_set: HashSet<&str> = req.ready_commits.iter().map(String::as_str).collect();

    struct CommitCandidate {
        commit: String,
        unclaimed: i64,
        latest_started_at: String,
        other_workers: i64,
    }
    let candidates: Vec<CommitCandidate> = commit_rows
        .into_iter()
        .map(|r| CommitCandidate {
            commit: r.get("git_commit"),
            unclaimed: r.get("unclaimed_cnt"),
            latest_started_at: r.get("latest_started_at"),
            other_workers: r.get("other_workers"),
        })
        .filter(|c| !skip_set.contains(c.commit.as_str()))
        .filter(|c| !req.only_ready_commits || ready_set.contains(c.commit.as_str()))
        .collect();

    let pending_total: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM matches WHERE telemetry_status = 'pending'")
            .fetch_one(&mut *tx)
            .await?;

    // Choose optimal commit for this worker.
    let chosen: Option<&CommitCandidate> = if mode == "live-edge" {
        // Always prioritize newest live commit first so today's matches verify within ~60s.
        candidates.first()
    } else if let Some(pref) = req.preferred_commit.as_deref()
        && let Some(found) = candidates.iter().find(|c| c.commit == pref)
    {
        Some(found)
    } else if let Some(found) = candidates
        .iter()
        .filter(|c| ready_set.contains(c.commit.as_str()))
        .max_by(|a, b| a.latest_started_at.cmp(&b.latest_started_at))
    {
        Some(found)
    } else {
        // Prefer newest commit that isn't a small tail (<150) already being finished by another worker.
        candidates
            .iter()
            .find(|c| c.other_workers == 0 || c.unclaimed >= 150)
            .or_else(|| candidates.first())
    };

    let (budget, cooldown_ms) = compute_worker_budget_tx(
        &mut tx,
        &WorkerBudgetParams {
            worker_id: &worker_id,
            shared_api_key: req.shared_api_key,
            concurrency,
            local_cap: req.max_req_per_10s,
            global_max_req_per_10s,
            active_cutoff: &active_cutoff,
            now,
        },
    )
    .await?;

    let mut claimed = Vec::new();
    let mut chosen_commit: Option<String> = None;
    let mut chosen_map: Option<String> = None;
    let mut next_commit_hint: Option<String> = None;

    if let Some(cand) = chosen {
        chosen_commit = Some(cand.commit.clone());
        let requested_batch = req
            .batch_size
            .unwrap_or_else(|| (concurrency * 8).clamp(8, 120))
            .clamp(2, 200);
        // Dynamic tail shrinking so slow workers don't hoard the tail of a commit.
        let total_workers_on_commit = cand.other_workers + 1;
        let effective_batch = if cand.unclaimed <= requested_batch * total_workers_on_commit {
            ((cand.unclaimed + total_workers_on_commit - 1) / total_workers_on_commit)
                .clamp(2, requested_batch)
        } else {
            requested_batch
        };

        let pref_map = req.preferred_map.as_deref().unwrap_or("");
        let match_rows = sqlx::query(
            "SELECT m.external_id, m.map, m.started_at
             FROM matches m
             LEFT JOIN replay_leases rl ON rl.game_id = m.external_id
             WHERE m.telemetry_status = 'pending'
               AND m.git_commit = ?1
               AND rl.game_id IS NULL
             ORDER BY CASE WHEN ?2 != '' AND m.map = ?2 THEN 0 ELSE 1 END,
                      m.map ASC,
                      m.started_at ASC
             LIMIT ?3",
        )
        .bind(&cand.commit)
        .bind(pref_map)
        .bind(effective_batch)
        .fetch_all(&mut *tx)
        .await?;

        for r in match_rows {
            let game_id: String = r.get("external_id");
            let map: String = r.get("map");
            let started_at: String = r.get("started_at");
            if chosen_map.is_none() {
                chosen_map = Some(map.clone());
            }
            claimed.push(ClaimedMatchItem {
                game_id,
                map,
                started_at,
            });
        }

        for chunk in claimed.chunks(100) {
            let mut qb = QueryBuilder::<Sqlite>::new(
                "INSERT OR REPLACE INTO replay_leases (game_id, worker_id, git_commit, map, claimed_at, lease_expires_at) ",
            );
            qb.push_values(chunk, |mut b, item| {
                b.push_bind(&item.game_id)
                    .push_bind(&worker_id)
                    .push_bind(&cand.commit)
                    .push_bind(&item.map)
                    .push_bind(&now_iso)
                    .push_bind(&expires_iso);
            });
            qb.build().execute(&mut *tx).await?;
        }

        // Pre-warm hint when the chosen commit is nearing completion.
        let remaining_after = cand.unclaimed - claimed.len() as i64;
        if remaining_after < effective_batch * 2 {
            next_commit_hint = candidates
                .iter()
                .find(|c| c.commit != cand.commit && (c.other_workers == 0 || c.unclaimed >= 150))
                .or_else(|| candidates.iter().find(|c| c.commit != cand.commit))
                .map(|c| c.commit.clone());
        }
    }

    let live_leases: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM replay_leases WHERE worker_id = ?1")
            .bind(&worker_id)
            .fetch_one(&mut *tx)
            .await?;

    let rate = req
        .matches_per_min
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);

    sqlx::query(
        "INSERT INTO replay_workers (
            worker_id, label, platform, transport, mode, concurrency, shared_api_key,
            current_commit, current_map, status, active_leases,
            matches_per_min, openfront_req_budget, last_heartbeat_at, started_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'active', ?10, ?11, ?12, ?13, ?13)
         ON CONFLICT(worker_id) DO UPDATE SET
            label = excluded.label,
            platform = excluded.platform,
            transport = excluded.transport,
            mode = excluded.mode,
            concurrency = excluded.concurrency,
            shared_api_key = excluded.shared_api_key,
            current_commit = COALESCE(excluded.current_commit, replay_workers.current_commit),
            current_map = COALESCE(excluded.current_map, replay_workers.current_map),
            status = 'active',
            active_leases = excluded.active_leases,
            matches_per_min = CASE WHEN excluded.matches_per_min > 0 THEN excluded.matches_per_min ELSE replay_workers.matches_per_min END,
            openfront_req_budget = excluded.openfront_req_budget,
            last_heartbeat_at = excluded.last_heartbeat_at",
    )
    .bind(&worker_id)
    .bind(&label)
    .bind(&platform)
    .bind(&transport)
    .bind(mode)
    .bind(concurrency)
    .bind(if req.shared_api_key { 1_i64 } else { 0_i64 })
    .bind(&chosen_commit)
    .bind(&chosen_map)
    .bind(live_leases)
    .bind(rate)
    .bind(budget)
    .bind(&now_iso)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(WorkerClaimResponse {
        lease_expires_at: expires_iso,
        commit: chosen_commit,
        next_commit_hint,
        matches: claimed,
        openfront_req_per_10s: budget,
        cooldown_ms,
        pending_total,
    })
}

pub async fn heartbeat_replay_worker(
    pool: &SqlitePool,
    req: &WorkerHeartbeatRequest,
    global_max_req_per_10s: i64,
) -> Result<WorkerHeartbeatResponse, sqlx::Error> {
    let now = Utc::now();
    let now_iso = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let expires_iso = (now + ChronoDuration::seconds(LEASE_TTL_SECS))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let active_cutoff = (now - ChronoDuration::seconds(WORKER_ACTIVE_WINDOW_SECS))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let worker_id = sanitize_label(&req.worker_id, "worker");

    let mut tx = begin_write(pool).await?;

    let mut extended: i64 = 0;
    if !req.active_game_ids.is_empty() {
        for chunk in req.active_game_ids.chunks(200) {
            let mut qb =
                QueryBuilder::<Sqlite>::new("UPDATE replay_leases SET lease_expires_at = ");
            qb.push_bind(&expires_iso)
                .push(" WHERE worker_id = ")
                .push_bind(&worker_id)
                .push(" AND game_id IN (");
            let mut sep = qb.separated(", ");
            for gid in chunk {
                sep.push_bind(gid);
            }
            sep.push_unseparated(")");
            let res = qb.build().execute(&mut *tx).await?;
            extended += res.rows_affected() as i64;
        }
    } else {
        let res =
            sqlx::query("UPDATE replay_leases SET lease_expires_at = ?1 WHERE worker_id = ?2")
                .bind(&expires_iso)
                .bind(&worker_id)
                .execute(&mut *tx)
                .await?;
        extended = res.rows_affected() as i64;
    }

    let rate_limit_until = req.rate_limit_cooldown_ms.filter(|ms| *ms > 0).map(|ms| {
        (now + ChronoDuration::milliseconds(ms.min(120_000)))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    });

    let existing = sqlx::query(
        "SELECT concurrency, shared_api_key, status FROM replay_workers WHERE worker_id = ?1",
    )
    .bind(&worker_id)
    .fetch_optional(&mut *tx)
    .await?;

    let concurrency = req
        .concurrency
        .or_else(|| existing.as_ref().map(|r| r.get::<i64, _>("concurrency")))
        .unwrap_or(1)
        .clamp(1, 64);
    let shared_api_key = req
        .shared_api_key
        .or_else(|| {
            existing
                .as_ref()
                .map(|r| r.get::<i64, _>("shared_api_key") != 0)
        })
        .unwrap_or(true);
    let status = match req.status.as_deref() {
        Some("paused") => "paused",
        Some("offline") | Some("stopped") => "offline",
        _ => "active",
    };

    let (budget, cooldown_ms) = compute_worker_budget_tx(
        &mut tx,
        &WorkerBudgetParams {
            worker_id: &worker_id,
            shared_api_key,
            concurrency,
            local_cap: req.max_req_per_10s,
            global_max_req_per_10s,
            active_cutoff: &active_cutoff,
            now,
        },
    )
    .await?;

    let live_leases: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM replay_leases WHERE worker_id = ?1")
            .bind(&worker_id)
            .fetch_one(&mut *tx)
            .await?;

    let label = req
        .label
        .as_deref()
        .map(|l| sanitize_label(l, &worker_id))
        .unwrap_or_else(|| worker_id.clone());

    sqlx::query(
        "INSERT INTO replay_workers (
            worker_id, label, concurrency, shared_api_key, current_commit, current_map,
            status, active_leases, matches_per_min, openfront_req_budget, rate_limit_until,
            last_heartbeat_at, started_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)
         ON CONFLICT(worker_id) DO UPDATE SET
            label = COALESCE(NULLIF(?2, ''), replay_workers.label),
            concurrency = ?3,
            shared_api_key = ?4,
            current_commit = COALESCE(?5, replay_workers.current_commit),
            current_map = COALESCE(?6, replay_workers.current_map),
            status = ?7,
            active_leases = ?8,
            matches_per_min = COALESCE(?13, replay_workers.matches_per_min),
            openfront_req_budget = ?10,
            rate_limit_until = COALESCE(?11, replay_workers.rate_limit_until),
            last_heartbeat_at = ?12",
    )
    .bind(&worker_id)
    .bind(&label)
    .bind(concurrency)
    .bind(if shared_api_key { 1_i64 } else { 0_i64 })
    .bind(&req.current_commit)
    .bind(&req.current_map)
    .bind(status)
    .bind(live_leases)
    .bind(req.matches_per_min.unwrap_or(0.0).max(0.0))
    .bind(budget)
    .bind(&rate_limit_until)
    .bind(&now_iso)
    .bind(req.matches_per_min.filter(|v| v.is_finite() && *v >= 0.0))
    .execute(&mut *tx)
    .await?;

    let pending_total: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM matches WHERE telemetry_status = 'pending'")
            .fetch_one(&mut *tx)
            .await?;

    tx.commit().await?;
    Ok(WorkerHeartbeatResponse {
        ok: true,
        lease_expires_at: expires_iso,
        extended_leases: extended,
        openfront_req_per_10s: budget,
        cooldown_ms,
        pending_total,
    })
}

/// How often a match is tried before a failure or a desync is final.
const MAX_FAILED_ATTEMPTS: i64 = 3;
const MAX_DESYNC_ATTEMPTS: i64 = 2;

/// A checked submission, ready to be stored.
struct PreparedResult {
    game_id: String,
    status: &'static str,
    error: Option<String>,
    verified: Option<PreparedFacts>,
}

struct PreparedFacts {
    derived: Derived,
    match_blob: Vec<u8>,
    player_blobs: Vec<(String, Vec<u8>)>,
}

fn prepare_facts(mut facts: MatchFacts, game_id: &str, map: &str) -> Result<PreparedFacts, String> {
    replay_facts::validate(&facts, game_id)?;
    let derived = replay_facts::derive(&facts, map)?;
    let pack_err = |e: std::io::Error| format!("could not store facts: {e}");
    let mut player_blobs = Vec::with_capacity(facts.players.len());
    for mut p in std::mem::take(&mut facts.players) {
        let public_id = std::mem::take(&mut p.public_id);
        player_blobs.push((public_id, replay_facts::pack(&p).map_err(pack_err)?));
    }
    Ok(PreparedFacts {
        derived,
        match_blob: replay_facts::pack(&facts).map_err(pack_err)?,
        player_blobs,
    })
}

fn prepare_result(item: SubmittedMatchResult, map: &str) -> PreparedResult {
    let mut status = match item.status.as_str() {
        "verified" => "verified",
        "desync" => "desync",
        "unsupported" => "unsupported",
        _ => "failed",
    };
    let mut error = item.error;
    let mut verified = None;
    if status == "verified" {
        let checked = match item.facts {
            Some(facts) => prepare_facts(*facts, &item.game_id, map),
            None => Err("no facts".to_string()),
        };
        match checked {
            Ok(v) => verified = Some(v),
            Err(why) => {
                tracing::warn!(game_id = %item.game_id, %why, "quarantined a replay result");
                status = "failed";
                error = Some(format!("quarantined: {why}"));
            }
        }
    }
    PreparedResult {
        game_id: item.game_id,
        status,
        error: error.map(|s| s.trim().chars().take(240).collect()),
        verified,
    }
}

async fn player_ids_by_public_id(
    tx: &mut Transaction<'_, Sqlite>,
    public_ids: &[&str],
) -> Result<HashMap<String, i64>, sqlx::Error> {
    let mut out = HashMap::with_capacity(public_ids.len());
    for chunk in public_ids.chunks(400) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "SELECT id, external_id FROM players WHERE external_id IN (",
        );
        let mut sep = qb.separated(", ");
        for p in chunk {
            sep.push_bind(*p);
        }
        sep.push_unseparated(")");
        for r in qb.build().fetch_all(&mut **tx).await? {
            out.insert(r.get("external_id"), r.get("id"));
        }
    }
    Ok(out)
}

/// Replace all feature rows of a match. Returns the number of rows written.
async fn store_match_features(
    tx: &mut Transaction<'_, Sqlite>,
    game_id: &str,
    features: &[PlayerFeatureRow],
    ids: &HashMap<String, i64>,
) -> Result<usize, sqlx::Error> {
    sqlx::query("DELETE FROM player_features WHERE game_id = ?1")
        .bind(game_id)
        .execute(&mut **tx)
        .await?;
    let resolved: Vec<(i64, &PlayerFeatureRow)> = features
        .iter()
        .zip(1_i64..)
        .map(|(f, n)| (ids.get(&f.external_id).copied().unwrap_or(-n), f))
        .collect();
    for batch in resolved.chunks(25) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "INSERT INTO player_features (
                telemetry_ver, game_id, player_id, public_id, is_afk, survival_secs, early_death_legit,
                troops_gen, troops_sent_net, troops_sent_qual, troops_recv,
                gold_gen, gold_sent_net, gold_sent_qual, gold_recv,
                allied_rail_gold, allied_trade_gold,
                nation_kills_milli, nation_spawnkills_milli, bot_kills,
                nation_troops_killed, tank_score, enemy_assets, naval_denial,
                warships_built, warship_effectiveness,
                net_enemy_nuke_dmg, sams_teammate, units_built, structures_fed_milli,
                peak_tiles, active_ticks, unbordered_cap_ticks, unbordered_regen_waste,
                killed_at, betrayals
            ) ",
        );
        qb.push_values(batch, |mut b, (pid, f)| {
            b.push_bind(TELEMETRY_VERSION)
                .push_bind(game_id.to_string())
                .push_bind(*pid)
                .push_bind(&f.external_id)
                .push_bind(i64::from(f.is_afk))
                .push_bind(f.survival_secs)
                .push_bind(i64::from(f.early_death_legit))
                .push_bind(f.troops_gen)
                .push_bind(f.troops_sent_net)
                .push_bind(f.troops_sent_qual)
                .push_bind(f.troops_recv)
                .push_bind(f.gold_gen)
                .push_bind(f.gold_sent_net)
                .push_bind(f.gold_sent_qual)
                .push_bind(f.gold_recv)
                .push_bind(f.allied_rail_gold)
                .push_bind(f.allied_trade_gold)
                .push_bind(f.nation_kills_milli)
                .push_bind(f.nation_spawnkills_milli)
                .push_bind(f.bot_kills)
                .push_bind(f.nation_troops_killed)
                .push_bind(f.tank_score)
                .push_bind(f.enemy_assets)
                .push_bind(f.naval_denial)
                .push_bind(f.warships_built)
                .push_bind(f.warship_effectiveness)
                .push_bind(f.net_enemy_nuke_dmg)
                .push_bind(f.sams_teammate)
                .push_bind(f.units_built)
                .push_bind(f.structures_fed_milli)
                .push_bind(f.peak_tiles)
                .push_bind(f.active_ticks)
                .push_bind(f.unbordered_cap_ticks)
                .push_bind(f.unbordered_regen_waste)
                .push_bind(f.killed_at)
                .push_bind(f.betrayals);
        });
        qb.build().execute(&mut **tx).await?;
    }
    Ok(resolved.len())
}

pub async fn submit_replay_results(
    pool: &SqlitePool,
    mut req: WorkerSubmitRequest,
) -> Result<WorkerSubmitResponse, sqlx::Error> {
    if req.results.is_empty() {
        return Ok(WorkerSubmitResponse {
            accepted: 0,
            skipped: 0,
            feature_rows: 0,
        });
    }

    // Checking, deriving and compressing is CPU work: do it before taking the write lock.
    let submitted = std::mem::take(&mut req.results);
    let mut maps: HashMap<String, String> = HashMap::with_capacity(submitted.len());
    for item in &submitted {
        let map: Option<String> =
            sqlx::query_scalar("SELECT map FROM matches WHERE external_id = ?1")
                .bind(&item.game_id)
                .fetch_optional(pool)
                .await?;
        maps.insert(item.game_id.clone(), map.unwrap_or_default());
    }
    let results: Vec<PreparedResult> = tokio::task::spawn_blocking(move || {
        submitted
            .into_iter()
            .map(|item| {
                let map = maps.get(&item.game_id).map_or("", String::as_str);
                prepare_result(item, map)
            })
            .collect()
    })
    .await
    .map_err(|e| sqlx::Error::Protocol(format!("submit worker failed: {e}")))?;

    let worker_id = sanitize_label(&req.worker_id, "worker");
    let now_iso = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut tx = begin_write(pool).await?;

    let mut public_ids: Vec<&str> = results
        .iter()
        .filter_map(|r| r.verified.as_ref())
        .flat_map(|v| v.derived.features.iter().map(|f| f.external_id.as_str()))
        .collect();
    public_ids.sort_unstable();
    public_ids.dedup();
    let ids = player_ids_by_public_id(&mut tx, &public_ids).await?;

    let mut accepted = 0usize;
    let mut skipped = 0usize;
    let mut feature_rows = 0usize;
    let mut verified_inc = 0_i64;
    let mut desync_inc = 0_i64;
    let mut failed_inc = 0_i64;
    let mut unsupported_inc = 0_i64;
    let mut finished_game_ids: Vec<&str> = Vec::with_capacity(results.len());

    for item in &results {
        let derived = item.verified.as_ref().map(|v| &v.derived);
        let res = sqlx::query(
            "UPDATE matches
             SET telemetry_status = CASE
                     WHEN ?1 = 'failed' AND telemetry_attempts + 1 < ?6 THEN 'pending'
                     WHEN ?1 = 'desync' AND telemetry_attempts + 1 < ?7 THEN 'pending'
                     ELSE ?1 END,
                 spawn_phase_end = COALESCE(?2, spawn_phase_end),
                 garbage_time_tick = COALESCE(?3, garbage_time_tick),
                 telemetry_error = ?4,
                 telemetry_attempts = telemetry_attempts + 1,
                 telemetry_ver = ?8
             WHERE external_id = ?5
               AND telemetry_status IN ('pending', 'failed')",
        )
        .bind(item.status)
        .bind(derived.map(|d| d.spawn_phase_end))
        .bind(derived.map(|d| d.garbage_time_tick))
        .bind(&item.error)
        .bind(&item.game_id)
        .bind(MAX_FAILED_ATTEMPTS)
        .bind(MAX_DESYNC_ATTEMPTS)
        .bind(TELEMETRY_VERSION)
        .execute(&mut *tx)
        .await?;

        finished_game_ids.push(item.game_id.as_str());

        if res.rows_affected() == 0 {
            skipped += 1;
            continue;
        }
        accepted += 1;
        match item.status {
            "verified" => verified_inc += 1,
            "desync" => desync_inc += 1,
            "unsupported" => unsupported_inc += 1,
            _ => failed_inc += 1,
        }

        if let Some(v) = &item.verified {
            feature_rows +=
                store_match_features(&mut tx, &item.game_id, &v.derived.features, &ids).await?;
            sqlx::query("DELETE FROM facts.player_facts WHERE game_id = ?1")
                .bind(&item.game_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT OR REPLACE INTO facts.match_facts (game_id, version, data) VALUES (?1, ?2, ?3)",
            )
            .bind(&item.game_id)
            .bind(TELEMETRY_VERSION)
            .bind(&v.match_blob)
            .execute(&mut *tx)
            .await?;
            for (public_id, blob) in &v.player_blobs {
                sqlx::query(
                    "INSERT INTO facts.player_facts (game_id, public_id, data) VALUES (?1, ?2, ?3)",
                )
                .bind(&item.game_id)
                .bind(public_id)
                .bind(blob)
                .execute(&mut *tx)
                .await?;
            }
        }
    }

    for chunk in finished_game_ids.chunks(200) {
        let mut qb = QueryBuilder::<Sqlite>::new("DELETE FROM replay_leases WHERE game_id IN (");
        let mut sep = qb.separated(", ");
        for gid in chunk {
            sep.push_bind(*gid);
        }
        sep.push_unseparated(")");
        qb.build().execute(&mut *tx).await?;
    }

    let live_leases: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM replay_leases WHERE worker_id = ?1")
            .bind(&worker_id)
            .fetch_one(&mut *tx)
            .await?;

    sqlx::query(
        "UPDATE replay_workers
         SET verified_count = verified_count + ?1,
             desync_count = desync_count + ?2,
             failed_count = failed_count + ?3,
             unsupported_count = unsupported_count + ?4,
             active_leases = ?5,
             matches_per_min = COALESCE(?6, matches_per_min),
             last_heartbeat_at = ?7
         WHERE worker_id = ?8",
    )
    .bind(verified_inc)
    .bind(desync_inc)
    .bind(failed_inc)
    .bind(unsupported_inc)
    .bind(live_leases)
    .bind(req.matches_per_min.filter(|v| v.is_finite() && *v >= 0.0))
    .bind(&now_iso)
    .bind(&worker_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(WorkerSubmitResponse {
        accepted,
        skipped,
        feature_rows,
    })
}

/// Rate every verified match that is still `Pending`, oldest first. Only the players of these
/// matches change. A match that cannot be rated now stays `Pending` until the nightly recount.
pub async fn rate_verified_matches(
    pool: &SqlitePool,
    cfg: &WeightsConfig,
) -> Result<usize, sqlx::Error> {
    let waiting: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM matches
         WHERE telemetry_status = 'verified' AND rating_swing = ?1
         ORDER BY started_at ASC, external_id ASC LIMIT 200",
    )
    .bind(elo_v2::PENDING_SWING)
    .fetch_all(pool)
    .await?;
    let mut rated = 0;
    for match_id in waiting {
        match rate_verified_match(pool, match_id, cfg).await {
            Ok(true) => rated += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!(match_id, %error, "could not rate a verified match yet"),
        }
    }
    Ok(rated)
}

async fn rate_verified_match(
    pool: &SqlitePool,
    match_id: i64,
    cfg: &WeightsConfig,
) -> Result<bool, sqlx::Error> {
    let mut tx = begin_write(pool).await?;
    // Checked again under the write lock, so a match never counts twice.
    let row: Option<(Option<String>, String)> = sqlx::query_as(
        "SELECT openfront_numeric_id, raw_json FROM matches
         WHERE id = ?1 AND telemetry_status = 'verified' AND rating_swing = ?2",
    )
    .bind(match_id)
    .bind(elo_v2::PENDING_SWING)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((numeric_id, raw_json)) = row else {
        return Ok(false);
    };
    let Ok(mut parsed) = openfront::parse_game_detail(&raw_json, None) else {
        return Ok(false);
    };
    parsed.openfront_numeric_id = numeric_id;
    apply_match_in_tx(&mut tx, &parsed, Some(match_id), cfg).await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn release_replay_leases(
    pool: &SqlitePool,
    req: &WorkerReleaseRequest,
) -> Result<WorkerReleaseResponse, sqlx::Error> {
    let worker_id = sanitize_label(&req.worker_id, "worker");
    let now_iso = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut tx = begin_write(pool).await?;

    let released = if req.game_ids.is_empty() {
        sqlx::query("DELETE FROM replay_leases WHERE worker_id = ?1")
            .bind(&worker_id)
            .execute(&mut *tx)
            .await?
            .rows_affected() as i64
    } else {
        let mut total = 0_i64;
        for chunk in req.game_ids.chunks(200) {
            let mut qb =
                QueryBuilder::<Sqlite>::new("DELETE FROM replay_leases WHERE worker_id = ");
            qb.push_bind(&worker_id).push(" AND game_id IN (");
            let mut sep = qb.separated(", ");
            for gid in chunk {
                sep.push_bind(gid);
            }
            sep.push_unseparated(")");
            total += qb.build().execute(&mut *tx).await?.rows_affected() as i64;
        }
        total
    };

    let live_leases: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM replay_leases WHERE worker_id = ?1")
            .bind(&worker_id)
            .fetch_one(&mut *tx)
            .await?;

    let new_status = if req.mark_offline {
        "offline"
    } else {
        "paused"
    };
    sqlx::query(
        "UPDATE replay_workers
         SET status = ?1, active_leases = ?2, last_heartbeat_at = ?3
         WHERE worker_id = ?4",
    )
    .bind(new_status)
    .bind(live_leases)
    .bind(&now_iso)
    .bind(&worker_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(WorkerReleaseResponse { released })
}

pub async fn report_engine_commit_status(
    pool: &SqlitePool,
    req: &WorkerCommitStatusRequest,
) -> Result<(), sqlx::Error> {
    let commit = req.git_commit.trim();
    if commit.is_empty() {
        return Ok(());
    }
    let now_iso = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let status = match req.status.as_str() {
        "READY" => "READY",
        "BUILDING" => "BUILDING",
        "NEEDS_ADAPTER" => "NEEDS_ADAPTER",
        "PRUNED" => "PRUNED",
        _ => "PENDING",
    };
    let wt_path = if req.is_local_vm {
        req.worktree_path.as_deref()
    } else {
        None
    };
    let err_short = req
        .error
        .as_deref()
        .map(|s| s.trim().chars().take(240).collect::<String>());
    let fail_inc = if status == "NEEDS_ADAPTER" || req.error.is_some() {
        1_i64
    } else {
        0_i64
    };

    sqlx::query(
        "INSERT INTO engine_commits (git_commit, status, worktree_path, built_at, last_used, failure_count, last_error)
         VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6)
         ON CONFLICT(git_commit) DO UPDATE SET
            status = CASE
                WHEN excluded.status = 'READY' THEN 'READY'
                WHEN engine_commits.status = 'READY' AND excluded.status != 'PRUNED' THEN engine_commits.status
                WHEN excluded.status = 'NEEDS_ADAPTER' AND ?7 = 1 THEN 'NEEDS_ADAPTER'
                ELSE excluded.status
            END,
            worktree_path = COALESCE(excluded.worktree_path, engine_commits.worktree_path),
            built_at = CASE WHEN excluded.status = 'READY' THEN COALESCE(engine_commits.built_at, excluded.built_at) ELSE engine_commits.built_at END,
            last_used = excluded.last_used,
            failure_count = CASE WHEN excluded.status = 'READY' THEN 0 ELSE engine_commits.failure_count + excluded.failure_count END,
            last_error = CASE WHEN excluded.status = 'READY' THEN NULL ELSE COALESCE(excluded.last_error, engine_commits.last_error) END",
    )
    .bind(commit)
    .bind(status)
    .bind(wt_path)
    .bind(&now_iso)
    .bind(fail_inc)
    .bind(&err_short)
    .bind(if req.permanent { 1_i64 } else { 0_i64 })
    .execute(pool)
    .await?;

    Ok(())
}

pub async fn requeue_replay_matches(
    pool: &SqlitePool,
    req: &WorkerRequeueRequest,
) -> Result<WorkerRequeueResponse, sqlx::Error> {
    let allowed: Vec<&str> = req
        .statuses
        .iter()
        .filter_map(|s| match s.as_str() {
            "desync" => Some("desync"),
            "failed" => Some("failed"),
            "unsupported" => Some("unsupported"),
            _ => None,
        })
        .collect();
    if allowed.is_empty() {
        return Ok(WorkerRequeueResponse { requeued: 0 });
    }

    let mut tx = begin_write(pool).await?;
    let mut qb =
        QueryBuilder::<Sqlite>::new("SELECT external_id FROM matches WHERE telemetry_status IN (");
    let mut sep = qb.separated(", ");
    for s in &allowed {
        sep.push_bind(*s);
    }
    sep.push_unseparated(")");
    if let Some(commit) = req
        .git_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        qb.push(" AND git_commit = ").push_bind(commit);
    }
    if let Some(limit) = req.limit.filter(|l| *l > 0) {
        qb.push(" ORDER BY started_at DESC LIMIT ").push_bind(limit);
    }

    let rows = qb.build().fetch_all(&mut *tx).await?;
    let ids: Vec<String> = rows.into_iter().map(|r| r.get("external_id")).collect();
    let mut requeued = 0_i64;
    for chunk in ids.chunks(300) {
        let mut del = QueryBuilder::<Sqlite>::new("DELETE FROM replay_leases WHERE game_id IN (");
        let mut dsep = del.separated(", ");
        for id in chunk {
            dsep.push_bind(id);
        }
        dsep.push_unseparated(")");
        del.build().execute(&mut *tx).await?;

        let mut upd = QueryBuilder::<Sqlite>::new(
            "UPDATE matches SET telemetry_status = 'pending', telemetry_error = NULL, telemetry_attempts = 0 WHERE external_id IN (",
        );
        let mut usep = upd.separated(", ");
        for id in chunk {
            usep.push_bind(id);
        }
        usep.push_unseparated(")");
        requeued += upd.build().execute(&mut *tx).await?.rows_affected() as i64;
    }

    tx.commit().await?;
    Ok(WorkerRequeueResponse { requeued })
}

/// Send every match recorded before telemetry v3 back to the queue. Its old feature rows stay until
/// a new result replaces them, but they no longer count. Run after a backup.
pub async fn requeue_outdated_matches(pool: &SqlitePool) -> Result<i64, sqlx::Error> {
    let outdated: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM matches
         WHERE telemetry_ver < ?1 AND telemetry_status != 'pending'
           AND git_commit IS NOT NULL AND git_commit != ''",
    )
    .bind(TELEMETRY_VERSION)
    .fetch_all(pool)
    .await?;
    // Small batches, so a running server never waits long for the write lock.
    let mut requeued = 0_i64;
    for chunk in outdated.chunks(100) {
        let mut qb = QueryBuilder::<Sqlite>::new(
            "UPDATE matches
             SET telemetry_status = 'pending', telemetry_error = NULL, telemetry_attempts = 0
             WHERE telemetry_ver < ",
        );
        qb.push_bind(TELEMETRY_VERSION).push(" AND id IN (");
        let mut ids = qb.separated(", ");
        for id in chunk {
            ids.push_bind(*id);
        }
        ids.push_unseparated(")");
        requeued += qb.build().execute(pool).await?.rows_affected() as i64;
    }

    let mut tx = begin_write(pool).await?;
    // Verdicts of older builders can be wrong; the current one decides again.
    sqlx::query(
        "UPDATE engine_commits SET status = 'PENDING', failure_count = 0, last_error = NULL
         WHERE status = 'NEEDS_ADAPTER'",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM replay_leases")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(requeued)
}

/// Recompute feature rows from the stored facts, after a formula change. `only` limits it to
/// those matches; empty means all of them.
pub async fn rederive_features(
    pool: &SqlitePool,
    only: &[String],
) -> Result<(usize, usize), sqlx::Error> {
    let mut games: Vec<(String, String)> = sqlx::query_as(
        "SELECT mf.game_id, m.map FROM facts.match_facts mf
         JOIN matches m ON m.external_id = mf.game_id
         WHERE m.telemetry_status = 'verified' ORDER BY mf.game_id",
    )
    .fetch_all(pool)
    .await?;
    if !only.is_empty() {
        games.retain(|(g, _)| only.contains(g));
    }
    let decode = |e: String| sqlx::Error::Decode(e.into());
    let (mut matches, mut rows) = (0usize, 0usize);
    for chunk in games.chunks(50) {
        let mut tx = begin_write(pool).await?;
        for (game_id, map) in chunk {
            let blob: Vec<u8> =
                sqlx::query_scalar("SELECT data FROM facts.match_facts WHERE game_id = ?1")
                    .bind(game_id)
                    .fetch_one(&mut *tx)
                    .await?;
            let mut facts: MatchFacts =
                replay_facts::unpack(&blob).map_err(|e| decode(format!("{game_id}: {e}")))?;
            for r in
                sqlx::query("SELECT public_id, data FROM facts.player_facts WHERE game_id = ?1")
                    .bind(game_id)
                    .fetch_all(&mut *tx)
                    .await?
            {
                let mut p: PlayerFacts = replay_facts::unpack(&r.get::<Vec<u8>, _>("data"))
                    .map_err(|e| decode(format!("{game_id}: {e}")))?;
                p.public_id = r.get("public_id");
                facts.players.push(p);
            }
            facts.players.sort_by_key(|p| p.i);
            let derived =
                replay_facts::derive(&facts, map).map_err(|e| decode(format!("{game_id}: {e}")))?;
            let public_ids: Vec<&str> = derived
                .features
                .iter()
                .map(|f| f.external_id.as_str())
                .collect();
            let ids = player_ids_by_public_id(&mut tx, &public_ids).await?;
            rows += store_match_features(&mut tx, game_id, &derived.features, &ids).await?;
            sqlx::query(
                "UPDATE matches SET spawn_phase_end = ?1, garbage_time_tick = ?2 WHERE external_id = ?3",
            )
            .bind(derived.spawn_phase_end)
            .bind(derived.garbage_time_tick)
            .bind(game_id)
            .execute(&mut *tx)
            .await?;
            matches += 1;
        }
        tx.commit().await?;
    }
    Ok((matches, rows))
}

pub async fn health_stats(pool: &SqlitePool) -> HealthStats {
    let counts = sqlx::query(
        "SELECT
            (SELECT COUNT(*) FROM players) AS players_cnt,
            (SELECT COUNT(*) FROM nations WHERE active_players > 0) AS nations_cnt,
            (SELECT COUNT(*) FROM ai_nations WHERE games_played > 0) AS ai_nations_cnt,
            (SELECT COUNT(*) FROM matches) AS matches_cnt,
            (SELECT COUNT(*) FROM matches WHERE telemetry_status = 'verified') AS verified_cnt,
            (SELECT COUNT(*) FROM matches WHERE telemetry_status = 'desync') AS desync_cnt,
            (SELECT COUNT(*) FROM matches WHERE telemetry_status IN ('verified', 'desync', 'failed')) AS processed_cnt",
    )
    .fetch_one(pool)
    .await;

    match counts {
        Ok(row) => {
            let last_sync_at = get_sync_state(pool, "last_sync_at").await.ok().flatten();
            let backfill_cursor = get_sync_state(pool, "backfill_cursor").await.ok().flatten();
            let ingest_mode = get_sync_state(pool, "ingest_mode")
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| "idle".to_string());

            let matches_cnt: i64 = row.get("matches_cnt");
            let verified_cnt: i64 = row.get("verified_cnt");
            let desync_cnt: i64 = row.get("desync_cnt");
            let processed_cnt: i64 = row.get("processed_cnt");
            let telemetry_coverage_pct = if matches_cnt > 0 {
                elo_v2::round2(verified_cnt as f64 * 100.0 / matches_cnt as f64)
            } else {
                0.0
            };
            let desync_rate_pct = if processed_cnt > 0 {
                elo_v2::round2(desync_cnt as f64 * 100.0 / processed_cnt as f64)
            } else {
                0.0
            };

            let engine_commits = sqlx::query(
                "SELECT git_commit, status, built_at, last_used
                 FROM engine_commits
                 ORDER BY COALESCE(last_used, built_at) DESC
                 LIMIT 20",
            )
            .fetch_all(pool)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| EngineCommitStatus {
                git_commit: r.get("git_commit"),
                status: r.get("status"),
                built_at: r.get("built_at"),
                last_used: r.get("last_used"),
            })
            .collect();

            let latest_day: Option<String> =
                sqlx::query_scalar("SELECT MAX(match_day) FROM lobby_difficulty_daily")
                    .fetch_optional(pool)
                    .await
                    .ok()
                    .flatten();
            let lobby_difficulty_daily = if let Some(day) = latest_day {
                sqlx::query(
                    "SELECT match_day, difficulty, size_bucket, offset, sample_games, win_rate
                     FROM lobby_difficulty_daily
                     WHERE match_day = ?1
                     ORDER BY difficulty ASC, size_bucket ASC",
                )
                .bind(day)
                .fetch_all(pool)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|r| DailyLobbyOffsetRow {
                    match_day: r.get("match_day"),
                    difficulty: r.get("difficulty"),
                    size_bucket: r.get("size_bucket"),
                    offset: r.get("offset"),
                    sample_games: r.get("sample_games"),
                    win_rate: r.get("win_rate"),
                })
                .collect()
            } else {
                Vec::new()
            };

            HealthStats {
                db_ok: true,
                ingest_mode,
                last_sync_at,
                backfill_cursor,
                tracked_players: row.get("players_cnt"),
                tracked_nations: row.get("nations_cnt"),
                tracked_ai_nations: row.get("ai_nations_cnt"),
                tracked_matches: matches_cnt,
                telemetry_coverage_pct,
                desync_rate_pct,
                engine_commits,
                lobby_difficulty_daily,
            }
        }
        Err(_) => HealthStats {
            db_ok: false,
            ingest_mode: "error".to_string(),
            last_sync_at: None,
            backfill_cursor: None,
            tracked_players: 0,
            tracked_nations: 0,
            tracked_ai_nations: 0,
            tracked_matches: 0,
            telemetry_coverage_pct: 0.0,
            desync_rate_pct: 0.0,
            engine_commits: Vec::new(),
            lobby_difficulty_daily: Vec::new(),
        },
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerRow {
    pub id: i64,
    pub external_id: String,
    pub rank: i64,
    pub name: String,
    pub nation: String,
    pub tier: &'static str,
    pub rating: f64,
    pub rd: f64,
    pub delta: f64,
    pub wins: i64,
    pub losses: i64,
    pub games_played: i64,
    pub win_rate: f64,
    pub streak: String,
    pub region: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayersPage {
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
    pub elo_version: &'static str,
    pub last_sync_at: Option<String>,
    pub items: Vec<PlayerRow>,
}

#[derive(Debug, Clone, Default)]
pub struct PlayersFilter {
    pub region: Option<String>,
    pub q: Option<String>,
    pub ids: Option<Vec<String>>,
    pub sort: Option<String>,
    pub dir: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

pub async fn list_players(
    pool: &SqlitePool,
    f: &PlayersFilter,
) -> Result<PlayersPage, sqlx::Error> {
    let region = f
        .region
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("ALL"));
    let search = normalized_search(f.q.as_deref()).map(|s| like_contains_pattern(&s));
    let id_list = normalized_id_list(f.ids.as_deref());
    if matches!(&id_list, Some(list) if list.is_empty()) {
        return Ok(PlayersPage {
            total: 0,
            limit: f.limit,
            offset: f.offset,
            elo_version: elo::active_elo_version(),
            last_sync_at: get_sync_state(pool, "last_sync_at").await.ok().flatten(),
            items: Vec::new(),
        });
    }

    let dir_sql = match f.dir.as_deref().map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("asc") => "ASC",
        Some("desc") => "DESC",
        _ => match f.sort.as_deref() {
            Some("rank") | Some("name") | Some("handle") => "ASC",
            _ => "DESC",
        },
    };

    let order_sql = match f.sort.as_deref() {
        Some("rank") => format!("r.rank {dir_sql}"),
        Some("name") | Some("handle") => format!("r.handle COLLATE NOCASE {dir_sql}, r.rank ASC"),
        Some("nation") => {
            format!("COALESCE(r.nation_name, 'ZZZ') COLLATE NOCASE {dir_sql}, r.rank ASC")
        }
        Some("delta") => format!("r.last_delta {dir_sql}, r.rank ASC"),
        Some("winRate") | Some("win_rate") => {
            format!("r.win_rate {dir_sql}, r.games_played DESC, r.rank ASC")
        }
        Some("wins") => format!("r.wins {dir_sql}, r.rank ASC"),
        Some("games") => format!("r.games_played {dir_sql}, r.rank ASC"),
        _ => format!("r.rating {dir_sql}, r.wins DESC, r.id ASC"),
    };

    // Hiding changes names, not the number of players, so a plain count skips the masked view.
    let mut count_qb = QueryBuilder::<Sqlite>::new(if search.is_some() || id_list.is_some() {
        "SELECT COUNT(*) FROM public_players p LEFT JOIN nations n ON n.id = p.nation_id WHERE 1=1"
    } else {
        "SELECT COUNT(*) FROM players p WHERE 1=1"
    });
    if let Some(reg) = region {
        count_qb.push(" AND p.region = ").push_bind(reg);
    }
    if let Some(ref pat) = search {
        count_qb
            .push(" AND (p.handle LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\' OR p.external_id LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\' OR COALESCE(n.name, '') LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\')");
    }
    if let Some(ref ids) = id_list {
        count_qb.push(" AND p.external_id IN (");
        let mut sep = count_qb.separated(", ");
        for id in ids {
            sep.push_bind(id.clone());
        }
        sep.push_unseparated(")");
    }
    let total: i64 = count_qb.build_query_scalar().fetch_one(pool).await?;

    let mut qb = QueryBuilder::<Sqlite>::new(
        "WITH ranked AS (
            SELECT
                p.id, p.external_id, p.handle, p.region, p.rating, p.rd, p.last_delta,
                p.wins, p.losses, p.streak, p.games_played, p.updated_at,
                n.name AS nation_name,
                CASE WHEN p.games_played > 0 THEN (CAST(p.wins AS REAL) * 100.0 / p.games_played) ELSE 0.0 END AS win_rate,
                ROW_NUMBER() OVER (ORDER BY p.rating DESC, p.wins DESC, p.id ASC) AS rank
            FROM public_players p
            LEFT JOIN nations n ON n.id = p.nation_id
        )
        SELECT id, external_id, rank, handle, nation_name, rating, rd, last_delta,
               wins, losses, streak, games_played, win_rate, region, updated_at
        FROM ranked r WHERE 1=1",
    );
    if let Some(reg) = region {
        qb.push(" AND r.region = ").push_bind(reg);
    }
    if let Some(ref pat) = search {
        qb.push(" AND (r.handle LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\' OR r.external_id LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\' OR COALESCE(r.nation_name, '') LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\')");
    }
    if let Some(ref ids) = id_list {
        qb.push(" AND r.external_id IN (");
        let mut sep = qb.separated(", ");
        for id in ids {
            sep.push_bind(id.clone());
        }
        sep.push_unseparated(")");
    }
    qb.push(" ORDER BY ").push(order_sql);
    qb.push(" LIMIT ")
        .push_bind(f.limit)
        .push(" OFFSET ")
        .push_bind(f.offset);

    let rows = qb.build().fetch_all(pool).await?;
    let items = rows
        .into_iter()
        .map(|r| {
            let rating: f64 = r.get("rating");
            let streak_num: i64 = r.get("streak");
            let win_rate_raw: f64 = r.get("win_rate");
            let external_id: String = r.get("external_id");
            PlayerRow {
                id: accounts::public_row_id(&external_id, r.get("id")),
                external_id,
                rank: r.get("rank"),
                name: r.get("handle"),
                nation: r
                    .get::<Option<String>, _>("nation_name")
                    .unwrap_or_else(|| "Independent".to_string()),
                tier: elo::rating_tier(rating),
                rating,
                rd: r.get("rd"),
                delta: r.get("last_delta"),
                wins: r.get("wins"),
                losses: r.get("losses"),
                games_played: r.get("games_played"),
                win_rate: (win_rate_raw * 10.0).round() / 10.0,
                streak: elo::format_streak(streak_num),
                region: r.get("region"),
                updated_at: r.get("updated_at"),
            }
        })
        .collect();

    let last_sync_at = get_sync_state(pool, "last_sync_at").await.ok().flatten();

    Ok(PlayersPage {
        total,
        limit: f.limit,
        offset: f.offset,
        elo_version: elo::active_elo_version(),
        last_sync_at,
        items,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerMatchEntry {
    pub match_id: i64,
    pub external_id: String,
    pub map: String,
    pub mode: String,
    pub difficulty: String,
    pub elo_mode: String,
    pub lobby_offset: f64,
    pub won: bool,
    pub placement: i64,
    pub rating_before: f64,
    pub rating_after: f64,
    pub delta: f64,
    pub duration_secs: i64,
    pub ended_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerRoleBadge {
    pub role: String,
    pub label: String,
    pub rank: i64,
    pub rating: f64,
    pub games_played: i64,
}

/// Most rating points one profile returns: a whole career for nearly everyone.
const RATING_HISTORY_LIMIT: i64 = 2_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RatingPoint {
    pub match_id: i64,
    pub rating: f64,
    pub delta: f64,
    pub recorded_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerDetailResponse {
    pub player: PlayerRow,
    pub elo_version: &'static str,
    pub role_badges: Vec<PlayerRoleBadge>,
    pub recent_matches: Vec<PlayerMatchEntry>,
    pub rating_history: Vec<RatingPoint>,
}

/// Public profile. Hidden players are found by their alias and shown without name and clan.
pub async fn get_player_detail(
    pool: &SqlitePool,
    id: &str,
) -> Result<Option<PlayerDetailResponse>, sqlx::Error> {
    match accounts::resolve_public_player(pool, id).await? {
        Some(row_id) => player_detail(pool, "public_players", row_id).await,
        None => Ok(None),
    }
}

/// The player's own page: real name and clan, also in anonymous mode.
pub async fn own_player_detail(
    pool: &SqlitePool,
    row_id: i64,
) -> Result<Option<PlayerDetailResponse>, sqlx::Error> {
    player_detail(pool, "players", row_id).await
}

async fn player_detail(
    pool: &SqlitePool,
    source: &'static str,
    row_id: i64,
) -> Result<Option<PlayerDetailResponse>, sqlx::Error> {
    // Rank is computed only for the requested player (rows ahead of it in the
    // global order, using idx_players_rating) instead of numbering every player.
    let row = sqlx::query(&format!(
        "WITH target AS (
            SELECT
                p.id, p.external_id, p.handle, p.region, p.rating, p.rd, p.last_delta,
                p.wins, p.losses, p.streak, p.games_played, p.updated_at,
                n.name AS nation_name,
                CASE WHEN p.games_played > 0 THEN (CAST(p.wins AS REAL) * 100.0 / p.games_played) ELSE 0.0 END AS win_rate
            FROM {source} p
            LEFT JOIN nations n ON n.id = p.nation_id
            WHERE p.id = ?1
        )
        SELECT p.id, p.external_id, p.handle, p.nation_name, p.rating, p.rd, p.last_delta,
               p.wins, p.losses, p.streak, p.games_played, p.win_rate, p.region, p.updated_at,
               (1 + (SELECT COUNT(*) FROM players q
                      WHERE q.rating > p.rating
                         OR (q.rating = p.rating AND (q.wins > p.wins
                             OR (q.wins = p.wins AND q.id < p.id))))) AS rank
        FROM target p"
    ))
    .bind(row_id)
    .fetch_optional(pool)
    .await?;

    let Some(r) = row else {
        return Ok(None);
    };

    let pid: i64 = r.get("id");
    let rating: f64 = r.get("rating");
    let streak_num: i64 = r.get("streak");
    let win_rate_raw: f64 = r.get("win_rate");
    let external_id: String = r.get("external_id");
    let player = PlayerRow {
        id: accounts::public_row_id(&external_id, pid),
        external_id,
        rank: r.get("rank"),
        name: r.get("handle"),
        nation: r
            .get::<Option<String>, _>("nation_name")
            .unwrap_or_else(|| "Independent".to_string()),
        tier: elo::rating_tier(rating),
        rating,
        rd: r.get("rd"),
        delta: r.get("last_delta"),
        wins: r.get("wins"),
        losses: r.get("losses"),
        games_played: r.get("games_played"),
        win_rate: (win_rate_raw * 10.0).round() / 10.0,
        streak: elo::format_streak(streak_num),
        region: r.get("region"),
        updated_at: r.get("updated_at"),
    };

    let match_rows = sqlx::query(
        "SELECT m.id AS match_id, m.external_id, m.map, m.mode, m.difficulty,
                COALESCE(m.elo_mode, 'lite') AS elo_mode,
                COALESCE(m.lobby_offset, 0.0) AS lobby_offset,
                mp.won, mp.placement, mp.rating_before, mp.rating_after, mp.delta,
                m.duration_secs, m.ended_at
         FROM match_participants mp
         JOIN matches m ON m.id = mp.match_id
         WHERE mp.player_id = ?1
         ORDER BY m.ended_at DESC, m.id DESC
         LIMIT 25",
    )
    .bind(pid)
    .fetch_all(pool)
    .await?;

    let recent_matches = match_rows
        .into_iter()
        .map(|mr| PlayerMatchEntry {
            match_id: mr.get("match_id"),
            external_id: mr.get("external_id"),
            map: mr.get("map"),
            mode: mr.get("mode"),
            difficulty: mr.get("difficulty"),
            elo_mode: mr.get("elo_mode"),
            lobby_offset: mr.get("lobby_offset"),
            won: mr.get::<i64, _>("won") != 0,
            placement: mr.get("placement"),
            rating_before: mr.get("rating_before"),
            rating_after: mr.get("rating_after"),
            delta: mr.get("delta"),
            duration_secs: mr.get("duration_secs"),
            ended_at: mr.get("ended_at"),
        })
        .collect();

    let badge_rows = sqlx::query(
        "WITH ranked AS (
            SELECT role, player_id, rating, games_played,
                   ROW_NUMBER() OVER (PARTITION BY role ORDER BY rating DESC, games_played DESC, player_id ASC) AS rank
            FROM role_ladders
        )
        SELECT role, rank, rating, games_played
        FROM ranked
        WHERE player_id = ?1
        ORDER BY rating DESC",
    )
    .bind(pid)
    .fetch_all(pool)
    .await?;

    let role_badges = badge_rows
        .into_iter()
        .map(|br| {
            let role: String = br.get("role");
            let label = match role.as_str() {
                "slayer" => "Slayer",
                "feeder" => "Feeder",
                "rail-eco" => "Rail/Eco",
                _ => "Specialist",
            }
            .to_string();
            PlayerRoleBadge {
                role,
                label,
                rank: br.get("rank"),
                rating: br.get("rating"),
                games_played: br.get("games_played"),
            }
        })
        .collect();

    // Newest points first, so that the limit drops the oldest ones. `id` is the order in which
    // ratings were applied; `recorded_at` (match end) is not, because matches can overlap.
    let history_rows = sqlx::query(
        "SELECT match_id, rating, delta, recorded_at
         FROM rating_history
         WHERE player_id = ?1
         ORDER BY id DESC
         LIMIT ?2",
    )
    .bind(pid)
    .bind(RATING_HISTORY_LIMIT)
    .fetch_all(pool)
    .await?;

    let rating_history = history_rows
        .into_iter()
        .rev()
        .map(|hr| RatingPoint {
            match_id: hr.get("match_id"),
            rating: hr.get("rating"),
            delta: hr.get("delta"),
            recorded_at: hr.get("recorded_at"),
        })
        .collect();

    Ok(Some(PlayerDetailResponse {
        player,
        elo_version: elo_v2::active_elo_version(),
        role_badges,
        recent_matches,
        rating_history,
    }))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleLeaderboardRow {
    pub id: i64,
    pub external_id: String,
    pub rank: i64,
    pub name: String,
    pub nation: String,
    pub tier: &'static str,
    pub rating: f64,
    pub games_played: i64,
    pub avg_role_score: f64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleLeaderboardPage {
    pub role: String,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
    pub elo_version: &'static str,
    pub last_sync_at: Option<String>,
    pub items: Vec<RoleLeaderboardRow>,
}

pub async fn list_role_leaderboard(
    pool: &SqlitePool,
    role: &str,
    q: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<RoleLeaderboardPage, sqlx::Error> {
    let search = normalized_search(q).map(|s| like_contains_pattern(&s));

    let mut count_qb = QueryBuilder::<Sqlite>::new(
        "SELECT COUNT(*) FROM role_ladders rl
         JOIN public_players p ON p.id = rl.player_id
         LEFT JOIN nations n ON n.id = p.nation_id
         WHERE rl.role = ",
    );
    count_qb.push_bind(role);
    if let Some(ref pat) = search {
        count_qb
            .push(" AND (p.handle LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\' OR p.external_id LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\' OR COALESCE(n.name, '') LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\')");
    }
    let total: i64 = count_qb.build_query_scalar().fetch_one(pool).await?;

    let mut qb = QueryBuilder::<Sqlite>::new(
        "WITH ranked AS (
            SELECT
                p.id, p.external_id, p.handle, n.name AS nation_name,
                rl.rating, rl.games_played, rl.avg_role_score, rl.updated_at,
                ROW_NUMBER() OVER (ORDER BY rl.rating DESC, rl.games_played DESC, p.id ASC) AS rank
            FROM role_ladders rl
            JOIN public_players p ON p.id = rl.player_id
            LEFT JOIN nations n ON n.id = p.nation_id
            WHERE rl.role = ",
    );
    qb.push_bind(role);
    qb.push(
        "
        )
        SELECT id, external_id, rank, handle, nation_name, rating, games_played, avg_role_score, updated_at
        FROM ranked WHERE 1=1",
    );
    if let Some(ref pat) = search {
        qb.push(" AND (handle LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\' OR external_id LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\' OR COALESCE(nation_name, '') LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\')");
    }
    qb.push(" ORDER BY rank ASC LIMIT ")
        .push_bind(limit)
        .push(" OFFSET ")
        .push_bind(offset);

    let rows = qb.build().fetch_all(pool).await?;
    let items = rows
        .into_iter()
        .map(|r| {
            let rating: f64 = r.get("rating");
            let external_id: String = r.get("external_id");
            RoleLeaderboardRow {
                id: accounts::public_row_id(&external_id, r.get("id")),
                external_id,
                rank: r.get("rank"),
                name: r.get("handle"),
                nation: r
                    .get::<Option<String>, _>("nation_name")
                    .unwrap_or_else(|| "Independent".to_string()),
                tier: elo::rating_tier(rating),
                rating,
                games_played: r.get("games_played"),
                avg_role_score: r.get("avg_role_score"),
                updated_at: r.get("updated_at"),
            }
        })
        .collect();

    let last_sync_at = get_sync_state(pool, "last_sync_at").await.ok().flatten();
    Ok(RoleLeaderboardPage {
        role: role.to_string(),
        total,
        limit,
        offset,
        elo_version: elo_v2::active_elo_version(),
        last_sync_at,
        items,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClanRow {
    pub id: i64,
    /// Global ranked position, or `None` for clans below `MIN_CLAN_PLAYERS`.
    pub rank: Option<i64>,
    pub is_ranked: bool,
    pub name: String,
    pub tag: String,
    pub avg_rating: f64,
    pub delta: f64,
    /// Members whose last rated match is inside the `CLAN_ACTIVE_DAYS` window.
    pub active_players: i64,
    /// All players currently attached to this clan tag (any time).
    pub members: i64,
    pub wins: i64,
    pub losses: i64,
    pub win_rate: f64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClansPage {
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
    pub elo_version: &'static str,
    pub last_sync_at: Option<String>,
    /// Active-player threshold a clan needs to be ranked.
    pub min_clan_players: i64,
    /// Activity window in days (0 = all members count).
    pub clan_active_days: i64,
    pub items: Vec<ClanRow>,
}

#[derive(Debug, Clone, Default)]
pub struct ClansFilter {
    pub q: Option<String>,
    pub ids: Option<Vec<String>>,
    pub sort: Option<String>,
    pub dir: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

/// Escape SQLite `LIKE` wildcards (`%`, `_`) and the escape char itself so user
/// input matches literally inside `LIKE ? ESCAPE '\'`, then wrap in `%...%`.
pub fn like_contains_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('%');
    for c in raw.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// Trim a search query and drop it when empty / whitespace-only.
fn normalized_search(q: Option<&str>) -> Option<String> {
    q.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect())
}

/// Sanitize an optional ID filter list (capped at 50 entries).
fn normalized_id_list(raw: Option<&[String]>) -> Option<Vec<String>> {
    raw.map(|slice| {
        slice
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && s.len() <= 64)
            .take(50)
            .map(str::to_owned)
            .collect()
    })
}

/// ISO cutoff for "active" clan members (`""` = everyone counts).
fn clan_activity_cutoff(active_days: i64) -> String {
    if active_days <= 0 {
        return String::new();
    }
    (Utc::now() - chrono::Duration::days(active_days))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Push the clan CTEs:
/// - `clan_base`: every clan with `active_players` = members active since `cutoff`
///   and `members` = all attached players.
/// - `ranked_clans`: clans meeting `min_players`, with contiguous global ranks computed
///   BEFORE any search filter / pagination so ranks stay global.
fn push_clan_ctes(qb: &mut QueryBuilder<'_, Sqlite>, cutoff: &str, min_players: i64) {
    qb.push(
        "WITH recent AS (
            SELECT nation_id, COUNT(*) AS recent_players
            FROM players
            WHERE nation_id IS NOT NULL AND updated_at >= ",
    );
    qb.push_bind(cutoff.to_string());
    qb.push(
        "
            GROUP BY nation_id
        ),
        clan_base AS (
            SELECT
                c.id, c.name, c.tag, c.avg_rating, c.last_delta,
                COALESCE(r.recent_players, 0) AS active_players,
                c.active_players AS members,
                c.wins, c.losses, c.updated_at,
                CASE WHEN (c.wins + c.losses) > 0 THEN (CAST(c.wins AS REAL) * 100.0 / (c.wins + c.losses)) ELSE 0.0 END AS win_rate
            FROM nations c
            LEFT JOIN recent r ON r.nation_id = c.id
        ),
        ranked_clans AS (
            SELECT
                id, name, tag, avg_rating, last_delta, active_players, members,
                wins, losses, updated_at, win_rate,
                ROW_NUMBER() OVER (ORDER BY avg_rating DESC, wins DESC, id ASC) AS rank
            FROM clan_base
            WHERE active_players >= ",
    );
    qb.push_bind(min_players);
    qb.push("\n        )\n");
}

fn clan_row_from(r: &sqlx::sqlite::SqliteRow) -> ClanRow {
    let wr: f64 = r.get("win_rate");
    let rank: Option<i64> = r.get("rank");
    ClanRow {
        id: r.get("id"),
        rank,
        is_ranked: rank.is_some(),
        name: r.get("name"),
        tag: r.get("tag"),
        avg_rating: r.get("avg_rating"),
        delta: r.get("last_delta"),
        active_players: r.get("active_players"),
        members: r.get("members"),
        wins: r.get("wins"),
        losses: r.get("losses"),
        win_rate: (wr * 10.0).round() / 10.0,
        updated_at: r.get("updated_at"),
    }
}

/// Ranked Clan Elo leaderboard (human clans only), using `MIN_CLAN_PLAYERS` and
/// `CLAN_ACTIVE_DAYS` from config.
pub async fn list_clans(pool: &SqlitePool, f: &ClansFilter) -> Result<ClansPage, sqlx::Error> {
    let cfg = elo::active_config();
    let cutoff = clan_activity_cutoff(cfg.clan_active_days);
    let mut page = list_clans_with(pool, f, cfg.min_clan_players, &cutoff).await?;
    page.clan_active_days = cfg.clan_active_days;
    Ok(page)
}

/// [`list_clans`] with an explicit threshold and every member counted as active.
pub async fn list_clans_with_min(
    pool: &SqlitePool,
    f: &ClansFilter,
    min_clan_players: i64,
) -> Result<ClansPage, sqlx::Error> {
    list_clans_with(pool, f, min_clan_players, "").await
}

/// [`list_clans`] with an explicit threshold and activity cutoff (`""` = all members).
pub async fn list_clans_with(
    pool: &SqlitePool,
    f: &ClansFilter,
    min_clan_players: i64,
    active_cutoff: &str,
) -> Result<ClansPage, sqlx::Error> {
    let min_players = min_clan_players.max(1);
    let search = normalized_search(f.q.as_deref()).map(|s| like_contains_pattern(&s));
    let id_list = normalized_id_list(f.ids.as_deref()).map(|list| {
        list.into_iter()
            .map(|s| s.to_ascii_uppercase())
            .collect::<Vec<_>>()
    });
    if matches!(&id_list, Some(list) if list.is_empty()) {
        return Ok(ClansPage {
            total: 0,
            limit: f.limit,
            offset: f.offset,
            elo_version: elo::active_elo_version(),
            last_sync_at: get_sync_state(pool, "last_sync_at").await.ok().flatten(),
            min_clan_players: min_players,
            clan_active_days: 0,
            items: Vec::new(),
        });
    }

    let dir_sql = match f.dir.as_deref().map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("asc") => "ASC",
        Some("desc") => "DESC",
        _ => match f.sort.as_deref() {
            Some("rank") | Some("name") => "ASC",
            _ => "DESC",
        },
    };

    let order_sql = match f.sort.as_deref() {
        Some("rank") => format!("rank {dir_sql}"),
        Some("name") => format!("name COLLATE NOCASE {dir_sql}, rank ASC"),
        Some("delta") => format!("last_delta {dir_sql}, rank ASC"),
        Some("activePlayers") | Some("active_players") => {
            format!("active_players {dir_sql}, rank ASC")
        }
        Some("winRate") | Some("win_rate") => format!("win_rate {dir_sql}, wins DESC, rank ASC"),
        _ => format!("avg_rating {dir_sql}, wins DESC, id ASC"),
    };

    let mut count_qb = QueryBuilder::<Sqlite>::new("");
    push_clan_ctes(&mut count_qb, active_cutoff, min_players);
    count_qb.push("SELECT COUNT(*) FROM ranked_clans WHERE 1=1");
    if let Some(ref pat) = search {
        count_qb
            .push(" AND LOWER(tag) LIKE LOWER(")
            .push_bind(pat.clone())
            .push(") ESCAPE '\\'");
    }
    if let Some(ref ids) = id_list {
        count_qb.push(" AND UPPER(tag) IN (");
        let mut sep = count_qb.separated(", ");
        for id in ids {
            sep.push_bind(id.clone());
        }
        sep.push_unseparated(")");
    }
    let total: i64 = count_qb.build_query_scalar().fetch_one(pool).await?;

    let mut qb = QueryBuilder::<Sqlite>::new("");
    push_clan_ctes(&mut qb, active_cutoff, min_players);
    qb.push(
        "SELECT id, rank, name, tag, avg_rating, last_delta, active_players, members, wins, losses, win_rate, updated_at
        FROM ranked_clans WHERE 1=1",
    );
    if let Some(ref pat) = search {
        qb.push(" AND LOWER(tag) LIKE LOWER(")
            .push_bind(pat.clone())
            .push(") ESCAPE '\\'");
    }
    if let Some(ref ids) = id_list {
        qb.push(" AND UPPER(tag) IN (");
        let mut sep = qb.separated(", ");
        for id in ids {
            sep.push_bind(id.clone());
        }
        sep.push_unseparated(")");
    }
    qb.push(" ORDER BY ").push(order_sql);
    qb.push(" LIMIT ")
        .push_bind(f.limit)
        .push(" OFFSET ")
        .push_bind(f.offset);

    let rows = qb.build().fetch_all(pool).await?;
    let items = rows.iter().map(clan_row_from).collect();

    let last_sync_at = get_sync_state(pool, "last_sync_at").await.ok().flatten();

    Ok(ClansPage {
        total,
        limit: f.limit,
        offset: f.offset,
        elo_version: elo::active_elo_version(),
        last_sync_at,
        min_clan_players: min_players,
        clan_active_days: 0,
        items,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClanDetailResponse {
    pub clan: ClanRow,
    pub elo_version: &'static str,
    pub min_clan_players: i64,
    pub clan_active_days: i64,
    pub top_roster: Vec<PlayerRow>,
}

/// Clan detail by numeric id or tag. Clans below the ranked threshold still resolve
/// (with `rank: null`, `isRanked: false`) so clickable tags never dead-end in a 404.
pub async fn get_clan_detail(
    pool: &SqlitePool,
    id_or_tag: &str,
) -> Result<Option<ClanDetailResponse>, sqlx::Error> {
    let cfg = elo::active_config();
    let cutoff = clan_activity_cutoff(cfg.clan_active_days);
    let mut detail = get_clan_detail_with(pool, id_or_tag, cfg.min_clan_players, &cutoff).await?;
    if let Some(d) = detail.as_mut() {
        d.clan_active_days = cfg.clan_active_days;
    }
    Ok(detail)
}

/// [`get_clan_detail`] with an explicit threshold and every member counted as active.
pub async fn get_clan_detail_with_min(
    pool: &SqlitePool,
    id_or_tag: &str,
    min_clan_players: i64,
) -> Result<Option<ClanDetailResponse>, sqlx::Error> {
    get_clan_detail_with(pool, id_or_tag, min_clan_players, "").await
}

/// [`get_clan_detail`] with an explicit threshold and activity cutoff.
pub async fn get_clan_detail_with(
    pool: &SqlitePool,
    id_or_tag: &str,
    min_clan_players: i64,
    active_cutoff: &str,
) -> Result<Option<ClanDetailResponse>, sqlx::Error> {
    let min_players = min_clan_players.max(1);
    let parsed_id = id_or_tag.trim().parse::<i64>().ok();
    let upper = id_or_tag.trim().to_ascii_uppercase();

    let mut qb = QueryBuilder::<Sqlite>::new("");
    push_clan_ctes(&mut qb, active_cutoff, min_players);
    qb.push(
        "SELECT b.id, r.rank, b.name, b.tag, b.avg_rating, b.last_delta, b.active_players,
               b.members, b.wins, b.losses, b.updated_at, b.win_rate
        FROM clan_base b
        LEFT JOIN ranked_clans r ON r.id = b.id
        WHERE UPPER(b.tag) = ",
    );
    qb.push_bind(upper.clone());
    qb.push(" OR (");
    qb.push_bind(parsed_id);
    qb.push(" IS NOT NULL AND b.id = ");
    qb.push_bind(parsed_id);
    qb.push(") ORDER BY (UPPER(b.tag) = ");
    qb.push_bind(upper);
    qb.push(") DESC LIMIT 1");

    let row = qb.build().fetch_optional(pool).await?;
    let Some(r) = row else {
        return Ok(None);
    };

    let clan = clan_row_from(&r);
    let nid = clan.id;

    let roster_rows = sqlx::query(
        "WITH roster AS (
            SELECT
                p.id, p.external_id, p.handle, p.region, p.rating, p.rd, p.last_delta,
                p.wins, p.losses, p.streak, p.games_played, p.updated_at,
                CASE WHEN p.games_played > 0 THEN (CAST(p.wins AS REAL) * 100.0 / p.games_played) ELSE 0.0 END AS win_rate
            FROM public_players p
            WHERE p.nation_id = ?1
            ORDER BY p.rating DESC, p.wins DESC, p.id ASC
            LIMIT 25
        )
        SELECT p.id, p.external_id, p.handle, p.rating, p.rd, p.last_delta,
               p.wins, p.losses, p.streak, p.games_played, p.win_rate, p.region, p.updated_at,
               (1 + (SELECT COUNT(*) FROM players q
                      WHERE q.rating > p.rating
                         OR (q.rating = p.rating AND (q.wins > p.wins
                             OR (q.wins = p.wins AND q.id < p.id))))) AS rank
        FROM roster p
        ORDER BY p.rating DESC, p.wins DESC, p.id ASC",
    )
    .bind(nid)
    .fetch_all(pool)
    .await?;

    let top_roster = roster_rows
        .into_iter()
        .map(|pr| {
            let rating: f64 = pr.get("rating");
            let streak_num: i64 = pr.get("streak");
            let win_rate_raw: f64 = pr.get("win_rate");
            PlayerRow {
                id: pr.get("id"),
                external_id: pr.get("external_id"),
                rank: pr.get("rank"),
                name: pr.get("handle"),
                nation: clan.name.clone(),
                tier: elo::rating_tier(rating),
                rating,
                rd: pr.get("rd"),
                delta: pr.get("last_delta"),
                wins: pr.get("wins"),
                losses: pr.get("losses"),
                games_played: pr.get("games_played"),
                win_rate: (win_rate_raw * 10.0).round() / 10.0,
                streak: elo::format_streak(streak_num),
                region: pr.get("region"),
                updated_at: pr.get("updated_at"),
            }
        })
        .collect();

    Ok(Some(ClanDetailResponse {
        clan,
        elo_version: elo::active_elo_version(),
        min_clan_players: min_players,
        clan_active_days: 0,
        top_roster,
    }))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiNationRow {
    pub id: i64,
    pub rank: i64,
    pub name: String,
    pub tag: String,
    pub difficulty: String,
    pub rating: f64,
    pub delta: f64,
    pub matches: i64,
    pub games_played: i64,
    pub wins: i64,
    pub losses: i64,
    pub win_rate: f64,
    pub avg_duration_secs: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiNationsPage {
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
    pub elo_version: &'static str,
    pub last_sync_at: Option<String>,
    pub items: Vec<AiNationRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiNationDetailResponse {
    pub nation: AiNationRow,
    pub elo_version: &'static str,
    pub recent_matches: Vec<MatchRow>,
}

pub async fn list_ai_nations(
    pool: &SqlitePool,
    q: Option<&str>,
    sort: Option<&str>,
    dir: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<AiNationsPage, sqlx::Error> {
    let named_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM ai_nations WHERE games_played > 0")
            .fetch_one(pool)
            .await
            .unwrap_or(0);

    if named_count > 0 {
        let dir_sql = match dir.map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("asc") => "ASC",
            Some("desc") => "DESC",
            _ => match sort {
                Some("rank") | Some("name") => "ASC",
                _ => "DESC",
            },
        };

        let order_sql = match sort {
            Some("rank") => format!("rank {dir_sql}"),
            Some("name") => format!("name COLLATE NOCASE {dir_sql}, rank ASC"),
            Some("delta") => format!("last_delta {dir_sql}, rank ASC"),
            Some("games") | Some("gamesPlayed") | Some("games_played") | Some("matches") => {
                format!("games_played {dir_sql}, wins DESC, rank ASC")
            }
            Some("wins") => format!("wins {dir_sql}, rating DESC, rank ASC"),
            Some("winRate") | Some("win_rate") => {
                format!("win_rate {dir_sql}, wins DESC, rank ASC")
            }
            _ => format!("rating {dir_sql}, wins DESC, id ASC"),
        };

        let search = normalized_search(q).map(|s| like_contains_pattern(&s));

        let mut count_qb =
            QueryBuilder::<Sqlite>::new("SELECT COUNT(*) FROM ai_nations WHERE games_played > 0");
        if let Some(ref pat) = search {
            count_qb
                .push(" AND LOWER(name) LIKE LOWER(")
                .push_bind(pat)
                .push(") ESCAPE '\\'");
        }
        let total: i64 = count_qb.build_query_scalar().fetch_one(pool).await?;

        let mut qb = QueryBuilder::<Sqlite>::new(
            "WITH ranked AS (
                SELECT
                    an.id, an.name, an.rating, an.last_delta, an.games_played, an.wins, an.losses, an.updated_at,
                    CASE WHEN an.games_played > 0 THEN (CAST(an.wins AS REAL) * 100.0 / an.games_played) ELSE 0.0 END AS win_rate,
                    COALESCE((SELECT CAST(ROUND(AVG(m.duration_secs)) AS INTEGER) FROM ai_nation_matches anm JOIN matches m ON m.id = anm.match_id WHERE anm.ai_nation_id = an.id), 0) AS avg_duration_secs,
                    COALESCE((SELECT anm.difficulty FROM ai_nation_matches anm WHERE anm.ai_nation_id = an.id ORDER BY anm.match_id DESC LIMIT 1), 'Mixed') AS latest_difficulty,
                    ROW_NUMBER() OVER (ORDER BY an.rating DESC, an.wins DESC, an.id ASC) AS rank
                FROM ai_nations an
                WHERE an.games_played > 0
            )
            SELECT id, rank, name, rating, last_delta, games_played, wins, losses, win_rate, avg_duration_secs, latest_difficulty, updated_at
            FROM ranked WHERE 1=1",
        );
        if let Some(ref pat) = search {
            qb.push(" AND LOWER(name) LIKE LOWER(")
                .push_bind(pat)
                .push(") ESCAPE '\\'");
        }
        qb.push(" ORDER BY ").push(order_sql);
        qb.push(" LIMIT ")
            .push_bind(limit)
            .push(" OFFSET ")
            .push_bind(offset);

        let rows = qb.build().fetch_all(pool).await?;
        let items = rows
            .into_iter()
            .map(|r| {
                let name: String = r.get("name");
                let wr: f64 = r.get("win_rate");
                let games_played: i64 = r.get("games_played");
                AiNationRow {
                    id: r.get("id"),
                    rank: r.get("rank"),
                    tag: name.to_ascii_uppercase(),
                    name,
                    difficulty: r.get("latest_difficulty"),
                    rating: r.get("rating"),
                    delta: r.get("last_delta"),
                    matches: games_played,
                    games_played,
                    wins: r.get("wins"),
                    losses: r.get("losses"),
                    win_rate: (wr * 10.0).round() / 10.0,
                    avg_duration_secs: r.get("avg_duration_secs"),
                    updated_at: r.get("updated_at"),
                }
            })
            .collect();

        let last_sync_at = get_sync_state(pool, "last_sync_at").await.ok().flatten();
        return Ok(AiNationsPage {
            total,
            limit,
            offset,
            elo_version: elo_v2::active_elo_version(),
            last_sync_at,
            items,
        });
    }

    // Fallback for databases whose stored matches do not contain `info.tribes`.
    let rows = sqlx::query(
        "SELECT
            difficulty,
            COUNT(*) AS matches,
            SUM(CASE WHEN humans_won = 0 THEN 1 ELSE 0 END) AS wins,
            SUM(CASE WHEN humans_won = 1 THEN 1 ELSE 0 END) AS losses,
            CAST(ROUND(AVG(duration_secs)) AS INTEGER) AS avg_duration_secs,
            MAX(ended_at) AS updated_at
         FROM matches
         GROUP BY difficulty",
    )
    .fetch_all(pool)
    .await?;

    let search_lower = normalized_search(q).map(|s| s.to_ascii_lowercase());
    let mut all: Vec<AiNationRow> = rows
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            let difficulty: String = r.get("difficulty");
            let matches: i64 = r.get("matches");
            let wins: i64 = r.get("wins");
            let losses: i64 = r.get("losses");
            let avg_duration_secs: i64 = r.get("avg_duration_secs");
            let total_games = wins + losses;
            let wr = if total_games > 0 {
                ((wins as f64) * 100.0 / (total_games as f64) * 10.0).round() / 10.0
            } else {
                0.0
            };
            AiNationRow {
                id: (i + 1) as i64,
                rank: 0,
                name: format!("AI Nations ({difficulty})"),
                tag: difficulty.trim().to_ascii_uppercase(),
                rating: elo_v2::difficulty_benchmark(&difficulty),
                delta: 0.0,
                difficulty,
                matches,
                games_played: matches,
                wins,
                losses,
                win_rate: wr,
                avg_duration_secs,
                updated_at: r.get::<Option<String>, _>("updated_at").unwrap_or_default(),
            }
        })
        .collect();

    all.sort_by(|a, b| {
        b.rating
            .total_cmp(&a.rating)
            .then_with(|| b.win_rate.total_cmp(&a.win_rate))
            .then_with(|| a.name.cmp(&b.name))
    });
    for (idx, item) in all.iter_mut().enumerate() {
        item.rank = (idx + 1) as i64;
    }

    if let Some(ref needle) = search_lower {
        all.retain(|n| {
            n.name.to_ascii_lowercase().contains(needle)
                || n.difficulty.to_ascii_lowercase().contains(needle)
        });
    }

    let asc = match dir.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("asc") => true,
        Some("desc") => false,
        _ => matches!(sort, Some("rank") | Some("name")),
    };

    all.sort_by(|a, b| {
        let ord = match sort {
            Some("rank") => a.rank.cmp(&b.rank),
            Some("name") => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            Some("matches") | Some("games") | Some("gamesPlayed") => a.matches.cmp(&b.matches),
            Some("winRate") | Some("win_rate") => a.win_rate.total_cmp(&b.win_rate),
            Some("avgDuration") | Some("avg_duration_secs") => {
                a.avg_duration_secs.cmp(&b.avg_duration_secs)
            }
            _ => a.rating.total_cmp(&b.rating),
        };
        if asc { ord } else { ord.reverse() }
    });

    let total = all.len() as i64;
    let start = (offset.max(0) as usize).min(all.len());
    let end = start.saturating_add(limit.max(1) as usize).min(all.len());
    let items = all[start..end].to_vec();

    let last_sync_at = get_sync_state(pool, "last_sync_at").await.ok().flatten();

    Ok(AiNationsPage {
        total,
        limit,
        offset,
        elo_version: elo_v2::active_elo_version(),
        last_sync_at,
        items,
    })
}

pub async fn get_ai_nation_detail(
    pool: &SqlitePool,
    id_or_name: &str,
) -> Result<Option<AiNationDetailResponse>, sqlx::Error> {
    let trimmed = id_or_name.trim();
    let parsed_id = trimmed.parse::<i64>().ok();

    let named_row = sqlx::query(
        "WITH ranked AS (
            SELECT
                an.id, an.name, an.rating, an.last_delta, an.games_played, an.wins, an.losses, an.updated_at,
                CASE WHEN an.games_played > 0 THEN (CAST(an.wins AS REAL) * 100.0 / an.games_played) ELSE 0.0 END AS win_rate,
                COALESCE((SELECT CAST(ROUND(AVG(m.duration_secs)) AS INTEGER) FROM ai_nation_matches anm JOIN matches m ON m.id = anm.match_id WHERE anm.ai_nation_id = an.id), 0) AS avg_duration_secs,
                COALESCE((SELECT anm.difficulty FROM ai_nation_matches anm WHERE anm.ai_nation_id = an.id ORDER BY anm.match_id DESC LIMIT 1), 'Mixed') AS latest_difficulty,
                ROW_NUMBER() OVER (ORDER BY an.rating DESC, an.wins DESC, an.id ASC) AS rank
            FROM ai_nations an
            WHERE an.games_played > 0
        )
        SELECT id, rank, name, rating, last_delta, games_played, wins, losses, win_rate, avg_duration_secs, latest_difficulty, updated_at
        FROM ranked
        WHERE LOWER(name) = LOWER(?1) OR (?2 IS NOT NULL AND id = ?2)
        LIMIT 1",
    )
    .bind(trimmed)
    .bind(parsed_id)
    .fetch_optional(pool)
    .await?;

    if let Some(r) = named_row {
        let nid: i64 = r.get("id");
        let name: String = r.get("name");
        let wr: f64 = r.get("win_rate");
        let games_played: i64 = r.get("games_played");
        let nation = AiNationRow {
            id: nid,
            rank: r.get("rank"),
            tag: name.to_ascii_uppercase(),
            name,
            difficulty: r.get("latest_difficulty"),
            rating: r.get("rating"),
            delta: r.get("last_delta"),
            matches: games_played,
            games_played,
            wins: r.get("wins"),
            losses: r.get("losses"),
            win_rate: (wr * 10.0).round() / 10.0,
            avg_duration_secs: r.get("avg_duration_secs"),
            updated_at: r.get("updated_at"),
        };

        let rows = sqlx::query(
            "SELECT m.id, m.external_id, m.map, m.mode, m.difficulty,
                    COALESCE(m.elo_mode, 'lite') AS elo_mode,
                    COALESCE(m.lobby_offset, 0.0) AS lobby_offset,
                    COALESCE(m.telemetry_status, 'pending') AS telemetry_status,
                    m.num_players, m.max_players,
                    m.humans_won, COALESCE((SELECT o.winner_label FROM match_label_overrides o WHERE o.game_id = m.external_id), m.winner_label) AS winner_label, COALESCE((SELECT o.runner_up_label FROM match_label_overrides o WHERE o.game_id = m.external_id), m.runner_up_label) AS runner_up_label, m.rating_swing,
                    m.started_at, m.ended_at, m.duration_secs
             FROM ai_nation_matches anm
             JOIN matches m ON m.id = anm.match_id
             WHERE anm.ai_nation_id = ?1
             ORDER BY m.ended_at DESC, m.id DESC
             LIMIT 25",
        )
        .bind(nid)
        .fetch_all(pool)
        .await?;

        let recent_matches = rows.into_iter().map(match_row_from).collect();
        return Ok(Some(AiNationDetailResponse {
            nation,
            elo_version: elo_v2::active_elo_version(),
            recent_matches,
        }));
    }

    // Fallback to difficulty-grouped AI Nations lookup (e.g. `HARD`).
    let target = trimmed.to_ascii_uppercase();
    let page = list_ai_nations(pool, None, Some("rating"), Some("desc"), 100, 0).await?;
    let Some(nation) = page.items.into_iter().find(|n| n.tag == target) else {
        return Ok(None);
    };

    let rows = sqlx::query(
        "SELECT id, external_id, map, mode, difficulty,
                COALESCE(elo_mode, 'lite') AS elo_mode,
                COALESCE(lobby_offset, 0.0) AS lobby_offset,
                COALESCE(telemetry_status, 'pending') AS telemetry_status,
                num_players, max_players,
                humans_won, COALESCE((SELECT o.winner_label FROM match_label_overrides o WHERE o.game_id = matches.external_id), matches.winner_label) AS winner_label, COALESCE((SELECT o.runner_up_label FROM match_label_overrides o WHERE o.game_id = matches.external_id), matches.runner_up_label) AS runner_up_label, rating_swing,
                started_at, ended_at, duration_secs
         FROM matches
         WHERE UPPER(difficulty) = ?1
         ORDER BY ended_at DESC, id DESC
         LIMIT 25",
    )
    .bind(&target)
    .fetch_all(pool)
    .await?;

    let recent_matches = rows.into_iter().map(match_row_from).collect();

    Ok(Some(AiNationDetailResponse {
        nation,
        elo_version: elo_v2::active_elo_version(),
        recent_matches,
    }))
}

// ---------------------------------------------------------------------------
// AI Nations by map + difficulty ("AI by Map" tab). Built only from data every
// stored match already has (`matches.map`, `matches.difficulty`, `humans_won`),
// because OpenFront match records do not name the individual AI nations.
// ---------------------------------------------------------------------------

/// Games of prior weight used to smooth win rates for the AI-by-map ranking, so
/// a map+difficulty with 1-2 games cannot jump to #1 on a lucky result.
const AI_MAP_PRIOR_GAMES: f64 = 10.0;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiMapRow {
    /// Stable key `"{map}::{difficulty}"` used by `/api/ai-maps/{id}`.
    pub id: String,
    pub rank: i64,
    pub name: String,
    pub map: String,
    pub difficulty: String,
    /// Smoothed AI-Nations win rate used for ranking (0-100).
    pub strength: f64,
    pub matches: i64,
    pub wins: i64,
    pub losses: i64,
    pub win_rate: f64,
    pub avg_duration_secs: i64,
    pub last_played_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiMapsPage {
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
    pub elo_version: &'static str,
    pub last_sync_at: Option<String>,
    pub items: Vec<AiMapRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiMapDetailResponse {
    pub group: AiMapRow,
    pub elo_version: &'static str,
    pub recent_matches: Vec<MatchRow>,
}

#[derive(Debug, Clone, Default)]
pub struct AiMapsFilter {
    pub q: Option<String>,
    pub sort: Option<String>,
    pub dir: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// All map+difficulty groups with contiguous global ranks (strongest AI first).
async fn ranked_ai_maps(pool: &SqlitePool) -> Result<Vec<AiMapRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT
            map,
            difficulty,
            COUNT(*) AS matches,
            SUM(CASE WHEN humans_won = 0 THEN 1 ELSE 0 END) AS wins,
            SUM(CASE WHEN humans_won = 1 THEN 1 ELSE 0 END) AS losses,
            CAST(ROUND(AVG(duration_secs)) AS INTEGER) AS avg_duration_secs,
            MAX(ended_at) AS last_played_at
         FROM matches
         GROUP BY map, difficulty",
    )
    .fetch_all(pool)
    .await?;

    let mut all: Vec<AiMapRow> = rows
        .into_iter()
        .map(|r| {
            let map: String = r.get("map");
            let difficulty: String = r.get("difficulty");
            let matches: i64 = r.get("matches");
            let wins: i64 = r.get("wins");
            let losses: i64 = r.get("losses");
            let games = wins + losses;
            let win_rate = if games > 0 {
                round1(wins as f64 * 100.0 / games as f64)
            } else {
                0.0
            };
            AiMapRow {
                id: format!("{map}::{difficulty}"),
                rank: 0,
                name: format!("AI Nations · {map} ({difficulty})"),
                map,
                difficulty,
                strength: 0.0,
                matches,
                wins,
                losses,
                win_rate,
                avg_duration_secs: r.get("avg_duration_secs"),
                last_played_at: r.get("last_played_at"),
            }
        })
        .collect();

    let (total_wins, total_games) = all.iter().fold((0_i64, 0_i64), |(w, g), r| {
        (w + r.wins, g + r.wins + r.losses)
    });
    let prior = if total_games > 0 {
        total_wins as f64 / total_games as f64
    } else {
        0.5
    };
    for r in &mut all {
        let games = (r.wins + r.losses) as f64;
        r.strength = round1(
            (r.wins as f64 + prior * AI_MAP_PRIOR_GAMES) / (games + AI_MAP_PRIOR_GAMES) * 100.0,
        );
    }

    all.sort_by(|a, b| {
        b.strength
            .total_cmp(&a.strength)
            .then_with(|| b.matches.cmp(&a.matches))
            .then_with(|| a.map.to_lowercase().cmp(&b.map.to_lowercase()))
            .then_with(|| a.difficulty.cmp(&b.difficulty))
    });
    for (idx, r) in all.iter_mut().enumerate() {
        r.rank = (idx + 1) as i64;
    }
    Ok(all)
}

/// Paginated, searchable, sortable AI-by-map standings. Ranks stay global when searching.
pub async fn list_ai_maps(pool: &SqlitePool, f: &AiMapsFilter) -> Result<AiMapsPage, sqlx::Error> {
    let mut all = ranked_ai_maps(pool).await?;

    if let Some(q) = normalized_search(f.q.as_deref()) {
        let needle = q.to_lowercase();
        all.retain(|r| {
            r.map.to_lowercase().contains(&needle) || r.difficulty.to_lowercase().contains(&needle)
        });
    }

    // `all` is already in rank order (#1 = strongest AI). Every other sort keeps rank as tiebreak.
    let sort = f.sort.as_deref().unwrap_or("rank");
    let dir = f.dir.as_deref().map(|s| s.to_ascii_lowercase());
    let by_rank = matches!(sort, "rank" | "strength" | "rating");
    if by_rank {
        // "rank asc" == "strength desc" == default; flip only for the opposite direction.
        let flip = match sort {
            "rank" => dir.as_deref() == Some("desc"),
            _ => dir.as_deref() == Some("asc"),
        };
        if flip {
            all.reverse();
        }
    } else {
        let asc = match dir.as_deref() {
            Some("asc") => true,
            Some("desc") => false,
            _ => matches!(sort, "name" | "map"),
        };
        all.sort_by(|a, b| {
            let ord = match sort {
                "name" | "map" => a
                    .map
                    .to_lowercase()
                    .cmp(&b.map.to_lowercase())
                    .then_with(|| a.difficulty.cmp(&b.difficulty)),
                "difficulty" => elo::difficulty_benchmark(&a.difficulty)
                    .total_cmp(&elo::difficulty_benchmark(&b.difficulty)),
                "matches" => a.matches.cmp(&b.matches),
                "winRate" | "win_rate" => a.win_rate.total_cmp(&b.win_rate),
                "avgDuration" | "avg_duration_secs" => {
                    a.avg_duration_secs.cmp(&b.avg_duration_secs)
                }
                _ => std::cmp::Ordering::Equal,
            };
            let ord = if asc { ord } else { ord.reverse() };
            ord.then_with(|| a.rank.cmp(&b.rank))
        });
    }

    let total = all.len() as i64;
    let start = (f.offset.max(0) as usize).min(all.len());
    let end = start.saturating_add(f.limit.max(1) as usize).min(all.len());
    let items = all[start..end].to_vec();
    let last_sync_at = get_sync_state(pool, "last_sync_at").await.ok().flatten();

    Ok(AiMapsPage {
        total,
        limit: f.limit,
        offset: f.offset,
        elo_version: elo::active_elo_version(),
        last_sync_at,
        items,
    })
}

/// Detail for one `"{map}::{difficulty}"` group with its 25 most recent matches.
pub async fn get_ai_map_detail(
    pool: &SqlitePool,
    id: &str,
) -> Result<Option<AiMapDetailResponse>, sqlx::Error> {
    let Some((map, difficulty)) = id.trim().rsplit_once("::") else {
        return Ok(None);
    };
    let all = ranked_ai_maps(pool).await?;
    let Some(group) = all.into_iter().find(|r| {
        r.map.eq_ignore_ascii_case(map.trim())
            && r.difficulty.eq_ignore_ascii_case(difficulty.trim())
    }) else {
        return Ok(None);
    };

    let rows = sqlx::query(
        "SELECT id, external_id, map, mode, difficulty,
                COALESCE(elo_mode, 'lite') AS elo_mode,
                COALESCE(lobby_offset, 0.0) AS lobby_offset,
                COALESCE(telemetry_status, 'pending') AS telemetry_status,
                num_players, max_players,
                humans_won, COALESCE((SELECT o.winner_label FROM match_label_overrides o WHERE o.game_id = matches.external_id), matches.winner_label) AS winner_label, COALESCE((SELECT o.runner_up_label FROM match_label_overrides o WHERE o.game_id = matches.external_id), matches.runner_up_label) AS runner_up_label, rating_swing,
                started_at, ended_at, duration_secs
         FROM matches
         WHERE map = ?1 AND difficulty = ?2
         ORDER BY ended_at DESC, id DESC
         LIMIT 25",
    )
    .bind(&group.map)
    .bind(&group.difficulty)
    .fetch_all(pool)
    .await?;

    let recent_matches = rows.into_iter().map(match_row_from).collect();

    Ok(Some(AiMapDetailResponse {
        group,
        elo_version: elo_v2::active_elo_version(),
        recent_matches,
    }))
}

fn match_row_from(r: sqlx::sqlite::SqliteRow) -> MatchRow {
    MatchRow {
        id: r.get("id"),
        external_id: r.get("external_id"),
        map: r.get("map"),
        mode: r.get("mode"),
        difficulty: r.get("difficulty"),
        elo_mode: r.get("elo_mode"),
        lobby_offset: r.get("lobby_offset"),
        telemetry_status: r.get("telemetry_status"),
        num_players: r.get("num_players"),
        max_players: r.get("max_players"),
        humans_won: r.get::<i64, _>("humans_won") != 0,
        winner: r.get("winner_label"),
        runner_up: r.get("runner_up_label"),
        duration_secs: r.get("duration_secs"),
        rating_swing: r.get("rating_swing"),
        started_at: r.get("started_at"),
        ended_at: r.get("ended_at"),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchRow {
    pub id: i64,
    pub external_id: String,
    pub map: String,
    pub mode: String,
    pub difficulty: String,
    pub elo_mode: String,
    pub lobby_offset: f64,
    pub telemetry_status: String,
    pub num_players: i64,
    pub max_players: i64,
    pub humans_won: bool,
    pub winner: String,
    pub runner_up: String,
    pub duration_secs: i64,
    pub rating_swing: String,
    pub started_at: String,
    pub ended_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchesPage {
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
    pub elo_version: &'static str,
    pub last_sync_at: Option<String>,
    pub items: Vec<MatchRow>,
}

#[derive(Debug, Clone, Default)]
pub struct MatchesFilter {
    pub q: Option<String>,
    pub difficulty: Option<String>,
    pub winner: Option<String>, // "humans" | "nations"
    pub limit: i64,
    pub offset: i64,
}

pub async fn list_matches(
    pool: &SqlitePool,
    limit: i64,
    offset: i64,
) -> Result<MatchesPage, sqlx::Error> {
    list_matches_filtered(
        pool,
        &MatchesFilter {
            limit,
            offset,
            ..Default::default()
        },
    )
    .await
}

pub async fn list_matches_filtered(
    pool: &SqlitePool,
    f: &MatchesFilter,
) -> Result<MatchesPage, sqlx::Error> {
    let search = normalized_search(f.q.as_deref()).map(|s| like_contains_pattern(&s));
    let difficulty = f
        .difficulty
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("ALL"));
    let humans_won_filter = match f
        .winner
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("humans") => Some(1_i64),
        Some("nations") => Some(0_i64),
        _ => None,
    };

    let push_filters = |qb: &mut QueryBuilder<'_, Sqlite>| {
        if let Some(diff) = difficulty {
            qb.push(" AND UPPER(m.difficulty) = UPPER(")
                .push_bind(diff.to_string())
                .push(")");
        }
        if let Some(hw) = humans_won_filter {
            qb.push(" AND m.humans_won = ").push_bind(hw);
        }
        if let Some(ref pat) = search {
            qb.push(" AND (LOWER(m.map) LIKE LOWER(")
                .push_bind(pat.clone())
                .push(") ESCAPE '\\' OR LOWER(m.external_id) LIKE LOWER(")
                .push_bind(pat.clone())
                .push(") ESCAPE '\\' OR LOWER(COALESCE((SELECT o.winner_label FROM match_label_overrides o WHERE o.game_id = m.external_id), m.winner_label)) LIKE LOWER(")
                .push_bind(pat.clone())
                .push(") ESCAPE '\\' OR EXISTS (SELECT 1 FROM match_participants mp JOIN public_players p ON p.id = mp.player_id WHERE mp.match_id = m.id AND LOWER(p.handle) LIKE LOWER(")
                .push_bind(pat.clone())
                .push(") ESCAPE '\\'))");
        }
    };

    let mut count_qb = QueryBuilder::<Sqlite>::new("SELECT COUNT(*) FROM matches m WHERE 1=1");
    push_filters(&mut count_qb);
    let total: i64 = count_qb.build_query_scalar().fetch_one(pool).await?;

    let mut qb = QueryBuilder::<Sqlite>::new(
        "SELECT m.id, m.external_id, m.map, m.mode, m.difficulty,
                COALESCE(m.elo_mode, 'lite') AS elo_mode,
                COALESCE(m.lobby_offset, 0.0) AS lobby_offset,
                COALESCE(m.telemetry_status, 'pending') AS telemetry_status,
                m.num_players, m.max_players,
                m.humans_won, COALESCE((SELECT o.winner_label FROM match_label_overrides o WHERE o.game_id = m.external_id), m.winner_label) AS winner_label, COALESCE((SELECT o.runner_up_label FROM match_label_overrides o WHERE o.game_id = m.external_id), m.runner_up_label) AS runner_up_label, m.duration_secs,
                m.rating_swing, m.started_at, m.ended_at
         FROM matches m
         WHERE 1=1",
    );
    push_filters(&mut qb);
    qb.push(" ORDER BY m.ended_at DESC, m.id DESC LIMIT ")
        .push_bind(f.limit)
        .push(" OFFSET ")
        .push_bind(f.offset);

    let rows = qb.build().fetch_all(pool).await?;

    let items = rows.into_iter().map(match_row_from).collect();

    let last_sync_at = get_sync_state(pool, "last_sync_at").await.ok().flatten();

    Ok(MatchesPage {
        total,
        limit: f.limit,
        offset: f.offset,
        elo_version: elo::active_elo_version(),
        last_sync_at,
        items,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchParticipantDetail {
    pub external_id: String,
    pub name: String,
    pub clan_tag: Option<String>,
    pub won: bool,
    pub placement: i64,
    pub final_tiles: Option<i64>,
    pub killed_at_tick: Option<i64>,
    pub rated: bool,
    pub rating_before: Option<f64>,
    pub rating_after: Option<f64>,
    pub delta: Option<f64>,
    pub tier_after: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchSwingLeader {
    pub name: String,
    pub external_id: String,
    pub delta: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchDetailSummary {
    pub rated: bool,
    pub participant_count: usize,
    pub avg_rating_before: Option<f64>,
    pub biggest_gain: Option<MatchSwingLeader>,
    pub biggest_drop: Option<MatchSwingLeader>,
    pub total_elo_exchanged: f64,
    pub unrated_reason: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchDetailResponse {
    pub r#match: MatchRow,
    pub elo_version: String,
    pub summary: MatchDetailSummary,
    pub participants: Vec<MatchParticipantDetail>,
}

/// Detailed scoreboard for a single match (by `external_id` or numeric `id`).
/// For rated matches returns exact Elo before/after/delta from `match_participants`;
/// for unrated matches falls back to `matches.raw_json` so every lobby can be inspected.
pub async fn get_match_detail(
    pool: &SqlitePool,
    id_or_external: &str,
) -> Result<Option<MatchDetailResponse>, sqlx::Error> {
    let trimmed = id_or_external.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed_id = trimmed.parse::<i64>().ok();
    let row = sqlx::query(
        "SELECT id, external_id, map, mode, difficulty,
                COALESCE(elo_mode, 'lite') AS elo_mode,
                COALESCE(lobby_offset, 0.0) AS lobby_offset,
                COALESCE(telemetry_status, 'pending') AS telemetry_status,
                num_players, max_players,
                humans_won, COALESCE((SELECT o.winner_label FROM match_label_overrides o WHERE o.game_id = matches.external_id), matches.winner_label) AS winner_label, COALESCE((SELECT o.runner_up_label FROM match_label_overrides o WHERE o.game_id = matches.external_id), matches.runner_up_label) AS runner_up_label, duration_secs,
                rating_swing, started_at, ended_at, raw_json, elo_version
         FROM matches
         WHERE external_id = ?1 OR (?2 IS NOT NULL AND id = ?2)
         ORDER BY (external_id = ?1) DESC
         LIMIT 1",
    )
    .bind(trimmed)
    .bind(parsed_id)
    .fetch_optional(pool)
    .await?;

    let Some(r) = row else {
        return Ok(None);
    };

    let match_id: i64 = r.get("id");
    let raw_json: String = r.get("raw_json");
    let elo_version: String = r.get("elo_version");
    let m_row = match_row_from(r);

    let p_rows = sqlx::query(
        "SELECT p.external_id, p.handle, COALESCE(n.tag, p.clan_tag) AS clan_tag,
                mp.won, mp.placement, mp.final_tiles, mp.killed_at_tick,
                mp.rating_before, mp.rating_after, mp.delta
         FROM match_participants mp
         JOIN public_players p ON p.id = mp.player_id
         LEFT JOIN nations n ON n.id = mp.nation_id AND NOT p.is_anonymous
         WHERE mp.match_id = ?1
         ORDER BY mp.delta DESC, mp.placement ASC, p.handle COLLATE NOCASE ASC",
    )
    .bind(match_id)
    .fetch_all(pool)
    .await?;

    if !p_rows.is_empty() {
        let mut participants = Vec::with_capacity(p_rows.len());
        let mut sum_before = 0.0;
        let mut total_exchanged = 0.0;
        let mut biggest_gain: Option<MatchSwingLeader> = None;
        let mut biggest_drop: Option<MatchSwingLeader> = None;

        for pr in p_rows {
            let ext_id: String = pr.get("external_id");
            let name: String = pr.get("handle");
            let rating_before: f64 = pr.get("rating_before");
            let rating_after: f64 = pr.get("rating_after");
            let delta: f64 = pr.get("delta");

            sum_before += rating_before;
            total_exchanged += delta.abs();

            if biggest_gain.as_ref().is_none_or(|g| delta > g.delta) {
                biggest_gain = Some(MatchSwingLeader {
                    name: name.clone(),
                    external_id: ext_id.clone(),
                    delta,
                });
            }
            if biggest_drop.as_ref().is_none_or(|d| delta < d.delta) {
                biggest_drop = Some(MatchSwingLeader {
                    name: name.clone(),
                    external_id: ext_id.clone(),
                    delta,
                });
            }

            participants.push(MatchParticipantDetail {
                external_id: ext_id,
                name,
                clan_tag: pr.get("clan_tag"),
                won: pr.get::<i64, _>("won") != 0,
                placement: pr.get("placement"),
                final_tiles: pr.get("final_tiles"),
                killed_at_tick: pr.get("killed_at_tick"),
                rated: true,
                rating_before: Some(rating_before),
                rating_after: Some(rating_after),
                delta: Some(delta),
                tier_after: Some(elo::rating_tier(rating_after)),
            });
        }

        let count = participants.len();
        return Ok(Some(MatchDetailResponse {
            r#match: m_row,
            elo_version,
            summary: MatchDetailSummary {
                rated: true,
                participant_count: count,
                avg_rating_before: Some(round1(sum_before / count as f64)),
                biggest_gain,
                biggest_drop,
                total_elo_exchanged: round1(total_exchanged * 0.5),
                unrated_reason: None,
            },
            participants,
        }));
    }

    // Fallback for unrated matches: parse stored raw_json to list participating humans.
    let mut participants = Vec::new();
    let mut unrated_reason =
        "Unrated lobby (below minimum active team size, duration, or modded rules).";
    if let Ok(parsed) = openfront::parse_game_detail(&raw_json, None) {
        if parsed.is_modded_rules {
            unrated_reason = "Unrated lobby (modded game rules enabled).";
        }
        if m_row.rating_swing == elo_v2::PENDING_SWING {
            unrated_reason = "Not rated yet. This match counts once its replay is verified.";
        }
        let hidden = accounts::hidden_players(pool).await?;
        for mut p in parsed.participants {
            if let Some((alias_id, alias_name)) = hidden.get(&p.external_id) {
                p.external_id = alias_id.clone();
                p.handle = alias_name.clone();
                p.clan_tag = None;
            }
            participants.push(MatchParticipantDetail {
                external_id: p.external_id,
                name: p.handle,
                clan_tag: p.clan_tag,
                won: p.won,
                placement: p.placement,
                final_tiles: p.final_tiles,
                killed_at_tick: p.killed_at_tick,
                rated: false,
                rating_before: None,
                rating_after: None,
                delta: None,
                tier_after: None,
            });
        }
        participants.sort_by(|a, b| {
            a.placement
                .cmp(&b.placement)
                .then_with(|| a.name.cmp(&b.name))
        });
    }

    Ok(Some(MatchDetailResponse {
        r#match: m_row,
        elo_version,
        summary: MatchDetailSummary {
            rated: false,
            participant_count: participants.len(),
            avg_rating_before: None,
            biggest_gain: None,
            biggest_drop: None,
            total_elo_exchanged: 0.0,
            unrated_reason: Some(unrated_reason),
        },
        participants,
    }))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InsightsClimber {
    pub external_id: String,
    pub name: String,
    pub clan_tag: Option<String>,
    pub net_delta: f64,
    pub matches: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InsightsStreak {
    pub external_id: String,
    pub name: String,
    pub clan_tag: Option<String>,
    pub streak: i64,
    pub rating: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InsightsMapStat {
    pub id: String,
    pub map: String,
    pub difficulty: String,
    pub matches: i64,
    pub ai_win_rate: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommunityInsightsResponse {
    pub total_matches: i64,
    pub humans_wins: i64,
    pub nations_wins: i64,
    pub humans_win_rate: f64,
    pub nations_win_rate: f64,
    pub top_climber_7d: Option<InsightsClimber>,
    pub hottest_streak: Option<InsightsStreak>,
    pub most_played_map: Option<InsightsMapStat>,
    pub hardest_map: Option<InsightsMapStat>,
}

/// Aggregate community telemetry for the Overview Pulse strip.
pub async fn get_insights(pool: &SqlitePool) -> Result<CommunityInsightsResponse, sqlx::Error> {
    let totals = sqlx::query(
        "SELECT
            COUNT(*) AS total_matches,
            COALESCE(SUM(CASE WHEN humans_won = 1 THEN 1 ELSE 0 END), 0) AS humans_wins,
            COALESCE(SUM(CASE WHEN humans_won = 0 THEN 1 ELSE 0 END), 0) AS nations_wins
         FROM matches",
    )
    .fetch_one(pool)
    .await?;

    let total_matches: i64 = totals.get("total_matches");
    let humans_wins: i64 = totals.get("humans_wins");
    let nations_wins: i64 = totals.get("nations_wins");
    let humans_win_rate = if total_matches > 0 {
        round1(humans_wins as f64 * 100.0 / total_matches as f64)
    } else {
        0.0
    };
    let nations_win_rate = if total_matches > 0 {
        round1(nations_wins as f64 * 100.0 / total_matches as f64)
    } else {
        0.0
    };

    let cutoff_7d = (Utc::now() - chrono::Duration::days(7))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let climber_row = sqlx::query(
        "SELECT p.external_id, p.handle, p.clan_tag,
                SUM(rh.delta) AS net_delta, COUNT(*) AS matches
         FROM rating_history rh
         JOIN public_players p ON p.id = rh.player_id
         WHERE rh.recorded_at >= ?1 AND NOT p.is_anonymous
         GROUP BY rh.player_id
         HAVING COUNT(*) >= 2
         ORDER BY net_delta DESC
         LIMIT 1",
    )
    .bind(&cutoff_7d)
    .fetch_optional(pool)
    .await?;

    let top_climber_7d = climber_row.map(|r| InsightsClimber {
        external_id: r.get("external_id"),
        name: r.get("handle"),
        clan_tag: r.get("clan_tag"),
        net_delta: round1(r.get("net_delta")),
        matches: r.get("matches"),
    });

    let streak_row = sqlx::query(
        "SELECT external_id, handle, clan_tag, streak, rating
         FROM public_players
         WHERE streak > 0 AND NOT is_anonymous
         ORDER BY streak DESC, rating DESC
         LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;

    let hottest_streak = streak_row.map(|r| InsightsStreak {
        external_id: r.get("external_id"),
        name: r.get("handle"),
        clan_tag: r.get("clan_tag"),
        streak: r.get("streak"),
        rating: round1(r.get("rating")),
    });

    let ai_maps = ranked_ai_maps(pool).await?;
    let most_played_map = ai_maps
        .iter()
        .max_by_key(|m| m.matches)
        .map(|m| InsightsMapStat {
            id: m.id.clone(),
            map: m.map.clone(),
            difficulty: m.difficulty.clone(),
            matches: m.matches,
            ai_win_rate: m.win_rate,
        });
    let hardest_map = ai_maps
        .iter()
        .filter(|m| m.matches >= 10)
        .max_by(|a, b| {
            a.win_rate
                .total_cmp(&b.win_rate)
                .then_with(|| a.matches.cmp(&b.matches))
        })
        .or_else(|| ai_maps.first())
        .map(|m| InsightsMapStat {
            id: m.id.clone(),
            map: m.map.clone(),
            difficulty: m.difficulty.clone(),
            matches: m.matches,
            ai_win_rate: m.win_rate,
        });

    Ok(CommunityInsightsResponse {
        total_matches,
        humans_wins,
        nations_wins,
        humans_win_rate,
        nations_win_rate,
        top_climber_7d,
        hottest_streak,
        most_played_map,
        hardest_map,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedMatchEntry {
    pub external_id: String,
    pub map: String,
    pub difficulty: String,
    pub won: bool,
    pub a_delta: f64,
    pub b_delta: f64,
    pub ended_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedLobbyStats {
    pub shared_matches_count: i64,
    pub shared_wins: i64,
    pub shared_losses: i64,
    pub shared_win_rate: f64,
    pub a_avg_delta_shared: f64,
    pub b_avg_delta_shared: f64,
    pub recent_shared: Vec<SharedMatchEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerCompareResponse {
    pub player_a: PlayerDetailResponse,
    pub player_b: PlayerDetailResponse,
    pub shared: SharedLobbyStats,
}

/// Side-by-side comparison of two players including shared Humans vs Nations lobbies.
pub async fn compare_players(
    pool: &SqlitePool,
    id_a: &str,
    id_b: &str,
) -> Result<Option<PlayerCompareResponse>, sqlx::Error> {
    let (Some(pid_a), Some(pid_b)) = (
        accounts::resolve_public_player(pool, id_a).await?,
        accounts::resolve_public_player(pool, id_b).await?,
    ) else {
        return Ok(None);
    };
    let (Some(player_a), Some(player_b)) = (
        player_detail(pool, "public_players", pid_a).await?,
        player_detail(pool, "public_players", pid_b).await?,
    ) else {
        return Ok(None);
    };

    let agg_row = sqlx::query(
        "SELECT
            COUNT(*) AS cnt,
            COALESCE(SUM(CASE WHEN a.won = 1 THEN 1 ELSE 0 END), 0) AS wins,
            COALESCE(SUM(CASE WHEN a.won = 0 THEN 1 ELSE 0 END), 0) AS losses,
            COALESCE(AVG(a.delta), 0.0) AS a_avg,
            COALESCE(AVG(b.delta), 0.0) AS b_avg
         FROM match_participants a
         JOIN match_participants b ON b.match_id = a.match_id
         WHERE a.player_id = ?1 AND b.player_id = ?2",
    )
    .bind(pid_a)
    .bind(pid_b)
    .fetch_one(pool)
    .await?;

    let cnt: i64 = agg_row.get("cnt");
    let wins: i64 = agg_row.get("wins");
    let losses: i64 = agg_row.get("losses");
    let win_rate = if cnt > 0 {
        round1(wins as f64 * 100.0 / cnt as f64)
    } else {
        0.0
    };

    let recent_rows = sqlx::query(
        "SELECT m.external_id, m.map, m.difficulty, a.won, a.delta AS a_delta, b.delta AS b_delta, m.ended_at
         FROM match_participants a
         JOIN match_participants b ON b.match_id = a.match_id
         JOIN matches m ON m.id = a.match_id
         WHERE a.player_id = ?1 AND b.player_id = ?2
         ORDER BY m.ended_at DESC, m.id DESC
         LIMIT 10",
    )
    .bind(pid_a)
    .bind(pid_b)
    .fetch_all(pool)
    .await?;

    let recent_shared = recent_rows
        .into_iter()
        .map(|r| SharedMatchEntry {
            external_id: r.get("external_id"),
            map: r.get("map"),
            difficulty: r.get("difficulty"),
            won: r.get::<i64, _>("won") != 0,
            a_delta: round1(r.get("a_delta")),
            b_delta: round1(r.get("b_delta")),
            ended_at: r.get("ended_at"),
        })
        .collect();

    Ok(Some(PlayerCompareResponse {
        player_a,
        player_b,
        shared: SharedLobbyStats {
            shared_matches_count: cnt,
            shared_wins: wins,
            shared_losses: losses,
            shared_win_rate: win_rate,
            a_avg_delta_shared: round1(agg_row.get("a_avg")),
            b_avg_delta_shared: round1(agg_row.get("b_avg")),
            recent_shared,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_game_json(game_id: &str, start_ms: i64, humans_won: bool) -> String {
        let winner = if humans_won {
            r#"["team","Humans","c1","c2","c3"]"#
        } else {
            r#"["team","Nations"]"#
        };
        format!(
            r#"{{
                "info": {{
                    "gameID": "{game_id}",
                    "num_turns": 4000,
                    "config": {{
                        "gameMap": "White Sea",
                        "difficulty": "Hard",
                        "maxPlayers": 12
                    }},
                    "players": [
                        {{
                            "clientID": "c1",
                            "username": "Galway",
                            "clanTag": "JK",
                            "team": "Humans",
                            "publicID": "pub1",
                            "stats": {{
                                "attacks": ["900000", "400000", "0"],
                                "conquests": ["0", "2", "8"],
                                "tiles": ["60000"],
                                "finalTiles": "50000",
                                "peakTroops": "800000",
                                "gold": ["300000", "200000", "500000", "0", "0", "0"],
                                "units": {{ "city": ["6", "2", "1"] }}
                            }}
                        }},
                        {{
                            "clientID": "c2",
                            "username": "Prussia",
                            "clanTag": "MARX",
                            "team": "Humans",
                            "publicID": "pub2",
                            "stats": {{
                                "attacks": ["500000", "300000", "0"],
                                "conquests": ["0", "1", "5"],
                                "tiles": ["35000"],
                                "finalTiles": "30000",
                                "peakTroops": "500000",
                                "gold": ["200000", "100000", "250000", "0", "0", "0"],
                                "units": {{ "city": ["4", "1", "0"] }}
                            }}
                        }},
                        {{
                            "clientID": "c3",
                            "username": "Iberia",
                            "clanTag": "JK",
                            "team": "Humans",
                            "publicID": "pub3",
                            "stats": {{
                                "attacks": ["400000", "200000", "0"],
                                "conquests": ["0", "1", "3"],
                                "tiles": ["28000"],
                                "finalTiles": "22000",
                                "peakTroops": "400000",
                                "gold": ["180000", "80000", "200000", "0", "0", "0"],
                                "units": {{ "city": ["3", "1", "0"] }}
                            }}
                        }},
                        {{
                            "clientID": "c4",
                            "username": "Normandy",
                            "clanTag": null,
                            "team": "Humans",
                            "publicID": "pub4",
                            "stats": {{
                                "attacks": ["250000", "150000", "0"],
                                "conquests": ["0", "0", "2"],
                                "tiles": ["18000"],
                                "finalTiles": "0",
                                "peakTroops": "250000",
                                "gold": ["120000", "50000", "100000", "0", "0", "0"],
                                "units": {{ "city": ["2", "0", "0"] }},
                                "killedAt": "2400"
                            }}
                        }},
                        {{
                            "clientID": "c5",
                            "username": "Venice",
                            "clanTag": "MARX",
                            "team": "Humans",
                            "publicID": "pub5",
                            "stats": {{
                                "attacks": ["100000", "80000", "0"],
                                "conquests": ["0", "0", "1"],
                                "tiles": ["9000"],
                                "finalTiles": "0",
                                "peakTroops": "120000",
                                "gold": ["50000", "20000", "40000", "0", "0", "0"],
                                "units": {{ "city": ["1", "0", "0"] }},
                                "killedAt": "700"
                            }}
                        }}
                    ],
                    "start": {start_ms},
                    "end": {},
                    "duration": 400,
                    "winner": {winner}
                }}
            }}"#,
            start_ms + 400_000
        )
    }

    #[tokio::test]
    async fn ingest_is_idempotent_and_replay_produces_identical_ratings() {
        let pool = init_pool("sqlite::memory:").await.unwrap();

        let m1 = openfront::parse_game_detail(&sample_game_json("g1", 1793491270407, true), None)
            .unwrap();
        let m2 = openfront::parse_game_detail(&sample_game_json("g2", 1793492270407, false), None)
            .unwrap();

        assert!(ingest_match(&pool, &m1).await.unwrap());
        assert!(
            !ingest_match(&pool, &m1).await.unwrap(),
            "duplicate match must be ignored"
        );
        assert!(ingest_match(&pool, &m2).await.unwrap());

        let known = known_external_ids(&pool, &["g1".into(), "g2".into(), "g3".into()])
            .await
            .unwrap();
        assert!(known.contains("g1"));
        assert!(known.contains("g2"));
        assert!(!known.contains("g3"));

        let before_players = list_players(
            &pool,
            &PlayersFilter {
                limit: 50,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(before_players.total, 5);
        // Top contributor Galway must outrank early-death lowest contributor Venice.
        assert_eq!(before_players.items[0].external_id, "pub1");
        assert_eq!(before_players.items[4].external_id, "pub5");
        assert!(before_players.items[0].rating > before_players.items[4].rating);

        let before_nations = list_clans_with_min(
            &pool,
            &ClansFilter {
                limit: 50,
                ..Default::default()
            },
            1,
        )
        .await
        .unwrap();

        let summary = replay_all_matches(&pool).await.unwrap();
        assert_eq!(summary.total_matches, 2);
        assert_eq!(summary.rated_matches, 2);
        assert_eq!(summary.unrated_matches, 0);
        assert_eq!(summary.players, 5);
        assert_eq!(summary.nations, 2);

        let after_players = list_players(
            &pool,
            &PlayersFilter {
                limit: 50,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(before_players.items.len(), after_players.items.len());
        for (a, b) in before_players.items.iter().zip(after_players.items.iter()) {
            assert_eq!(a.external_id, b.external_id);
            assert_eq!(a.rating, b.rating);
            assert_eq!(a.delta, b.delta);
            assert_eq!(a.wins, b.wins);
            assert_eq!(a.losses, b.losses);
            assert_eq!(a.streak, b.streak);
        }

        let after_nations = list_clans_with_min(
            &pool,
            &ClansFilter {
                limit: 50,
                ..Default::default()
            },
            1,
        )
        .await
        .unwrap();
        assert_eq!(before_nations.items.len(), after_nations.items.len());
        for (a, b) in before_nations.items.iter().zip(after_nations.items.iter()) {
            assert_eq!(a.tag, b.tag);
            assert_eq!(a.avg_rating, b.avg_rating);
            assert_eq!(a.delta, b.delta);
            assert_eq!(a.active_players, b.active_players);
        }
    }

    async fn seed_clan(pool: &SqlitePool, tag: &str, active_players: i64, avg_rating: f64) {
        seed_clan_with_activity(pool, tag, active_players, 0, avg_rating).await;
    }

    /// Clan with `recent` members last seen 2026-12-10 and `stale` members last seen 2026-10-01.
    async fn seed_clan_with_activity(
        pool: &SqlitePool,
        tag: &str,
        recent: i64,
        stale: i64,
        avg_rating: f64,
    ) {
        let res = sqlx::query(
            "INSERT INTO nations (name, tag, avg_rating, last_delta, active_players, wins, losses, updated_at)
             VALUES (?1, ?1, ?2, 0.0, ?3, 3, 1, '2026-12-01T00:00:00Z')",
        )
        .bind(tag)
        .bind(avg_rating)
        .bind(recent + stale)
        .execute(pool)
        .await
        .unwrap();
        let clan_id = res.last_insert_rowid();
        for i in 0..(recent + stale) {
            let seen = if i < recent {
                "2026-12-10T00:00:00.000Z"
            } else {
                "2026-10-01T00:00:00.000Z"
            };
            sqlx::query(
                "INSERT INTO players (external_id, handle, clan_tag, nation_id, region, rating, rd,
                    last_delta, wins, losses, streak, games_played, updated_at)
                 VALUES (?1, ?1, ?2, ?3, 'GLOBAL', 1500, 350, 0, 1, 0, 1, 1, ?4)",
            )
            .bind(format!("{tag}-{i}"))
            .bind(tag)
            .bind(clan_id)
            .bind(seen)
            .execute(pool)
            .await
            .unwrap();
        }
    }

    async fn seeded_clan_pool() -> SqlitePool {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        // Highest-rated clans are small and must not consume rank numbers.
        seed_clan(&pool, "TINY", 3, 1900.0).await;
        seed_clan(&pool, "TEN", 10, 1850.0).await;
        seed_clan(&pool, "ALPHA", 11, 1800.0).await;
        seed_clan(&pool, "BRAVO", 20, 1700.0).await;
        seed_clan(&pool, "A_B", 12, 1650.0).await;
        seed_clan(&pool, "AXB", 12, 1640.0).await;
        seed_clan(&pool, "HVN", 15, 1600.0).await;
        pool
    }

    fn clans_filter(q: Option<&str>) -> ClansFilter {
        ClansFilter {
            q: q.map(str::to_owned),
            limit: 50,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn small_clans_are_excluded_and_ranks_are_contiguous() {
        let pool = seeded_clan_pool().await;
        let page = list_clans_with_min(&pool, &clans_filter(None), 11)
            .await
            .unwrap();

        assert_eq!(page.total, 5, "TINY (3) and TEN (10) must not be counted");
        assert_eq!(page.min_clan_players, 11);
        let tags: Vec<&str> = page.items.iter().map(|c| c.tag.as_str()).collect();
        assert_eq!(tags, ["ALPHA", "BRAVO", "A_B", "AXB", "HVN"]);
        let ranks: Vec<Option<i64>> = page.items.iter().map(|c| c.rank).collect();
        assert_eq!(ranks, [Some(1), Some(2), Some(3), Some(4), Some(5)]);
        assert!(page.items.iter().all(|c| c.is_ranked));
    }

    #[tokio::test]
    async fn unranked_clan_detail_still_resolves() {
        let pool = seeded_clan_pool().await;

        let ten = get_clan_detail_with_min(&pool, "ten", 11)
            .await
            .unwrap()
            .expect("10-player clan must resolve on direct lookup");
        assert_eq!(ten.clan.tag, "TEN");
        assert_eq!(ten.clan.rank, None);
        assert!(!ten.clan.is_ranked);
        assert_eq!(ten.min_clan_players, 11);

        let alpha = get_clan_detail_with_min(&pool, "ALPHA", 11)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(alpha.clan.rank, Some(1));
        assert!(alpha.clan.is_ranked);

        assert!(
            get_clan_detail_with_min(&pool, "NOPE", 11)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn clan_search_is_case_insensitive_literal_and_keeps_global_rank() {
        let pool = seeded_clan_pool().await;

        let hv = list_clans_with_min(&pool, &clans_filter(Some("  hv ")), 11)
            .await
            .unwrap();
        assert_eq!(hv.total, 1);
        assert_eq!(hv.items[0].tag, "HVN");
        assert_eq!(
            hv.items[0].rank,
            Some(5),
            "search must keep the global rank"
        );

        let underscore = list_clans_with_min(&pool, &clans_filter(Some("a_b")), 11)
            .await
            .unwrap();
        assert_eq!(underscore.total, 1, "'_' must not act as a wildcard");
        assert_eq!(underscore.items[0].tag, "A_B");

        let percent = list_clans_with_min(&pool, &clans_filter(Some("%")), 11)
            .await
            .unwrap();
        assert_eq!(percent.total, 0, "'%' must not act as a wildcard");
        assert!(percent.items.is_empty());

        let small = list_clans_with_min(&pool, &clans_filter(Some("t")), 11)
            .await
            .unwrap();
        assert!(
            small
                .items
                .iter()
                .all(|c| c.tag != "TINY" && c.tag != "TEN"),
            "1-10 player clans must stay out of search results"
        );

        let blank = list_clans_with_min(&pool, &clans_filter(Some("   ")), 11)
            .await
            .unwrap();
        assert_eq!(blank.total, 5, "whitespace-only query is ignored");
    }

    #[test]
    fn like_pattern_escapes_wildcards() {
        assert_eq!(like_contains_pattern("a%b_c\\d"), "%a\\%b\\_c\\\\d%");
    }

    async fn seed_match(
        pool: &SqlitePool,
        ext: &str,
        map: &str,
        difficulty: &str,
        humans_won: bool,
    ) {
        sqlx::query(
            "INSERT INTO matches (external_id, map, mode, difficulty, num_players, max_players,
                humans_won, winner_label, runner_up_label, rating_swing, started_at, ended_at,
                duration_secs, raw_json, elo_version, ingested_at)
             VALUES (?1, ?2, 'HvN 12p', ?3, 10, 12, ?4, 'w', 'r', 'Unrated',
                '2026-12-01T00:00:00Z', ?5, 600, '{}', 'test', '2026-12-01T00:00:00Z')",
        )
        .bind(ext)
        .bind(map)
        .bind(difficulty)
        .bind(if humans_won { 1_i64 } else { 0_i64 })
        .bind(format!("2026-12-01T00:{:02}:00Z", ext.len()))
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ai_maps_rank_by_smoothed_win_rate_and_search_keeps_rank() {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        // World Hard: AI wins 8/10. Europe Hard: AI wins 1/1 (lucky, tiny sample).
        // Asia Impossible: AI wins 2/6.
        for i in 0..10 {
            seed_match(&pool, &format!("w{i}"), "World", "Hard", i >= 8).await;
        }
        seed_match(&pool, "e0", "Europe", "Hard", false).await;
        for i in 0..6 {
            seed_match(&pool, &format!("a{i}"), "Asia", "Impossible", i >= 2).await;
        }

        let page = list_ai_maps(
            &pool,
            &AiMapsFilter {
                limit: 50,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(page.total, 3);
        let ids: Vec<&str> = page.items.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["World::Hard", "Europe::Hard", "Asia::Impossible"]);
        assert_eq!(page.items[0].rank, 1);
        assert_eq!(page.items[0].wins, 8);
        assert_eq!(page.items[0].losses, 2);
        assert_eq!(page.items[0].win_rate, 80.0);
        assert_eq!(page.items[1].win_rate, 100.0, "raw rate shown as-is");

        let asia = list_ai_maps(
            &pool,
            &AiMapsFilter {
                q: Some("ASI".into()),
                limit: 50,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(asia.total, 1);
        assert_eq!(asia.items[0].rank, 3, "search keeps the global rank");

        let by_matches = list_ai_maps(
            &pool,
            &AiMapsFilter {
                sort: Some("matches".into()),
                dir: Some("asc".into()),
                limit: 50,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(by_matches.items[0].map, "Europe");

        let detail = get_ai_map_detail(&pool, "world::hard")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.group.rank, 1);
        assert_eq!(detail.recent_matches.len(), 10);
        assert!(get_ai_map_detail(&pool, "nope").await.unwrap().is_none());
        assert!(
            get_ai_map_detail(&pool, "Mars::Hard")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn targeted_ranks_match_the_global_leaderboard() {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        seed_clan_with_activity(&pool, "AAA", 3, 0, 1500.0).await;
        seed_clan_with_activity(&pool, "BBB", 3, 0, 1500.0).await;
        // Spread ratings with ties on rating and wins so every tie-break is used.
        let tweaks = [
            ("AAA-0", 1800.0, 5),
            ("AAA-1", 1600.0, 2),
            ("AAA-2", 1600.0, 2),
            ("BBB-0", 1700.0, 1),
            ("BBB-1", 1600.0, 4),
            ("BBB-2", 1400.0, 9),
        ];
        for (ext, rating, wins) in tweaks {
            sqlx::query("UPDATE players SET rating = ?2, wins = ?3 WHERE external_id = ?1")
                .bind(ext)
                .bind(rating)
                .bind(wins)
                .execute(&pool)
                .await
                .unwrap();
        }
        let filter = PlayersFilter {
            limit: 50,
            ..Default::default()
        };
        let page = list_players(&pool, &filter).await.unwrap();
        assert_eq!(page.items.len(), 6);
        for p in &page.items {
            let detail = get_player_detail(&pool, &p.external_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(detail.player.rank, p.rank, "player {}", p.external_id);
        }
        let clan = get_clan_detail_with_min(&pool, "AAA", 1)
            .await
            .unwrap()
            .unwrap();
        for r in &clan.top_roster {
            let global = page
                .items
                .iter()
                .find(|p| p.external_id == r.external_id)
                .unwrap();
            assert_eq!(r.rank, global.rank, "roster {}", r.external_id);
        }
        let ranks: Vec<_> = clan.top_roster.iter().map(|r| r.rank).collect();
        assert_eq!(ranks, [1, 4, 5]);

        // LIKE wildcards in the search box are matched literally.
        let pct = PlayersFilter {
            q: Some("%".to_string()),
            limit: 50,
            ..Default::default()
        };
        assert_eq!(list_players(&pool, &pct).await.unwrap().total, 0);
        let under = PlayersFilter {
            q: Some("A_A".to_string()),
            limit: 50,
            ..Default::default()
        };
        assert_eq!(list_players(&pool, &under).await.unwrap().total, 0);
    }

    #[tokio::test]
    async fn only_recently_active_members_count_toward_ranking() {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        // 8 recent + 10 stale members: 18 total, but only 8 active in the window.
        seed_clan_with_activity(&pool, "OLDGUARD", 8, 10, 1900.0).await;
        seed_clan_with_activity(&pool, "FRESH", 12, 0, 1700.0).await;
        let cutoff = "2026-11-18T00:00:00.000Z";

        let page = list_clans_with(&pool, &clans_filter(None), 11, cutoff)
            .await
            .unwrap();
        let tags: Vec<&str> = page.items.iter().map(|c| c.tag.as_str()).collect();
        assert_eq!(tags, ["FRESH"]);
        assert_eq!(page.items[0].active_players, 12);
        assert_eq!(page.items[0].members, 12);

        let old = get_clan_detail_with(&pool, "oldguard", 11, cutoff)
            .await
            .unwrap()
            .unwrap();
        assert!(!old.clan.is_ranked);
        assert_eq!(old.clan.active_players, 8);
        assert_eq!(old.clan.members, 18);

        // Without a window every member counts and OLDGUARD is ranked #1.
        let all = list_clans_with(&pool, &clans_filter(None), 11, "")
            .await
            .unwrap();
        assert_eq!(all.items[0].tag, "OLDGUARD");
    }

    #[tokio::test]
    async fn in_memory_simulation_matches_db_replay_without_mutating_db() {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        let sample = r#"{
            "info": {
                "gameID": "simTest1",
                "config": { "gameMap": "World", "gameMode": "Team", "difficulty": "Hard", "numPlayers": 5 },
                "start": 1793500000000,
                "end": 1793500500000,
                "numTurns": 5000,
                "winner": ["team", "Humans"],
                "players": [
                    { "clientID": "c1", "publicID": "p1", "username": "[CLN] Ace", "team": "Humans", "stats": { "attacks": [100000, 50000], "gold": [900000], "tiles": [20000, 15000] } },
                    { "clientID": "c2", "publicID": "p2", "username": "[CLN] Bravo", "team": "Humans", "stats": { "attacks": [80000, 40000], "gold": [700000], "tiles": [18000, 12000] } },
                    { "clientID": "c3", "publicID": "p3", "username": "Charlie", "team": "Humans", "stats": { "attacks": [60000, 30000], "gold": [500000], "tiles": [14000, 9000] } },
                    { "clientID": "c4", "publicID": "p4", "username": "Delta", "team": "Humans", "stats": { "attacks": [40000, 20000], "gold": [300000], "tiles": [10000, 6000] } },
                    { "clientID": "c5", "publicID": "p5", "username": "Echo", "team": "Humans", "stats": { "attacks": [20000, 10000], "gold": [100000], "tiles": [6000, 3000] } }
                ]
            }
        }"#;
        let parsed = openfront::parse_game_detail(sample, None).unwrap();
        assert!(ingest_match(&pool, &parsed).await.unwrap());

        let base_cfg = elo::EloConfig::default();
        let cand_cfg = elo::EloConfig {
            k_placement: 60.0,
            weight_combat: 0.8,
            weight_conquests: 0.05,
            weight_territory: 0.05,
            weight_economy: 0.05,
            weight_assets: 0.05,
            ..elo::EloConfig::default()
        };

        let cached = load_chronological_matches(&pool).await.unwrap();
        assert_eq!(cached.len(), 1);
        let sim_base = simulate_replay_in_memory(&cached, &base_cfg);
        let sim_cand = simulate_replay_in_memory(&cached, &cand_cfg);
        let diff = diff_simulations(&sim_base, &sim_cand, 50, 25, 1.0);
        assert_eq!(diff.candidate.rated_matches, 1);
        assert!(diff.top_players.iter().any(|r| r.rating_diff.abs() > 0.0));

        let single = simulate_single_match(&cached, "simTest1", &base_cfg, &cand_cfg).unwrap();
        assert!(single.baseline_rated && single.candidate_rated);
        assert_eq!(single.players.len(), 5);

        // Verify replay with candidate config matches in-memory simulation ratings.
        let summary = replay_all_matches_with_config(&pool, &cand_cfg)
            .await
            .unwrap();
        assert_eq!(summary.rated_matches, 1);
        let db_players = list_players(
            &pool,
            &PlayersFilter {
                limit: 50,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        for sp in &sim_cand.players {
            let dp = db_players
                .items
                .iter()
                .find(|p| p.external_id == sp.external_id)
                .unwrap();
            assert!((dp.rating - sp.rating).abs() < 0.01);
        }
    }

    #[tokio::test]
    async fn purge_deleted_players_scrubs_rated_unrated_and_prevents_replay_resurrection() {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        let rated_raw = r#"{
            "info": {
                "gameID": "purgeRated1",
                "config": { "gameMap": "World", "gameMode": "Team", "difficulty": "Hard", "maxPlayers": 5 },
                "start": 1793500000000,
                "end": 1793500500000,
                "num_turns": 5000,
                "winner": ["team", "Humans", "c1"],
                "players": [
                    { "clientID": "c1", "publicID": "delPub1", "username": "SecretGuy", "clanTag": "SOLO", "team": "Humans", "stats": { "attacks": ["100000", "50000"], "gold": ["900000"], "tiles": ["20000"], "finalTiles": "18000" } },
                    { "clientID": "c2", "publicID": "keep2", "username": "Bravo", "clanTag": "KEEP", "team": "Humans", "stats": { "attacks": ["80000", "40000"], "gold": ["700000"], "tiles": ["18000"], "finalTiles": "12000" } },
                    { "clientID": "c3", "publicID": "keep3", "username": "Charlie", "clanTag": "KEEP", "team": "Humans", "stats": { "attacks": ["60000", "30000"], "gold": ["500000"], "tiles": ["14000"], "finalTiles": "9000" } },
                    { "clientID": "c4", "publicID": "keep4", "username": "Delta", "team": "Humans", "stats": { "attacks": ["40000", "20000"], "gold": ["300000"], "tiles": ["10000"], "finalTiles": "6000" } },
                    { "clientID": "c5", "publicID": "keep5", "username": "Echo", "team": "Humans", "stats": { "attacks": ["20000", "10000"], "gold": ["100000"], "tiles": ["6000"], "finalTiles": "3000" } },
                    { "clientID": "c6", "publicID": "keep6", "username": "Foxtrot", "team": "Humans", "stats": { "attacks": ["15000", "8000"], "gold": ["80000"], "tiles": ["5000"], "finalTiles": "2000" } }
                ]
            }
        }"#;
        let unrated_raw = r#"{
            "info": {
                "gameID": "purgeUnrated1",
                "config": { "gameMap": "Europe", "gameMode": "Team", "difficulty": "Easy", "maxPlayers": 2, "infiniteGold": true },
                "start": 1793500600000,
                "end": 1793500900000,
                "num_turns": 3000,
                "winner": ["team", "Humans", "u1"],
                "players": [
                    { "clientID": "u1", "publicID": "delPub1", "username": "SecretGuy", "clanTag": "SOLO", "team": "Humans", "stats": { "finalTiles": "5000" } },
                    { "clientID": "u2", "publicID": "keep2", "username": "Bravo", "team": "Humans", "stats": { "finalTiles": "2000" } }
                ]
            }
        }"#;

        let p1 = openfront::parse_game_detail(rated_raw, None).unwrap();
        let p2 = openfront::parse_game_detail(unrated_raw, None).unwrap();
        assert!(ingest_match(&pool, &p1).await.unwrap());
        assert!(ingest_match(&pool, &p2).await.unwrap());

        let summary =
            purge_deleted_players(&pool, &["delPub1".to_string(), "REDACTED".to_string()])
                .await
                .unwrap();
        assert_eq!(summary.requested, 1);
        assert_eq!(summary.players_deleted, 1);
        assert_eq!(summary.matches_scrubbed, 2);
        assert_eq!(summary.nations_updated, 1);

        // Player, participant, history, and empty SOLO clan are gone.
        assert!(get_player_detail(&pool, "delPub1").await.unwrap().is_none());
        assert!(get_clan_detail(&pool, "SOLO").await.unwrap().is_none());

        // Raw JSON and labels on both rated & unrated matches no longer contain deleted info.
        let rows = sqlx::query("SELECT external_id, winner_label, raw_json FROM matches")
            .fetch_all(&pool)
            .await
            .unwrap();
        for r in rows {
            let ext: String = r.get("external_id");
            let label: String = r.get("winner_label");
            let raw: String = r.get("raw_json");
            assert!(
                !raw.contains("delPub1"),
                "raw_json leaked publicID in {ext}"
            );
            assert!(
                !raw.contains("SecretGuy"),
                "raw_json leaked username in {ext}"
            );
            assert!(!raw.contains("SOLO"), "raw_json leaked clanTag in {ext}");
            assert!(
                !label.contains("SecretGuy"),
                "winner_label leaked username in {ext}"
            );
        }

        // Unrated match detail fallback displays REDACTED.
        let unrated_detail = get_match_detail(&pool, "purgeUnrated1")
            .await
            .unwrap()
            .unwrap();
        assert!(
            unrated_detail
                .participants
                .iter()
                .all(|p| p.external_id != "delPub1" && p.name != "SecretGuy")
        );

        // Full replay must not resurrect the deleted player or clan (5 remaining active players).
        let replay = replay_all_matches(&pool).await.unwrap();
        assert_eq!(replay.players, 5);
        assert!(get_player_detail(&pool, "delPub1").await.unwrap().is_none());
        assert!(get_clan_detail(&pool, "SOLO").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn ai_nations_ranked_by_name_and_survive_replay() {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        let raw = r#"{
            "gitCommit": "abc123def456",
            "info": {
                "gameID": "gTribe1",
                "num_turns": 4000,
                "config": { "gameMap": "White Sea", "difficulty": "Hard", "maxPlayers": 12 },
                "tribes": [
                    { "name": "ROYS" },
                    { "name": "Pre-Sapient Horde" },
                    { "name": "roys" }
                ],
                "players": [
                    { "clientID": "c1", "username": "Alpha", "team": "Humans", "publicID": "p1", "stats": { "attacks": ["800000","200000","0"], "conquests": ["0","2","5"], "tiles": ["60000"], "finalTiles": "50000", "peakTroops": "600000", "gold": ["300000","100000","200000","0","0","0"], "units": { "city": ["4","1","0"], "wshp": ["4","4","0","1"] }, "boats": { "trans": ["0","0","0","5","0"] } } },
                    { "clientID": "c2", "username": "Beta", "team": "Humans", "publicID": "p2", "stats": { "attacks": ["300000","100000","0"], "conquests": ["0","0","2"], "tiles": ["20000"], "finalTiles": "15000", "peakTroops": "200000", "gold": ["100000","50000","50000","0","0","0"], "units": { "city": ["2","0","0"] } } }
                ],
                "start": 1793491270407,
                "end": 1793491695069,
                "duration": 424,
                "winner": ["team", "Nations"]
            }
        }"#;
        let parsed = openfront::parse_game_detail(raw, None).unwrap();
        assert_eq!(parsed.git_commit.as_deref(), Some("abc123def456"));
        assert_eq!(parsed.ai_nations.len(), 2);
        assert!(ingest_match(&pool, &parsed).await.unwrap());

        let page = list_ai_nations(&pool, Some("sapient"), None, None, 25, 0)
            .await
            .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].name, "Pre-Sapient Horde");
        assert_eq!(page.items[0].wins, 1);

        let detail = get_ai_nation_detail(&pool, "ROYS").await.unwrap().unwrap();
        assert_eq!(detail.nation.name, "ROYS");
        assert_eq!(detail.recent_matches.len(), 1);

        let summary = replay_all_matches(&pool).await.unwrap();
        assert_eq!(summary.ai_nations, 2);
        assert_eq!(summary.rated_matches, 1);
    }

    #[tokio::test]
    async fn only_verified_matches_change_ratings() {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        let cfg = WeightsConfig::default();
        assert!(!cfg.rate_unverified);
        let raw = |game: &str, a: &str, b: &str, start: i64| {
            let player = |id: &str| {
                format!(
                    r#"{{ "clientID": "c{id}", "username": "{id}", "team": "Humans", "publicID": "{id}", "stats": {{ "attacks": ["600000","100000","0"], "conquests": ["0","2","3"], "tiles": ["50000"], "finalTiles": "40000", "peakTroops": "500000", "gold": ["250000","50000","120000","0","0","0"] }} }}"#
                )
            };
            format!(
                r#"{{ "gitCommit": "commitA", "info": {{ "gameID": "{game}", "num_turns": 3000,
                    "config": {{ "gameMap": "World", "difficulty": "Hard", "maxPlayers": 10 }},
                    "tribes": [{{ "name": "ROYS" }}], "players": [{}, {}],
                    "start": {start}, "end": {}, "duration": 300, "winner": ["team", "Humans"] }} }}"#,
                player(a),
                player(b),
                start + 300_000
            )
        };
        for (game, a, b, start) in [
            ("gDone", "pubA", "pubB", 1_793_500_000_000),
            ("gWaits", "pubB", "pubC", 1_793_600_000_000),
        ] {
            let parsed = openfront::parse_game_detail(&raw(game, a, b, start), None).unwrap();
            let mut tx = begin_write(&pool).await.unwrap();
            apply_match_in_tx(&mut tx, &parsed, None, &cfg)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        let count = |sql: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(sql)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        // New matches are stored, but nobody gets a rating from them yet.
        assert_eq!(
            count("SELECT COUNT(*) FROM matches WHERE rating_swing = 'Pending'").await,
            2
        );
        assert_eq!(count("SELECT COUNT(*) FROM players").await, 0);
        assert_eq!(count("SELECT COUNT(*) FROM ai_nations").await, 0);
        let detail = get_match_detail(&pool, "gWaits").await.unwrap().unwrap();
        assert!(!detail.summary.rated);
        assert!(detail.summary.unrated_reason.unwrap().contains("verified"));

        let req = WorkerSubmitRequest {
            worker_id: "w1".to_string(),
            telemetry_version: TELEMETRY_VERSION,
            matches_per_min: None,
            results: vec![SubmittedMatchResult {
                game_id: "gDone".to_string(),
                status: "verified".to_string(),
                error: None,
                facts: Some(Box::new(replay_facts::test_facts(
                    "gDone",
                    &["pubA", "pubB"],
                ))),
            }],
        };
        assert_eq!(submit_replay_results(&pool, req).await.unwrap().accepted, 1);

        // An id that feature rows still use is not given to another player.
        sqlx::query("UPDATE player_features SET player_id = 500 WHERE public_id = 'pubA'")
            .execute(&pool)
            .await
            .unwrap();
        for _ in 0..2 {
            let summary = replay_all_matches_v2(&pool, &cfg).await.unwrap();
            assert_eq!((summary.rated_matches, summary.players), (1, 2));
            assert_eq!(
                count("SELECT COUNT(*) FROM players WHERE external_id = 'pubC'").await,
                0
            );
            assert_eq!(count("SELECT MIN(id) FROM players").await, 501);
            assert_eq!(count("SELECT MAX(games_played) FROM players").await, 1);
            assert_eq!(count("SELECT games_played FROM ai_nations").await, 1);
            assert_eq!(
                count("SELECT COUNT(*) FROM matches WHERE elo_mode = 'full' AND rating_swing <> 'Pending'").await,
                1
            );
        }
    }

    /// Everything a rebuild writes, without its timestamps.
    async fn rating_tables(pool: &SqlitePool) -> Vec<String> {
        let mut out = Vec::new();
        for sql in [
            "SELECT json_array(id, external_id, handle, clan_tag, rating, rd, last_delta, wins, losses, streak, games_played, updated_at) FROM players ORDER BY id",
            "SELECT json_array(external_id, rating_swing, elo_mode, lobby_offset) FROM matches ORDER BY external_id",
            "SELECT json_array(match_id, player_id, won, rating_before, rating_after, delta) FROM match_participants ORDER BY 1",
            "SELECT json_array(match_id, player_id, rating, delta, recorded_at) FROM rating_history ORDER BY 1",
            "SELECT json_array(tag, avg_rating, last_delta, active_players, wins, losses) FROM nations ORDER BY tag",
            "SELECT json_array(name, rating, last_delta, wins, losses, games_played) FROM ai_nations ORDER BY name",
        ] {
            let rows: Vec<String> = sqlx::query_scalar(sql).fetch_all(pool).await.unwrap();
            assert!(!rows.is_empty(), "{sql}");
            out.extend(rows);
        }
        out
    }

    #[tokio::test]
    async fn a_verified_match_changes_only_its_players_and_equals_a_full_recount() {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        let cfg = WeightsConfig::default();
        let games = [
            ("g1", ["pubA", "pubB"], "Humans", 1_793_500_000_000_i64),
            ("g2", ["pubB", "pubC"], "Nations", 1_793_600_000_000),
            ("g3", ["pubA", "pubC"], "Humans", 1_793_700_000_000),
        ];
        for (game, ids, winner, start) in games {
            let players = ids.map(|id| {
                let clan = if id == "pubC" { "TWO" } else { "ONE" };
                format!(
                    r#"{{ "clientID": "c{id}", "username": "{id}", "clanTag": "{clan}", "team": "Humans", "publicID": "{id}", "stats": {{ "attacks": ["600000","100000","0"], "conquests": ["0","2","3"], "tiles": ["50000"], "finalTiles": "40000", "gold": ["250000","50000","120000","0","0","0"] }} }}"#
                )
            });
            let raw = format!(
                r#"{{ "gitCommit": "commitA", "info": {{ "gameID": "{game}", "num_turns": 3000,
                    "config": {{ "gameMap": "World", "difficulty": "Hard", "maxPlayers": 10 }},
                    "tribes": [{{ "name": "ROYS" }}], "players": [{}],
                    "start": {start}, "end": {}, "duration": 300, "winner": ["team", "{winner}"] }} }}"#,
                players.join(","),
                start + 300_000
            );
            let parsed = openfront::parse_game_detail(&raw, None).unwrap();
            let mut tx = begin_write(&pool).await.unwrap();
            apply_match_in_tx(&mut tx, &parsed, None, &cfg)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        assert_eq!(rate_verified_matches(&pool, &cfg).await.unwrap(), 0);

        let player = |id: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (f64, i64, String)>(
                    "SELECT rating, games_played, updated_at FROM players WHERE external_id = ?1",
                )
                .bind(id)
                .fetch_optional(&pool)
                .await
                .unwrap()
            }
        };
        let mut before_g2 = None;
        for (game, ids, _, _) in games {
            let req = WorkerSubmitRequest {
                worker_id: "w1".to_string(),
                telemetry_version: TELEMETRY_VERSION,
                matches_per_min: None,
                results: vec![SubmittedMatchResult {
                    game_id: game.to_string(),
                    status: "verified".to_string(),
                    error: None,
                    facts: Some(Box::new(replay_facts::test_facts(game, &ids))),
                }],
            };
            submit_replay_results(&pool, req).await.unwrap();
            assert_eq!(rate_verified_matches(&pool, &cfg).await.unwrap(), 1);
            assert_eq!(rate_verified_matches(&pool, &cfg).await.unwrap(), 0);
            match game {
                "g1" => {
                    assert_eq!(player("pubC").await, None);
                    before_g2 = player("pubA").await;
                    assert_eq!(before_g2.as_ref().unwrap().1, 1);
                }
                "g2" => {
                    assert_eq!(player("pubA").await, before_g2, "pubA did not play g2");
                    assert_eq!(player("pubB").await.unwrap().1, 2);
                }
                _ => assert_eq!(player("pubA").await.unwrap().1, 2),
            }
        }

        let live = rating_tables(&pool).await;
        replay_all_matches_v2(&pool, &cfg).await.unwrap();
        assert_eq!(live, rating_tables(&pool).await);
    }

    #[tokio::test]
    async fn rating_history_ends_at_the_current_rating() {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        let games = RATING_HISTORY_LIMIT + 5;
        // Every match is worth +1. Each pair overlaps: the match that started first ends last.
        for sql in [
            "INSERT INTO players (id, external_id, handle, rating, games_played, updated_at)
             VALUES (1, 'pubA', 'A', 1000.0 + ?1, ?1, '2026-12-01T00:00:00.000Z')",
            "WITH RECURSIVE g(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM g WHERE n < ?1)
             INSERT INTO matches (id, external_id, map, mode, difficulty, winner_label,
                runner_up_label, rating_swing, started_at, ended_at, raw_json, elo_version, ingested_at)
             SELECT n, 'g' || n, 'World', 'HvN', 'Hard', 'Humans', 'Nations', '1',
                strftime('%Y-%m-%dT%H:%M:%fZ', '2026-11-01', (n * 10) || ' minutes'),
                strftime('%Y-%m-%dT%H:%M:%fZ', '2026-11-01', (n * 10 + 20 + (n % 2) * 15) || ' minutes'),
                '{}', 'v', '2026-12-01T00:00:00.000Z'
             FROM g",
            "INSERT INTO rating_history (player_id, match_id, rating, delta, recorded_at)
             SELECT 1, id, 1000.0 + id, 1.0, ended_at FROM matches WHERE id <= ?1 ORDER BY id",
        ] {
            sqlx::query(sql).bind(games).execute(&pool).await.unwrap();
        }

        let detail = get_player_detail(&pool, "pubA").await.unwrap().unwrap();
        let points = &detail.rating_history;
        assert_eq!(points.len() as i64, RATING_HISTORY_LIMIT);
        assert_eq!(points.last().unwrap().rating, detail.player.rating);
        for pair in points.windows(2) {
            assert_eq!(pair[0].rating + pair[1].delta, pair[1].rating);
        }
    }

    #[tokio::test]
    async fn replay_preserves_stable_player_ids_promotes_full_mode_and_purge_cleans_features() {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        // Ingest Match 2 (newer) BEFORE Match 1 (older) so chronological replay order differs from insert order!
        let m2 = r#"{
            "gitCommit": "commitA",
            "info": {
                "gameID": "gNewer",
                "num_turns": 3000,
                "config": { "gameMap": "World", "difficulty": "Hard", "maxPlayers": 10 },
                "players": [
                    { "clientID": "c1", "username": "PlayerB", "team": "Humans", "publicID": "pubB", "stats": { "attacks": ["500000","100000","0"], "conquests": ["0","2","2"], "tiles": ["40000"], "finalTiles": "35000", "peakTroops": "400000", "gold": ["200000","50000","100000","0","0","0"], "units": { "city": ["3","0","0"] } } },
                    { "clientID": "c2", "username": "PlayerC", "team": "Humans", "publicID": "pubC", "stats": { "attacks": ["250000","100000","0"], "conquests": ["0","0","1"], "tiles": ["20000"], "finalTiles": "15000", "peakTroops": "200000", "gold": ["100000","25000","50000","0","0","0"], "units": { "city": ["1","0","0"] } } }
                ],
                "start": 1793600000000,
                "end": 1793600300000,
                "duration": 300,
                "winner": ["team", "Humans"]
            }
        }"#;
        let m1 = r#"{
            "gitCommit": "commitA",
            "info": {
                "gameID": "gOlder",
                "num_turns": 3000,
                "config": { "gameMap": "France", "difficulty": "Hard", "maxPlayers": 10 },
                "players": [
                    { "clientID": "c1", "username": "PlayerA", "team": "Humans", "publicID": "pubA", "stats": { "attacks": ["600000","100000","0"], "conquests": ["0","2","3"], "tiles": ["50000"], "finalTiles": "40000", "peakTroops": "500000", "gold": ["250000","50000","120000","0","0","0"], "units": { "city": ["4","0","0"] } } },
                    { "clientID": "c2", "username": "PlayerB", "team": "Humans", "publicID": "pubB", "stats": { "attacks": ["300000","100000","0"], "conquests": ["0","1","1"], "tiles": ["25000"], "finalTiles": "20000", "peakTroops": "250000", "gold": ["120000","30000","60000","0","0","0"], "units": { "city": ["2","0","0"] } } }
                ],
                "start": 1793500000000,
                "end": 1793500300000,
                "duration": 300,
                "winner": ["team", "Humans"]
            }
        }"#;
        ingest_match(&pool, &openfront::parse_game_detail(m2, None).unwrap())
            .await
            .unwrap();
        ingest_match(&pool, &openfront::parse_game_detail(m1, None).unwrap())
            .await
            .unwrap();

        let id_before_a: i64 =
            sqlx::query_scalar("SELECT id FROM players WHERE external_id = 'pubA'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let id_before_b: i64 =
            sqlx::query_scalar("SELECT id FROM players WHERE external_id = 'pubB'")
                .fetch_one(&pool)
                .await
                .unwrap();

        // Rows from before telemetry v3 are never used for ratings.
        sqlx::query(
            "INSERT INTO player_features (game_id, player_id, survival_secs, troops_gen, troops_sent_net,
                troops_sent_qual, troops_recv, gold_gen, gold_sent_net, gold_sent_qual, gold_recv,
                allied_rail_gold, allied_trade_gold, nation_kills_milli, nation_spawnkills_milli, bot_kills,
                nation_troops_killed, tank_score, enemy_assets, naval_denial, net_enemy_nuke_dmg, sams_teammate,
                units_built, structures_fed_milli, peak_tiles, active_ticks, unbordered_cap_ticks,
                unbordered_regen_waste, betrayals)
             VALUES ('gOlder', ?1, 300, 9, 0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0)",
        )
        .bind(id_before_a)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE matches SET telemetry_status = 'verified' WHERE external_id = 'gOlder'",
        )
        .execute(&pool)
        .await
        .unwrap();
        replay_all_matches(&pool).await.unwrap();
        let mode_of = |id: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, String>(
                    "SELECT elo_mode FROM matches WHERE external_id = ?1",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(mode_of("gOlder").await, "lite");
        let status_of = |id: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (String, Option<String>, i64)>(
                    "SELECT telemetry_status, telemetry_error, telemetry_attempts FROM matches WHERE external_id = ?1",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(requeue_outdated_matches(&pool).await.unwrap(), 1);
        assert_eq!(status_of("gOlder").await.0, "pending");

        let submit = |facts: Option<MatchFacts>, status: &str| {
            let req = WorkerSubmitRequest {
                worker_id: "w1".to_string(),
                telemetry_version: TELEMETRY_VERSION,
                matches_per_min: Some(12.5),
                results: vec![SubmittedMatchResult {
                    game_id: "gOlder".to_string(),
                    status: status.to_string(),
                    error: None,
                    facts: facts.map(Box::new),
                }],
            };
            submit_replay_results(&pool, req)
        };

        // A "verified" result without facts, or with facts that do not add up, is quarantined.
        submit(None, "verified").await.unwrap();
        let (status, error, attempts) = status_of("gOlder").await;
        assert_eq!((status.as_str(), attempts), ("pending", 1));
        assert_eq!(error.as_deref(), Some("quarantined: no facts"));
        let mut broken = replay_facts::test_facts("gOlder", &["pubA", "pubB"]);
        broken.players[0].state.troops[39] += 1_000;
        submit(Some(broken), "verified").await.unwrap();
        submit(None, "failed").await.unwrap();
        assert_eq!(
            status_of("gOlder").await.0,
            "failed",
            "third failure is final"
        );
        let nothing: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM facts.player_facts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(nothing, 0);

        // pubA idles with a full army. A split-start map excuses that, other maps do not, both for
        // new results and when stored facts are derived again.
        let set_map = |map: String| {
            let pool = pool.clone();
            async move {
                sqlx::query("UPDATE matches SET map = ?1 WHERE external_id = 'gOlder'")
                    .bind(map)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        };
        let cap_ticks = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT SUM(unbordered_cap_ticks) FROM player_features WHERE game_id = 'gOlder' AND telemetry_ver = 3",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let own_map: String =
            sqlx::query_scalar("SELECT map FROM matches WHERE external_id = 'gOlder'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let mut idle = replay_facts::test_facts("gOlder", &["pubA", "pubB"]);
        idle.players[0].fill = {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode([200_u8; 400])
        };
        idle.players[0]
            .flows
            .insert("intents".into(), vec![1, 1, 1, 1]);
        set_map("Four Islands".into()).await;
        let ok = submit(Some(idle), "verified").await.unwrap();
        assert_eq!((ok.accepted, ok.feature_rows), (1, 2));
        assert_eq!(status_of("gOlder").await.0, "verified");
        assert_eq!(cap_ticks().await, 0);
        set_map("World".into()).await;
        rederive_features(&pool, &[]).await.unwrap();
        assert!(cap_ticks().await > 0);
        set_map("Four Islands".into()).await;
        rederive_features(&pool, &[]).await.unwrap();
        assert_eq!(cap_ticks().await, 0);
        set_map(own_map).await;

        // Re-deriving from the stored facts gives the same rows.
        let gen_sum = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT SUM(troops_gen) FROM player_features WHERE game_id = 'gOlder' AND telemetry_ver = 3",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let before = gen_sum().await;
        assert!(before > 0);
        sqlx::query("UPDATE player_features SET troops_gen = 0")
            .execute(&pool)
            .await
            .unwrap();
        let other = ["gOther".to_string()];
        assert_eq!(rederive_features(&pool, &other).await.unwrap(), (0, 0));
        assert_eq!(gen_sum().await, 0, "other matches stay as they are");
        let this = ["gOlder".to_string()];
        assert_eq!(rederive_features(&pool, &this).await.unwrap(), (1, 2));
        assert_eq!(rederive_features(&pool, &[]).await.unwrap(), (1, 2));
        assert_eq!(gen_sum().await, before);
        assert_eq!(requeue_outdated_matches(&pool).await.unwrap(), 0);

        // Run `--replay` TWICE — player IDs must remain identical and gOlder must promote to 'full'!
        for _ in 0..2 {
            let summary = replay_all_matches(&pool).await.unwrap();
            assert_eq!(summary.rated_matches, 2);
            let id_after_a: i64 =
                sqlx::query_scalar("SELECT id FROM players WHERE external_id = 'pubA'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let id_after_b: i64 =
                sqlx::query_scalar("SELECT id FROM players WHERE external_id = 'pubB'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(id_after_a, id_before_a);
            assert_eq!(id_after_b, id_before_b);
            let mode: String =
                sqlx::query_scalar("SELECT elo_mode FROM matches WHERE external_id = 'gOlder'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(mode, "full");
        }

        // Purging pubA must also remove its rows from `player_features`.
        let purge = purge_deleted_players(&pool, &["pubA".to_string()])
            .await
            .unwrap();
        assert_eq!(purge.players_deleted, 1);
        let remaining_a_feats: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM player_features WHERE player_id = ?1")
                .bind(id_before_a)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(remaining_a_feats, 0);
        let remaining_b_feats: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM player_features WHERE player_id = ?1")
                .bind(id_before_b)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(remaining_b_feats, 1);
        let facts_left: Vec<String> =
            sqlx::query_scalar("SELECT public_id FROM facts.player_facts ORDER BY public_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(facts_left, ["pubB"]);
    }

    #[tokio::test]
    async fn distributed_worker_leases_split_disjoint_batches_and_budget() {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        for (idx, map) in ["World", "World", "France", "France", "Turkiye", "Turkiye"]
            .iter()
            .enumerate()
        {
            let raw = format!(
                r#"{{"gitCommit":"cHash1","info":{{"gameID":"gDist{idx}","num_turns":2000,"config":{{"gameMap":"{map}","difficulty":"Hard","maxPlayers":8}},"players":[{{"clientID":"c1","username":"U1","team":"Humans","publicID":"p1","stats":{{"attacks":["1000","0","0"],"tiles":["1000"],"gold":["1000"],"units":{{"city":["1","0","0"]}}}}}},{{"clientID":"c2","username":"U2","team":"Humans","publicID":"p2","stats":{{"attacks":["1000","0","0"],"tiles":["1000"],"gold":["1000"],"units":{{"city":["1","0","0"]}}}}}}],"start":{},"end":{},"duration":200,"winner":["team","Humans"]}}}}"#,
                1793500000000_i64 + (idx as i64) * 10_000,
                1793500200000_i64 + (idx as i64) * 10_000,
            );
            ingest_match(&pool, &openfront::parse_game_detail(&raw, None).unwrap())
                .await
                .unwrap();
        }

        let claim1 = claim_replay_batch(
            &pool,
            &WorkerClaimRequest {
                worker_id: "vm-1".to_string(),
                telemetry_version: TELEMETRY_VERSION,
                only_ready_commits: false,
                label: "vm-primary".to_string(),
                platform: "linux-arm64".to_string(),
                transport: "http".to_string(),
                mode: "backfill".to_string(),
                concurrency: 2,
                shared_api_key: true,
                max_req_per_10s: Some(70),
                preferred_commit: None,
                preferred_map: Some("World".to_string()),
                ready_commits: vec![],
                skip_commits: vec![],
                batch_size: Some(3),
                matches_per_min: Some(4.0),
            },
            120,
        )
        .await
        .unwrap();
        assert_eq!(claim1.commit.as_deref(), Some("cHash1"));
        assert_eq!(claim1.matches.len(), 3);
        assert_eq!(claim1.matches[0].map, "World");
        assert_eq!(claim1.matches[1].map, "World");

        let claim2 = claim_replay_batch(
            &pool,
            &WorkerClaimRequest {
                worker_id: "pc-1".to_string(),
                telemetry_version: TELEMETRY_VERSION,
                only_ready_commits: false,
                label: "local-pc".to_string(),
                platform: "win32-x64".to_string(),
                transport: "ssh-tunnel".to_string(),
                mode: "backfill".to_string(),
                concurrency: 6,
                shared_api_key: true,
                max_req_per_10s: Some(120),
                preferred_commit: None,
                preferred_map: None,
                ready_commits: vec![],
                skip_commits: vec![],
                batch_size: Some(10),
                matches_per_min: Some(25.0),
            },
            120,
        )
        .await
        .unwrap();
        let ids1: HashSet<&str> = claim1.matches.iter().map(|m| m.game_id.as_str()).collect();
        let ids2: HashSet<&str> = claim2.matches.iter().map(|m| m.game_id.as_str()).collect();
        assert!(
            ids1.is_disjoint(&ids2),
            "workers must receive disjoint game leases"
        );
        assert!(!ids2.is_empty());
        // Budget split: pc-1 has weight 6 out of (2 + 6 = 8) => floor(120 * 6/8) = 90 <= 120
        assert_eq!(claim2.openfront_req_per_10s, 90);

        // Release pc-1 leases and verify status reflects live workers.
        let rel = release_replay_leases(
            &pool,
            &WorkerReleaseRequest {
                worker_id: "pc-1".to_string(),
                game_ids: vec![],
                mark_offline: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(rel.released, ids2.len() as i64);

        let st = get_replay_engine_status(&pool).await.unwrap();
        assert_eq!(st.leased_count, 3);
        assert!(!st.active_workers.is_empty());
    }

    /// OpenFront's summary can miss that a player was active. Their telemetry must still count.
    #[tokio::test]
    async fn telemetry_counts_for_players_who_had_no_rating_yet() {
        let pool = init_pool("sqlite::memory:").await.unwrap();
        let raw = r#"{
            "info": {
                "gameID": "gSolo",
                "num_turns": 4000,
                "config": { "gameMap": "World", "difficulty": "Hard", "maxPlayers": 10 },
                "players": [
                    { "clientID": "c1", "username": "A", "team": "Humans", "publicID": "pubA", "stats": { "attacks": ["600000","100000","0"], "tiles": ["50000"], "finalTiles": "40000", "gold": ["250000"] } },
                    { "clientID": "c2", "username": "Late", "team": "Humans", "publicID": "pubLate" }
                ],
                "start": 1793500000000, "end": 1793500400000, "duration": 400,
                "winner": ["team", "Humans"]
            }
        }"#;
        ingest_match(&pool, &openfront::parse_game_detail(raw, None).unwrap())
            .await
            .unwrap();
        let count = |sql: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(sql)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(count("SELECT COUNT(*) FROM players").await, 0);

        let facts = replay_facts::test_facts("gSolo", &["pubA", "pubLate"]);
        let sent = submit_replay_results(
            &pool,
            WorkerSubmitRequest {
                worker_id: "w1".to_string(),
                telemetry_version: TELEMETRY_VERSION,
                matches_per_min: None,
                results: vec![SubmittedMatchResult {
                    game_id: "gSolo".to_string(),
                    status: "verified".to_string(),
                    error: None,
                    facts: Some(Box::new(facts)),
                }],
            },
        )
        .await
        .unwrap();
        assert_eq!(sent.feature_rows, 2);
        for _ in 0..2 {
            replay_all_matches(&pool).await.unwrap();
            let rated: Vec<(String, i64)> =
                sqlx::query_as("SELECT external_id, wins FROM players ORDER BY external_id")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert_eq!(rated, [("pubA".into(), 1), ("pubLate".into(), 1)]);
        }
        let loaded = load_calibration_matches(&pool).await.unwrap();
        assert_eq!(loaded[0].features[0].external_id, "pubLate");
        assert_eq!(loaded[0].features[1].external_id, "pubA");

        // Deletion must not depend on a row in `players` either.
        sqlx::query("DELETE FROM players")
            .execute(&pool)
            .await
            .unwrap();
        purge_deleted_players(&pool, &["pubLate".to_string()])
            .await
            .unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM player_features").await, 1);
        assert_eq!(count("SELECT COUNT(*) FROM facts.player_facts").await, 1);
    }

    /// Workers write all the time. Writers have to queue instead of failing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn writers_wait_for_each_other() {
        let dir = std::env::temp_dir().join(format!("hvn-writers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!(
            "sqlite://{}?mode=rwc",
            dir.join("t.db").display().to_string().replace('\\', "/")
        );
        let pool = init_pool(&url).await.unwrap();
        let mut tasks = tokio::task::JoinSet::new();
        for task in 0..4 {
            let pool = pool.clone();
            tasks.spawn(async move {
                for n in 0..25 {
                    // Like a purge: read first, then write.
                    let mut tx = begin_write(&pool).await?;
                    let seen: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM nations")
                        .fetch_one(&mut *tx)
                        .await?;
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    sqlx::query("INSERT INTO nations (name, tag, updated_at) VALUES (?1, ?1, 'x')")
                        .bind(format!("{task}-{n}-{seen}"))
                        .execute(&mut *tx)
                        .await?;
                    tx.commit().await?;
                    purge_deleted_players(&pool, &["nobody".to_string()]).await?;
                }
                Ok::<_, sqlx::Error>(())
            });
        }
        while let Some(done) = tasks.join_next().await {
            done.unwrap().unwrap();
        }
        pool.close().await;
        // Windows can hold the files a moment longer; leftovers in the temp folder do no harm.
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `HVN_DB_COPY=<sqlite url of a disposable copy> HVN_FACTS_DIR=<audit output> \
    ///  cargo test real_database -- --ignored`
    #[tokio::test]
    #[ignore = "changes the database it is given; needs a copy of a real one"]
    async fn real_database_replays_repeatably_and_forgets_deleted_players() {
        let pool = init_pool(&std::env::var("HVN_DB_COPY").unwrap())
            .await
            .unwrap();
        let ratings = || async {
            sqlx::query_as::<_, (i64, String, f64, i64)>(
                "SELECT id, external_id, rating, wins + losses FROM players ORDER BY id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        requeue_outdated_matches(&pool).await.unwrap();
        for file in std::fs::read_dir(std::env::var("HVN_FACTS_DIR").unwrap()).unwrap() {
            let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
            let mut recorded: serde_json::Value = serde_json::from_str(&text).unwrap();
            let facts: MatchFacts = serde_json::from_value(recorded["facts"].take()).unwrap();
            let (game_id, players) = (facts.game_id.clone(), facts.players.len());
            let sent = submit_replay_results(
                &pool,
                WorkerSubmitRequest {
                    worker_id: "test".to_string(),
                    telemetry_version: TELEMETRY_VERSION,
                    matches_per_min: None,
                    results: vec![SubmittedMatchResult {
                        game_id: game_id.clone(),
                        status: "verified".to_string(),
                        error: None,
                        facts: Some(Box::new(facts)),
                    }],
                },
            )
            .await
            .unwrap();
            assert_eq!(
                (sent.accepted, sent.feature_rows),
                (1, players),
                "{game_id}"
            );
        }
        let started = std::time::Instant::now();
        let first = replay_all_matches(&pool).await.unwrap();
        eprintln!("replay took {:?}: {first:?}", started.elapsed());
        let before = ratings().await;
        let not_promoted: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM matches m WHERE telemetry_status = 'verified' AND elo_mode <> 'full'
             AND EXISTS (SELECT 1 FROM player_features f WHERE f.game_id = m.external_id AND f.telemetry_ver >= 3)",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(not_promoted, 0);
        replay_all_matches(&pool).await.unwrap();
        assert_eq!(before, ratings().await);

        // The players with the most facts and the most matches.
        let mut ids: Vec<String> = sqlx::query_scalar(
            "SELECT public_id FROM facts.player_facts GROUP BY public_id ORDER BY COUNT(*) DESC, public_id LIMIT 2",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        ids.extend(
            sqlx::query_scalar::<_, String>(
                "SELECT external_id FROM players ORDER BY wins + losses DESC, id LIMIT 2",
            )
            .fetch_all(&pool)
            .await
            .unwrap(),
        );
        purge_deleted_players(&pool, &ids).await.unwrap();
        replay_all_matches(&pool).await.unwrap();
        for id in &ids {
            for sql in [
                "SELECT COUNT(*) FROM players WHERE external_id = ?1",
                "SELECT COUNT(*) FROM facts.player_facts WHERE public_id = ?1",
                "SELECT COUNT(*) FROM player_features WHERE public_id = ?1",
                "SELECT COUNT(*) FROM matches WHERE instr(raw_json, ?1) > 0",
            ] {
                let left: i64 = sqlx::query_scalar(sql)
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                assert_eq!(left, 0, "{sql}");
            }
        }
    }
}

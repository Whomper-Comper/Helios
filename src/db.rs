//! SQLite persistence, migrations, idempotent match ingestion, replay, and read queries.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use chrono::Utc;
use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool, Transaction};

use crate::elo::{self, MatchParticipantInput, PlayerRatingState};
use crate::openfront::{self, ParsedMatch};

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
    let pool = SqlitePoolOptions::new()
        .max_connections(max_conns)
        .connect_with(opts)
        .await?;

    sqlx::migrate!("./migrations").run(&pool).await?;
    Ok(pool)
}

fn ensure_parent_dir(database_url: &str) {
    let without_scheme = database_url
        .strip_prefix("sqlite://")
        .or_else(|| database_url.strip_prefix("sqlite:"))
        .unwrap_or(database_url);
    let path_part = without_scheme.split('?').next().unwrap_or(without_scheme);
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
    let mut tx = pool.begin().await?;

    let exists: Option<i64> = sqlx::query_scalar("SELECT id FROM matches WHERE external_id = ?1")
        .bind(&parsed.external_id)
        .fetch_optional(&mut *tx)
        .await?;

    if exists.is_some() {
        tx.commit().await?;
        return Ok(false);
    }

    apply_match_in_tx(&mut tx, parsed, None).await?;
    tx.commit().await?;
    Ok(true)
}

/// Deterministically wipe derived ratings/tables and replay all stored `matches.raw_json`
/// in strict chronological order `(started_at ASC, external_id ASC)`.
///
/// Useful whenever the temporary win-based Elo (`temp-win-v1`) is swapped for a new formula.
pub async fn replay_all_matches(pool: &SqlitePool) -> Result<usize, sqlx::Error> {
    let mut tx = pool.begin().await?;

    let stored = sqlx::query(
        "SELECT id, openfront_numeric_id, raw_json FROM matches ORDER BY started_at ASC, external_id ASC",
    )
    .fetch_all(&mut *tx)
    .await?;

    sqlx::query("DELETE FROM rating_history")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM match_participants")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM players").execute(&mut *tx).await?;
    sqlx::query("DELETE FROM nations").execute(&mut *tx).await?;

    let mut replayed = 0usize;
    for row in stored {
        let match_id: i64 = row.get("id");
        let numeric_id: Option<String> = row.get("openfront_numeric_id");
        let raw_json: String = row.get("raw_json");

        if let Ok(mut parsed) = openfront::parse_game_detail(&raw_json, None) {
            parsed.openfront_numeric_id = numeric_id;
            apply_match_in_tx(&mut tx, &parsed, Some(match_id)).await?;
            replayed += 1;
        }
    }

    tx.commit().await?;
    Ok(replayed)
}

async fn apply_match_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    parsed: &ParsedMatch,
    existing_match_id: Option<i64>,
) -> Result<(), sqlx::Error> {
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut touched_nations: HashSet<i64> = HashSet::new();

    // 1. Load existing player state and resolve nation IDs.
    let mut existing_ids: HashMap<String, (Option<i64>, Option<i64>, PlayerRatingState)> =
        HashMap::new();
    let mut resolved_nations: HashMap<String, i64> = HashMap::new();
    let mut elo_inputs = Vec::with_capacity(parsed.participants.len());

    for p in &parsed.participants {
        if let Some(tag) = &p.clan_tag
            && !resolved_nations.contains_key(tag)
        {
            let nid = ensure_nation(tx, tag, &now).await?;
            resolved_nations.insert(tag.clone(), nid);
            touched_nations.insert(nid);
        }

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
            if let Some(pn) = prev_nation {
                touched_nations.insert(pn);
            }
            let st = PlayerRatingState {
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
            (None, None, PlayerRatingState::new(&p.external_id))
        };

        elo_inputs.push(MatchParticipantInput {
            state: state.clone(),
            won: p.won,
        });
        existing_ids.insert(
            p.external_id.clone(),
            (player_id_opt, prev_nation_opt, state),
        );
    }

    // 2. Run pure temporary win-based Elo calculation.
    let updates = elo::evaluate_match(&parsed.difficulty, &elo_inputs);
    let rating_swing = elo::format_rating_swing(&updates);

    // 3. Insert or update `matches` row.
    let match_id = if let Some(mid) = existing_match_id {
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
        .bind(elo::ELO_VERSION)
        .bind(mid)
        .execute(&mut **tx)
        .await?;
        mid
    } else {
        let res = sqlx::query(
            "INSERT INTO matches (
                external_id, openfront_numeric_id, map, mode, difficulty,
                num_players, max_players, humans_won, winner_label, runner_up_label,
                rating_swing, started_at, ended_at, duration_secs, raw_json, elo_version, ingested_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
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
        .bind(elo::ELO_VERSION)
        .bind(&now)
        .execute(&mut **tx)
        .await?;
        res.last_insert_rowid()
    };

    // 4. Upsert players, match_participants, and rating_history.
    for (p, upd) in parsed.participants.iter().zip(updates.iter()) {
        let (player_id_opt, prev_nation_opt, _) = existing_ids
            .get(&p.external_id)
            .cloned()
            .unwrap_or((None, None, PlayerRatingState::new(&p.external_id)));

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
    .bind(elo::INITIAL_RATING)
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

// ---------------------------------------------------------------------------
// Read-only query models & helpers for src/api.rs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct HealthStats {
    pub db_ok: bool,
    pub ingest_mode: String,
    pub last_sync_at: Option<String>,
    pub backfill_cursor: Option<String>,
    pub tracked_players: i64,
    pub tracked_nations: i64,
    pub tracked_matches: i64,
}

pub async fn health_stats(pool: &SqlitePool) -> HealthStats {
    let counts = sqlx::query(
        "SELECT
            (SELECT COUNT(*) FROM players) AS players_cnt,
            (SELECT COUNT(*) FROM nations WHERE active_players > 0) AS nations_cnt,
            (SELECT COUNT(*) FROM matches) AS matches_cnt",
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
            HealthStats {
                db_ok: true,
                ingest_mode,
                last_sync_at,
                backfill_cursor,
                tracked_players: row.get("players_cnt"),
                tracked_nations: row.get("nations_cnt"),
                tracked_matches: row.get("matches_cnt"),
            }
        }
        Err(_) => HealthStats {
            db_ok: false,
            ingest_mode: "error".to_string(),
            last_sync_at: None,
            backfill_cursor: None,
            tracked_players: 0,
            tracked_nations: 0,
            tracked_matches: 0,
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
    let search =
        f.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{s}%"));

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

    let mut count_qb = QueryBuilder::<Sqlite>::new(
        "SELECT COUNT(*) FROM players p LEFT JOIN nations n ON n.id = p.nation_id WHERE 1=1",
    );
    if let Some(reg) = region {
        count_qb.push(" AND p.region = ").push_bind(reg);
    }
    if let Some(ref pat) = search {
        count_qb
            .push(" AND (p.handle LIKE ")
            .push_bind(pat)
            .push(" OR p.external_id LIKE ")
            .push_bind(pat)
            .push(" OR COALESCE(n.name, '') LIKE ")
            .push_bind(pat)
            .push(")");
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
            FROM players p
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
            .push(" OR r.external_id LIKE ")
            .push_bind(pat)
            .push(" OR COALESCE(r.nation_name, '') LIKE ")
            .push_bind(pat)
            .push(")");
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
            PlayerRow {
                id: r.get("id"),
                external_id: r.get("external_id"),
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
        elo_version: elo::ELO_VERSION,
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
    pub recent_matches: Vec<PlayerMatchEntry>,
    pub rating_history: Vec<RatingPoint>,
}

pub async fn get_player_detail(
    pool: &SqlitePool,
    id_or_external: &str,
) -> Result<Option<PlayerDetailResponse>, sqlx::Error> {
    let parsed_id = id_or_external.parse::<i64>().ok();
    let row = sqlx::query(
        "WITH ranked AS (
            SELECT
                p.id, p.external_id, p.handle, p.region, p.rating, p.rd, p.last_delta,
                p.wins, p.losses, p.streak, p.games_played, p.updated_at,
                n.name AS nation_name,
                CASE WHEN p.games_played > 0 THEN (CAST(p.wins AS REAL) * 100.0 / p.games_played) ELSE 0.0 END AS win_rate,
                ROW_NUMBER() OVER (ORDER BY p.rating DESC, p.wins DESC, p.id ASC) AS rank
            FROM players p
            LEFT JOIN nations n ON n.id = p.nation_id
        )
        SELECT id, external_id, rank, handle, nation_name, rating, rd, last_delta,
               wins, losses, streak, games_played, win_rate, region, updated_at
        FROM ranked
        WHERE external_id = ?1 OR (?2 IS NOT NULL AND id = ?2)
        LIMIT 1",
    )
    .bind(id_or_external)
    .bind(parsed_id)
    .fetch_optional(pool)
    .await?;

    let Some(r) = row else {
        return Ok(None);
    };

    let pid: i64 = r.get("id");
    let rating: f64 = r.get("rating");
    let streak_num: i64 = r.get("streak");
    let win_rate_raw: f64 = r.get("win_rate");
    let player = PlayerRow {
        id: pid,
        external_id: r.get("external_id"),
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
            won: mr.get::<i64, _>("won") != 0,
            placement: mr.get("placement"),
            rating_before: mr.get("rating_before"),
            rating_after: mr.get("rating_after"),
            delta: mr.get("delta"),
            duration_secs: mr.get("duration_secs"),
            ended_at: mr.get("ended_at"),
        })
        .collect();

    let history_rows = sqlx::query(
        "SELECT match_id, rating, delta, recorded_at
         FROM rating_history
         WHERE player_id = ?1
         ORDER BY recorded_at ASC, id ASC
         LIMIT 200",
    )
    .bind(pid)
    .fetch_all(pool)
    .await?;

    let rating_history = history_rows
        .into_iter()
        .map(|hr| RatingPoint {
            match_id: hr.get("match_id"),
            rating: hr.get("rating"),
            delta: hr.get("delta"),
            recorded_at: hr.get("recorded_at"),
        })
        .collect();

    Ok(Some(PlayerDetailResponse {
        player,
        elo_version: elo::ELO_VERSION,
        recent_matches,
        rating_history,
    }))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClanRow {
    pub id: i64,
    pub rank: i64,
    pub name: String,
    pub tag: String,
    pub avg_rating: f64,
    pub delta: f64,
    pub active_players: i64,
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
    pub items: Vec<ClanRow>,
}

pub async fn list_clans(
    pool: &SqlitePool,
    sort: Option<&str>,
    dir: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<ClansPage, sqlx::Error> {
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
        Some("activePlayers") | Some("active_players") => {
            format!("active_players {dir_sql}, rank ASC")
        }
        Some("winRate") | Some("win_rate") => format!("win_rate {dir_sql}, wins DESC, rank ASC"),
        _ => format!("avg_rating {dir_sql}, wins DESC, id ASC"),
    };

    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM nations WHERE active_players > 0")
        .fetch_one(pool)
        .await?;

    let mut qb = QueryBuilder::<Sqlite>::new(
        "WITH ranked AS (
            SELECT
                id, name, tag, avg_rating, last_delta, active_players, wins, losses, updated_at,
                CASE WHEN (wins + losses) > 0 THEN (CAST(wins AS REAL) * 100.0 / (wins + losses)) ELSE 0.0 END AS win_rate,
                ROW_NUMBER() OVER (ORDER BY avg_rating DESC, wins DESC, id ASC) AS rank
            FROM nations
            WHERE active_players > 0
        )
        SELECT id, rank, name, tag, avg_rating, last_delta, active_players, wins, losses, win_rate, updated_at
        FROM ranked ORDER BY ",
    );
    qb.push(order_sql);
    qb.push(" LIMIT ")
        .push_bind(limit)
        .push(" OFFSET ")
        .push_bind(offset);

    let rows = qb.build().fetch_all(pool).await?;
    let items = rows
        .into_iter()
        .map(|r| {
            let wr: f64 = r.get("win_rate");
            ClanRow {
                id: r.get("id"),
                rank: r.get("rank"),
                name: r.get("name"),
                tag: r.get("tag"),
                avg_rating: r.get("avg_rating"),
                delta: r.get("last_delta"),
                active_players: r.get("active_players"),
                wins: r.get("wins"),
                losses: r.get("losses"),
                win_rate: (wr * 10.0).round() / 10.0,
                updated_at: r.get("updated_at"),
            }
        })
        .collect();

    let last_sync_at = get_sync_state(pool, "last_sync_at").await.ok().flatten();

    Ok(ClansPage {
        total,
        limit,
        offset,
        elo_version: elo::ELO_VERSION,
        last_sync_at,
        items,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClanDetailResponse {
    pub clan: ClanRow,
    pub elo_version: &'static str,
    pub top_roster: Vec<PlayerRow>,
}

pub async fn get_clan_detail(
    pool: &SqlitePool,
    id_or_tag: &str,
) -> Result<Option<ClanDetailResponse>, sqlx::Error> {
    let parsed_id = id_or_tag.parse::<i64>().ok();
    let upper = id_or_tag.trim().to_ascii_uppercase();

    let row = sqlx::query(
        "WITH ranked AS (
            SELECT
                id, name, tag, avg_rating, last_delta, active_players, wins, losses, updated_at,
                CASE WHEN (wins + losses) > 0 THEN (CAST(wins AS REAL) * 100.0 / (wins + losses)) ELSE 0.0 END AS win_rate,
                ROW_NUMBER() OVER (ORDER BY avg_rating DESC, wins DESC, id ASC) AS rank
            FROM nations
            WHERE active_players > 0
        )
        SELECT id, rank, name, tag, avg_rating, last_delta, active_players, wins, losses, win_rate, updated_at
        FROM ranked
        WHERE tag = ?1 OR (?2 IS NOT NULL AND id = ?2)
        LIMIT 1",
    )
    .bind(&upper)
    .bind(parsed_id)
    .fetch_optional(pool)
    .await?;

    let Some(r) = row else {
        return Ok(None);
    };

    let nid: i64 = r.get("id");
    let wr: f64 = r.get("win_rate");
    let clan = ClanRow {
        id: nid,
        rank: r.get("rank"),
        name: r.get("name"),
        tag: r.get("tag"),
        avg_rating: r.get("avg_rating"),
        delta: r.get("last_delta"),
        active_players: r.get("active_players"),
        wins: r.get("wins"),
        losses: r.get("losses"),
        win_rate: (wr * 10.0).round() / 10.0,
        updated_at: r.get("updated_at"),
    };

    let roster_rows = sqlx::query(
        "WITH ranked AS (
            SELECT
                p.id, p.external_id, p.handle, p.region, p.rating, p.rd, p.last_delta,
                p.wins, p.losses, p.streak, p.games_played, p.updated_at, p.nation_id,
                CASE WHEN p.games_played > 0 THEN (CAST(p.wins AS REAL) * 100.0 / p.games_played) ELSE 0.0 END AS win_rate,
                ROW_NUMBER() OVER (ORDER BY p.rating DESC, p.wins DESC, p.id ASC) AS rank
            FROM players p
        )
        SELECT id, external_id, rank, handle, rating, rd, last_delta,
               wins, losses, streak, games_played, win_rate, region, updated_at
        FROM ranked
        WHERE nation_id = ?1
        ORDER BY rating DESC, wins DESC
        LIMIT 25",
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
        elo_version: elo::ELO_VERSION,
        top_roster,
    }))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiNationRow {
    pub rank: i64,
    pub name: String,
    pub tag: String,
    pub difficulty: String,
    pub rating: f64,
    pub matches: i64,
    pub wins: i64,
    pub losses: i64,
    pub win_rate: f64,
    pub avg_duration_secs: i64,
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
    sort: Option<&str>,
    dir: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<AiNationsPage, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT
            difficulty,
            COUNT(*) AS matches,
            SUM(CASE WHEN humans_won = 0 THEN 1 ELSE 0 END) AS wins,
            SUM(CASE WHEN humans_won = 1 THEN 1 ELSE 0 END) AS losses,
            CAST(ROUND(AVG(duration_secs)) AS INTEGER) AS avg_duration_secs
         FROM matches
         GROUP BY difficulty",
    )
    .fetch_all(pool)
    .await?;

    let mut all: Vec<AiNationRow> = rows
        .into_iter()
        .map(|r| {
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
                rank: 0,
                name: format!("AI Nations ({difficulty})"),
                tag: difficulty.trim().to_ascii_uppercase(),
                rating: elo::difficulty_benchmark(&difficulty),
                difficulty,
                matches,
                wins,
                losses,
                win_rate: wr,
                avg_duration_secs,
            }
        })
        .collect();

    // Assign default rank by benchmark rating desc, then win rate desc.
    all.sort_by(|a, b| {
        b.rating
            .total_cmp(&a.rating)
            .then_with(|| b.win_rate.total_cmp(&a.win_rate))
            .then_with(|| a.name.cmp(&b.name))
    });
    for (idx, item) in all.iter_mut().enumerate() {
        item.rank = (idx + 1) as i64;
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
            Some("matches") => a.matches.cmp(&b.matches),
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
        elo_version: elo::ELO_VERSION,
        last_sync_at,
        items,
    })
}

pub async fn get_ai_nation_detail(
    pool: &SqlitePool,
    difficulty_or_tag: &str,
) -> Result<Option<AiNationDetailResponse>, sqlx::Error> {
    let target = difficulty_or_tag.trim().to_ascii_uppercase();
    let page = list_ai_nations(pool, Some("rating"), Some("desc"), 100, 0).await?;
    let Some(nation) = page.items.into_iter().find(|n| n.tag == target) else {
        return Ok(None);
    };

    let rows = sqlx::query(
        "SELECT id, external_id, map, mode, difficulty, num_players, max_players,
                humans_won, winner_label, runner_up_label, rating_swing,
                started_at, ended_at, duration_secs
         FROM matches
         WHERE UPPER(difficulty) = ?1
         ORDER BY ended_at DESC, id DESC
         LIMIT 25",
    )
    .bind(&target)
    .fetch_all(pool)
    .await?;

    let recent_matches = rows
        .into_iter()
        .map(|r| MatchRow {
            id: r.get("id"),
            external_id: r.get("external_id"),
            map: r.get("map"),
            mode: r.get("mode"),
            difficulty: r.get("difficulty"),
            num_players: r.get("num_players"),
            max_players: r.get("max_players"),
            humans_won: r.get::<i64, _>("humans_won") != 0,
            winner: r.get("winner_label"),
            runner_up: r.get("runner_up_label"),
            rating_swing: r.get("rating_swing"),
            started_at: r.get("started_at"),
            ended_at: r.get("ended_at"),
            duration_secs: r.get("duration_secs"),
        })
        .collect();

    Ok(Some(AiNationDetailResponse {
        nation,
        elo_version: elo::ELO_VERSION,
        recent_matches,
    }))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchRow {
    pub id: i64,
    pub external_id: String,
    pub map: String,
    pub mode: String,
    pub difficulty: String,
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

pub async fn list_matches(
    pool: &SqlitePool,
    limit: i64,
    offset: i64,
) -> Result<MatchesPage, sqlx::Error> {
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM matches")
        .fetch_one(pool)
        .await?;

    let rows = sqlx::query(
        "SELECT id, external_id, map, mode, difficulty, num_players, max_players,
                humans_won, winner_label, runner_up_label, duration_secs,
                rating_swing, started_at, ended_at
         FROM matches
         ORDER BY ended_at DESC, id DESC
         LIMIT ?1 OFFSET ?2",
    )
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?;

    let items = rows
        .into_iter()
        .map(|r| MatchRow {
            id: r.get("id"),
            external_id: r.get("external_id"),
            map: r.get("map"),
            mode: r.get("mode"),
            difficulty: r.get("difficulty"),
            num_players: r.get("num_players"),
            max_players: r.get("max_players"),
            humans_won: r.get::<i64, _>("humans_won") != 0,
            winner: r.get("winner_label"),
            runner_up: r.get("runner_up_label"),
            duration_secs: r.get("duration_secs"),
            rating_swing: r.get("rating_swing"),
            started_at: r.get("started_at"),
            ended_at: r.get("ended_at"),
        })
        .collect();

    let last_sync_at = get_sync_state(pool, "last_sync_at").await.ok().flatten();

    Ok(MatchesPage {
        total,
        limit,
        offset,
        elo_version: elo::ELO_VERSION,
        last_sync_at,
        items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_game_json(game_id: &str, start_ms: i64, humans_won: bool) -> String {
        let winner = if humans_won {
            r#"["team","Humans","c1"]"#
        } else {
            r#"["team","Nations"]"#
        };
        format!(
            r#"{{
                "info": {{
                    "gameID": "{game_id}",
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
                            "publicID": "pub1",
                            "stats": {{ "finalTiles": "50000" }}
                        }},
                        {{
                            "clientID": "c2",
                            "username": "Prussia",
                            "clanTag": "MARX",
                            "publicID": "pub2",
                            "stats": {{ "killedAt": "900" }}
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
        assert_eq!(before_players.total, 2);

        let replayed = replay_all_matches(&pool).await.unwrap();
        assert_eq!(replayed, 2);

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
            assert_eq!(a.wins, b.wins);
            assert_eq!(a.losses, b.losses);
        }
    }
}

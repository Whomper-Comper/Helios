//! SQLite persistence, migrations, idempotent match ingestion, replay, and read queries.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use chrono::Utc;
use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool, Transaction};

use crate::elo::{self, MatchContext, MatchParticipantInput, PlayerRatingState};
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

/// Summary returned by `replay_all_matches`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplaySummary {
    pub total_matches: usize,
    pub rated_matches: usize,
    pub unrated_matches: usize,
    pub players: usize,
    pub nations: usize,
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
/// in strict chronological order `(started_at ASC, external_id ASC)`.
///
/// Streams raw match payloads in bounded chunks and batches derived table writes so
/// replaying tens of thousands of stored matches completes quickly with low memory usage.
pub async fn replay_all_matches(pool: &SqlitePool) -> Result<ReplaySummary, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let cfg = elo::active_config();
    let elo_version = elo::active_elo_version();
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
    let mut next_player_id: i64 = 1;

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
                    let pid = next_player_id;
                    next_player_id += 1;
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
    for rp in players_by_ext.values() {
        sqlx::query(
            "UPDATE players
             SET handle = ?1, clan_tag = ?2, nation_id = ?3,
                 rating = ?4, rd = ?5, last_delta = ?6, wins = ?7, losses = ?8,
                 streak = ?9, games_played = ?10, updated_at = ?11
             WHERE id = ?12",
        )
        .bind(&rp.handle)
        .bind(&rp.clan_tag)
        .bind(rp.nation_id)
        .bind(rp.state.rating)
        .bind(rp.state.rd)
        .bind(rp.last_delta)
        .bind(rp.state.wins)
        .bind(rp.state.losses)
        .bind(rp.state.streak)
        .bind(rp.state.games_played)
        .bind(&rp.updated_at)
        .bind(rp.id)
        .execute(&mut *tx)
        .await?;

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
    })
}

async fn apply_match_in_tx(
    tx: &mut Transaction<'_, Sqlite>,
    parsed: &ParsedMatch,
    existing_match_id: Option<i64>,
) -> Result<(), sqlx::Error> {
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut touched_nations: HashSet<i64> = HashSet::new();

    let elo_version = elo::active_elo_version();

    // 1. Load existing player state for participants.
    let mut existing_ids: HashMap<String, (Option<i64>, Option<i64>, PlayerRatingState)> =
        HashMap::new();
    let mut elo_inputs = Vec::with_capacity(parsed.participants.len());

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
            stats: p.active_stats.clone(),
        });
        existing_ids.insert(
            p.external_id.clone(),
            (player_id_opt, prev_nation_opt, state),
        );
    }

    // 2. Run teammate-comparison pairwise Elo calculation.
    let ctx = MatchContext {
        duration_secs: parsed.duration_secs,
        num_turns: parsed.num_turns,
        is_modded_rules: parsed.is_modded_rules,
    };
    let eval = elo::evaluate_match(ctx, &elo_inputs);
    let rating_swing = elo::format_rating_swing(&eval);

    // 3. Insert or update `matches` row (always persisted with full raw_json for replay).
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
        .bind(elo_version)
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
        .bind(elo_version)
        .bind(&now)
        .execute(&mut **tx)
        .await?;
        res.last_insert_rowid()
    };

    if !eval.rated {
        return Ok(());
    }

    // 4. Upsert rated players, nations, match_participants, and rating_history.
    let mut resolved_nations: HashMap<String, i64> = HashMap::new();
    for (p, upd) in parsed.participants.iter().zip(eval.updates.iter()) {
        if !upd.rated {
            continue;
        }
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
            .unwrap_or((None, None, PlayerRatingState::new(&p.external_id)));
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
    let search = normalized_search(f.q.as_deref()).map(|s| like_contains_pattern(&s));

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
            .push(" ESCAPE '\\' OR r.external_id LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\' OR COALESCE(r.nation_name, '') LIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\')");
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
    // Rank is computed only for the requested player (rows ahead of it in the
    // global order, using idx_players_rating) instead of numbering every player.
    let row = sqlx::query(
        "WITH target AS (
            SELECT
                p.id, p.external_id, p.handle, p.region, p.rating, p.rd, p.last_delta,
                p.wins, p.losses, p.streak, p.games_played, p.updated_at,
                n.name AS nation_name,
                CASE WHEN p.games_played > 0 THEN (CAST(p.wins AS REAL) * 100.0 / p.games_played) ELSE 0.0 END AS win_rate
            FROM players p
            LEFT JOIN nations n ON n.id = p.nation_id
            WHERE p.external_id = ?1 OR (?2 IS NOT NULL AND p.id = ?2)
            ORDER BY (p.external_id = ?1) DESC
            LIMIT 1
        )
        SELECT p.id, p.external_id, p.handle, p.nation_name, p.rating, p.rd, p.last_delta,
               p.wins, p.losses, p.streak, p.games_played, p.win_rate, p.region, p.updated_at,
               (1 + (SELECT COUNT(*) FROM players q
                      WHERE q.rating > p.rating
                         OR (q.rating = p.rating AND (q.wins > p.wins
                             OR (q.wins = p.wins AND q.id < p.id))))) AS rank
        FROM target p",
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
        elo_version: elo::active_elo_version(),
        recent_matches,
        rating_history,
    }))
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
            FROM players p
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
        elo_version: elo::active_elo_version(),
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
        elo_version: elo::active_elo_version(),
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
        "SELECT id, external_id, map, mode, difficulty, num_players, max_players,
                humans_won, winner_label, runner_up_label, rating_swing,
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

    Ok(Some(AiMapDetailResponse {
        group,
        elo_version: elo::active_elo_version(),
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
        elo_version: elo::active_elo_version(),
        last_sync_at,
        items,
    })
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
}

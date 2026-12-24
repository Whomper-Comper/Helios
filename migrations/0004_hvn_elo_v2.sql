-- HvN Elo v2 schema upgrade: per-name AI nations, normalized player_features (with warship effectiveness),
-- forward-only daily lobby difficulty freeze, telemetry status tracking, engine commits, and 30-day role sub-ladders.

ALTER TABLE matches ADD COLUMN telemetry_status TEXT NOT NULL DEFAULT 'pending';
ALTER TABLE matches ADD COLUMN git_commit TEXT;
ALTER TABLE matches ADD COLUMN elo_mode TEXT NOT NULL DEFAULT 'lite';
ALTER TABLE matches ADD COLUMN lobby_offset REAL NOT NULL DEFAULT 0.0;
ALTER TABLE matches ADD COLUMN map_id INTEGER;
ALTER TABLE matches ADD COLUMN commit_id INTEGER;
ALTER TABLE matches ADD COLUMN spawn_phase_end INTEGER;
ALTER TABLE matches ADD COLUMN garbage_time_tick INTEGER;
ALTER TABLE matches ADD COLUMN schema_ver INTEGER NOT NULL DEFAULT 2;

CREATE TABLE IF NOT EXISTS ai_nations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    rating REAL NOT NULL DEFAULT 1500.0,
    last_delta REAL NOT NULL DEFAULT 0.0,
    wins INTEGER NOT NULL DEFAULT 0,
    losses INTEGER NOT NULL DEFAULT 0,
    games_played INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS ai_nation_matches (
    match_id INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
    ai_nation_id INTEGER NOT NULL REFERENCES ai_nations(id) ON DELETE CASCADE,
    difficulty TEXT NOT NULL,
    won INTEGER NOT NULL DEFAULT 0,
    rating_before REAL NOT NULL,
    rating_after REAL NOT NULL,
    delta REAL NOT NULL,
    PRIMARY KEY (match_id, ai_nation_id)
);

CREATE TABLE IF NOT EXISTS lobby_difficulty_daily (
    match_day      TEXT    NOT NULL,
    difficulty     TEXT    NOT NULL,
    size_bucket    TEXT    NOT NULL,
    offset         REAL    NOT NULL DEFAULT 0.0,
    sample_games   INTEGER NOT NULL DEFAULT 0,
    win_rate       REAL    NOT NULL DEFAULT 0.5,
    frozen_at      TEXT    NOT NULL,
    PRIMARY KEY (match_day, difficulty, size_bucket)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS player_features (
    game_id                 TEXT    NOT NULL,
    player_id               INTEGER NOT NULL,
    is_afk                  INTEGER NOT NULL DEFAULT 0,
    survival_secs           INTEGER NOT NULL,
    early_death_legit       INTEGER NOT NULL DEFAULT 0,
    troops_gen              INTEGER NOT NULL,
    troops_sent_net         INTEGER NOT NULL,
    troops_sent_qual        INTEGER NOT NULL,
    troops_recv             INTEGER NOT NULL,
    gold_gen                INTEGER NOT NULL,
    gold_sent_net           INTEGER NOT NULL,
    gold_sent_qual          INTEGER NOT NULL,
    gold_recv               INTEGER NOT NULL,
    allied_rail_gold        INTEGER NOT NULL,
    allied_trade_gold       INTEGER NOT NULL,
    nation_kills_milli      INTEGER NOT NULL,
    nation_spawnkills_milli INTEGER NOT NULL,
    bot_kills               INTEGER NOT NULL,
    nation_troops_killed    INTEGER NOT NULL,
    tank_score              INTEGER NOT NULL,
    enemy_assets            INTEGER NOT NULL,
    naval_denial            INTEGER NOT NULL,
    warships_built          INTEGER NOT NULL DEFAULT 0,
    warship_effectiveness   INTEGER NOT NULL DEFAULT 0,
    net_enemy_nuke_dmg      INTEGER NOT NULL,
    sams_teammate           INTEGER NOT NULL,
    units_built             INTEGER NOT NULL,
    structures_fed_milli    INTEGER NOT NULL,
    peak_tiles              INTEGER NOT NULL,
    active_ticks            INTEGER NOT NULL,
    unbordered_cap_ticks    INTEGER NOT NULL,
    unbordered_regen_waste  INTEGER NOT NULL,
    killed_at               INTEGER,
    betrayals               INTEGER NOT NULL,
    PRIMARY KEY (game_id, player_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS role_ladders (
    role            TEXT    NOT NULL,
    player_id       INTEGER NOT NULL REFERENCES players(id) ON DELETE CASCADE,
    rating          REAL    NOT NULL DEFAULT 1500.0,
    theta           REAL    NOT NULL DEFAULT 0.0,
    games_played    INTEGER NOT NULL DEFAULT 0,
    avg_role_score  REAL    NOT NULL DEFAULT 0.0,
    updated_at      TEXT    NOT NULL,
    PRIMARY KEY (role, player_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS engine_commits (
    git_commit      TEXT PRIMARY KEY,
    status          TEXT NOT NULL,
    worktree_path   TEXT,
    built_at        TEXT,
    last_used       TEXT
);

CREATE INDEX IF NOT EXISTS idx_ai_nations_rating ON ai_nations (rating DESC, wins DESC);
CREATE INDEX IF NOT EXISTS idx_ai_nations_name ON ai_nations (name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_ai_nation_matches_nation ON ai_nation_matches (ai_nation_id, match_id DESC);
CREATE INDEX IF NOT EXISTS idx_matches_chrono ON matches(started_at, external_id);
CREATE INDEX IF NOT EXISTS idx_matches_status_commit ON matches(telemetry_status, git_commit);
CREATE INDEX IF NOT EXISTS idx_role_ladders_rank ON role_ladders(role, rating DESC, games_played DESC);

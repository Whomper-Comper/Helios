-- Phase 2 initial schema for HvN Elo (SQLite)

CREATE TABLE IF NOT EXISTS nations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    tag TEXT NOT NULL UNIQUE,
    avg_rating REAL NOT NULL DEFAULT 1500.0,
    last_delta REAL NOT NULL DEFAULT 0.0,
    active_players INTEGER NOT NULL DEFAULT 0,
    wins INTEGER NOT NULL DEFAULT 0,
    losses INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS players (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    external_id TEXT NOT NULL UNIQUE,
    handle TEXT NOT NULL,
    clan_tag TEXT,
    nation_id INTEGER REFERENCES nations(id) ON DELETE SET NULL,
    region TEXT NOT NULL DEFAULT 'GLOBAL',
    rating REAL NOT NULL DEFAULT 1500.0,
    rd REAL NOT NULL DEFAULT 350.0,
    last_delta REAL NOT NULL DEFAULT 0.0,
    wins INTEGER NOT NULL DEFAULT 0,
    losses INTEGER NOT NULL DEFAULT 0,
    streak INTEGER NOT NULL DEFAULT 0,
    games_played INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS matches (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    external_id TEXT NOT NULL UNIQUE,
    openfront_numeric_id TEXT,
    map TEXT NOT NULL,
    mode TEXT NOT NULL,
    difficulty TEXT NOT NULL,
    num_players INTEGER NOT NULL DEFAULT 0,
    max_players INTEGER NOT NULL DEFAULT 0,
    humans_won INTEGER NOT NULL DEFAULT 0,
    winner_label TEXT NOT NULL,
    runner_up_label TEXT NOT NULL,
    rating_swing TEXT NOT NULL,
    started_at TEXT NOT NULL,
    ended_at TEXT NOT NULL,
    duration_secs INTEGER NOT NULL DEFAULT 0,
    raw_json TEXT NOT NULL,
    elo_version TEXT NOT NULL,
    ingested_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS match_participants (
    match_id INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
    player_id INTEGER NOT NULL REFERENCES players(id) ON DELETE CASCADE,
    nation_id INTEGER REFERENCES nations(id) ON DELETE SET NULL,
    client_id TEXT NOT NULL,
    won INTEGER NOT NULL DEFAULT 0,
    placement INTEGER NOT NULL DEFAULT 0,
    final_tiles INTEGER,
    killed_at_tick INTEGER,
    rating_before REAL NOT NULL,
    rating_after REAL NOT NULL,
    delta REAL NOT NULL,
    PRIMARY KEY (match_id, player_id)
);

CREATE TABLE IF NOT EXISTS rating_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    player_id INTEGER NOT NULL REFERENCES players(id) ON DELETE CASCADE,
    match_id INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
    rating REAL NOT NULL,
    delta REAL NOT NULL,
    recorded_at TEXT NOT NULL,
    UNIQUE (player_id, match_id)
);

CREATE TABLE IF NOT EXISTS sync_state (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_players_rating ON players (rating DESC, wins DESC);
CREATE INDEX IF NOT EXISTS idx_players_nation_id ON players (nation_id);
CREATE INDEX IF NOT EXISTS idx_players_handle ON players (handle COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_nations_avg_rating ON nations (avg_rating DESC, wins DESC);
CREATE INDEX IF NOT EXISTS idx_matches_started_at ON matches (started_at DESC, external_id DESC);
CREATE INDEX IF NOT EXISTS idx_matches_ended_at ON matches (ended_at DESC);
CREATE INDEX IF NOT EXISTS idx_match_participants_player ON match_participants (player_id, match_id DESC);
CREATE INDEX IF NOT EXISTS idx_rating_history_player ON rating_history (player_id, recorded_at ASC, id ASC);

-- HvN Elo v2 distributed replay tether, lease queue, worker telemetry, and compliance indexes.

ALTER TABLE matches ADD COLUMN telemetry_error TEXT;
ALTER TABLE matches ADD COLUMN telemetry_attempts INTEGER NOT NULL DEFAULT 0;

ALTER TABLE engine_commits ADD COLUMN failure_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE engine_commits ADD COLUMN last_error TEXT;

CREATE TABLE IF NOT EXISTS replay_leases (
    game_id          TEXT PRIMARY KEY,
    worker_id        TEXT NOT NULL,
    git_commit       TEXT NOT NULL,
    map              TEXT NOT NULL,
    claimed_at       TEXT NOT NULL,
    lease_expires_at TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS replay_workers (
    worker_id            TEXT PRIMARY KEY,
    label                TEXT NOT NULL,
    platform             TEXT NOT NULL DEFAULT 'unknown',
    transport            TEXT NOT NULL DEFAULT 'http',
    mode                 TEXT NOT NULL DEFAULT 'backfill',
    concurrency          INTEGER NOT NULL DEFAULT 1,
    shared_api_key       INTEGER NOT NULL DEFAULT 1,
    current_commit       TEXT,
    current_map          TEXT,
    status               TEXT NOT NULL DEFAULT 'active',
    active_leases        INTEGER NOT NULL DEFAULT 0,
    verified_count       INTEGER NOT NULL DEFAULT 0,
    desync_count         INTEGER NOT NULL DEFAULT 0,
    failed_count         INTEGER NOT NULL DEFAULT 0,
    unsupported_count    INTEGER NOT NULL DEFAULT 0,
    matches_per_min      REAL NOT NULL DEFAULT 0.0,
    openfront_req_budget INTEGER NOT NULL DEFAULT 30,
    rate_limit_until     TEXT,
    last_heartbeat_at    TEXT NOT NULL,
    started_at           TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_replay_leases_worker ON replay_leases (worker_id);
CREATE INDEX IF NOT EXISTS idx_replay_leases_expires ON replay_leases (lease_expires_at);
CREATE INDEX IF NOT EXISTS idx_matches_pending_commit_map
    ON matches (telemetry_status, git_commit, map, started_at)
    WHERE telemetry_status = 'pending';
CREATE INDEX IF NOT EXISTS idx_player_features_player ON player_features (player_id);

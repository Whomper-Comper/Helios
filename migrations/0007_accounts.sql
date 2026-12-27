-- Player accounts, signed in with an OpenFront identity token.
-- Everything uses the OpenFront public id: `--replay` deletes and rebuilds `players`, so no table
-- here may reference `players(id)`.

CREATE TABLE IF NOT EXISTS accounts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    public_id TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL,
    prefs TEXT NOT NULL DEFAULT '{}',
    muted TEXT NOT NULL DEFAULT '[]',
    bio TEXT NOT NULL DEFAULT '',
    bio_updated_at TEXT,
    accent TEXT NOT NULL DEFAULT 'default',
    pins TEXT NOT NULL DEFAULT '[]',
    profile_locked INTEGER NOT NULL DEFAULT 0,
    share_badge INTEGER NOT NULL DEFAULT 1,
    share_profile INTEGER NOT NULL DEFAULT 1,
    share_achievements INTEGER NOT NULL DEFAULT 1,
    share_follows INTEGER NOT NULL DEFAULT 0,
    peak_rating REAL,
    visit_at TEXT,
    visit_rating REAL,
    latest_at TEXT,
    latest_rating REAL
);

-- Only the SHA-256 of a session token is stored.
CREATE TABLE IF NOT EXISTS account_sessions (
    token_hash TEXT PRIMARY KEY,
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    device TEXT NOT NULL,
    created_at TEXT NOT NULL,
    last_seen_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_account_sessions_account ON account_sessions (account_id);

-- Hashes of tokens that were used, kept until the token expires, so each works once.
CREATE TABLE IF NOT EXISTS used_identity_tokens (
    token_hash TEXT PRIMARY KEY,
    expires_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS account_stars (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    PRIMARY KEY (account_id, target)
);
CREATE INDEX IF NOT EXISTS idx_account_stars_target ON account_stars (target);

CREATE TABLE IF NOT EXISTS account_follows (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    public_id TEXT NOT NULL,
    was_ahead INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    PRIMARY KEY (account_id, public_id)
);
CREATE INDEX IF NOT EXISTS idx_account_follows_public ON account_follows (public_id);

CREATE TABLE IF NOT EXISTS account_goals (
    account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    target REAL NOT NULL,
    start_rating REAL NOT NULL,
    created_at TEXT NOT NULL,
    reached_at TEXT
);

CREATE TABLE IF NOT EXISTS account_achievements (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    earned_at TEXT NOT NULL,
    PRIMARY KEY (account_id, key)
);

-- Rows hold ids only. Names are looked up when shown, so hidden and deleted players never leak.
CREATE TABLE IF NOT EXISTS account_notifications (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    dedupe TEXT NOT NULL,
    game_id TEXT,
    public_id TEXT,
    detail TEXT,
    created_at TEXT NOT NULL,
    read_at TEXT,
    UNIQUE (account_id, kind, dedupe)
);
CREATE INDEX IF NOT EXISTS idx_account_notifications_public ON account_notifications (public_id);

-- One row per player who hides their name. It can outlive the account ("keep my name hidden").
-- `labels_done = 0` means that stored match labels still have to be updated.
CREATE TABLE IF NOT EXISTS player_privacy (
    public_id TEXT PRIMARY KEY,
    alias_id TEXT NOT NULL UNIQUE,
    alias_name TEXT NOT NULL,
    anonymous INTEGER NOT NULL DEFAULT 1,
    labels_done INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

-- Public labels of matches whose stored label would name a hidden player.
CREATE TABLE IF NOT EXISTS match_label_overrides (
    game_id TEXT PRIMARY KEY,
    winner_label TEXT NOT NULL,
    runner_up_label TEXT NOT NULL
);

-- What visitors may see. Every public query reads this instead of `players`.
CREATE VIEW IF NOT EXISTS public_players AS
SELECT
    p.id,
    COALESCE(h.alias_id, p.external_id) AS external_id,
    COALESCE(h.alias_name, p.handle) AS handle,
    CASE WHEN h.public_id IS NULL THEN p.clan_tag END AS clan_tag,
    CASE WHEN h.public_id IS NULL THEN p.nation_id END AS nation_id,
    p.region, p.rating, p.rd, p.last_delta, p.wins, p.losses, p.streak, p.games_played, p.updated_at,
    (h.public_id IS NOT NULL) AS is_anonymous
FROM players p
LEFT JOIN player_privacy h ON h.public_id = p.external_id AND h.anonymous = 1;

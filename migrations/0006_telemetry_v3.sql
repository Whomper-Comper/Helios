-- Telemetry v3: which telemetry version produced a match result and its feature rows.
-- 0 = recorded before v3. Those rows are kept until they are replaced, but never used for ratings.
-- The raw facts live in a second database file next to this one (see db::attach_facts_db).

ALTER TABLE matches ADD COLUMN telemetry_ver INTEGER NOT NULL DEFAULT 0;
ALTER TABLE player_features ADD COLUMN telemetry_ver INTEGER NOT NULL DEFAULT 0;

-- A player without a rated match has no row in `players`, so v3 rows name their player themselves.
-- For those players `player_id` is a negative placeholder.
ALTER TABLE player_features ADD COLUMN public_id TEXT;
CREATE INDEX idx_player_features_public ON player_features (public_id) WHERE public_id IS NOT NULL;

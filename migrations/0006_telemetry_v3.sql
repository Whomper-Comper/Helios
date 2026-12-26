-- Telemetry v3: which telemetry version produced a match result and its feature rows.
-- 0 = recorded before v3. Those rows are kept until they are replaced, but never used for ratings.
-- The raw facts live in a second database file next to this one (see db::attach_facts_db).

ALTER TABLE matches ADD COLUMN telemetry_ver INTEGER NOT NULL DEFAULT 0;
ALTER TABLE player_features ADD COLUMN telemetry_ver INTEGER NOT NULL DEFAULT 0;

-- Rename the human-clan table: `nations` always held clans (AI Nations come from `matches`).
-- ALTER TABLE ... RENAME also rewrites the foreign keys that point at it.
ALTER TABLE nations RENAME TO clans;
DROP INDEX IF EXISTS idx_nations_avg_rating;
CREATE INDEX IF NOT EXISTS idx_clans_avg_rating ON clans (avg_rating DESC, wins DESC);

-- Clan activity window: recent members per clan.
CREATE INDEX IF NOT EXISTS idx_players_nation_updated ON players (nation_id, updated_at);

-- Covering indexes so AI Nation aggregates do not scan rows carrying raw_json.
CREATE INDEX IF NOT EXISTS idx_matches_difficulty_cov ON matches (difficulty, humans_won, duration_secs);
CREATE INDEX IF NOT EXISTS idx_matches_map_difficulty_cov ON matches (map, difficulty, humans_won, duration_secs, ended_at);

-- Featured achievement badges, allowlisted external profile links, and custom Helios profile URL slug.
ALTER TABLE accounts ADD COLUMN badges TEXT NOT NULL DEFAULT '[]';
ALTER TABLE accounts ADD COLUMN links TEXT NOT NULL DEFAULT '[]';
ALTER TABLE accounts ADD COLUMN links_updated_at TEXT;
ALTER TABLE accounts ADD COLUMN slug TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_accounts_slug ON accounts (slug) WHERE slug IS NOT NULL;

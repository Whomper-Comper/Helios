#!/usr/bin/env bash
set -euo pipefail

DB_PATH="/var/lib/hvn-elo/hvn-elo.db"
BACKUP_DIR="/var/backups/hvn-elo"
RETENTION_DAYS=14

if [[ ! -f "$DB_PATH" ]]; then
  echo "Database not found at $DB_PATH; skipping backup."
  exit 0
fi

mkdir -p "$BACKUP_DIR"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
DEST="$BACKUP_DIR/hvn-elo-${STAMP}.db"

sqlite3 "$DB_PATH" ".timeout 5000" ".backup '${DEST}'"
gzip -f "$DEST"

find "$BACKUP_DIR" -type f -name 'hvn-elo-*.db.gz' -mtime +"$RETENTION_DAYS" -delete
echo "Backup completed: ${DEST}.gz"

# Replay facts are large and only grow, and can be simulated again: keep one copy, a week old at
# most. Its rows are compressed already.
FACTS_PATH="/var/lib/hvn-elo/hvn-elo-facts.db"
FACTS_DEST="$BACKUP_DIR/hvn-elo-facts.db"
if [[ -f "$FACTS_PATH" && -z "$(find "$FACTS_DEST" -mtime -7 2>/dev/null)" ]]; then
  sqlite3 "$FACTS_PATH" ".timeout 5000" ".backup '${FACTS_DEST}.new'"
  mv -f "${FACTS_DEST}.new" "$FACTS_DEST"
  echo "Replay facts backed up: $FACTS_DEST"
fi

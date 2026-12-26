#!/usr/bin/env bash
# Rebuild all ratings when matches have gained full telemetry since the last rebuild.
# Run by hvn-elo-rerate.timer, which is installed but not enabled.
set -euo pipefail

DB_PATH="${DB_PATH:-/var/lib/hvn-elo/hvn-elo.db}"
WAITING="$(sqlite3 -readonly "$DB_PATH" ".timeout 5000" \
  "SELECT COUNT(*) FROM matches WHERE telemetry_status = 'verified' AND telemetry_ver >= 3 AND COALESCE(elo_mode, 'lite') <> 'full';")"
if [[ "$WAITING" -eq 0 ]]; then
  echo "Every verified match already has its full rating."
  exit 0
fi
echo "Rebuilding ratings: $WAITING verified matches still have the lite rating."
exec /opt/hvn-elo/bin/hvn-elo --replay

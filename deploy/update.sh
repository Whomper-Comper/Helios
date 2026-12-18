#!/usr/bin/env bash
set -euo pipefail

# Zero-downtime-style atomic binary swap + healthcheck rollback for Oracle Linux ARM64.
APP_USER="hvn-elo"
APP_DIR="/opt/hvn-elo"
BIN_PATH="$APP_DIR/bin/hvn-elo"
BACKUP_PATH="$APP_DIR/bin/hvn-elo.prev"
STAGE_PATH="$APP_DIR/bin/hvn-elo.new"
REPO_DIR="${1:-$(pwd)}"
DB_PATH="/var/lib/hvn-elo/hvn-elo.db"
BACKUP_DIR="/var/backups/hvn-elo"
PREDEPLOY_KEEP=5
PREDEPLOY_BACKUP=""

if [[ $EUID -ne 0 ]]; then
  echo "Run as root (sudo bash deploy/update.sh)" >&2
  exit 1
fi

export PATH="$HOME/.cargo/bin:$PATH"
cd "$REPO_DIR"

if [[ -d .git ]]; then
  echo "==> Pulling latest changes..."
  git pull --ff-only
fi

echo "==> Building release binary natively on ARM64..."
cargo build --release

install -m 0755 target/release/hvn-elo "$STAGE_PATH"
if [[ -f "$BIN_PATH" ]]; then
  cp -a "$BIN_PATH" "$BACKUP_PATH"
fi

mv -f "$STAGE_PATH" "$BIN_PATH"
rm -rf "$APP_DIR/public.new"
cp -r public "$APP_DIR/public.new"
rm -rf "$APP_DIR/public.prev"
if [[ -d "$APP_DIR/public" ]]; then
  mv "$APP_DIR/public" "$APP_DIR/public.prev"
fi
mv "$APP_DIR/public.new" "$APP_DIR/public"
# Never copy .env from the source tree: /opt/hvn-elo/.env is protected runtime state
# and is edited only on the VM.
if [[ -f .env ]]; then
  echo "==> NOTE: ignoring $REPO_DIR/.env (live config stays in $APP_DIR/.env)"
fi
chown -R "$APP_USER:$APP_USER" "$APP_DIR"

mkdir -p /var/lib/hvn-elo /var/backups/hvn-elo
chown -R "$APP_USER:$APP_USER" /var/lib/hvn-elo

if ! command -v sqlite3 >/dev/null 2>&1; then
  echo "==> Installing sqlite3 for online backups..."
  dnf install -y sqlite
fi

if [[ -f deploy/hvn-elo-backup.sh ]]; then
  install -m 0755 deploy/hvn-elo-backup.sh "$APP_DIR/bin/hvn-elo-backup.sh"
fi

if [[ -f deploy/hvn-elo.service ]]; then
  install -m 0644 deploy/hvn-elo.service /etc/systemd/system/hvn-elo.service
fi
if [[ -f deploy/hvn-elo-backup.service && -f deploy/hvn-elo-backup.timer ]]; then
  install -m 0644 deploy/hvn-elo-backup.service /etc/systemd/system/hvn-elo-backup.service
  install -m 0644 deploy/hvn-elo-backup.timer /etc/systemd/system/hvn-elo-backup.timer
fi
systemctl daemon-reload
if [[ -f /etc/systemd/system/hvn-elo-backup.timer ]]; then
  systemctl enable --now hvn-elo-backup.timer
fi

# Snapshot the DB BEFORE the new binary starts: it may apply new migrations, and an
# older binary refuses to start on a DB with migrations it does not know. The snapshot
# lets a rollback restore binary + schema together.
mkdir -p "$BACKUP_DIR"
if [[ -f "$DB_PATH" ]]; then
  PREDEPLOY_BACKUP="$BACKUP_DIR/predeploy-$(date -u +%Y%m%dT%H%M%SZ).db"
  echo "==> Pre-deploy DB snapshot: $PREDEPLOY_BACKUP"
  sqlite3 "$DB_PATH" ".timeout 10000" ".backup '$PREDEPLOY_BACKUP'"
  chown "$APP_USER:$APP_USER" "$PREDEPLOY_BACKUP"
  # Keep only the newest few pre-deploy snapshots (daily backups are separate).
  ls -1t "$BACKUP_DIR"/predeploy-*.db 2>/dev/null | tail -n +$((PREDEPLOY_KEEP + 1)) | xargs -r rm -f
fi

echo "==> Restarting hvn-elo.service..."
systemctl restart hvn-elo.service

# Startup can take a while (migrations), so poll instead of a fixed short sleep.
HEALTH_OK=0
for _ in $(seq 1 30); do
  HEALTH_JSON="$(curl -fsS http://127.0.0.1/api/health || true)"
  if [[ "$HEALTH_JSON" == *'"status":"ok"'* && "$HEALTH_JSON" == *'"db_ok":true'* ]]; then
    HEALTH_OK=1
    break
  fi
  sleep 1
done

if [[ "$HEALTH_OK" == 1 ]]; then
  echo "==> Healthcheck passed!"
  rm -f "$BACKUP_PATH"
  rm -rf "$APP_DIR/public.prev"
  exit 0
fi

echo "!! Healthcheck failed — rolling back..." >&2
systemctl stop hvn-elo.service || true
if [[ -n "$PREDEPLOY_BACKUP" && -f "$PREDEPLOY_BACKUP" ]]; then
  echo "!! Restoring pre-deploy DB snapshot $PREDEPLOY_BACKUP" >&2
  cp -f "$PREDEPLOY_BACKUP" "$DB_PATH"
  rm -f "$DB_PATH-wal" "$DB_PATH-shm"
  chown "$APP_USER:$APP_USER" "$DB_PATH"
fi
if [[ -f "$BACKUP_PATH" ]]; then
  mv -f "$BACKUP_PATH" "$BIN_PATH"
fi
if [[ -d "$APP_DIR/public.prev" ]]; then
  rm -rf "$APP_DIR/public"
  mv "$APP_DIR/public.prev" "$APP_DIR/public"
fi
chown -R "$APP_USER:$APP_USER" "$APP_DIR"
systemctl restart hvn-elo.service
exit 1

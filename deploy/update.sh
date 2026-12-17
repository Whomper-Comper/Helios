#!/usr/bin/env bash
set -euo pipefail

# Zero-downtime-style atomic binary swap + healthcheck rollback for Oracle Linux ARM64.
APP_USER="hvn-elo"
APP_DIR="/opt/hvn-elo"
BIN_PATH="$APP_DIR/bin/hvn-elo"
BACKUP_PATH="$APP_DIR/bin/hvn-elo.prev"
STAGE_PATH="$APP_DIR/bin/hvn-elo.new"
REPO_DIR="${1:-$(pwd)}"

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
if [[ -f .env ]]; then
  install -m 0640 .env "$APP_DIR/.env"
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

echo "==> Restarting hvn-elo.service..."
systemctl restart hvn-elo.service

sleep 2
HEALTH_JSON="$(curl -fsS http://127.0.0.1/api/health || true)"
if [[ "$HEALTH_JSON" == *'"status":"ok"'* && "$HEALTH_JSON" == *'"db_ok":true'* ]]; then
  echo "==> Healthcheck passed!"
  rm -f "$BACKUP_PATH"
  rm -rf "$APP_DIR/public.prev"
  exit 0
fi

echo "!! Healthcheck failed — rolling back..." >&2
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

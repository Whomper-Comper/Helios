#!/usr/bin/env bash
set -euo pipefail

# Zero-downtime-style atomic binary swap + healthcheck rollback for Oracle Linux ARM64.
APP_USER="hvn-elo"
APP_DIR="/opt/hvn-elo"
BIN_PATH="$APP_DIR/bin/hvn-elo"
BACKUP_PATH="$APP_DIR/bin/hvn-elo.prev"
STAGE_PATH="$APP_DIR/bin/hvn-elo.new"
REPO_DIR="${1:-$(pwd)}"
UNIT_PATH="/etc/systemd/system/hvn-elo.service"
UNIT_BACKUP="/etc/systemd/system/hvn-elo.service.prev"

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
if [[ -d worker ]]; then
  rm -rf "$APP_DIR/worker.new"
  cp -r worker "$APP_DIR/worker.new"
  rm -rf "$APP_DIR/worker.prev"
  if [[ -d "$APP_DIR/worker" ]]; then
    mv "$APP_DIR/worker" "$APP_DIR/worker.prev"
  fi
  mv "$APP_DIR/worker.new" "$APP_DIR/worker"
fi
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

# Work out which port the app must listen on. A reverse proxy (nginx with
# HTTPS) may own port 80, so prefer, in order: PORT in /opt/hvn-elo/.env, the
# loopback port nginx proxies to, the PORT of the currently installed unit, 80.
detect_app_port() {
  local p=""
  if [[ -f "$APP_DIR/.env" ]]; then
    p="$(grep -E '^[[:space:]]*PORT[[:space:]]*=' "$APP_DIR/.env" | tail -n1 | cut -d= -f2- | tr -dc '0-9' || true)"
  fi
  if [[ -z "$p" && -f /etc/nginx/conf.d/hvn-elo.conf ]]; then
    p="$(grep -hoE 'proxy_pass[[:space:]]+https?://(127\.0\.0\.1|localhost|\[::1\]):[0-9]+' /etc/nginx/conf.d/hvn-elo.conf 2>/dev/null \
      | grep -oE '[0-9]+$' | head -n1 || true)"
  fi
  if [[ -z "$p" && -d /etc/nginx ]]; then
    p="$(grep -rhoE 'proxy_pass[[:space:]]+https?://(127\.0\.0\.1|localhost|\[::1\]):[0-9]+' /etc/nginx/ 2>/dev/null \
      | grep -oE '[0-9]+$' | head -n1 || true)"
  fi
  if [[ -z "$p" && -d /etc/nginx ]]; then
    # proxy_pass to a named upstream: take its loopback server port.
    p="$(grep -rhoE '^[[:space:]]*server[[:space:]]+(127\.0\.0\.1|localhost|\[::1\]):[0-9]+' /etc/nginx/ 2>/dev/null \
      | grep -oE '[0-9]+$' | head -n1 || true)"
  fi
  if [[ -z "$p" && -f "$UNIT_PATH" ]]; then
    p="$(grep -oE '^Environment=PORT=[0-9]+' "$UNIT_PATH" | tail -n1 | cut -d= -f3 || true)"
  fi
  echo "${p:-80}"
}
APP_PORT="$(detect_app_port)"
echo "==> App port: $APP_PORT"

if [[ -f deploy/hvn-elo.service ]]; then
  if [[ -f "$UNIT_PATH" ]]; then
    cp -a "$UNIT_PATH" "$UNIT_BACKUP"
  fi
  install -m 0644 deploy/hvn-elo.service "$UNIT_PATH"
  sed -i "s/^Environment=PORT=.*/Environment=PORT=${APP_PORT}/" "$UNIT_PATH"
fi
if [[ -f deploy/hvn-elo-backup.service && -f deploy/hvn-elo-backup.timer ]]; then
  install -m 0644 deploy/hvn-elo-backup.service /etc/systemd/system/hvn-elo-backup.service
  install -m 0644 deploy/hvn-elo-backup.timer /etc/systemd/system/hvn-elo-backup.timer
fi
for unit in hvn-elo-worker.service hvn-elo-engine-updater.service hvn-elo-engine-updater.timer hvn-elo-compactor.service hvn-elo-compactor.timer; do
  if [[ -f "deploy/$unit" ]]; then
    install -m 0644 "deploy/$unit" "/etc/systemd/system/$unit"
  fi
done
systemctl daemon-reload
if [[ -f /etc/systemd/system/hvn-elo-backup.timer ]]; then
  systemctl enable --now hvn-elo-backup.timer
fi
for unit in hvn-elo-engine-updater.timer hvn-elo-compactor.timer; do
  if [[ -f "/etc/systemd/system/$unit" ]]; then
    systemctl enable --now "$unit"
  fi
done

NGINX_SITE="/etc/nginx/conf.d/hvn-elo.conf"
if [[ -f deploy/nginx-hvn-elo.conf && -f "$NGINX_SITE" ]]; then
  echo "==> Syncing Nginx site config ($NGINX_SITE)..."
  cp -a "$NGINX_SITE" "${NGINX_SITE}.prev"
  install -m 0644 deploy/nginx-hvn-elo.conf "$NGINX_SITE"
  if nginx -t >/dev/null 2>&1; then
    systemctl reload nginx || true
    rm -f "${NGINX_SITE}.prev"
  else
    echo "!! nginx -t failed after updating $NGINX_SITE — rolling back nginx config..." >&2
    mv -f "${NGINX_SITE}.prev" "$NGINX_SITE"
  fi
fi

echo "==> Restarting hvn-elo.service..."
systemctl restart hvn-elo.service

# Check the app directly on its own port (not through nginx), for up to 30 s.
HEALTH_URL="http://127.0.0.1:${APP_PORT}/api/health"
HEALTH_JSON=""
for _ in $(seq 1 30); do
  sleep 1
  HEALTH_JSON="$(curl -fsS --max-time 5 "$HEALTH_URL" || true)"
  if [[ "$HEALTH_JSON" == *'"status":"ok"'* && "$HEALTH_JSON" == *'"db_ok":true'* ]]; then
    echo "==> Healthcheck passed! ($HEALTH_URL)"
    rm -f "$BACKUP_PATH" "$UNIT_BACKUP"
    rm -rf "$APP_DIR/public.prev" "$APP_DIR/worker.prev"
    if systemctl is-enabled hvn-elo-worker.service >/dev/null 2>&1; then
      systemctl restart hvn-elo-worker.service || true
    fi
    exit 0
  fi
done

echo "!! Healthcheck failed on $HEALTH_URL — rolling back..." >&2
echo "--- hvn-elo service log (last 30 lines) ---" >&2
journalctl -u hvn-elo.service -n 30 --no-pager >&2 || true
ss -ltnp 2>/dev/null | grep -E ":(80|443|${APP_PORT})[[:space:]]" >&2 || true
echo "-------------------------------------------" >&2
if [[ -f "$BACKUP_PATH" ]]; then
  mv -f "$BACKUP_PATH" "$BIN_PATH"
fi
if [[ -d "$APP_DIR/public.prev" ]]; then
  rm -rf "$APP_DIR/public"
  mv "$APP_DIR/public.prev" "$APP_DIR/public"
fi
if [[ -d "$APP_DIR/worker.prev" ]]; then
  rm -rf "$APP_DIR/worker"
  mv "$APP_DIR/worker.prev" "$APP_DIR/worker"
fi
if [[ -f "$UNIT_BACKUP" ]]; then
  mv -f "$UNIT_BACKUP" "$UNIT_PATH"
  systemctl daemon-reload
fi
if [[ -f "$UNIT_BACKUP" ]]; then
  cp -a "$UNIT_BACKUP" "$UNIT_PATH"
  systemctl daemon-reload
fi
chown -R "$APP_USER:$APP_USER" "$APP_DIR"
systemctl restart hvn-elo.service
exit 1

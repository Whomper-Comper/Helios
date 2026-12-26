#!/usr/bin/env bash
set -euo pipefail

# Zero-downtime blue/green deployment for Oracle Linux ARM64 behind Nginx.
# Alternates between `blue` (127.0.0.1:8081) and `green` (127.0.0.1:8082),
# verifies /api/health on the new slot before reloading Nginx, drains the
# old slot gracefully, and leaves the live slot untouched on any failure.
APP_USER="hvn-elo"
APP_DIR="/opt/hvn-elo"
RELEASES_DIR="$APP_DIR/releases"
STATE_DIR="/etc/hvn-elo"
ACTIVE_SLOT_FILE="$APP_DIR/active-slot"
REPO_DIR="${1:-$(pwd)}"
NGINX_SITE="/etc/nginx/conf.d/hvn-elo.conf"
NGINX_UPSTREAM="/etc/nginx/conf.d/hvn-elo-upstream.conf"
LEGACY_UNIT="/etc/systemd/system/hvn-elo.service"
TEMPLATE_UNIT="/etc/systemd/system/hvn-elo@.service"
DRAIN_SECS="${DEPLOY_DRAIN_SECS:-5}"

BLUE_PORT=8081
GREEN_PORT=8082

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

mkdir -p "$RELEASES_DIR" "$STATE_DIR" /var/lib/hvn-elo /var/backups/hvn-elo
chown -R "$APP_USER:$APP_USER" /var/lib/hvn-elo

if ! command -v sqlite3 >/dev/null 2>&1; then
  echo "==> Installing sqlite3 for online backups..."
  dnf install -y sqlite
fi

if [[ -f deploy/hvn-elo-backup.sh ]]; then
  mkdir -p "$APP_DIR/bin"
  install -m 0755 deploy/hvn-elo-backup.sh "$APP_DIR/bin/hvn-elo-backup.sh"
  install -m 0755 deploy/hvn-elo-rerate.sh "$APP_DIR/bin/hvn-elo-rerate.sh"
fi

if [[ -f .env ]]; then
  install -m 0640 .env "$APP_DIR/.env"
fi

# Install auxiliary systemd units and enable timers.
if [[ -f deploy/hvn-elo-backup.service && -f deploy/hvn-elo-backup.timer ]]; then
  install -m 0644 deploy/hvn-elo-backup.service /etc/systemd/system/hvn-elo-backup.service
  install -m 0644 deploy/hvn-elo-backup.timer /etc/systemd/system/hvn-elo-backup.timer
fi
for unit in hvn-elo-worker.service hvn-elo-engine-updater.service hvn-elo-engine-updater.timer hvn-elo-compactor.service hvn-elo-compactor.timer hvn-elo-rerate.service hvn-elo-rerate.timer; do
  if [[ -f "deploy/$unit" ]]; then
    install -m 0644 "deploy/$unit" "/etc/systemd/system/$unit"
  fi
done

wait_for_health() {
  local port="$1"
  local url="http://127.0.0.1:${port}/api/health"
  local json=""
  for _ in $(seq 1 30); do
    sleep 1
    json="$(curl -fsS --max-time 5 "$url" || true)"
    if [[ "$json" == *'"status":"ok"'* && "$json" == *'"db_ok":true'* ]]; then
      echo "==> Healthcheck passed! ($url)"
      return 0
    fi
  done
  return 1
}

sync_worker() {
  if [[ -d worker ]]; then
    rm -rf "$APP_DIR/worker.new"
    cp -r worker "$APP_DIR/worker.new"
    rm -rf "$APP_DIR/worker.prev"
    if [[ -d "$APP_DIR/worker" ]]; then
      mv "$APP_DIR/worker" "$APP_DIR/worker.prev"
    fi
    mv "$APP_DIR/worker.new" "$APP_DIR/worker"
    chown -R "$APP_USER:$APP_USER" "$APP_DIR/worker"
    rm -rf "$APP_DIR/worker.prev"
  fi
  if systemctl is-enabled hvn-elo-worker.service >/dev/null 2>&1; then
    systemctl restart hvn-elo-worker.service || true
  fi
  # Refresh the archive for remote workers in the background; the old one stays until it is ready.
  if [[ -f /etc/systemd/system/hvn-elo-engine-updater.service ]]; then
    systemctl start --no-block hvn-elo-engine-updater.service || true
  fi
}

# Fallback to single-unit restart only when Nginx is not installed/configured.
if ! command -v nginx >/dev/null 2>&1 || [[ ! -f "$NGINX_SITE" ]]; then
  echo "==> Nginx site not found; falling back to single-service update..."
  BIN_PATH="$APP_DIR/bin/hvn-elo"
  BACKUP_PATH="$APP_DIR/bin/hvn-elo.prev"
  STAGE_PATH="$APP_DIR/bin/hvn-elo.new"
  mkdir -p "$APP_DIR/bin"
  install -m 0755 target/release/hvn-elo "$STAGE_PATH"
  [[ -f "$BIN_PATH" ]] && cp -a "$BIN_PATH" "$BACKUP_PATH"
  mv -f "$STAGE_PATH" "$BIN_PATH"
  rm -rf "$APP_DIR/public.new"
  cp -r public "$APP_DIR/public.new"
  rm -rf "$APP_DIR/public.prev"
  [[ -d "$APP_DIR/public" ]] && mv "$APP_DIR/public" "$APP_DIR/public.prev"
  mv "$APP_DIR/public.new" "$APP_DIR/public"
  chown -R "$APP_USER:$APP_USER" "$APP_DIR"
  if [[ -f deploy/hvn-elo.service ]]; then
    install -m 0644 deploy/hvn-elo.service "$LEGACY_UNIT"
  fi
  systemctl daemon-reload
  systemctl restart hvn-elo.service
  if wait_for_health 80; then
    rm -f "$BACKUP_PATH"
    rm -rf "$APP_DIR/public.prev"
    sync_worker
    exit 0
  fi
  echo "!! Healthcheck failed — rolling back..." >&2
  [[ -f "$BACKUP_PATH" ]] && mv -f "$BACKUP_PATH" "$BIN_PATH"
  if [[ -d "$APP_DIR/public.prev" ]]; then
    rm -rf "$APP_DIR/public"
    mv "$APP_DIR/public.prev" "$APP_DIR/public"
  fi
  chown -R "$APP_USER:$APP_USER" "$APP_DIR"
  systemctl restart hvn-elo.service
  exit 1
fi

# ── Zero-Downtime Blue/Green Deploy behind Nginx ──────────────────────────
if [[ ! -f deploy/hvn-elo@.service ]]; then
  echo "!! Missing deploy/hvn-elo@.service" >&2
  exit 1
fi

install -m 0644 deploy/hvn-elo@.service "$TEMPLATE_UNIT"
printf 'HOST=127.0.0.1\nPORT=%d\n' "$BLUE_PORT" > "$STATE_DIR/slot-blue.env"
printf 'HOST=127.0.0.1\nPORT=%d\n' "$GREEN_PORT" > "$STATE_DIR/slot-green.env"
chmod 0644 "$STATE_DIR/slot-blue.env" "$STATE_DIR/slot-green.env"
systemctl daemon-reload

for unit in hvn-elo-backup.timer hvn-elo-engine-updater.timer hvn-elo-compactor.timer; do
  if [[ -f "/etc/systemd/system/$unit" ]]; then
    systemctl enable --now "$unit"
  fi
done

ACTIVE_SLOT=""
if [[ -f "$ACTIVE_SLOT_FILE" ]]; then
  ACTIVE_SLOT="$(tr -d '[:space:]' < "$ACTIVE_SLOT_FILE" || true)"
fi

if [[ "$ACTIVE_SLOT" == "blue" ]]; then
  NEXT_SLOT="green"
  NEXT_PORT="$GREEN_PORT"
  OLD_SLOT="blue"
else
  NEXT_SLOT="blue"
  NEXT_PORT="$BLUE_PORT"
  OLD_SLOT="green"
  # Only consider OLD_SLOT active if it was explicitly recorded before.
  [[ "$ACTIVE_SLOT" != "green" ]] && OLD_SLOT=""
fi

NEXT_DIR="$RELEASES_DIR/$NEXT_SLOT"
NEXT_STAGE="${NEXT_DIR}.staging"
echo "==> Deploying to inactive slot: $NEXT_SLOT (127.0.0.1:$NEXT_PORT)..."

# Stage new release completely before touching the target slot directory.
rm -rf "$NEXT_STAGE"
mkdir -p "$NEXT_STAGE/bin"
install -m 0755 target/release/hvn-elo "$NEXT_STAGE/bin/hvn-elo"
cp -r public "$NEXT_STAGE/public"
chown -R "$APP_USER:$APP_USER" "$NEXT_STAGE"

# Ensure the inactive slot is stopped before swapping its files.
systemctl stop "hvn-elo@${NEXT_SLOT}.service" >/dev/null 2>&1 || true
rm -rf "$NEXT_DIR"
mv "$NEXT_STAGE" "$NEXT_DIR"

echo "==> Starting hvn-elo@${NEXT_SLOT}.service..."
systemctl enable "hvn-elo@${NEXT_SLOT}.service" >/dev/null 2>&1 || true
systemctl start "hvn-elo@${NEXT_SLOT}.service"

if ! wait_for_health "$NEXT_PORT"; then
  echo "!! New slot $NEXT_SLOT failed healthcheck on port $NEXT_PORT — keeping live traffic untouched!" >&2
  journalctl -u "hvn-elo@${NEXT_SLOT}.service" -n 30 --no-pager >&2 || true
  systemctl stop "hvn-elo@${NEXT_SLOT}.service" >/dev/null 2>&1 || true
  systemctl disable "hvn-elo@${NEXT_SLOT}.service" >/dev/null 2>&1 || true
  exit 1
fi

# Atomically switch Nginx upstream to the healthy new slot and reload gracefully.
UPSTREAM_BACKUP=""
if [[ -f "$NGINX_UPSTREAM" ]]; then
  UPSTREAM_BACKUP="${NGINX_UPSTREAM}.prev"
  cp -a "$NGINX_UPSTREAM" "$UPSTREAM_BACKUP"
fi
cat > "${NGINX_UPSTREAM}.new" <<EOF
upstream hvn_elo_backend {
    server 127.0.0.1:${NEXT_PORT} max_fails=1 fail_timeout=5s;
    keepalive 32;
}
EOF
mv -f "${NGINX_UPSTREAM}.new" "$NGINX_UPSTREAM"

SITE_BACKUP=""
if [[ -f deploy/nginx-hvn-elo.conf ]]; then
  SITE_BACKUP="${NGINX_SITE}.prev"
  cp -a "$NGINX_SITE" "$SITE_BACKUP"
  install -m 0644 deploy/nginx-hvn-elo.conf "$NGINX_SITE"
fi

if ! nginx -t >/dev/null 2>&1; then
  echo "!! nginx -t failed — restoring previous Nginx config and stopping new slot..." >&2
  nginx -t >&2 || true
  [[ -n "$SITE_BACKUP" && -f "$SITE_BACKUP" ]] && mv -f "$SITE_BACKUP" "$NGINX_SITE"
  if [[ -n "$UPSTREAM_BACKUP" && -f "$UPSTREAM_BACKUP" ]]; then
    mv -f "$UPSTREAM_BACKUP" "$NGINX_UPSTREAM"
  else
    rm -f "$NGINX_UPSTREAM"
  fi
  systemctl stop "hvn-elo@${NEXT_SLOT}.service" >/dev/null 2>&1 || true
  systemctl disable "hvn-elo@${NEXT_SLOT}.service" >/dev/null 2>&1 || true
  exit 1
fi

echo "==> Reloading Nginx to route traffic to $NEXT_SLOT (127.0.0.1:$NEXT_PORT)..."
systemctl reload nginx
rm -f "${NGINX_SITE}.prev" "${NGINX_UPSTREAM}.prev"

echo "$NEXT_SLOT" > "$ACTIVE_SLOT_FILE"
chown "$APP_USER:$APP_USER" "$ACTIVE_SLOT_FILE"
printf 'REPLAY_SERVER_URL=http://127.0.0.1:%d\n' "$NEXT_PORT" > "$STATE_DIR/active-backend.env"
chmod 0644 "$STATE_DIR/active-backend.env"

# Gracefully drain and stop the old slot / legacy unit after Nginx has switched.
echo "==> Draining previous instance for ${DRAIN_SECS}s..."
sleep "$DRAIN_SECS"
if [[ -n "$OLD_SLOT" ]]; then
  echo "==> Stopping old slot hvn-elo@${OLD_SLOT}.service..."
  systemctl stop "hvn-elo@${OLD_SLOT}.service" >/dev/null 2>&1 || true
  systemctl disable "hvn-elo@${OLD_SLOT}.service" >/dev/null 2>&1 || true
fi
if systemctl is-active --quiet hvn-elo.service; then
  echo "==> Retiring legacy hvn-elo.service after zero-downtime cutover..."
  systemctl disable --now hvn-elo.service >/dev/null 2>&1 || true
fi

# Keep /opt/hvn-elo/bin/hvn-elo and /opt/hvn-elo/public updated for CLI tools (--replay).
mkdir -p "$APP_DIR/bin"
ln -sfn "$NEXT_DIR/bin/hvn-elo" "$APP_DIR/bin/hvn-elo"
rm -rf "$APP_DIR/public.prev"
if [[ -d "$APP_DIR/public" && ! -L "$APP_DIR/public" ]]; then
  mv "$APP_DIR/public" "$APP_DIR/public.prev"
fi
ln -sfn "$NEXT_DIR/public" "$APP_DIR/public"
rm -rf "$APP_DIR/public.prev"
chown -h "$APP_USER:$APP_USER" "$APP_DIR/bin/hvn-elo" "$APP_DIR/public"

# Update background telemetry worker last (zero impact on web serving).
sync_worker

echo "==> Zero-downtime deploy complete! Active slot: $NEXT_SLOT (127.0.0.1:$NEXT_PORT)"

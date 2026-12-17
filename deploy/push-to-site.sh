#!/usr/bin/env bash
set -euo pipefail

# ==============================================================================
# CONFIGURATION — Edit these values for your server
# (Environment variables with the same names override these defaults.)
# ==============================================================================
SERVER_IP="${DEPLOY_HOST:-144.22.139.141}"        # Server IP or domain
SERVER_USER="${DEPLOY_USER:-opc}"                  # SSH username
SERVER_PORT="${DEPLOY_PORT:-22}"                   # SSH port
SSH_KEY_PATH="${SSH_KEY:-}"                        # Path to private key (e.g. ~/.ssh/oracle_hvn), or leave "" for default SSH agent/key
REMOTE_DIR="${DEPLOY_DIR:-/home/opc/hvn-elo}"      # Source directory on the VM
HEALTHCHECK_URL="${HEALTHCHECK_URL:-http://${SERVER_IP}/api/health}"
PUSH_GIT_DEFAULT=false                             # Set to true to always `git push origin main` before deploying
# ==============================================================================

# Usage:
#   bash deploy/push-to-site.sh [--push-git]

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
PUSH_GIT="$PUSH_GIT_DEFAULT"

for arg in "$@"; do
  case "$arg" in
    --push-git) PUSH_GIT=true ;;
    -h|--help)
      echo "Usage: bash deploy/push-to-site.sh [--push-git]"
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 1
      ;;
  esac
done

cd "$REPO_ROOT"

if [[ "$PUSH_GIT" == true ]]; then
  echo "==> Pushing main to origin..."
  git push origin main
fi

SSH_OPTS=(-p "$SERVER_PORT" -o StrictHostKeyChecking=accept-new -o BatchMode=yes -o ConnectTimeout=30)
SCP_OPTS=(-P "$SERVER_PORT" -o StrictHostKeyChecking=accept-new -o BatchMode=yes -o ConnectTimeout=30)
if [[ -n "$SSH_KEY_PATH" ]]; then
  # Expand leading ~ if user wrote ~/...
  SSH_KEY_EXPANDED="${SSH_KEY_PATH/#\~/$HOME}"
  SSH_OPTS+=(-i "$SSH_KEY_EXPANDED")
  SCP_OPTS+=(-i "$SSH_KEY_EXPANDED")
fi

TAR_PATH="$(mktemp -t hvn-elo-src.XXXXXX).tar.gz"
trap 'rm -f "$TAR_PATH"' EXIT

echo "==> Packing source archive..."
tar -czf "$TAR_PATH" --exclude=target --exclude=.git --exclude=data .

echo "==> Uploading source to ${SERVER_USER}@${SERVER_IP}:${SERVER_PORT}..."
scp "${SCP_OPTS[@]}" "$TAR_PATH" "${SERVER_USER}@${SERVER_IP}:/tmp/hvn-elo-src.tar.gz"

echo "==> Building and restarting hvn-elo.service on VM..."
ssh "${SSH_OPTS[@]}" "${SERVER_USER}@${SERVER_IP}" bash -s -- "$REMOTE_DIR" <<'EOF'
set -euo pipefail
REMOTE_DIR="$1"
mkdir -p "$REMOTE_DIR"
tar -xzf /tmp/hvn-elo-src.tar.gz -C "$REMOTE_DIR"
rm -f /tmp/hvn-elo-src.tar.gz
sed -i 's/\r$//' "$REMOTE_DIR/deploy/"*.sh "$REMOTE_DIR/deploy/hvn-elo.service"
sudo bash "$REMOTE_DIR/deploy/update.sh" "$REMOTE_DIR"
EOF

echo "==> Verifying live endpoint ${HEALTHCHECK_URL}..."
curl -fsS "$HEALTHCHECK_URL"
echo ""
echo "==> Deploy complete!"

#!/usr/bin/env bash
# Runs an HvN Elo replay worker on a Linux machine that does nothing else, such as a Claude cloud
# session. Every run is time-limited: it finishes its matches, returns the rest and exits.
#
#   cloud-worker.sh --check          test the setup, simulate nothing
#   cloud-worker.sh                  work for 9 minutes (fits a 10-minute command limit)
#   cloud-worker.sh --minutes 60     work longer, for machines without that limit
#
# Environment:
#   OPENFRONT_USER_AGENT   registered bot name (required, not a secret)
#   REPLAY_WORKER_TOKEN    worker token   } leave both unset when the environment adds them
#   OPENFRONT_API_KEY      OpenFront key  } as network secrets
#   REPLAY_SERVER_URL      default https://helios.numb.dev
#   WORKER_LABEL           default cloud-<random>
#
# Guide: docs/REMOTE-WORKERS.md. AGPL-3.0; the engine is © OpenFront and Contributors.
set -euo pipefail

SERVER="${REPLAY_SERVER_URL:-https://helios.numb.dev}"
SERVER="${SERVER%/}"
API="${OPENFRONT_API_BASE:-https://api.openfront.io}"
STATE="${HVN_HOME:-$HOME/.hvn-worker}"
MINUTES=9
CHECK=0
while (($#)); do
  case "$1" in
    --check) CHECK=1; shift ;;
    --minutes) MINUTES="${2:?--minutes needs a number}"; shift 2 ;;
    --label) WORKER_LABEL="${2:?--label needs a name}"; shift 2 ;;
    -h|--help) sed -n '2,19p' "$0"; exit 0 ;;
    *) echo "Unknown option: $1" >&2; exit 2 ;;
  esac
done
[[ "$MINUTES" =~ ^[1-9][0-9]*$ ]] || { echo "--minutes must be a whole number" >&2; exit 2; }

die() { echo "[cloud-worker] $1" >&2; exit "${2:-1}"; }
[[ "$(uname -s)" == Linux ]] || die "This script is for Linux."
[[ -n "${OPENFRONT_USER_AGENT:-}" ]] || die "Set OPENFRONT_USER_AGENT to the registered bot name."

mkdir -p "$STATE"
# One run at a time per machine.
if command -v flock >/dev/null; then
  exec 9>"$STATE/lock"
  flock -n 9 || die "A worker is already running on this machine." 75
fi

# Secrets go to curl through a private file, never through the command line.
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
auth_file() { # <secret> <file>
  if [[ -n "$1" && "$1" != network-secret ]]; then
    (umask 077; printf 'header = "Authorization: Bearer %s"\n' "$1" >"$2")
  else
    : >"$2"
  fi
}
auth_file "${REPLAY_WORKER_TOKEN:-}" "$TMP/server.cfg"
auth_file "${OPENFRONT_API_KEY:-}" "$TMP/api.cfg"
export REPLAY_WORKER_TOKEN="${REPLAY_WORKER_TOKEN:-network-secret}"
export OPENFRONT_API_KEY="${OPENFRONT_API_KEY:-network-secret}"

# --- Node.js 24 or newer -------------------------------------------------------------------------
node_ok() {
  "$1" -e 'const [a, b] = process.versions.node.split(".").map(Number); process.exit(a > 24 || (a === 24 && b >= 15) ? 0 : 1)' 2>/dev/null
}
find_node() {
  local n
  for n in "$(command -v node || true)" /opt/node*/bin/node "$STATE"/node/bin/node "$STATE"/npm-node/node_modules/node/bin/node; do
    if [[ -x "$n" ]] && node_ok "$n"; then NODE="$n"; return 0; fi
  done
  return 1
}
install_node() {
  local arch base="https://nodejs.org/dist/latest-v24.x" file
  case "$(uname -m)" in x86_64) arch=x64 ;; aarch64|arm64) arch=arm64 ;; *) die "Unsupported CPU: $(uname -m)" ;; esac
  echo "[cloud-worker] installing Node.js 24 for this worker only..."
  if curl -fsSL --retry 2 "$base/SHASUMS256.txt" -o "$TMP/sums" &&
    file="$(grep -oE "node-v24[0-9.]+-linux-$arch\.tar\.gz" "$TMP/sums" | head -1)" && [[ -n "$file" ]] &&
    curl -fsSL --retry 2 "$base/$file" -o "$TMP/$file" &&
    (cd "$TMP" && grep " $file\$" sums | sha256sum -c --quiet -); then
    rm -rf "$STATE/node"
    mkdir -p "$STATE/node"
    tar -xzf "$TMP/$file" -C "$STATE/node" --strip-components=1
  elif command -v npm >/dev/null; then
    npm install --prefix "$STATE/npm-node" --no-audit --no-fund --silent node@24
  fi
}
find_node || { install_node; find_node; } || die "Node.js 24.15 or newer is needed and could not be installed. Allow nodejs.org or registry.npmjs.org."

# --- Worker bundle -------------------------------------------------------------------------------
CURRENT="$(cat "$STATE/current" 2>/dev/null || true)"
[[ -n "$CURRENT" && -f "$STATE/releases/$CURRENT/worker/tether.mjs" ]] || CURRENT=""
CODE="$(curl -sS --retry 2 --max-time 300 -K "$TMP/server.cfg" -H "If-None-Match: \"$CURRENT\"" \
  -D "$TMP/headers" -o "$TMP/bundle.tar.gz" -w '%{http_code}' "$SERVER/api/worker/bundle")" || CODE=000
case "$CODE" in
  304) ;;
  200)
    WANT="$(tr -d '\r' <"$TMP/headers" | awk 'tolower($1) == "x-bundle-sha256:" { print $2 }' | tail -1)"
    HAVE="$(sha256sum "$TMP/bundle.tar.gz" | cut -d' ' -f1)"
    [[ -n "$WANT" && "$WANT" == "$HAVE" ]] || die "The worker bundle arrived damaged (SHA-256 does not match)."
    rm -rf "$STATE/releases/$HAVE"
    mkdir -p "$STATE/releases/$HAVE"
    tar -xzf "$TMP/bundle.tar.gz" -C "$STATE/releases/$HAVE" --no-same-owner
    printf '%s' "$HAVE" >"$STATE/current"
    find "$STATE/releases" -mindepth 1 -maxdepth 1 ! -name "$HAVE" -exec rm -rf {} +
    CURRENT="$HAVE"
    ;;
  401) die "The server rejected the worker token (401). Check the REPLAY_WORKER_TOKEN secret." 3 ;;
  403) die "Access to $SERVER is blocked (403). Allow the domain in this environment, or add a Cloudflare skip rule for /api/worker/*." 4 ;;
  404) die "The server has no worker bundle yet (404)." 4 ;;
  000) die "$SERVER cannot be reached. Allow the domain in this environment." 4 ;;
  *) [[ -n "$CURRENT" ]] || die "Downloading the worker failed (HTTP $CODE)." 4 ;;
esac
ROOT="$STATE/releases/$CURRENT"

# --- Checks --------------------------------------------------------------------------------------
SINCE="$(date -u -d '1 hour ago' +%Y-%m-%dT%H:%M:%SZ)"
CODE="$(curl -sS --max-time 30 -K "$TMP/api.cfg" -A "$OPENFRONT_USER_AGENT" -o /dev/null -w '%{http_code}' \
  "$API/public/players/recently-deleted?since=$SINCE")" || CODE=000
case "$CODE" in
  2??|429) ;;
  401) die "OpenFront rejected the API key (401). Check the OPENFRONT_API_KEY secret." 3 ;;
  *) die "$API cannot be used (HTTP $CODE). Allow the domain in this environment." 4 ;;
esac

if [[ -z "${WORKER_LABEL:-}" ]]; then
  ID="${CLAUDE_CODE_REMOTE_SESSION_ID:-}"
  if [[ -z "$ID" ]]; then
    [[ -s "$STATE/id" ]] || od -An -N4 -tx1 /dev/urandom | tr -d ' \n' >"$STATE/id"
    ID="$(cat "$STATE/id")"
  fi
  WORKER_LABEL="cloud-${ID: -6}"
fi

export ENGINE_POOL_DIR="$STATE/engine-pool" HVN_DATA_DIR="$STATE/data"
mkdir -p "$ENGINE_POOL_DIR" "$HVN_DATA_DIR"
rm -rf "$ENGINE_POOL_DIR/bundles"
ln -s "$ROOT/engine-pool/bundles" "$ENGINE_POOL_DIR/bundles"
# Node ignores HTTPS_PROXY and the system certificates unless told otherwise.
export NODE_USE_ENV_PROXY=1 NODE_USE_SYSTEM_CA=1 REPLAY_SERVER_URL="$SERVER"

echo "[cloud-worker] ready: $WORKER_LABEL, $(nproc) CPUs, node $("$NODE" -v), bundle ${CURRENT:0:12}"
if ((CHECK)); then
  "$NODE" "$ROOT/worker/tether.mjs" --server "$SERVER" --check
  exit
fi

SECS=$((MINUTES * 60))
rm -rf "$TMP" # exec skips the exit trap
exec "$NODE" "$ROOT/worker/tether.mjs" --server "$SERVER" --label "$WORKER_LABEL" \
  --dedicated --prebuilt-only --no-desync-samples --max-runtime-secs "$SECS"

#!/usr/bin/env bash
# HvN Elo v2 — Linux Fan-Friendly / Multi-Core Spread Replay Backfiller Launcher
# Prevents single-core Turbo Boost heat spikes & loud server fans by splitting work into small,
# staggered micro-slices spread across multiple cores instead of pinning 1-2 cores at 100%:
#   - Default (--spread): min(8, max(2, nproc/2)) threads × 28% duty (30-tick micro-slices, staggered)
#   - Alternate (--quiet): 2 threads × 55% duty
#   - Alternate (--full-speed): unthrottled 100% duty
#   - Always runs with nice -n 19, ionice -c 3, and optional systemd cgroup CPUQuota cap.
#
# Usage:
#   ./scripts/start-backfiller.sh                                       # Spread default (many cores, ~28% each)
#   ./scripts/start-backfiller.sh --env-file ./worker.env --label box1  # Custom creds & worker label
#   ./scripts/start-backfiller.sh --concurrency 6 --cpu-duty 20         # Ultra-cool 6 threads × 20%
#   ./scripts/start-backfiller.sh --quiet                               # 2 threads × 55% duty
#   ./scripts/start-backfiller.sh --full-speed --concurrency 4          # Unthrottled

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd)"
cd "$REPO_ROOT"

NPROCS="$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)"
DEFAULT_SPREAD_THREADS=$(( NPROCS / 2 ))
(( DEFAULT_SPREAD_THREADS < 2 )) && DEFAULT_SPREAD_THREADS=2
(( DEFAULT_SPREAD_THREADS > 8 )) && DEFAULT_SPREAD_THREADS=8

PROFILE="spread"
LABEL="${WORKER_LABEL:-$(hostname -s 2>/dev/null || echo linux-helper)}"
CONCURRENCY="${WORKER_CONCURRENCY:-}"
CPU_DUTY="${WORKER_CPU_DUTY:-}"
COOLDOWN_MS="${WORKER_COOLDOWN_MS:-}"
CPU_QUOTA="${WORKER_CPU_QUOTA:-}"
USE_SSH=0
USE_CGROUP=1
ENV_FILE=""
EXTRA_ARGS=()

print_usage() {
  cat <<'EOF'
HvN Elo v2 Linux Backfiller Launcher (Multi-Core Spread by default)

Profiles:
  --spread               (Default) Split small staggered workloads across many cores (2..8 threads × 28% duty)
  --quiet                Low-thread preset (2 threads × 55% duty)
  --full-speed           Unthrottled (100% duty, 0ms cooldown, no cgroup CPUQuota)

Options:
  --label <name>         Worker label shown on /replay (default: hostname)
  --concurrency <N>      Override worker thread count
  --cpu-duty <10..100>   Per-thread active CPU % via micro-yields (lower = cooler/quieter fans)
  --cooldown-ms <ms>     Pause between matches per thread (default: 300 spread / 250 quiet / 0 full)
  --cpu-quota <N%>       Linux systemd cgroup CPUQuota cap (default: auto = concurrency * cpu-duty + 15%)
  --no-cgroup            Skip systemd-run --user --scope CPUQuota wrapper
  --env-file <path>      Load credentials from a custom .env / worker.env file
  --ssh                  Use SSH tunnel mode instead of direct HTTPS REPLAY_SERVER_URL
  -h, --help             Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --spread) PROFILE="spread"; shift ;;
    --quiet) PROFILE="quiet"; shift ;;
    --full-speed) PROFILE="full"; shift ;;
    --label) LABEL="${2:?missing value for --label}"; shift 2 ;;
    --concurrency) CONCURRENCY="${2:?missing value for --concurrency}"; shift 2 ;;
    --cpu-duty) CPU_DUTY="${2:?missing value for --cpu-duty}"; shift 2 ;;
    --cooldown-ms) COOLDOWN_MS="${2:?missing value for --cooldown-ms}"; shift 2 ;;
    --cpu-quota) CPU_QUOTA="${2:?missing value for --cpu-quota}"; shift 2 ;;
    --env-file) ENV_FILE="${2:?missing value for --env-file}"; shift 2 ;;
    --no-cgroup) USE_CGROUP=0; shift ;;
    --ssh) USE_SSH=1; shift ;;
    -h|--help) print_usage; exit 0 ;;
    *) EXTRA_ARGS+=("$1"); shift ;;
  esac
done

if ! command -v node >/dev/null 2>&1; then
  echo "[ERROR] Node.js 24+ is required: https://nodejs.org/" >&2
  exit 1
fi

NODE_VER="$(node -v)"
NODE_MAJOR="${NODE_VER#v}"
NODE_MAJOR="${NODE_MAJOR%%.*}"
if [[ ! "$NODE_MAJOR" =~ ^[0-9]+$ ]] || (( NODE_MAJOR < 24 )); then
  echo "[ERROR] Node.js 24+ is required (found $NODE_VER)." >&2
  exit 1
fi

if (( USE_SSH == 1 )) && ! command -v ssh >/dev/null 2>&1; then
  echo "[ERROR] OpenSSH (ssh) is required for --ssh mode." >&2
  exit 1
fi

if [[ -z "$ENV_FILE" ]]; then
  if [[ -f "$REPO_ROOT/.env" ]]; then
    ENV_FILE="$REPO_ROOT/.env"
  elif [[ -f "$REPO_ROOT/data/worker.env" ]]; then
    ENV_FILE="$REPO_ROOT/data/worker.env"
  elif [[ -f "$REPO_ROOT/worker.env" ]]; then
    ENV_FILE="$REPO_ROOT/worker.env"
  fi
fi

if [[ -z "$ENV_FILE" || ! -f "$ENV_FILE" ]]; then
  echo "[ERROR] Missing .env or worker.env (copy .env.example or pass --env-file <path>)." >&2
  exit 1
fi

# Safely load key=value lines from ENV_FILE without executing arbitrary shell code
while IFS= read -r raw_line || [[ -n "$raw_line" ]]; do
  line="${raw_line%$'\r'}"
  [[ -z "${line// }" || "${line#\#}" != "$line" || "$line" != *=* ]] && continue
  key="${line%%=*}"
  val="${line#*=}"
  key="${key#"${key%%[![:space:]]*}"}"
  key="${key%"${key##*[![:space:]]}"}"
  val="${val#"${val%%[![:space:]]*}"}"
  val="${val%"${val##*[![:space:]]}"}"
  if [[ ( "$val" == \"*\" && "$val" == *\" ) || ( "$val" == \'*\' && "$val" == *\' ) ]]; then
    val="${val:1:${#val}-2}"
  fi
  if [[ "$key" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] && [[ -z "${!key+x}" ]]; then
    export "$key=$val"
  fi
done < "$ENV_FILE"

if pgrep -f "worker/tether\\.mjs" >/dev/null 2>&1; then
  echo "[INFO] A replay tether process is already running (PID: $(pgrep -f 'worker/tether\.mjs' | tr '\n' ' ')). Stop it first to avoid duplicate workers."
  exit 0
fi

if [[ ! -d "$REPO_ROOT/worker/node_modules" ]]; then
  echo "[SETUP] Installing worker dependency once..."
  (cd "$REPO_ROOT/worker" && npm install --omit=dev --no-audit --no-fund)
fi

case "$PROFILE" in
  spread)
    CONCURRENCY="${CONCURRENCY:-$DEFAULT_SPREAD_THREADS}"
    CPU_DUTY="${CPU_DUTY:-28}"
    COOLDOWN_MS="${COOLDOWN_MS:-300}"
    ;;
  quiet)
    CONCURRENCY="${CONCURRENCY:-2}"
    CPU_DUTY="${CPU_DUTY:-55}"
    COOLDOWN_MS="${COOLDOWN_MS:-250}"
    ;;
  full)
    CONCURRENCY="${CONCURRENCY:-$DEFAULT_SPREAD_THREADS}"
    CPU_DUTY=100
    COOLDOWN_MS=0
    USE_CGROUP=0
    ;;
esac

TETHER_ARGS=(
  "$REPO_ROOT/worker/tether.mjs"
  "--label" "$LABEL"
  "--concurrency" "$CONCURRENCY"
  "--cpu-duty" "$CPU_DUTY"
  "--cooldown-ms" "$COOLDOWN_MS"
)

if [[ "$PROFILE" == "spread" ]]; then
  TETHER_ARGS+=("--spread")
elif [[ "$PROFILE" == "quiet" ]]; then
  TETHER_ARGS+=("--quiet")
fi

if (( USE_SSH == 1 )); then
  TETHER_ARGS+=("--ssh")
elif [[ -n "${REPLAY_SERVER_URL:-}" ]]; then
  TETHER_ARGS+=("--server" "$REPLAY_SERVER_URL")
else
  TETHER_ARGS+=("--server" "https://helios.numb.dev")
fi
if (( ${#EXTRA_ARGS[@]} > 0 )); then
  TETHER_ARGS+=("${EXTRA_ARGS[@]}")
fi

RUN_CMD=()
if command -v nice >/dev/null 2>&1; then
  RUN_CMD+=(nice -n 19)
fi
if command -v ionice >/dev/null 2>&1; then
  RUN_CMD+=(ionice -c 3)
fi

QUOTA_LABEL="off"
if (( USE_CGROUP == 1 )) && command -v systemd-run >/dev/null 2>&1; then
  if [[ -z "$CPU_QUOTA" ]]; then
    AUTO_QUOTA=$(( CONCURRENCY * CPU_DUTY + 15 ))
    (( AUTO_QUOTA < 40 )) && AUTO_QUOTA=40
    CPU_QUOTA="${AUTO_QUOTA}%"
  fi
  if systemd-run --user --scope -p "CPUQuota=${CPU_QUOTA}" -- true >/dev/null 2>&1; then
    RUN_CMD=(systemd-run --user --scope -p "CPUQuota=${CPU_QUOTA}" -p "Nice=19" "${RUN_CMD[@]}")
    QUOTA_LABEL="$CPU_QUOTA"
  fi
fi

echo "[START] HvN Elo Linux Backfiller | profile=$PROFILE | label=$LABEL | threads=$CONCURRENCY/${NPROCS} | cpuDuty=${CPU_DUTY}%/thread | cooldown=${COOLDOWN_MS}ms | cgroupQuota=$QUOTA_LABEL | node=$NODE_VER"
echo "Keys: [p] pause/resume  [+] more threads  [-] fewer threads  [s] stats  [q] graceful quit"

exec "${RUN_CMD[@]}" node "${TETHER_ARGS[@]}"

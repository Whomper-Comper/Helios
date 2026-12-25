# HvN Elo

> **Unofficial Community Project:** HvN Elo is an independent, unofficial Human vs Nation tracker and is **not** affiliated with, endorsed by, or connected to OpenFront. Gambling, betting, odds, wagers, and staking are strictly prohibited.

## Current Status: Phase 5 Complete & Live
* **Backend (`src/`):** Rust (`axum 0.8`, `tokio`, `tower-http`) + SQLite (`sqlx`, WAL mode) serving read-only `/api/*` endpoints with 10-second in-memory response caching (capped at 512 entries, oldest evicted first) and hardened HTTP security headers (`X-Content-Type-Options`, `Referrer-Policy`, `X-Frame-Options`, `Content-Security-Policy` with `object-src 'none'`, `COOP`, `CORP`, `Permissions-Policy`).
* **Admin & Theme Studio (`src/admin.rs`, `src/config.rs`, `src/assets.rs`, `/admin`):** Session-authenticated studio (`HttpOnly`, `SameSite=Strict`, `__Host-` + `Secure` on HTTPS, per-session CSRF token, `Sec-Fetch-Site` + `Origin` checks, global + per-IP rate limiting, session revocation, SQLite audit log with per-account actor tracking; supports primary `ADMIN_USERNAME`/`ADMIN_PASSWORD_SHA256` and optional secondary `ADMIN_USERNAME_2`/`ADMIN_PASSWORD_2_SHA256`) managing dual **Dark / Light** color profiles (`colorScheme: "dark" | "light" | "system"`), 14 dual-mode themes & palettes, seed generator, glow controls, **36 heading/body + 10 mono fonts** with lazy `&text=` previews, **13 button palettes**, 10 button shapes × 7 variants, layout/motion/background controls, and raster-only branding uploads (PNG/JPEG/WebP/GIF up to a 50 MiB safety cap and `2048×2048`; metadata-stripped PNG re-encode + animated WebP preservation for `header-logo` & `hero-emblem`; SVG blocked for XSS safety).
* **Local `.env` & Calculation Tuner (`src/tuner.rs`, `tools/tuner/`, `--tuner`):** Strictly localhost-only (`127.0.0.1:3030`) studio with sidebar navigation, SVG rating distribution histogram, Formula & Replay Lab (21 `ELO_*` + 2 `CLAN_*` controls, read-only in-memory diffs), Single-Match Lab, Local `.env` Editor (masked secrets, SHA-256 hasher, `.env.bak` backups), host-only **Production Server (SSH)** management (test SSH, pull/diff/push `/opt/hvn-elo/.env` with automatic remote `.env.bak.*` backup, online DB backup, restart service, backup + remote `--replay`, live journal logs), and optional password-protected **Cloudflare Tunnel** sharing (`cloudflared` Quick/Named tunnels via `--tunnel` or the **Share Tunnel** tab; contributors are read-only by default and can never view SSH configs, admin secrets, or tunnel controls). Never mounted on the public server.
* **OpenFront.io Poller (`src/ingest.rs`, `src/openfront.rs`):** Background `tokio` worker backfilling public Humans vs Nations matches from `2026-11-01T00:00:00Z` onward (`limit=1000` cursor paging), then transitioning to continuous live polling. Server startup requires valid `OPENFRONT_API_KEY` (`ofdata_*`, sent as sensitive `Authorization: Bearer ...` header) and `OPENFRONT_USER_AGENT` (registered bot name), enforced fail-fast before booting the server (`--tuner` and `--replay` remain available for local offline work). Enforces a shared 10-second sliding-window rate limiter capped at `150 req / 10 s` (out of the `250 req / 10 s` API limit) and pre-filters known match IDs against SQLite. Games whose detail fetch fails (timeouts, 5xx, rate limits) go into a persisted retry queue (`sync_state.retry_game_ids`) retried for up to 10 cycles; 404s and unparseable payloads are dropped. Syncs `GET /public/players/recently-deleted` on startup and every `INGEST_DELETED_POLL_SECS` (default 6h) to permanently purge deleted accounts from SQLite (including removing `player_features` and scrubbing `matches.raw_json` so `--replay` cannot resurrect them); also runnable on demand via `hvn-elo --purge-deleted`.
* **Elo Engine (`src/elo_v2.rs`, `hvn-elo-v2`):** Role-adaptive Humans vs Nations Elo (`1000` initial rating, benchmarks `750/900/1050/1200`, `subladder_center = 1000`, doubled K-factors `64`/`40` v2 & `72`/`40` legacy, tiers shifted `-500`) with two telemetry tiers (`v2-full` from hash-verified replay telemetry in `player_features`, and `v2-lite` fallback from `?turns=false` summary stats). Uses a generalized power mean ($r = 4.0$) Role-Adaptive Core (`0.68 × S_role + 0.32 × S_macro`), global-netted and Bayesian-shrunk support, allied rail/trade gold credit, post-spawn-phase spawnkills, effectiveness-gated warship scoring (`units.wshp` / `boats.trans` / `boats.trade` — only productive warships earn credit; spam scores `0`), forward-only daily winrate-adaptive lobby difficulty offsets (`lobby_difficulty_daily`), and parallel 30-day Bradley-Terry role sub-ladders (`slayer`, `feeder`, `rail-eco`) via `rayon`. Tunable via gitignored `config/weights.private.toml` (template: `config/weights.example.toml`). Legacy teammate-comparison helpers remain in `src/elo.rs` for `--tuner` compatibility. Full raw `/public/game/{id}?turns=false` payloads are kept in `matches.raw_json`, so `hvn-elo --replay` rebuilds every derived table deterministically after a formula or schema change.
* **Distributed Replay Engine & Tether (`src/worker_api.rs`, `migrations/0005_replay_tether.sql`, `worker/`, AGPL-3.0):** Lease-based multi-server coordinator (`/api/worker/{claim,heartbeat,submit,release,commit-status,requeue}`) guarded by constant-time SHA-256 Bearer auth (`REPLAY_WORKER_TOKEN_SHA256` + optional rotation token `REPLAY_WORKER_TOKEN_2_SHA256`, fail-closed `503` until configured, per-IP/global brute-force `429`, and scoped `replay_status_v1` cache invalidation). Coexists across `vm-primary` (`live-edge` priority for today's games, `WORKER_CONCURRENCY=2`), your local PC (`node worker/tether.mjs --ssh` auto-reconnecting SSH tunnel with interactive `[p]`/`[+]`/`[-]`/`[s]`/`[q]` TTY controls), and extra Linux/Windows/Docker helper servers (`node worker/tether.mjs --server https://helios.numb.dev` or `worker/Dockerfile`), dynamically dividing OpenFront's shared `250 req/10s` budget (`REPLAY_GLOBAL_MAX_REQ_PER_10S`, default `120`) and sharing `429` cooldowns via a continuous watermark streaming pipeline in `worker/sim-dispatcher.mjs` (persistent cross-commit zero-`tsx` worker pool, V8 `resourceLimits`, `(worktree, map)` cache-affinity scheduling with heavy-map concurrency gating, lease release on commit-build errors so local glitches never mark valid matches `unsupported`, and progress-aware `480s` watchdog). Optimized `worker/sim-worker.ts` fixes both Compact-map `manifest.nations` mutation desyncs and `waterNukes` in-place terrain buffer mutation desyncs (`O(editCount)` fast terrain rollback + FNV-1a checksum guard), caches pristine `WaterManager` NavMeshes, strips browser `PlayerImpl.toUpdate` / tile-pair / motion-plan / movement `UnitUpdate` overhead via a headless fast-tick loop + sparse-turn cursor, attaches read-only `game.stats()` observer hooks for full combat/tanking/rail/trade/naval/nuke/SAM telemetry, uses O(1) `smallID` indexing, and emits `public_id` directly. `worker/engine-updater.mjs` uses blobless Git clones (`--filter=blob:none`), self-healing sparse checkouts, strict transient vs. `NEEDS_ADAPTER` classification, `git archive` per-tree-SHA map caches, direct `@openfront/*` `esbuild` bundling backed by `engine-pool/shared-deps/node_modules` (with automatic `npm ci` fallback), and `<2 MB` self-contained bundle directories (`engine-pool/bundles/`). `worker/storage-compactor.mjs` keeps `player_features` in SQLite by default (`FEATURE_ARCHIVE_ENABLED=false`) so weight changes in `config/weights.private.toml` only require a fast `hvn-elo --replay` (which preserves stable `players.id` and batches feature/player queries) without re-backfilling. Retains `worker/LICENSE` (AGPL-3.0) and `© OpenFront and Contributors`.
* **Frontend (`public/`):** Midnight Liquid-Glass & hybrid Balatro-wave WebGL shader UI (`public/js/ambient-shader.js` + `public/js/theme-runtime.js` dual-mode theme engine, dark mode default; `public/js/geminify-bg.js` samples live theme background colors for the Gemini logo variant) with Live API Sync popover in the top bar, swapped nav (`Overview · Players · Clans · Nations · AI by Map · Matches · Replay`), Replay Engine Progress page (`/replay` with auto-refreshing KPIs, Active Workers cluster table, segmented progress bar, commit status, and recent processed matches), **role sub-ladder tabs** (`Overall HvN Elo · Top Slayers · Top Feeders · Top Rail/Eco Architects`), dynamic `[data-elo-version]` binding, `v2-full`/`v2-lite` and daily lobby-offset badges, player role badges, clickable match scoreboards (`/matches/:id` with diverging Chart.js Elo swing chart), Community Pulse strip, Compare Players modal, ★ Starred Only filter, upgraded `/` (`Ctrl+K`) Command Palette, server-side search/sort/pagination, and shareable deep links (`/players/:id`, `/nations/:id`, `/clans/:tag`, `/ai-maps/:map::difficulty`, `/matches/:id`).
* **Clan Elo:** Only clans with **11+ active players** (`MIN_CLAN_PLAYERS`) are ranked. A member counts as active when they played an HvN match in the last `CLAN_ACTIVE_DAYS` days (default 30; `0` = all stored members). Ranks are contiguous and global (computed before search/pagination). Smaller clans are hidden from the leaderboard but still open on a direct link (`/clans/:tag`) with an *Unranked* badge.
* **AI Nations:** the *Nations* tab (`/nations`) ranks individual AI Nations extracted from `info.tribes` (with automatic fallback to difficulty-grouped standings when a database has no `info.tribes` entries). The *AI by Map* tab (`/ai-maps`) splits AI performance by map + difficulty (e.g. *World (Hard)*): AI win-loss, AI win %, average duration and recent matches, ranked by AI win rate smoothed toward the global rate (10-game prior) so tiny samples cannot top the table.
* **Operations (`deploy/`):** `hvn-elo.service` (`EnvironmentFile=-/etc/hvn-elo/env` and `EnvironmentFile=-/opt/hvn-elo/.env` override defaults) running behind Nginx HTTPS (`deploy/nginx-hvn-elo.conf` with `50m` upload body limit + `deploy/00-cloudflare.conf`, Let's Encrypt auto-renewal via `certbot-renew.timer`) on port `8080` (`8080/tcp` closed in `firewalld`), atomic update script with direct app-port `/api/health` rollback + `nginx -t` config rollback + `worker/` and v2 systemd unit syncing (`hvn-elo-worker.service`, `hvn-elo-engine-updater.{service,timer}`, `hvn-elo-compactor.{service,timer}` using Node 24 at `/opt/node24/bin/node`), and automated daily online SQLite backups (`hvn-elo-backup.timer`, 14-day retention).

## API Endpoints
* `GET /api/health` — Service health, DB check, ingest mode, sync cursor, tracked counts (including `tracked_ai_nations`, `min_clan_players`), `telemetry_coverage_pct`, `desync_rate_pct`, `engine_commits`, and `lobby_difficulty_daily`.
* `GET /api/config` — Public active theme config (dual `darkColors` / `lightColors`, typography, layout, motion, branding asset metadata).
* `GET /api/insights` — Community Pulse aggregate metrics (recent match volume, human win rate, most-played maps).
* `GET /api/compare?ids=a,b` — Side-by-side player comparison across rating, win rate, and history.
* `GET /api/assets/:slot` — Sanitized branding image (`header-logo`, `hero-emblem`, `favicon`) with `ETag`/`304` and CSP sandbox.
* `GET /api/players?region=&q=&ids=&sort=&dir=&limit=&offset=` — Paginated, sortable, searchable player leaderboard (`ids` preserves global rank for starred filters).
* `GET /api/leaderboard/:role?q=&limit=&offset=` — 30-day Bradley-Terry role sub-ladders (`overall`, `slayer`, `feeder`, `rail-eco`).
* `GET /api/players/:id` — Player profile, role badges, recent matches (`eloMode`, `lobbyOffset`), and rating history points.
* `GET /api/nations?q=&sort=&dir=&limit=&offset=` — Per-name AI Nation standings from `info.tribes` (falls back to difficulty tiers when absent).
* `GET /api/nations/:id` — AI Nation summary and recent matches.
* `GET /api/ai-maps?q=&sort=&dir=&limit=&offset=` — AI Nations by map + difficulty.
* `GET /api/ai-maps/:id` — One group (`id` = `"{map}::{difficulty}"`, URL-encoded) with its 25 latest matches.
* `GET /api/clans?q=&ids=&sort=&dir=&limit=&offset=` — Ranked Clan Elo leaderboard (clans with `MIN_CLAN_PLAYERS`+ active players).
* `GET /api/clans/:tag` — Clan summary and top roster (works for unranked clans too).
* `GET /api/matches?q=&map=&difficulty=&outcome=&rated=&limit=&offset=` — Filtered recent Humans vs Nations matches.
* `GET /api/matches/:id` — Detailed match scoreboard with per-player Elo before/after/delta.
* `GET /api/replay/status` — Headless replay engine progress (pending/verified/desync/unsupported/failed/leased counts, `player_features` count, live `activeWorkers` + `aggregateMatchesPerMin`, per-commit statuses, and latest 25 processed matches; 5s cache).
* `POST /api/worker/{claim,heartbeat,submit,release,commit-status,requeue}` — Fail-closed (`503` until `REPLAY_WORKER_TOKEN_SHA256` configured) Bearer-authenticated coordinator endpoints for multi-server replay workers.
* `/api/admin/*` — Authenticated, CSRF-protected theme/branding/diagnostics/session/audit routes used by `/admin`.

## Local Development
```powershell
cargo check
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
tesla run . --mode full --strict --json
cargo run -- --tuner   # Localhost-only .env & Elo simulator on http://127.0.0.1:3030 (--tuner-port <port>)
cargo run -- --tuner --tunnel --tunnel-password "<pass>"  # Optional Cloudflare Tunnel share (add --tunnel-edit to allow Elo .env saves)
cargo run              # Main site on http://127.0.0.1:3000
node worker/tether.mjs --ssh --label local-pc             # Tether local PC over auto-managed SSH tunnel to help backfill
./scripts/start-backfiller.sh --env-file ./worker.env     # Linux/macOS fan-friendly --spread launcher (many cores × 28% duty)
docker compose -f worker/docker-compose.quiet.yml up -d   # Linux Docker multi-core spread worker (6 threads × 25% duty)
node worker/tether.mjs --ssh --requeue-desync             # One-shot authenticated requeue of desynced matches
node worker/diagnose-desync.mjs                           # Local desync & timing benchmark against real matches
```
Open `http://127.0.0.1:3000` in your browser (default `PORT=3000`, `DATABASE_URL=sqlite://./data/hvn-elo.db?mode=rwc`). Set `INGEST_ENABLED=false` to run locally without polling OpenFront.io.

### Configuration (`.env`, gitignored)
Settings are read from the process environment, optionally loaded from a `.env` file (never committed; on the VM it lives at `/opt/hvn-elo/.env`).

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `HOST` / `PORT` | `0.0.0.0` / `3000` | Bind address |
| `DATABASE_URL` | `sqlite://./data/hvn-elo.db?mode=rwc` | SQLite database |
| `PUBLIC_DIR` | `public` | Static frontend |
| `INGEST_ENABLED` | `true` | Run the OpenFront poller |
| `OPENFRONT_API_BASE`, `OPENFRONT_API_KEY`, `OPENFRONT_USER_AGENT` | see `src/ingest.rs` | API base, **required** Bearer key (`ofdata_*`, expires ≤90d), and registered bot `User-Agent` |
| `INGEST_MAX_REQ_PER_10S`, `INGEST_CONCURRENCY`, `INGEST_LIVE_POLL_SECS`, `INGEST_DELETED_POLL_SECS` | `150`, `8`, `60`, `21600` | Poller tuning (capped at `150 req/10s`) & deleted-player sync interval |
| `MIN_CLAN_PLAYERS` | `11` | Active players a clan needs to be ranked (non-positive/invalid → 11) |
| `CLAN_ACTIVE_DAYS` | `30` | Days since a member's last rated match for them to count as active (`0` = no window) |
| `HVN_WEIGHTS_PATH` | `config/weights.private.toml` | Optional TOML file overriding `hvn-elo-v2` weights (gitignored; see `config/weights.example.toml`) |
| `ELO_VERSION`, `ELO_*` | `hvn-elo-v2` (see `src/elo_v2.rs` / `src/elo.rs`) | Elo formula version, `1000` initial rating (benchmarks `750/900/1050/1200`), and doubled K-factors (`64`/`40` v2, `72`/`40` legacy) |
| `REPLAY_WORKER_TOKEN_SHA256`, `REPLAY_WORKER_TOKEN_2_SHA256`, `REPLAY_GLOBAL_MAX_REQ_PER_10S` | unset (`503`) / `120` | Fail-closed coordinator Bearer hashes (supports rotation) & shared OpenFront API req/10s worker budget |
| `REPLAY_SERVER_URL`, `REPLAY_WORKER_TOKEN`, `WORKER_LABEL`, `WORKER_MODE`, `WORKER_CONCURRENCY`, `WORKER_MAX_WORKTREES` | see `.env.example` | Distributed worker/tether connection, `live-edge`/`backfill` mode, memory-aware concurrency, and worktree LRU cap |
| `FEATURE_ARCHIVE_ENABLED` | `false` | Opt-in archival of >30-day `elo_mode='full'` `player_features` (keep `false` to re-run weight tweaks via `--replay` without re-backfilling) |

### Rebuilding ratings (`--replay`) & Deletion Sync (`--purge-deleted`)
`hvn-elo --replay` rebuilds derived tables (`players`, `nations`, `ai_nations`, `match_participants`, `rating_history`, `role_ladders`) in strict chronological order while preserving stable `players.id` values and batch-loading `player_features`, so changing weights in `config/weights.private.toml` / `ELO_*` only needs `--replay` (never a full replay backfill).
`hvn-elo --purge-deleted` runs one sync pass against `GET /public/players/recently-deleted`, permanently deletes matching players (cascading `match_participants`, `rating_history`, `role_ladders`, and explicitly cleaning `player_features`), scrubs their `publicID`/`persistentID`/`username`/`clanTag` in `matches.raw_json` (including unrated matches), refreshes affected match labels and clans, then exits.

**Live vs replay order:** the live poller rates games in the order they are ingested (during backfill or after a retried fetch this can differ slightly from end-time order), while `--replay` always uses chronological order. Ratings after a replay can therefore differ by a few points from the live values; that is expected, and the replayed values are the canonical ones. Run it after any Elo formula or schema change, always after backing up the database (see `agentic_deploy.md`).

## Production Deployment (Oracle Linux ARM64, Nginx HTTPS + Cloudflare)
Live site: `https://helios.numb.dev` (primary, Cloudflare-proxied; direct IP and non-Cloudflare origin requests dropped by `deploy/00-cloudflare.conf` + `deploy/nginx-hvn-elo.conf`) and `https://helios.teamstats.pro` (live mirror with canonical/noindex headers pointing to `helios.numb.dev`). Every push to `main` is deployed automatically by `.github/workflows/deploy.yml` (see below); the manual steps are for first-time setup and emergencies.

Target VM: Oracle Cloud Ampere (`aarch64`), Oracle Linux 9, running `hvn-elo.service` on port `8080` behind Nginx HTTPS (`certbot-renew.timer`; `8080/tcp` closed in `firewalld`).

1. Initial VM setup:
   ```bash
   sudo bash deploy/setup-vm.sh
   ```
2. Zero-downtime-style updates (native ARM64 `cargo build --release` + atomic swap + `/api/health` rollback + backup timer install):
   ```bash
   sudo bash deploy/update.sh
   ```

### Auto-deploy (GitHub Actions)
`.github/workflows/deploy.yml` runs on push to `main` (and `workflow_dispatch`), one run at a time (`concurrency: deploy-production`): it packs the source (without `target/`, `.git/`, `data/`), uploads it over SSH with the `DEPLOY_SSH_KEY` secret (`DEPLOY_HOST`, `DEPLOY_USER`, `DEPLOY_PORT`), runs `deploy/update.sh` on the VM and checks `/api/health`. It never touches `/opt/hvn-elo/.env`, `/var/lib/hvn-elo/hvn-elo.db` or `/var/backups/hvn-elo/`.

Optional secret `DEPLOY_KNOWN_HOSTS` (output of `ssh-keyscan -p PORT HOST`) pins the VM's SSH host key; without it the workflow falls back to `StrictHostKeyChecking=accept-new` and prints a warning.

## Notes on AI Nation Standings
* **Per-name AI Nations (`info.tribes`):** When match payloads include `info.tribes`, HvN Elo extracts and ranks each unique tribe name individually in `ai_nations` / `ai_nation_matches` (and replays them deterministically during `--replay`). If a database has no `info.tribes` records, `/api/nations` automatically falls back to grouping AI Nations by difficulty tier.

## Docs & Agent Tooling
* Project instructions & OpenFront.io guidelines: [AGENTS.md](./AGENTS.md)
* Vibemaxxer CLI & workflow reference: [vibemaxxertools.md](./vibemaxxertools.md)
* Session handoff: `HANDOFF.md` is a local, gitignored notes file (not in the repo).

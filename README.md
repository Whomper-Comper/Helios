# HvN Elo

> **Unofficial Community Project:** HvN Elo is an independent, unofficial Human vs Nation tracker and is **not** affiliated with, endorsed by, or connected to OpenFront. Gambling, betting, odds, wagers, and staking are strictly prohibited.

## Current Status: Phase 5 Complete & Live
* **Backend (`src/`):** Rust (`axum 0.8`, `tokio`, `tower-http`) + SQLite (`sqlx`, WAL mode) serving read-only `/api/*` endpoints with 10-second in-memory response caching (capped at 512 entries, oldest evicted first) and hardened HTTP security headers (`X-Content-Type-Options`, `Referrer-Policy`, `X-Frame-Options`, `Content-Security-Policy` with `object-src 'none'`, `COOP`, `CORP`, `Permissions-Policy`).
* **Admin & Theme Studio (`src/admin.rs`, `src/config.rs`, `src/assets.rs`, `/admin`):** Session-authenticated studio (`HttpOnly`, `SameSite=Strict`, `__Host-` + `Secure` on HTTPS, per-session CSRF token, `Sec-Fetch-Site` + `Origin` checks, global + per-IP rate limiting, session revocation, SQLite audit log with per-account actor tracking; supports primary `ADMIN_USERNAME`/`ADMIN_PASSWORD_SHA256` and optional secondary `ADMIN_USERNAME_2`/`ADMIN_PASSWORD_2_SHA256`) managing dual **Dark / Light** color profiles (`colorScheme: "dark" | "light" | "system"`), 14 dual-mode themes & palettes, seed generator, glow controls, **36 heading/body + 10 mono fonts** with lazy `&text=` previews, **13 button palettes**, 10 button shapes × 7 variants, layout/motion/background controls, and raster-only branding uploads (PNG/JPEG/WebP/GIF up to a 50 MiB safety cap and `2048×2048`; metadata-stripped PNG re-encode + animated WebP preservation for `header-logo` & `hero-emblem`; SVG blocked for XSS safety).
* **Local `.env` & Calculation Tuner (`src/tuner.rs`, `tools/tuner/`, `--tuner`):** Strictly localhost-only (`127.0.0.1:3030`) studio with sidebar navigation, SVG rating distribution histogram, Formula & Replay Lab (21 `ELO_*` + 2 `CLAN_*` controls, read-only in-memory diffs), Single-Match Lab, Local `.env` Editor (masked secrets, SHA-256 hasher, `.env.bak` backups), host-only **Production Server (SSH)** management (test SSH, pull/diff/push `/opt/hvn-elo/.env` with automatic remote `.env.bak.*` backup, online DB backup, restart service, backup + remote `--replay`, live journal logs), and optional password-protected **Cloudflare Tunnel** sharing (`cloudflared` Quick/Named tunnels via `--tunnel` or the **Share Tunnel** tab; contributors are read-only by default and can never view SSH configs, admin secrets, or tunnel controls). Never mounted on the public server.
* **OpenFront.io Poller (`src/ingest.rs`, `src/openfront.rs`):** Background `tokio` worker backfilling public Humans vs Nations matches from `2026-11-01T00:00:00Z` onward (`limit=1000` cursor paging), then transitioning to continuous live polling. Server startup requires valid `OPENFRONT_API_KEY` (`ofdata_*`, sent as sensitive `Authorization: Bearer ...` header) and `OPENFRONT_USER_AGENT` (registered bot name), enforced fail-fast before booting the server (`--tuner` and `--replay` remain available for local offline work). Enforces a shared 10-second sliding-window rate limiter capped at `150 req / 10 s` (out of the `250 req / 10 s` API limit) and pre-filters known match IDs against SQLite. Games whose detail fetch fails (timeouts, 5xx, rate limits) go into a persisted retry queue (`sync_state.retry_game_ids`) retried for up to 10 cycles; 404s and unparseable payloads are dropped. Syncs `GET /public/players/recently-deleted` on startup and every `INGEST_DELETED_POLL_SECS` (default 6h) to permanently purge deleted accounts from SQLite (including removing `player_features` and scrubbing `matches.raw_json` so `--replay` cannot resurrect them); also runnable on demand via `hvn-elo --purge-deleted`.
* **Elo Engine (`src/elo_v2.rs`, `hvn-elo-v2.1`):** Role-adaptive Humans vs Nations Elo (`1000` initial rating, benchmarks `750/900/1050/1200`, `subladder_center = 1000`, doubled K-factors `64`/`40` v2 & `72`/`40` legacy, tiers shifted `-500`) with two telemetry tiers (`v2-full` from hash-verified replay telemetry in `player_features`, and `v2-lite` fallback from `?turns=false` summary stats). Uses a generalized power mean ($r = 4.0$) Role-Adaptive Core (`0.68 × S_role + 0.32 × S_macro`), global-netted and Bayesian-shrunk support with smooth 30%->70% human-land donation discounting and lobby support timeliness scaling, allied rail/trade gold credit, post-spawn-phase spawnkills, bomb kills counted as troops killed, ship points per nation ship sunk by shells or bombs (warship `1`, transport `0.25`, trade ship `0.5`; building warships alone scores `0`), no idle-army penalty on split-start (Nuke Wars) maps until 3 humans border a nation, forward-only daily winrate-adaptive lobby difficulty offsets (`lobby_difficulty_daily`), and parallel 30-day Bradley-Terry role sub-ladders (`slayer`, `feeder`, `rail-eco`) via `rayon`. Tunable via gitignored `config/weights.private.toml` (template: `config/weights.example.toml`). Legacy teammate-comparison helpers remain in `src/elo.rs` for `--tuner` compatibility. Full raw `/public/game/{id}?turns=false` payloads are kept in `matches.raw_json`, so `hvn-elo --replay` rebuilds every derived table deterministically after a formula or schema change.
* **Distributed Replay Engine (`src/worker_api.rs`, `src/replay_facts.rs`, `migrations/0006_telemetry_v3.sql`, `worker/`, AGPL-3.0):** Workers lease matches from `/api/worker/{claim,heartbeat,submit,release,commit-status,requeue}` (fail-closed Bearer auth with `REPLAY_WORKER_TOKEN_SHA256` and a second, separately revocable `REPLAY_WORKER_TOKEN_2_SHA256`), replay them with the original engine version and submit gzip'd **raw facts**. The server alone validates the facts, derives rating features from them and stores both ([docs/TELEMETRY.md](docs/TELEMETRY.md)); matches whose books do not balance are quarantined, never rated. Workers older than telemetry v3 get `426` and stop. A blocked host, bad key or rate limit releases the lease instead of failing the match, and all workers share one OpenFront budget (`REPLAY_GLOBAL_MAX_REQ_PER_10S`, default `90`). Workers: `vm-primary` (today's games first; `--autoscale` uses up to `WORKER_CONCURRENCY` threads while matches wait and none after two quiet minutes), a local PC (`node worker/tether.mjs --ssh`, keys `[p]`/`[+]`/`[-]`/`[s]`/`[q]`), any Linux/Windows/Docker machine (`--server https://helios.numb.dev`; `--dedicated` uses every CPU), and Claude cloud sessions through `worker/cloud-worker.sh`, which downloads the prebuilt worker from `/api/worker/bundle` ([docs/REMOTE-WORKERS.md](docs/REMOTE-WORKERS.md)). `worker/sim-worker.ts` runs a headless fast-tick loop with terrain rollback and cached NavMeshes; `worker/engine-updater.mjs` builds one self-contained bundle per engine commit; `worker/map-store.mjs` fetches only the needed maps and checks their Git hashes. Retains `worker/LICENSE` (AGPL-3.0) and `© OpenFront and Contributors`.
* **Player Accounts (`src/accounts.rs`, `src/account_api.rs`, `migrations/0007_accounts.sql`, `public/js/account.js`):** Optional sign-in with a one-time OpenFront identity token (no password or email). `/me` has a dashboard, rating goal, 25 verified-match achievements, up to 3 featured rarity badges, Creator badge, custom `/u/:slug` Helios profile links, allowlisted external social links, follows, inbox, public profile, synced stars and theme, anonymous mode and account deletion. Off until `OPENFRONT_IDENTITY_AUDIENCE` is set.
* **Frontend (`public/`):** Midnight Liquid-Glass & hybrid Balatro-wave WebGL shader UI (`public/js/ambient-shader.js` + `public/js/theme-runtime.js` dual-mode theme engine, dark mode default; `public/js/geminify-bg.js` samples live theme background colors for the Gemini logo variant) with Live API Sync popover in the top bar, swapped nav (`Overview · Players · Clans · Nations · AI by Map · Matches · Replay`), Replay Engine Progress page (`/replay` with auto-refreshing KPIs, Active Workers cluster table, segmented progress bar, commit status, and recent processed matches), **role sub-ladder tabs** (`Overall HvN Elo · Top Slayers · Top Feeders · Top Rail/Eco Architects`), dynamic `[data-elo-version]` binding, `v2-full`/`v2-lite` and daily lobby-offset badges, player role badges, clickable match scoreboards (`/matches/:id` with diverging Chart.js Elo swing chart), Community Pulse strip, Compare Players modal, ★ Starred Only filter, upgraded `/` (`Ctrl+K`) Command Palette, server-side search/sort/pagination, and shareable deep links (`/players/:id`, `/u/:slug`, `/nations/:id`, `/clans/:tag`, `/ai-maps/:map::difficulty`, `/matches/:id`).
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
* `GET /api/players/:id` — Player profile, role badges, recent matches (`eloMode`, `lobbyOffset`), and rating history (the newest 2,000 points, in the order ratings were applied).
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
* `GET /api/me`, `POST /api/me/{sign-in,sign-out,stars}`, `PUT /api/me/{settings,anonymous,profile,goal}`, `PUT/DELETE /api/me/follows/{id}`, `GET /api/me/{dashboard,notifications}`, `DELETE /api/me` — Player accounts (session cookie; changes need `X-CSRF-Token` and the same origin). `/api/players/{id}` includes an `account` part with only what the player shares.
* `GET /api/admin/accounts`, `POST /api/admin/accounts/{id}/clear-bio`, `POST /api/admin/accounts/{id}/clear-links`, `PUT /api/admin/accounts/{id}/lock` — Moderation of player profiles (admin session, audit-logged).
* `GET /api/worker/bundle` — Worker archive for remote machines (same Bearer token, `ETag`, SHA-256 header).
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
bash worker/cloud-worker.sh --check                       # Linux/Claude cloud worker (guide: docs/REMOTE-WORKERS.md)
node worker/build-worker-bundle.mjs                       # Build the archive that remote workers download
node worker/audit-facts.mjs                               # Check recorded facts on real matches (docs/TELEMETRY.md)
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
| `OPENFRONT_IDENTITY_AUDIENCE` | unset (accounts off) | Site name players choose in OpenFront when they create a sign-in token (production: `helios.numb.dev`) |
| `INGEST_MAX_REQ_PER_10S`, `INGEST_CONCURRENCY`, `INGEST_LIVE_POLL_SECS`, `INGEST_DELETED_POLL_SECS` | `150`, `8`, `60`, `21600` | Poller tuning (capped at `150 req/10s`) & deleted-player sync interval (a failed sync is retried after 10 minutes) |
| `MIN_CLAN_PLAYERS` | `11` | Active players a clan needs to be ranked (non-positive/invalid → 11) |
| `CLAN_ACTIVE_DAYS` | `30` | Days since a member's last rated match for them to count as active (`0` = no window) |
| `HVN_WEIGHTS_PATH` | `config/weights.private.toml` | Optional TOML file overriding `hvn-elo-v2.1` weights (gitignored; see `config/weights.example.toml`). An invalid file, or a missing file named here, stops startup |
| `REPLAY_WORKER_BUNDLE_PATH` | `data/worker-bundle.tar.gz` | Archive served to remote workers at `/api/worker/bundle` |
| `ELO_VERSION`, `ELO_MIN_DURATION_SECS`, `ELO_MIN_ACTIVE_HUMANS`, `ELO_SKIP_MODDED_RULES`, `ELO_RATE_UNVERIFIED` (default `false`) | see `src/elo_v2.rs` | Which matches v2 rates. All other `ELO_*` variables only affect the legacy v1 formula in the tuner |
| `REPLAY_WORKER_TOKEN_SHA256`, `REPLAY_WORKER_TOKEN_2_SHA256`, `REPLAY_GLOBAL_MAX_REQ_PER_10S` | unset (`503`) / `90` | Fail-closed coordinator Bearer hashes (supports rotation) & shared OpenFront API req/10s worker budget |
| `REPLAY_SERVER_URL`, `REPLAY_WORKER_TOKEN`, `WORKER_LABEL`, `WORKER_MODE`, `WORKER_CONCURRENCY`, `WORKER_MAX_WORKTREES` | see `.env.example` | Distributed worker/tether connection, `live-edge`/`backfill` mode, memory-aware concurrency, and worktree LRU cap |
| `WORKER_AUTOSCALE`, `WORKER_REST_AFTER_SECS`, `WORKER_REST_POLL_SECS` | `false` (VM service: `true`), `120`, `30` | Let a worker add threads when matches wait, end them all when nothing does, and look for new matches at this interval while resting |
| `FEATURE_ARCHIVE_ENABLED` | `false` | Opt-in archival of >30-day `elo_mode='full'` `player_features` (keep `false` to re-run weight tweaks via `--replay` without re-backfilling) |

### Rebuilding ratings (`--replay`) & Deletion Sync (`--purge-deleted`)
`hvn-elo --replay` rebuilds derived tables (`players`, `nations`, `ai_nations`, `match_participants`, `rating_history`, `role_ladders`) in strict chronological order while preserving stable `players.id` values and batch-loading `player_features`, so changing weights in the weights file only needs `--replay` (never a new simulation). Only telemetry v3 features count; matches without them use the lite formula.
`hvn-elo --purge-deleted` runs one sync pass against `GET /public/players/recently-deleted`, permanently deletes matching players (cascading `match_participants`, `rating_history`, `role_ladders`, and explicitly cleaning `player_features`), scrubs their `publicID`/`persistentID`/`username`/`clanTag` in `matches.raw_json` (including unrated matches), refreshes affected match labels and clans, then exits.

| Command | Purpose |
| :--- | :--- |
| `hvn-elo --requeue-outdated` | Queue every match simulated before telemetry v3 again. Old features stay until they are replaced. Back up first |
| `hvn-elo --rederive-features [MATCH_ID…]` | Recalculate features from stored facts after a formula change, for all matches or only those listed. No simulation |
| `hvn-elo --calibrate [--out FILE]` | Fit the v2 weights on older matches and test them on newer ones. Writes the file only if they predict unseen matches better. Only reads the database; needs 3,000 matches with v3 telemetry |

**Elo v2.1 (2026-12-29)** changed what counts, not the weights. All matches were re-scored from their stored facts:
- **Bombs:** nation troops killed by bombs count as troops killed, on every map. They were worth one asset point per 100,000 before.
- **Ships:** a nation ship is worth the same whether shells or bombs sank it: warship `1`, transport `0.25`, trade ship `0.5` (sunk or captured). Own ships built or lost change nothing.
- **Cutoff:** stats count until the last nation falls, not until one is left. Small lobbies used to stop counting seconds after the start.
- **Full armies:** on the 27 split-start (Nuke Wars) maps, idling at the troop cap costs nothing until 3 connected humans border a nation.

**Only verified matches count.** A new match is stored as `Pending`. When a worker submits its verified replay, the server rates it at once and changes only the players in it (and their clans and AI nations). Players without a verified match are not listed yet. `ELO_RATE_UNVERIFIED=true` also rates the others from their summary stats.

`hvn-elo-rerate.timer` runs `--replay` every night at 04:30 UTC, after the backup. A rating depends only on the player's own earlier matches, so the recount gives the same numbers, except for players whose matches were verified out of order. It is also the only thing that updates the role ladders, so keep it on in production. A new server needs `systemctl enable --now hvn-elo-rerate.timer` once.

**Live vs replay order:** live ratings follow the order in which matches are verified, while `--replay` always uses start-time order. If a player's own matches were verified out of order, their rating can differ by a few points after a replay; that is expected, and the replayed values are the canonical ones. Run it after any Elo formula or schema change, always after backing up the database (see `agentic_deploy.md`).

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

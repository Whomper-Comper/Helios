# HvN Elo

> **Unofficial Community Project:** HvN Elo is an independent, unofficial Human vs Nation tracker and is **not** affiliated with, endorsed by, or connected to OpenFront. Gambling, betting, odds, wagers, and staking are strictly prohibited.

## Current Status: Phases 2–4 Complete & Live
* **Backend (`src/`):** Rust (`axum 0.8`, `tokio`, `tower-http`) + SQLite (`sqlx`, WAL mode) serving read-only `/api/*` endpoints with 10-second in-memory response caching (capped at 512 entries, oldest evicted first) and HTTP security headers (`X-Content-Type-Options`, `Referrer-Policy`, `X-Frame-Options`, `Content-Security-Policy`).
* **OpenFront.io Poller (`src/ingest.rs`, `src/openfront.rs`):** Background `tokio` worker backfilling public Humans vs Nations matches from `2026-11-01T00:00:00Z` onward, then transitioning to continuous live polling. Games whose detail fetch fails (timeouts, 5xx, rate limits) go into a persisted retry queue (`sync_state.retry_game_ids`) that is retried at the start of each live cycle for up to 10 cycles; 404s and unparseable payloads are dropped. Pre-filters known match IDs against SQLite and enforces OpenFront.io's `~200 requests / 10 s` guideline via a shared 10-second sliding-window rate limiter (default `150 req / 10 s`, hard cap `180 req / 10 s`).
* **Elo Engine (`src/elo.rs`, `hvn-teammate-v1`):** Teammate-comparison Elo. Only valid HvN matches are rated (minimum duration, unmodded rules, minimum active human team size). Each active human's per-match stats are normalized against the team average (capped at `ELO_MAX_STAT_RATIO`, log-flattened), combined into a weighted score (`combat`, `conquests`, `territory`, `economy`, `assets`) with early-death and betrayal multipliers, and turned into rating changes through pairwise teammate duels with placement/normal K-factors and a rating floor. Full raw `/public/game/{id}?turns=false` payloads are kept in `matches.raw_json`, so `hvn-elo --replay` can rebuild every derived table deterministically after a formula or schema change.
* **Frontend (`public/`):** Midnight Liquid-Glass & hybrid Balatro-wave WebGL shader UI (`public/js/ambient-shader.js`: 3 soft paint-folding iterations feeding a 4-iteration cosine wave warp, with an 8-anchor 24h local-time spatial takeover palette `0:00` Dark Blue → `3:00` Black → `6:00` Blue → `9:00` Light Green → `12:00` Yellow → `15:00` Golden Orange → `18:00` Red → `21:00` Purple and `?tod=HH` preview override) wired to live `/api/*` data with server-side search, sortable columns, 50-row pagination, loading skeletons, retryable error bars, Chart.js trend/roster charts (self-hosted in `public/js/vendor/`, no CDN), and shareable deep links (`/players/:id`, `/nations/:id`, `/clans/:tag`, `/ai-maps/:map::difficulty`).
* **Clan Elo:** Only clans with **11+ active players** (`MIN_CLAN_PLAYERS`) are ranked. A member counts as active when they played an HvN match in the last `CLAN_ACTIVE_DAYS` days (default 30; `0` = all stored members). Ranks are contiguous and global (computed before search/pagination). Smaller clans are hidden from the leaderboard but still open on a direct link (`/clans/:tag`) with an *Unranked* badge. The Clan Elo tab has a server-side tag search (case-insensitive, `%`/`_` matched literally, Esc or × clears), and clan tags on the Players leaderboard and player profiles are clickable and open the clan view.
* **AI Nations:** the *Nations* tab groups AI Nations by OpenFront difficulty. The *AI by Map* tab (`/ai-maps`) splits them by map + difficulty (e.g. *World (Hard)*): AI win-loss, AI win %, average duration and recent matches, ranked by AI win rate smoothed toward the global rate (10-game prior) so tiny samples cannot top the table. Per-name nation standings are not possible: OpenFront's `?turns=false` payload lists human players only (see *Open questions*).
* **Operations (`deploy/`):** `hvn-elo.service` running behind Nginx HTTPS (`deploy/nginx-hvn-elo.conf`, `deploy/00-cloudflare.conf`, Let's Encrypt auto-renewal via `certbot-renew.timer`) on port `8080` (`8080/tcp` closed in `firewalld`), atomic update script with direct app-port `/api/health` rollback, and automated daily online SQLite backups (`hvn-elo-backup.timer`, 14-day retention).

## API Endpoints
* `GET /api/health` — Service health, DB check, ingest mode, sync cursor, and tracked counts.
* `GET /api/players?region=&q=&sort=&dir=&limit=&offset=` — Paginated, sortable, searchable player leaderboard (`q` matches handle, ID or clan tag; `%`/`_` are literal).
* `GET /api/players/:id` — Player profile, recent matches, and rating history points.
* `GET /api/nations?sort=&dir=&limit=&offset=` — AI Nation standings (grouped by difficulty).
* `GET /api/nations/:id` — AI Nation tier summary and recent matches.
* `GET /api/ai-maps?q=&sort=&dir=&limit=&offset=` — AI Nations by map + difficulty (`sort`: `rank`, `map`, `difficulty`, `matches`, `winRate`, `avgDuration`; `q` searches map names, ranks stay global).
* `GET /api/ai-maps/:id` — One group (`id` = `"{map}::{difficulty}"`, URL-encoded) with its 25 latest matches.
* `GET /api/clans?q=&sort=&dir=&limit=&offset=` — Ranked Clan Elo leaderboard (clans with `MIN_CLAN_PLAYERS`+ active players). `q` searches tags; response includes `minClanPlayers` and `clanActiveDays`. Each clan has `activePlayers` (members active in the window, used for ranking) and `members` (all stored members).
* `GET /api/clans/:tag` — Clan summary and top roster. Works for unranked clans too (`rank: null`, `isRanked: false`).
* `GET /api/matches?limit=&offset=` — Recent ingested Humans vs Nations matches.

## Local Development
```powershell
cargo check
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
tesla run . --mode full --strict --json
cargo run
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
| `OPENFRONT_API_BASE`, `INGEST_MAX_REQ_PER_10S`, `INGEST_CONCURRENCY`, `INGEST_LIVE_POLL_SECS` | see `src/ingest.rs` | Poller tuning (hard cap 180 req / 10 s) |
| `MIN_CLAN_PLAYERS` | `11` | Active players a clan needs to be ranked (non-positive/invalid → 11) |
| `CLAN_ACTIVE_DAYS` | `30` | Days since a member's last rated match for them to count as active (`0` = no window) |
| `ELO_VERSION`, `ELO_*` | see `src/elo.rs` | Elo formula version and weights / K-factors |

### Rebuilding ratings (`--replay`)
`hvn-elo --replay` wipes the derived tables (`players`, `nations`, `match_participants`, `rating_history`) and replays every stored `matches.raw_json` in chronological order, then exits.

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

## Open questions
* **Per-name AI Nation standings:** checked against live OpenFront payloads (Dec 2026): `info.players` contains only human players (`team: "Humans"`), the winner is just `["team","Nations"]`, and `info.tribes` holds ~10 community "tribe" names per game that almost never repeat. Nation names (e.g. "Brazil") only exist in OpenFront's map files, not in the match record, so per-name ranking needs a separate decision on the data source.

## Docs & Agent Tooling
* Project instructions & OpenFront.io guidelines: [AGENTS.md](./AGENTS.md)
* Vibemaxxer CLI & workflow reference: [vibemaxxertools.md](./vibemaxxertools.md)
* Session handoff: `HANDOFF.md` is a local, gitignored notes file (not in the repo).

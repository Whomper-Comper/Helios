# HvN Elo

> **Unofficial Community Project:** HvN Elo is an independent, unofficial Human vs Nation tracker and is **not** affiliated with, endorsed by, or connected to OpenFront. Gambling, betting, odds, wagers, and staking are strictly prohibited.

## Current Status: Phases 2–4 Complete & Live
* **Backend (`src/`):** Rust (`axum 0.8`, `tokio`, `tower-http`) + SQLite (`sqlx`, WAL mode) serving read-only `/api/*` endpoints with 10-second in-memory response caching and HTTP security headers (`X-Content-Type-Options`, `Referrer-Policy`, `X-Frame-Options`, `Content-Security-Policy`).
* **OpenFront.io Poller (`src/ingest.rs`, `src/openfront.rs`):** Background `tokio` worker backfilling public Humans vs Nations matches from `2026-11-01T00:00:00Z` onward, then transitioning to continuous live polling. Pre-filters known match IDs against SQLite and enforces OpenFront.io's `~200 requests / 10 s` guideline via a shared 10-second sliding-window rate limiter (default `150 req / 10 s`, hard cap `180 req / 10 s`).
* **Temporary Elo Engine (`src/elo.rs`):** Currently runs `temp-win-v1` (win-based testing placeholder). Full raw `/public/game/{id}?turns=false` payloads are persisted in `matches.raw_json` with deterministic `db::replay_all_matches` ready for the finalized community HvN formula.
* **Frontend (`public/`):** Midnight Liquid-Glass & Balatro WebGL shader UI wired to live `/api/*` data with server-side search, region filtering, sortable columns, 50-row pagination, loading skeletons, retryable error bars, Chart.js trend/roster charts, and shareable deep links (`/players/:id`, `/nations/:id`).
* **Operations (`deploy/`):** Direct port 80 `systemd` service (`AmbientCapabilities=CAP_NET_BIND_SERVICE`), atomic update script with `/api/health` rollback, and automated daily online SQLite backups (`hvn-elo-backup.timer`, 14-day retention).

## API Endpoints
* `GET /api/health` — Service health, DB check, ingest mode, sync cursor, and tracked counts.
* `GET /api/players?region=&q=&sort=&dir=&limit=&offset=` — Paginated, sortable, searchable player leaderboard.
* `GET /api/players/:id` — Player profile, recent matches, and rating history points.
* `GET /api/nations?sort=&dir=&limit=&offset=` — Paginated clan/nation standings.
* `GET /api/nations/:id` — Nation summary and top roster.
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

## Production Deployment (Oracle Linux ARM64, Port 80)
Target VM: Oracle Cloud Ampere (`aarch64`), Oracle Linux 9, running directly on port 80 via `systemd` with no reverse proxy.

1. Initial VM setup:
   ```bash
   sudo bash deploy/setup-vm.sh
   ```
2. Zero-downtime-style updates (native ARM64 `cargo build --release` + atomic swap + `/api/health` rollback + backup timer install):
   ```bash
   sudo bash deploy/update.sh
   ```

## Docs & Agent Tooling
* Project instructions & OpenFront.io guidelines: [AGENTS.md](./AGENTS.md)
* Vibemaxxer CLI & workflow reference: [vibemaxxertools.md](./vibemaxxertools.md)
* Session handoff: [HANDOFF.md](./HANDOFF.md)

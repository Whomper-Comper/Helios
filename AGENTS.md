# Project AGENTS.md — HvN Elo

## Explicit Rule Override
* **Global `AGENTS.md` Rule 15 (flat square black, no glow) is EXPLICITLY OVERRIDDEN for this project.**
* This project uses the **Midnight Liquid-Glass & Balatro Shader** aesthetic (`#0b0d17` base, translucent indigo glass cards, `1px` mint-cyan hairline borders, WebGL swirling cosine liquid shader, floating dual-glow hero emblem, and `Outfit` + `Inter` typography).

## Active Production Architecture (Phases 2–4 Complete & Live)
* **Backend (`src/`):** Axum 0.8 server + SQLite (`sqlx`) persistence + background OpenFront.io poller (`src/ingest.rs`) + read-only `/api/*` endpoints (`src/api.rs`) with 10s TTL caching and security headers (`X-Content-Type-Options`, `Referrer-Policy`, `X-Frame-Options`, `Content-Security-Policy`).
* **Temporary Elo (`src/elo.rs`):** Currently running `temp-win-v1` (win-based placeholder for testing only). Full raw `/public/game/{id}?turns=false` JSON is persisted in `matches.raw_json` with deterministic `db::replay_all_matches` ready for the finalized HvN formula.
* **Poller Floor & Rate Limit:** Hard start floor `2026-11-01T00:00:00Z` (chronological backfill → live loop), pre-filtering known `external_id`s against SQLite, enforcing OpenFront.io's `~200 requests / 10 s` guideline via a shared 10-second sliding-window limiter (default `150 req / 10 s`, hard ceiling `180 req / 10 s`).
* **Frontend (`public/`):** Live `/api/*` data wiring (`public/js/ui.js`), server-side search/sort/pagination, loading skeletons, retryable error states, Chart.js trend/roster charts, and shareable deep links (`/players/:id`, `/nations/:id`).
* **Ops (`deploy/`):** Daily online SQLite backups via `hvn-elo-backup.timer` (`03:30 UTC`, 14-day retention in `/var/backups/hvn-elo/`), LF endings enforced in `.gitattributes` (`*.sh`, `*.service`, `*.timer`).
* **Repo & Tooling:** GitHub remote `https://github.com/Whomper-Comper/Helios`; Vibemaxxer CLI reference in [vibemaxxertools.md](./vibemaxxertools.md) (**ask the user every time where Vibemaxxer tools are located** instead of assuming `PATH`); latest status in [HANDOFF.md](./HANDOFF.md).

## Verification Commands (No Local Windows Release EXE Builds)
* Ask the user where Vibemaxxer tools live first (temporary rule in [vibemaxxertools.md](./vibemaxxertools.md)), then run:
  * Scoped check: `tesla run . --changed --json`
  * Full pre-push gate: `tesla run . --mode full --strict --json`
  * Hygiene only: `tesla hygiene . --strict --json`
* Standard fallbacks: `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check`, `node --check public/js/ui.js`

## Mandatory OpenFront.io Guidelines
1. **Unofficial Notice:** Clearly state the site is unofficial and not affiliated with OpenFront in both the hero and footer.
2. **Naming & Logo:** Never use `"OpenFront"` as the site's main name or logo (use **`HvN Elo`**).
3. **API Rate Limits (Phase 2):** Respect `~200 requests / 10 s` and coordinate on their Discord if higher limits are needed.
4. **No Gambling:** Never add betting, odds, wagers, or staking features.
5. **AGPL Compliance:** If any OpenFront game code is ever used, publish the source under AGPL and retain `© OpenFront and Contributors`.

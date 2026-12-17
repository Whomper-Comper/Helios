# Project AGENTS.md — HvN Elo

## Explicit Rule Override
* **Global `AGENTS.md` Rule 15 (flat square black, no glow) is EXPLICITLY OVERRIDDEN for this project.**
* This project uses the **Midnight Liquid-Glass & Balatro Shader** aesthetic (`#0b0d17` base, translucent indigo glass cards, `1px` mint-cyan hairline borders, WebGL swirling cosine liquid shader, floating dual-glow hero emblem, and `Outfit` + `Inter` typography).

## Phase 2 Scope (Backend Data Layer, Temporary Elo & Poller)
* Phase 2 is **greenlit**: SQLite (`sqlx`) persistence, rate-limited OpenFront.io background poller (`src/ingest.rs`) running alongside the Axum web server, **temporary win-based Elo** (`src/elo.rs`, `temp-win-v1` — testing only, raw JSON stored for future replay), and read-only `/api/*` endpoints (`src/api.rs`).
* Hard ingestion start floor: `2026-11-01T00:00:00Z` (chronological backfill → continuous live loop).
* Poller must strictly respect OpenFront.io's `~200 requests / 10 s` guideline via a shared 10-second sliding-window rate limiter (default `150 req / 10 s`, hard ceiling `180 req / 10 s`) and pre-filter known `external_id`s against SQLite.
* Frontend live wiring (`public/js/ui.js`) is tracked as Phase 3.

## Mandatory OpenFront.io Guidelines
1. **Unofficial Notice:** Clearly state the site is unofficial and not affiliated with OpenFront in both the hero and footer.
2. **Naming & Logo:** Never use `"OpenFront"` as the site's main name or logo (use **`HvN Elo`**).
3. **API Rate Limits (Phase 2):** Respect `~200 requests / 10 s` and coordinate on their Discord if higher limits are needed.
4. **No Gambling:** Never add betting, odds, wagers, or staking features.
5. **AGPL Compliance:** If any OpenFront game code is ever used, publish the source under AGPL and retain `© OpenFront and Contributors`.

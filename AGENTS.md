# Project AGENTS.md — HvN Elo

## Explicit Rule Override
* **Global `AGENTS.md` Rule 15 (flat square black, no glow) is EXPLICITLY OVERRIDDEN for this project.**
* This project uses the **Midnight Liquid-Glass & Balatro Shader** aesthetic (`#0b0d17` base, translucent indigo glass cards, `1px` mint-cyan hairline borders, WebGL swirling cosine liquid shader, floating dual-glow hero emblem, and `Outfit` + `Inter` typography).

## Phase 1 Scope (UI Only)
* **Do NOT implement** Elo calculation formulas, rating math, database persistence, or OpenFront.io API ingestion until Phase 2 is explicitly greenlit.
* Backend is strictly a minimal Rust (`axum 0.8`) static-file server serving `./public` + `GET /api/health`.
* All leaderboard, nation, and match data is mocked in `public/js/mock-data.js`.

## Mandatory OpenFront.io Guidelines
1. **Unofficial Notice:** Clearly state the site is unofficial and not affiliated with OpenFront in both the hero and footer.
2. **Naming & Logo:** Never use `"OpenFront"` as the site's main name or logo (use **`HvN Elo`**).
3. **API Rate Limits (Phase 2):** Respect `~200 requests / 10 s` and coordinate on their Discord if higher limits are needed.
4. **No Gambling:** Never add betting, odds, wagers, or staking features.
5. **AGPL Compliance:** If any OpenFront game code is ever used, publish the source under AGPL and retain `© OpenFront and Contributors`.

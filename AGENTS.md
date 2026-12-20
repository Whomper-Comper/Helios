# Project AGENTS.md — HvN Elo

## Explicit Rule Override
* **Global `AGENTS.md` Rule 15 (flat square black, no glow) is EXPLICITLY OVERRIDDEN for this project.**
* This project uses the **Midnight Liquid-Glass & Balatro Shader** aesthetic (`#0b0d17` base, translucent indigo glass cards, `1px` mint-cyan hairline borders, WebGL swirling cosine liquid shader, floating dual-glow hero emblem, and `Outfit` + `Inter` typography).

## Active Production Architecture (Phase 5 Complete & Live)
* **Backend (`src/`):** Axum 0.8 server + SQLite (`sqlx`) persistence + background OpenFront.io poller (`src/ingest.rs`) + `/api/*` endpoints (`src/api.rs`) with 10s TTL caching and hardened security headers (`X-Content-Type-Options`, `Referrer-Policy`, `X-Frame-Options`, `Content-Security-Policy` with `object-src 'none'`, `COOP`, `CORP`, `Permissions-Policy`).
* **Admin Studio & Branding (`src/admin.rs`, `src/config.rs`, `src/assets.rs`):** Session-auth `/admin` (`HttpOnly`, `SameSite=Strict`, `__Host-` + `Secure` on HTTPS, per-session CSRF token, `Sec-Fetch-Site` + `Origin` checks, global + per-IP rate limiting, SQLite audit log). Dual `darkColors` / `lightColors` profiles (dark mode default; legacy light-mode migration runs `migrate_legacy_light_palette`), 36+10 font catalog, 13 button palettes, 10 button shapes × 7 variants, and raster-only uploads (PNG/JPEG/WebP/GIF, 50 MiB OOM safety cap, `2048×2048` max; animated WebP preserved via RIFF allowlist sanitizer for `header-logo` & `hero-emblem`; SVG blocked).
* **Local Tuner (`src/tuner.rs`, `tools/tuner/`):** Only launched via `hvn-elo --tuner` (hardcoded `127.0.0.1:<port>`, default `3030`, `Host` + `Sec-Fetch-Site` + `Origin` + per-launch `X-Tuner-Token` guards). Never mounted on the public router. Uses `db::simulate_replay_in_memory` / `db::simulate_single_match` for read-only dry runs and backs up `.env.bak` + SQLite `.pre-replay-*.bak` before confirmed writes.
* **Elo (`src/elo.rs`):** `hvn-teammate-v1` teammate-comparison Elo (see README). `EloConfig` supports `from_map`, `validate`, and `to_env_pairs`. Full raw `/public/game/{id}?turns=false` JSON is persisted in `matches.raw_json`; `hvn-elo --replay` (`db::replay_all_matches_with_config`) rebuilds all derived tables deterministically.
* **Clans:** stored in the `nations` table (human clans; AI Nations are derived from `matches`). Ranked only with `MIN_CLAN_PLAYERS` (default 11) members active within `CLAN_ACTIVE_DAYS` (default 30); keep this threshold out of AI Nation queries. Unranked clans still resolve on `/api/clans/:tag`.
* **Poller Floor & Rate Limit:** Hard start floor `2026-11-01T00:00:00Z` (chronological backfill → live loop), pre-filtering known `external_id`s against SQLite, enforcing OpenFront.io's `~200 requests / 10 s` guideline via a shared 10-second sliding-window limiter (default `150 req / 10 s`, hard ceiling `180 req / 10 s`).
* **Frontend (`public/`):** Live `/api/*` data wiring (`public/js/ui.js`, `public/js/theme-runtime.js`, `public/js/admin.js`), top-bar Live API Sync popover, clickable match scoreboards (`/matches/:id`), Community Pulse, Compare, Starred Only filter, `/` Command Palette, server-side search/sort/pagination, Chart.js trend/roster charts, and shareable deep links. `testing.canaryBadge` defaults to `false` on `main`. Background shader (`public/js/ambient-shader.js`) runs a hybrid Balatro paint-fold + 4-iteration cosine wave warp with 8-anchor 24h local-time palettes and `?tod=HH` preview override.
* **Ops (`deploy/`):** Primary domain `helios.numb.dev` (Cloudflare-proxied, Let's Encrypt cert, real-IP + `$is_cloudflare` guard via `deploy/00-cloudflare.conf` dropping non-Cloudflare/direct-IP requests with `444`) and live mirror `helios.teamstats.pro` (no redirect; canonical/noindex headers pointing to `helios.numb.dev`) via Nginx HTTPS (`deploy/nginx-hvn-elo.conf` with `client_max_body_size 50m;`, synced automatically by `deploy/update.sh` with `nginx -t` rollback; `certbot-renew.timer`; `8080/tcp` closed in `firewalld`). `deploy/hvn-elo.service` loads `EnvironmentFile=-/opt/hvn-elo/.env` after default `Environment=` lines so VM overrides win. Auto-deploy on push to `main` via `.github/workflows/deploy.yml` (tar + `scp`/`ssh` with `DEPLOY_SSH_KEY`, then `deploy/update.sh`, then `https://helios.numb.dev/api/health`). Daily online SQLite backups via `hvn-elo-backup.timer` (`03:30 UTC`, 14-day retention in `/var/backups/hvn-elo/`). LF endings enforced in `.gitattributes` (`*.sh`, `*.service`, `*.timer`, `*.sql`, `*.conf`); every new `migrations/*.sql` must be LF.
* **Protected runtime state (never commit, overwrite or reset):** `/opt/hvn-elo/.env`, `/var/lib/hvn-elo/hvn-elo.db`, `/var/backups/hvn-elo/`.
* **Repo & Tooling:** GitHub remote `https://github.com/Whomper-Comper/Helios`; Vibemaxxer CLI reference in [vibemaxxertools.md](./vibemaxxertools.md) (**ask the user every time where Vibemaxxer tools are located** instead of assuming `PATH`); latest status in `HANDOFF.md` (local, gitignored; not in the repo).

## Verification Commands (No Local Windows Release EXE Builds)
* Ask the user where Vibemaxxer tools live first (temporary rule in [vibemaxxertools.md](./vibemaxxertools.md)), then run:
  * Scoped check: `tesla run . --changed --json`
  * Full pre-push gate: `tesla run . --mode full --strict --json`
  * Hygiene only: `tesla hygiene . --strict --json`
* Standard fallbacks: `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check`, `node --check public/js/ui.js tools/tuner/tuner.js`

## Mandatory OpenFront.io Guidelines
1. **Unofficial Notice:** Clearly state the site is unofficial and not affiliated with OpenFront in both the hero and footer.
2. **Naming & Logo:** Never use `"OpenFront"` as the site's main name or logo (use **`HvN Elo`**).
3. **API Rate Limits (Phase 2):** Respect `~200 requests / 10 s` and coordinate on their Discord if higher limits are needed.
4. **No Gambling:** Never add betting, odds, wagers, or staking features.
5. **AGPL Compliance:** If any OpenFront game code is ever used, publish the source under AGPL and retain `© OpenFront and Contributors`.

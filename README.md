# HvN Elo

> **Unofficial Community Project:** HvN Elo is an independent, unofficial Human vs Nation tracker and is **not** affiliated with, endorsed by, or connected to OpenFront.

## Current Status: Phase 1 (UI Only)
* Frontend built with the **Midnight Liquid-Glass & Balatro Shader** design system (`public/`).
* All rankings, nation stats, and match records are currently **mocked preview data** (`public/js/mock-data.js`).
* Backend is a minimal Rust (`axum 0.8`) static-file server serving `./public` and `GET /api/health`.
* Elo math, database persistence, and live API ingestion are deferred to Phase 2.

## Local Development
```powershell
cargo check
cargo test
cargo clippy
cargo run
```
Open `http://127.0.0.1:3000` in your browser (default `PORT=3000`).

## Production Deployment (Oracle Linux ARM64, Port 80)
Target VM: Oracle Cloud Ampere (`aarch64`), 2 cores, 12 GB RAM, Oracle Linux.
Runs directly on port 80 via `systemd` (`AmbientCapabilities=CAP_NET_BIND_SERVICE`) with no reverse proxy.

1. Initial VM setup:
   ```bash
   sudo bash deploy/setup-vm.sh
   ```
2. Zero-downtime updates (native ARM64 `cargo build --release` + atomic swap + healthcheck rollback):
   ```bash
   sudo bash deploy/update.sh
   ```

# Agentic Deployment Guide — HvN Elo

## Target Server & SSH Reference
- **SSH Config:** Use `DEPLOY_HOST`, `DEPLOY_USER`, `DEPLOY_PORT`, and `DEPLOY_SSH_KEY` (stored as GitHub Actions secrets for CI or in local gitignored `.env` for `--tuner`).
- **Host / User:** `<DEPLOY_USER>@<DEPLOY_HOST>` (Oracle Cloud Ampere `aarch64`, Oracle Linux 9)
- **Service:** `hvn-elo.service` (`systemd`, behind Nginx HTTPS on port `8080`)
- **Required Runtime Env (fail-fast on server boot):** `OPENFRONT_API_KEY` (`ofdata_*`) and `OPENFRONT_USER_AGENT` must be set in `/etc/hvn-elo/env` or `/opt/hvn-elo/.env`. Optional: `OPENFRONT_IDENTITY_AUDIENCE=helios.numb.dev` turns player accounts on (unset = off).
- **Paths on VM:**
  - Source directory: `~/hvn-elo`
  - Installed runtime: `/opt/hvn-elo/bin/hvn-elo` and `/opt/hvn-elo/public`
  - Optional v2 weights override: `/opt/hvn-elo/config/weights.private.toml` (gitignored; see `config/weights.example.toml`)
  - Healthcheck: `http://127.0.0.1:8080/api/health` (and `https://helios.numb.dev/api/health`)

## Active CI/CD Pipeline
- Push to `main` (or `workflow_dispatch`) runs `.github/workflows/deploy.yml`: pack source -> `scp`/`ssh` with the `DEPLOY_SSH_KEY` secret (`DEPLOY_HOST`, `DEPLOY_USER`, `DEPLOY_PORT`) -> `deploy/update.sh` on the VM -> `/api/health` check. `concurrency: deploy-production` prevents overlapping deploys.
- Runtime state the pipeline must never overwrite: `/etc/hvn-elo/env`, `/opt/hvn-elo/.env` (config, incl. `MIN_CLAN_PLAYERS`, `OPENFRONT_API_KEY`, `OPENFRONT_USER_AGENT`), `/opt/hvn-elo/config/weights.private.toml`, `/var/lib/hvn-elo/hvn-elo.db`, `/var/backups/hvn-elo/`.
- Optional repo secret `DEPLOY_KNOWN_HOSTS` (`ssh-keyscan -p <port> <host>` output) pins the VM host key; without it the workflow uses `StrictHostKeyChecking=accept-new`.
- New `migrations/*.sql` files must use LF line endings (`.gitattributes` enforces `*.sql eol=lf`); a CRLF migration changes its checksum and sqlx refuses to start. Current migrations go through `0004_hvn_elo_v2.sql`.

## Backup + Replay After Schema or Elo Formula Changes
```bash
sudo systemctl stop hvn-elo.service
sudo cp /var/lib/hvn-elo/hvn-elo.db "/var/backups/hvn-elo/hvn-elo-$(date +%Y%m%d-%H%M%S).db"
sudo su -s /bin/bash hvn-elo -c "cd /opt/hvn-elo && DATABASE_URL='sqlite:///var/lib/hvn-elo/hvn-elo.db?mode=rwc' RUST_LOG='hvn_elo=info' /opt/hvn-elo/bin/hvn-elo --replay"
sudo systemctl start hvn-elo.service
sudo systemctl status hvn-elo.service --no-pager
```

## Local Cross-Compile vs. Native VM Build
Because local development is on **Windows x86_64** and the Oracle VM is **Oracle Linux 9 ARM64 (`aarch64`)**, a normal local `cargo build --release` produces a Windows `.exe` that cannot run on the VM.

| Approach | First Build | Subsequent Updates | Setup Required |
| :--- | :--- | :--- | :--- |
| **Native VM Build (Recommended)** | ~1–2 min (one-time Rust install + crate compile) | **~3–10 s** (incremental with warm `target/` cache) | None (handled by `deploy/setup-vm.sh` & `deploy/update.sh`) |
| **Local Cross-Compile (`cargo-zigbuild`)** | Fast on multi-core desktop | Fast (~5–15 s + `scp` upload) | Local `zig`, `cargo-zigbuild`, and `rustup target add aarch64-unknown-linux-gnu` |

**Recommendation:** Use **Native VM Builds** (`deploy/update.sh`) for routine updates — once the first build finishes, `/home/opc/hvn-elo/target` stays cached on the VM so only changed crates recompile, with zero glibc/linker mismatch risk. Only switch to local cross-compilation if you frequently do clean builds or want to avoid keeping a Rust toolchain on the VM.

### Optional: Local Cross-Compile Workflow (Windows x86_64 -> Oracle Linux 9 ARM64)
1. One-time local setup:
   ```powershell
   rustup target add aarch64-unknown-linux-gnu
   cargo install cargo-zigbuild
   # Ensure `zig` is installed and on PATH
   ```
2. Build for Oracle Linux 9 (glibc 2.34):
   ```powershell
   cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.34
   ```
3. Upload `target\aarch64-unknown-linux-gnu\release\hvn-elo` and `public/` via `scp`, install to `/opt/hvn-elo/bin/hvn-elo`, and `sudo systemctl restart hvn-elo.service`.

## Manual Fallback Update (Native VM Build, only if CI is unavailable)
1. Pack and upload source (excluding `target/`, `.git/`, and `data/`):
   ```bash
   tar -czf /tmp/hvn-elo-src.tar.gz --exclude=target --exclude=.git --exclude=data .
   scp -i "$DEPLOY_SSH_KEY_PATH" -P "${DEPLOY_PORT:-22}" /tmp/hvn-elo-src.tar.gz "${DEPLOY_USER}@${DEPLOY_HOST}:/tmp/hvn-elo-src.tar.gz"
   rm -f /tmp/hvn-elo-src.tar.gz
   ```
2. Extract (preserving `~/hvn-elo/target` for fast incremental builds) and run `deploy/update.sh`:
   ```bash
   tar -xzf /tmp/hvn-elo-src.tar.gz -C ~/hvn-elo
   rm -f /tmp/hvn-elo-src.tar.gz
   sed -i 's/\r$//' ~/hvn-elo/deploy/*.sh ~/hvn-elo/deploy/hvn-elo.service
   sudo bash ~/hvn-elo/deploy/update.sh ~/hvn-elo
   ```
3. Verify:
   ```bash
   sudo systemctl status hvn-elo.service --no-pager
   curl -fsS http://127.0.0.1:8080/api/health
   ```

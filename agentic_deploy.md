# Agentic Deployment Guide — HvN Elo

## Target Server & SSH Reference
- **SSH Instructions:** `%USERPROFILE%\.gemini\antigravity\worktrees\bot-control-panel\oracle_subdomain_ip_lookup\ORACLE_SSH.local.md`
- **Host / User:** `opc@203.0.113.10` (Oracle Cloud Ampere `aarch64`, Oracle Linux 9.8)
- **Service:** `hvn-elo.service` (`systemd`, direct port `80` via `AmbientCapabilities=CAP_NET_BIND_SERVICE`)
- **Paths on VM:**
  - Source directory: `/home/opc/hvn-elo`
  - Installed runtime: `/opt/hvn-elo/bin/hvn-elo` and `/opt/hvn-elo/public`
  - Healthcheck: `http://127.0.0.1/api/health` (and `http://203.0.113.10/api/health`)

## Active CI/CD Pipeline
- Push to `main` (or `workflow_dispatch`) runs `.github/workflows/deploy.yml`: pack source -> `scp`/`ssh` with the `DEPLOY_SSH_KEY` secret (`DEPLOY_HOST`, `DEPLOY_USER`, `DEPLOY_PORT`) -> `deploy/update.sh` on the VM -> `/api/health` check. `concurrency: deploy-production` prevents overlapping deploys.
- Runtime state the pipeline must never overwrite: `/opt/hvn-elo/.env` (config, incl. `MIN_CLAN_PLAYERS`), `/var/lib/hvn-elo/hvn-elo.db`, `/var/backups/hvn-elo/`.
- Before restarting, `update.sh` snapshots the live DB with `sqlite3 .backup` to `/var/backups/hvn-elo/predeploy-<timestamp>.db` (last 5 kept). If `/api/health` fails after the restart, it stops the service, restores that snapshot (migrations may already have changed the schema), then restores the previous binary and `public/`.
- `update.sh` no longer installs `.env`; config changes on the VM are made by hand in `/opt/hvn-elo/.env` (e.g. `MIN_CLAN_PLAYERS`, `CLAN_ACTIVE_DAYS`).
- Optional repo secret `DEPLOY_KNOWN_HOSTS` (`ssh-keyscan -p <port> <host>` output) pins the VM host key; without it the workflow uses `StrictHostKeyChecking=accept-new`.
- Migration `0002_clans_rename_and_indexes.sql` renames table `nations` -> `clans` and adds indexes. Rolling back past it needs the pre-deploy snapshot (done automatically on a failed health check).
- New `migrations/*.sql` files must use LF line endings (`.gitattributes` enforces `*.sql eol=lf`); a CRLF migration changes its checksum and sqlx refuses to start.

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
1. Pack and upload source (excluding `target/` and `.git/`):
   ```powershell
   $cfg = Get-Content (Join-Path $env:USERPROFILE 'Downloads\Antigravity\openfront\bot-control-panel\config.json') -Raw | ConvertFrom-Json
   $s = $cfg.server
   $tarPath = Join-Path $env:TEMP 'hvn-elo-src.tar.gz'
   tar -czf $tarPath --exclude=target --exclude=.git .
   scp -i $s.key -P $s.port -o StrictHostKeyChecking=accept-new -o BatchMode=yes -o ConnectTimeout=30 $tarPath "$($s.user)@$($s.host):/tmp/hvn-elo-src.tar.gz"
   Remove-Item $tarPath -Force
   ```
2. Extract (preserving `/home/opc/hvn-elo/target` for fast incremental builds) and run `deploy/update.sh`:
   ```bash
   tar -xzf /tmp/hvn-elo-src.tar.gz -C /home/opc/hvn-elo
   rm -f /tmp/hvn-elo-src.tar.gz
   sed -i 's/\r$//' /home/opc/hvn-elo/deploy/*.sh /home/opc/hvn-elo/deploy/hvn-elo.service
   sudo bash /home/opc/hvn-elo/deploy/update.sh /home/opc/hvn-elo
   ```
3. Verify:
   ```bash
   sudo systemctl status hvn-elo.service --no-pager
   curl -fsS http://127.0.0.1/api/health
   ```

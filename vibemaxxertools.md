# Vibemaxxer Tools Context (`Vibecode-QOL`)

> **Toolkit Source:** `%USERPROFILE%\Downloads\Vibecode-QOL`  
> **Installed Binaries on `PATH`:** `%USERPROFILE%\.vibemaxxer\bin\` (`tesla`, `radiant`, `pharos`, `magnetar`, `finish-push`, `antigravity-sync`, `czkawka-lite-cli`) + `%USERPROFILE%\.ant\bin\ant.exe`  
> **Operational Guide:** `%USERPROFILE%\Downloads\Vibecode-QOL\docs\USING-VIBEMAXXER.md`

Always pass `--json` when parsing structured output to minimize token usage. Never run local `cargo build --release` emitting a Windows `.exe` unless explicitly requested under Rule 3.

## 1. Task -> Tool Quick Router

| Goal | Command | Mutates Disk/Git? |
| :--- | :--- | :---: |
| Cold-start repo map (tree, stacks, docs, symbols, git) | `radiant map . --budget 120` | No |
| Inspect staged, unstaged, untracked & unpushed Git state | `radiant diff . --json` | No |
| Check all local repos for dirty trees, unpushed commits, stashes, worktrees | `radiant watch --only-alerts --json` | No |
| Gather Rule 8 handoff trail (Git, TODOs, active ports, Tier A/B triage) | `radiant trail . --json` (`--write HANDOFF.md`) | Only `--write` |
| Run scoped tests + lint + static hygiene on changed targets | `tesla run . --changed --json` | No |
| Run full pre-push / bug-hunt verification suite (`test` + `clippy` + `fmt` + hygiene) | `tesla run . --mode full --strict --json` | No |
| Run static hygiene only (secrets, PII paths, `AGENTS.md` cap, broken links) | `tesla hygiene . --strict --json` | No |
| Compact noisy compiler/test/runtime logs into an error block | `tesla roll <file> --budget 60 --json` | No |
| Summarize error/warn counts & top repeated log lines | `tesla log-stats <file> --json` | No |
| Diff `.env` vs `.env.example` keys (zero secret values printed) | `pharos env . --json` | No |
| Verify `%USERPROFILE%\.gemini\` BLAKE3 sync against `Agent-Instructions/` | `pharos sync-status --json` | No |
| Check toolchains, Git noreply email, `mcp_config.json` paths & `.venv`s | `pharos doctor . --json` | No |
| Audit per-turn prompt overhead, skill headers, MCP caches & brain disk | `pharos tokens .` | No |
| Audit surgical builds, logs, dev caches & `~/.gemini` bloat | `magnetar audit --scope repo --repo . --json` | No |
| Clean approved build/cache categories (preserves `target/release/*.exe`) | `magnetar clean --scope repo --repo . --builds --dry-run --json` | Yes (without `--dry-run`) |
| List / check / safely kill listening TCP ports (Win32 native) | `magnetar ports list --json` / `check <port>` / `kill --port <N> --dry-run` | Only `kill` |
| Pre-push read-only audit (git state, hygiene, build/log/worktree sizes) | `finish-push audit --json` | No |
| Pre-check, stage, commit & push to GitHub (Rule 2 gated) | `finish-push push --title "..." --bullet "..." --json` | Yes |
| Post-push cleanup (ask user first with exact sizes/paths) | `finish-push clean --builds --logs --worktrees --json` | Yes |
| Sync & validate Antigravity `library.json` registry | `antigravity-sync sync` + `antigravity-sync validate` | Only `sync` |
| Read-only duplicate / empty / `.bak` scan | `czkawka-lite-cli scan dup --dir . --json` | No |

## 2. Core CLI Notes

* **Tesla (`tesla`)**: Multi-stack test runner, static hygiene scanner, and log compactor (`run`, `hygiene`, `detect`, `init`, `roll`, `log-stats`). Auto-strips ANSI, folds external stack frames, collapses repeats into `[xN]`, mechanically blocks Rule 3 EXE builders, and kills hung trees via Windows Job Objects. Inline suppression: `// tesla:ignore`.
* **Radiant (`radiant`)**: `.gitignore`-aware repo mapper (`map`), Git diff summary (`diff`), parallel multi-repo sentinel (`watch`), and Rule 8 handoff generator (`trail`).
* **Pharos (`pharos`)**: 100% read-only diagnostics (`env`, `sync-status`, `doctor`, `tokens`). Never prints or stores secret values.
* **Magnetar (`magnetar`)**: Junction-safe surgical cleaner (`audit`, `clean`, always preserving `target/release/*.exe`) and Win32 native TCP listener / process-tree ops (`ports list|check|kill`).
* **`finish-push`**: Shim for `ant "%USERPROFILE%\.gemini\config\scripts\finish-push.mjs"` (`audit`, `push`, `clean`). Enforces secret blocklist + `tesla hygiene`, commits via stdin (PS 5.1 safe), pushes without `--force` (auto `-u`), and emits `cleanup_audit`.

## 3. Global Rules & Playbooks Summary (`Agent-Instructions/`)

* **Rule 2 (GitHub Push):** Local commits allowed; push only when explicitly asked. `"work is finished"` runs full ship flow (final EXE if applicable + `docs-sync` + `finish-push push --clean-builds`, still asking before logs/worktrees).
* **Rule 3 (EXE Gate):** Never run release `.exe` builders locally unless explicitly requested.
* **Rule 5 (`docs-sync`):** Update `README.md`, relevant docs, and project `AGENTS.md` before every push.
* **Rule 7 (ANT Default):** Use `ant` (`%USERPROFILE%\.ant\bin\ant.exe`) for JS/TS scripts instead of Node/Bun/Deno unless blocked.
* **Rule 8 (`session-handoff`):** Write/update `HANDOFF.md`, auto-delete only Tier A session temps, and list Tier B uncertain files in `Delete-Request` (never delete without approval).
* **Rule 12 (Windows PS 5.1 & Firefox):** Use `;` + `$LASTEXITCODE` (no `&&`/`||` in PS 5.1); prefer Firefox for previews.
* **Rule 15 Override (HvN Elo):** `HvN Elo` explicitly overrides the global flat-black rule in [AGENTS.md](./AGENTS.md) to use the Midnight Liquid-Glass & Balatro Shader aesthetic.
* **No PII / Noreply Git Email:** Never commit personal usernames, real emails, or secrets. Keep repo `git config user.email "Whomper-Comper@users.noreply.github.com"`.
* **Synced Skills (11):** `ant-js`, `antigravity-library`, `bug-hunt`, `disk-cleanup`, `docs-sync`, `project-bootstrap`, `project-organizer`, `session-handoff`, `ssh-remote-ops` *(WIP)*, `universal-test`, `windows-exe-release`.
* **Synced Actions (`%USERPROFILE%\.gemini\config\actions\`):** `unify-antigravity-library.md`, `organize-project.md`, `clean-computer-and-antigravity.md`, `duplicate-and-tidiness-audit.md`.

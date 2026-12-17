# Vibemaxxer Tools Context (`Vibecode-QOL`)

> **Mandatory First Step (Temporary Workflow):** Do **not** assume Vibemaxxer (`Vibecode-QOL`) tools are on `PATH` or at any fixed/hardcoded path. **Ask the user every time where their Vibemaxxer tools are located** before running `tesla`, `radiant`, `pharos`, `magnetar`, `finish-push`, `antigravity-sync`, `czkawka-lite-cli`, or `ant`. *(A permanent portable lookup fix will be added later.)*
>
> Once the user provides the location (`<VIBEMAXXER_ROOT>` / `<VIBEMAXXER_BIN>`), invoke the tools from there and consult `<VIBEMAXXER_ROOT>/docs/USING-VIBEMAXXER.md` if full flag details are needed. If Vibemaxxer is unavailable on the current machine, use the standard Rust/Git/JS fallbacks in the table below.

Always pass `--json` when parsing structured CLI output to minimize token usage. Never run local `cargo build --release` emitting a Windows `.exe` unless explicitly requested under Rule 3.

## 1. Task -> Tool Quick Router

*(Ask the user where the Vibemaxxer binaries/scripts live first, then run from that location.)*

| Goal | Vibemaxxer Command | Standard Fallback (No Vibemaxxer) | Mutates Disk/Git? |
| :--- | :--- | :--- | :---: |
| Cold-start repo map (tree, stacks, docs, symbols, git) | `radiant map . --budget 120` | `git ls-files` + read `README.md` / `AGENTS.md` | No |
| Inspect staged, unstaged, untracked & unpushed Git state | `radiant diff . --json` | `git status -sb` + `git diff --stat` | No |
| Check all local repos for dirty trees, unpushed commits, stashes, worktrees | `radiant watch --only-alerts --json` | — | No |
| Gather Rule 8 handoff trail (Git, TODOs, active ports, Tier A/B triage) | `radiant trail . --json` (`--write HANDOFF.md`) | `git status` + `git log -n 5` | Only `--write` |
| Run scoped tests + lint + static hygiene on changed targets | `tesla run . --changed --json` | `cargo test` + `cargo clippy --all-targets -- -D warnings` | No |
| Run full pre-push / bug-hunt verification suite (`test` + `clippy` + `fmt` + hygiene) | `tesla run . --mode full --strict --json` | `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo fmt --check` | No |
| Run static hygiene only (secrets, PII paths, `AGENTS.md` cap, broken links) | `tesla hygiene . --strict --json` | Manual secret/path audit | No |
| Compact noisy compiler/test/runtime logs into an error block | `tesla roll <file> --budget 60 --json` | — | No |
| Summarize error/warn counts & top repeated log lines | `tesla log-stats <file> --json` | — | No |
| Diff `.env` vs `.env.example` keys (zero secret values printed) | `pharos env . --json` | Compare keys manually (never print values) | No |
| Verify `~/.gemini/` BLAKE3 sync against `Agent-Instructions/` | `pharos sync-status --json` | — | No |
| Check toolchains, Git noreply email, MCP paths & `.venv`s | `pharos doctor . --json` | `rustc --version`, `cargo --version`, `git config user.email` | No |
| Audit per-turn prompt overhead, skill headers, MCP caches & brain disk | `pharos tokens .` | — | No |
| Audit surgical builds, logs, dev caches & `~/.gemini` bloat | `magnetar audit --scope repo --repo . --json` | Inspect `target/` size | No |
| Clean approved build/cache categories (preserves `target/release/*.exe`) | `magnetar clean --scope repo --repo . --builds --dry-run --json` | `cargo clean` *(remove `--dry-run` only after approval)* | Yes (without `--dry-run`) |
| List / check / safely kill listening TCP ports (Win32 native) | `magnetar ports list --json` / `check <port>` / `kill --port <N> --dry-run` | OS port inspector (`netstat`/`ss`) | Only `kill` |
| Pre-push read-only audit (git state, hygiene, build/log/worktree sizes) | `finish-push audit --json` | `git status -sb` + `git log @{u}..HEAD` | No |
| Pre-check, stage, commit & push to GitHub (Rule 2 gated) | `finish-push push --title "..." --bullet "..." --json` | `git add` + `git commit` + `git push` | Yes |
| Post-push cleanup (ask user first with exact sizes/paths) | `finish-push clean --builds --logs --worktrees --json` | Remove approved build/log/worktree paths | Yes |
| Sync & validate Antigravity `library.json` registry | `antigravity-sync sync` + `antigravity-sync validate` | — | Only `sync` |
| Read-only duplicate / empty / `.bak` scan | `czkawka-lite-cli scan dup --dir . --json` | — | No |

## 2. Core CLI Notes

* **Location Policy:** Never hardcode a directory or rely blindly on `PATH`. Ask the user where the Vibemaxxer binaries (`tesla`, `radiant`, `pharos`, `magnetar`, `finish-push`, `antigravity-sync`, `czkawka-lite-cli`) and `ant` runtime are located at the start of any task that uses them.
* **Tesla (`tesla`)**: Multi-stack test runner, static hygiene scanner, and log compactor (`run`, `hygiene`, `detect`, `init`, `roll`, `log-stats`). Auto-strips ANSI, folds external stack frames, collapses repeats into `[xN]`, mechanically blocks Rule 3 EXE builders, and kills hung trees via Windows Job Objects. Inline suppression: `// tesla:ignore`.
* **Radiant (`radiant`)**: `.gitignore`-aware repo mapper (`map`), Git diff summary (`diff`), parallel multi-repo sentinel (`watch`), and Rule 8 handoff generator (`trail`).
* **Pharos (`pharos`)**: 100% read-only diagnostics (`env`, `sync-status`, `doctor`, `tokens`). Never prints or stores secret values.
* **Magnetar (`magnetar`)**: Junction-safe surgical cleaner (`audit`, `clean`, always preserving `target/release/*.exe`) and Win32 native TCP listener / process-tree ops (`ports list|check|kill`).
* **`finish-push`**: CLI shim wrapping `finish-push.mjs` (`audit`, `push`, `clean`). Enforces secret blocklist + `tesla hygiene`, commits via stdin (PowerShell 5.1 safe), pushes without `--force` (auto `-u`), and emits `cleanup_audit`.

## 3. Global Rules & Playbooks Summary

* **Rule 2 (GitHub Push):** Local commits allowed; push only when explicitly asked. `"work is finished"` runs full ship flow (final EXE if applicable + `docs-sync` + `finish-push push --clean-builds`, still asking before logs/worktrees).
* **Rule 3 (EXE Gate):** Never run release `.exe` builders locally unless explicitly requested.
* **Rule 5 (`docs-sync`):** Update `README.md`, relevant docs, and project `AGENTS.md` before every push.
* **Rule 7 (ANT Default):** Prefer `ant` for JS/TS scripts when available (ask user for its location first) instead of Node/Bun/Deno unless blocked.
* **Rule 8 (`session-handoff`):** Write/update `HANDOFF.md`, auto-delete only Tier A session temps, and list Tier B uncertain files in `Delete-Request` (never delete without approval).
* **Rule 12 (Windows PS 5.1 & Browser):** On Windows PowerShell 5.1, use `;` + `$LASTEXITCODE` (no `&&`/`||`); prefer Firefox for local UI previews when available.
* **Rule 15 Override (HvN Elo):** `HvN Elo` explicitly overrides the global flat-black rule in [AGENTS.md](./AGENTS.md) to use the Midnight Liquid-Glass & Balatro Shader aesthetic.
* **No PII / Noreply Git Email:** Never commit personal usernames, absolute local user paths, real emails, or secrets. Configure a GitHub noreply email per contributor (`git config user.email "<username>@users.noreply.github.com"`).
* **Synced Skills (11):** `ant-js`, `antigravity-library`, `bug-hunt`, `disk-cleanup`, `docs-sync`, `project-bootstrap`, `project-organizer`, `session-handoff`, `ssh-remote-ops` *(WIP)*, `universal-test`, `windows-exe-release`.
* **Synced Actions (`~/.gemini/config/actions/`):** `unify-antigravity-library.md`, `organize-project.md`, `clean-computer-and-antigravity.md`, `duplicate-and-tidiness-audit.md`.

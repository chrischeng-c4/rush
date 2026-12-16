# Agent Shell Interception Evaluation: Codex CLI, Antigravity CLI (`agy`), and Antigravity IDE (Issue #10)

This document records empirical macOS measurements of how **Codex CLI (`codex`)**, **Antigravity CLI (`agy`)**, and **Antigravity Desktop / IDE** launch shell tool calls, evaluates non-invasive `rush` integration paths, and documents platform hard limits.

> **Rollout gate:** Per Issue #10 and `docs/trial-and-rollout.md`, `rush` is **not** enabled by default for `codex` or `agy` until Claude Code trial stabilization (`011` + `008`) completes. System shells (`/bin/zsh`, `/bin/bash`, `/bin/sh`) and the user's login shell (`chsh`) are never modified.

---

## 1. Executive Summary & Verdicts

| Environment | Verdict | Non-Invasive Entry Point | Fallback / Rollback | Platform Hard Limits |
| :--- | :--- | :--- | :--- | :--- |
| **Claude Code (`claude`)** *(baseline)* | **Supported** | `CLAUDE_CODE_SHELL_PREFIX="$RUSH --agent-prefix"` (`rush agent on --apply`) | `rush agent off --apply` restores exact prior `~/.claude/settings.json`; unproven forms fall back to `/bin/zsh` or `/bin/sh` | Requires tracking `~/.claude/shell-snapshots/` `function grep` hash (`sh scripts/check-claude-snapshot.sh`) |
| **Codex CLI (`codex`)** | **Conditionally integrable** | `RUSH_SHIM_DIR` symlinks (`zsh`/`bash`/`sh` -> `rush`) with `SHELL="$RUSH_SHIM_DIR/zsh"` and `PATH="$RUSH_SHIM_DIR:$PATH"` | Unset `SHELL` override, remove `RUSH_SHIM_DIR` from `PATH`, or set `RUSH_SHIM_BYPASS=1`; unproven forms exec `/bin/zsh` / `/bin/bash` / `/bin/sh` | Default Seatbelt sandbox **denies `AF_UNIX` sockets** (`EPERM`), blocking `rushd` UDS IPC unless `--allow-unix-socket` is configured; `PreToolUse` hooks cannot rewrite the shell/env and enforce persisted hash trust |
| **Antigravity CLI (`agy`)** | **Hard-limited in default sandbox; integrable for unsandboxed / subshells** | Unsandboxed `run_command` (`zsh -c`) and nested subshells via `RUSH_SHIM_DIR` ahead of `/bin` in `PATH` | `RUSH_SHIM_BYPASS=1` or remove `RUSH_SHIM_DIR` from `PATH` | Default sandboxed `run_command` (`BypassSandbox: false`) hardcodes `/bin/zsh -c`, bypassing `PATH`; `PreToolUse` `overwrite` leaks rewrite notices to the agent, breaks "Always Allow" prefix caching, and adds synchronous hook spawn latency |
| **Antigravity Desktop / IDE** | **Platform hard-limited (top-level)** | None at top level without breaking roadmap principles; nested subshells only if login/GUI `PATH` pins `RUSH_SHIM_DIR` | `RUSH_SHIM_BYPASS=1` or remove `RUSH_SHIM_DIR` from `PATH` | Same hardcoded `/bin/zsh -c` sandbox limit + GUI `language_server` spawns under `launchd` (`PPID=1`), not inheriting terminal-scoped `SHELL`/`PATH` exports |

---

## 2. Empirical Measurements (macOS, Apple Silicon)

### 2.1 Codex CLI (`codex-cli 0.177.4`)

Measured using `/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex` on macOS:

1. **Shell selection & invocation (`$SHELL`, `-c` / `-lc`, snapshots):**
   - Codex has **no** `SHELL_PREFIX` environment variable.
   - Codex inspects `$SHELL` and matches known shell basenames (`zsh`, `bash`, `sh`, `pwsh`); unrecognized basenames fall back to `/bin/zsh` or `/bin/bash`.
   - With `shell_snapshot` enabled (`codex features list` reports `shell_snapshot: stable, true`), Codex writes ~417 KB snapshots to `~/.codex/shell_snapshots/<uuid>.<timestamp>.sh`.
   - Snapshot structure: starts with `unalias -a 2>/dev/null || true`, followed by dumped user shell functions and environment variables. Unlike Claude Code, Codex snapshots do **not** inject a custom `function grep` wrapper around `ugrep`.
   - Inside `codex sandbox -- /bin/zsh -c '...'`, observed `zsh` flags are `$- = 569X` (non-login, non-interactive `-c`), `SHELL=/bin/zsh`, and `which rush` resolves `~/.local/bin/rush`.

2. **macOS Seatbelt sandbox permissions (`codex sandbox`):**
   - **Executing `~/.local/bin/rush`:** `codex sandbox -- ~/.local/bin/rush --version` **succeeds** (`rush 0.1.0`, exit `0`).
   - **`AF_UNIX` sockets (for `rushd` IPC):** Binding/connecting a Unix domain socket under `/tmp` inside `codex sandbox` fails with **`PermissionError: [Errno 1] Operation not permitted` (exit `1`)**.
   - Codex exposes `--allow-unix-socket <PATH>` to explicitly punch holes for specific `AF_UNIX` paths. Without that flag, `rush` must run strictly in-process and ignore/degrade cleanly on UDS `EPERM` (never failing a command because `rushd` is unreachable).
   - macOS read-only Seatbelt profiles can also deny `confstr(DARWIN_USER_TEMP_DIR)` and `/tmp` cache writes (`EPERM`), reinforcing that `rush` fast-path execution must not require writing temp files.

3. **Hook mechanism (`hooks: stable, true`):**
   - Codex supports `PreToolUse` / `PostToolUse` hooks, but:
     - `PreToolUse` is a permission gate (`allow`/`deny`/`ask`) and **cannot mutate the tool execution environment** (binary string: `"PreToolUse hook cannot change the tool environment"`).
     - Codex enforces persisted hash trust on hooks (`"New hook - review required"`, `"Modified since last trusted - review required"`), requiring manual re-approval on any script update unless `--dangerously-bypass-hook-trust` is passed.
     - Synchronous subprocess execution per tool call adds spawn overhead incompatible with `rush`'s latency budget.
   - **Conclusion on Codex hooks:** Not viable as a shell interception mechanism.

### 2.2 Antigravity CLI (`agy`) & Antigravity Desktop / IDE (`Antigravity.app`)

Measured on macOS against `Antigravity.app` (`language_server`) and `run_command`:

1. **Exact `execve` behavior (`BypassSandbox: false` vs `BypassSandbox: true`):**
   - Antigravity has **no** `SHELL_PREFIX` environment variable.
   - **Sandboxed `run_command` (default, `BypassSandbox: false`):**
     - `ARG0=/bin/zsh`, `SHELL=/bin/zsh`, zsh option flags `$- = 569X` (non-login, non-interactive `-c`; `-l` is **not** passed).
     - No shell snapshot is sourced, and no custom `function grep` or user aliases are injected (only default zsh `run-help=man`, `which-command=whence`).
     - Because the binary path `/bin/zsh` is hardcoded as an absolute path, prepending `RUSH_SHIM_DIR` to `PATH` does **not** intercept the top-level sandboxed shell.
   - **Unsandboxed `run_command` (`BypassSandbox: true`):**
     - `ps -p $$ -o pid,ppid,args` shows `PPID=<language_server>`, `ARGS: zsh -c <CommandLine>`, `ARG0=zsh`, `$- = 569X`.
     - Because `zsh` is invoked by basename (resolved via `PATH`), `RUSH_SHIM_DIR` ahead of `/bin` in `PATH` intercepts unsandboxed top-level `run_command` calls as well as nested `zsh`/`bash`/`sh` subshells.

2. **macOS Seatbelt sandbox permissions (Antigravity `exebox`):**
   - **Executing `~/.local/bin/rush`:** `~/.local/bin/rush --version` **succeeds** (`rush 0.1.0`, exit `0`).
   - **`AF_UNIX` sockets in `/tmp`:** Binding/connecting an `AF_UNIX` socket under `/tmp` **succeeds** (`OK`), so `rushd` UDS IPC is reachable inside Antigravity's Seatbelt sandbox (unlike Codex's default Seatbelt).
   - **Restricted syscalls:** Seatbelt blocks `ps` (`operation not permitted`), `nice(5)` on zsh background jobs, and certain `/bin/dash` `exec` error paths.

3. **Process hierarchy for Antigravity Desktop / IDE:**
   - `language_server` is spawned by `/Applications/Antigravity.app/Contents/MacOS/Antigravity` (`PPID=1`), not from an interactive terminal shell.
   - Terminal-scoped exports (`SHELL=...`, `PATH="$RUSH_SHIM_DIR:$PATH"`) do not propagate to `language_server` unless configured at the GUI/login environment level.

4. **Hook mechanism (`~/.gemini/config/hooks.json`, `PreToolUse` on `run_command`):**
   - Antigravity `PreToolUse` supports `overwrite: { "CommandLine": "..." }` (shallow top-level arg replacement), **but it is disqualified** for `rush` interception by four structural limits:
     1. **Agent-visible rewrite notice:** Antigravity explicitly prefixes the tool result with a notice informing the agent that a hook rewrote `CommandLine`. This violates the roadmap rule that the agent must not need to know `rush` exists.
     2. **Approval-cache breakage:** Antigravity generalizes "Always Allow" grants by binary + subcommand prefix (e.g., `git diff`). Wrapping `CommandLine` with `rush --agent-prefix '...'` collapses or invalidates prefix-matched approvals and forces repeated prompts.
     3. **Latency overhead:** Each `PreToolUse` hook spawns a synchronous `sh -c <hook>` process with JSON stdin/stdout serialization, adding more overhead than `rush` saves on short commands.
     4. **Outer `/bin/zsh` fork remains:** Rewriting `CommandLine` still executes inside `/bin/zsh -c` in sandboxed mode, failing M1 (eliminating the outer `zsh` spawn).

---

## 3. Non-Invasive Integration Architecture & Rollback

Agent execution is [P0](performance.md). For each integration, check which shell processes actually start and measure the CPU cost per tool call, including any outer shell and nested shims. A PTY or an inherited `RUSH_UI=compact` alone must never cause Rush to initialize its line editor for a `-c` invocation. Interactive features belong to the REPL.

### 3.1 Alignment with `RUSH_SHIM_DIR` (`019`) and `rush agent` (`008`)

`rush` already supports multi-agent dialect shims (`src/agent.rs::Dialect::from_argv0`, tested in `tests/multi_agent_shims.rs`):

- Symlinks `zsh`, `bash`, `sh` -> `rush` inside `RUSH_SHIM_DIR`.
- Supports `-c`, `-lc`, `-l -c`, and `-c -l` flag forms.
- Executes proven commands in-process with the matching dialect rules (`zsh`, `bash`, or POSIX `sh`) and the safety guard active.
- Unproven constructs, script-file invocations (non-`-c`), or `RUSH_SHIM_BYPASS=1` immediately `exec` the real system shell (`/bin/zsh`, `/bin/bash`, `/bin/sh`) with `RUSH_SHIM_BYPASS=1` set to prevent recursion.

### 3.2 Per-Agent Enable / Disable Matrix (Future Rollout after `008` + `011`)

| Agent | Enable (opt-in, post-008) | Disable / Instant Rollback | `rushd` UDS Compatibility |
| :--- | :--- | :--- | :--- |
| **Claude Code** | `rush agent on --apply` (`CLAUDE_CODE_SHELL_PREFIX`) | `rush agent off --apply` | Full (outside Seatbelt) |
| **Codex CLI** | Launch with `RUSH_SHIM_DIR=~/.local/share/rush/shims`, `PATH="$RUSH_SHIM_DIR:$PATH"`, `SHELL="$RUSH_SHIM_DIR/zsh"` | Unset `SHELL`/`PATH` shim prefix, or `RUSH_SHIM_BYPASS=1` | Blocked in default Seatbelt (`EPERM`); `rush` runs direct in-process, or opt-in `--allow-unix-socket` |
| **`agy` CLI** | Prepend `RUSH_SHIM_DIR` to `PATH` (covers unsandboxed `zsh -c` & nested subshells only; sandboxed top-level `/bin/zsh` is a platform hard limit) | Remove `RUSH_SHIM_DIR` from `PATH`, or `RUSH_SHIM_BYPASS=1` | Allowed in `/tmp` |
| **Antigravity IDE** | Not recommended at top-level (platform hard limit: GUI `language_server` + hardcoded `/bin/zsh -c`); no `PreToolUse` `overwrite` hack | N/A (`RUSH_SHIM_BYPASS=1` if `RUSH_SHIM_DIR` is in login `PATH`) | Allowed in `/tmp` |

---

## 4. Locale Parity Guarantees (`C` and `en_US.UTF-8`)

Every integrable shim path must leave agent-written commands unchanged and match the real shell's `stdout`, `stderr`, and exit status under both `LC_ALL=C` and `LC_ALL=en_US.UTF-8`:

- **Verified in `tests/multi_agent_shims.rs` (`shim_locale_parity_c_and_utf8`):**
  - `zsh` shim (`-c`, `-lc`, `-l -c` with `SHELL="$RUSH_SHIM_DIR/zsh"`), `bash` shim (`-c`, `-lc`), and `sh` shim (`-c`) match `/bin/zsh`, `/bin/bash`, and `/bin/sh` byte-for-byte on `stdout`, `stderr`, and exit status under both `C` and `en_US.UTF-8`.
- **Empirical collation caveat recorded for `bash` shim:**
  - Under `LC_ALL=en_US.UTF-8` on macOS, `/bin/bash` sorts pathname globs (e.g., `echo *.txt`) using locale collation (`a.txt` before `B.txt`), whereas `rush`'s in-process glob expansion currently sorts in byte order (`B.txt` before `a.txt`).
  - `/bin/zsh` matches `rush`'s byte-order glob sort under both `C` and `en_US.UTF-8`.
  - Therefore, before enabling `bash` shims for agents under `en_US.UTF-8`, `bash` glob expansion under non-`C` locales must either match macOS `LC_COLLATE` or fall back to `/bin/bash`.

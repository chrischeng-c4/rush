# Trial & Rollout Runbook (Issue 008)

This runbook covers the safe 1-minute single-session trial, read-only shadow comparison, trace inspection, Claude Code snapshot verification, and instant rollback for `rush` agent prefix mode.

## 1. 1-Minute Single-Session Trial (No Global Config Changes)

Start a single Claude Code session with `CLAUDE_CODE_SHELL_PREFIX` scoped only to that process:

```sh
RUSH=/tmp/cargo-target/rush-main/release/rush
CLAUDE_CODE_SHELL_PREFIX="$RUSH --agent-prefix" \
RUSH_AGENT_TRACE=/tmp/rush-trace.log \
claude
```

To enable `rush` across sessions in `~/.claude/settings.json` safely, always preview first (dry-run is the default):

```sh
# Dry-run: prints target file, old value, and new value without touching disk
rush agent on

# Apply: writes env.CLAUDE_CODE_SHELL_PREFIX and saves prior state in ~/.claude/.rush-agent-prev.json
rush agent on --apply

# Check current state + latest snapshot hash
rush agent status
```

## 2. Read-Only Shadow Comparison (`RUSH_AGENT_COMPARE=1`)

During trial sessions, set `RUSH_AGENT_COMPARE=1` to verify `rush` parity against `zsh` on **strictly read-only** commands (`echo`, `pwd`, `true`, `false`, `cat`, `head`, `tail`, `wc`, `grep`, `ls`, `stat`, `git status/rev-parse/log/diff/show/branch`, `gcloud config get-value/list`):

```sh
CLAUDE_CODE_SHELL_PREFIX="$RUSH --agent-prefix" \
RUSH_AGENT_TRACE=/tmp/rush-trace.log \
RUSH_AGENT_COMPARE=1 \
RUSH_AGENT_COMPARE_LOG=/tmp/rush-compare.log \
claude
```

Safety guarantees:
- **Write/mutating/network commands are NEVER re-run**: any command with write redirections (`>`, `>>`, `<>`, `&>`, `&>>`), command substitutions, or non-read-only commands (`rm`, `mv`, `cp`, `touch`, `mkdir`, `git add/commit/push`, `gh`, `curl`, etc.) runs **exactly once** and skips shadow comparison.
- Logs record only redacted command forms (`form::classify_program` + `ipc::redact_secrets`), exit codes, and byte lengths — never raw command text or secrets.

## 3. Trace Summary & `rush stats`

Inspect route coverage and fallback reasons without exposing command text:

```sh
# Daemon telemetry summary (M1 no-shell %, M2 in-proc %, top forms, top fallback reasons)
rush stats

# Per-call trace summary from RUSH_AGENT_TRACE
awk -F'\t' '{routes[$1]++; if ($1=="zsh" && $2!="") reasons[$2]++}
  END {
    for (r in routes) printf "%6d  %s\n", routes[r], r;
    print "--- zsh fallback reasons ---";
    for (k in reasons) printf "%6d  %s\n", reasons[k], k;
  }' /tmp/rush-trace.log | sort -rn
```

Look for:
- `compare_mismatch` lines in `$RUSH_AGENT_TRACE` or `$RUSH_AGENT_COMPARE_LOG` (target: **0**).
- High `M1(no-shell)` and `M2(in-proc)` rates in `rush stats` (stage-2 exit target: >= 99% non-zsh, then 0 zsh fallbacks for 14 days).

## 4. Snapshot Version Check (After Claude Code Upgrades)

When Claude Code updates, `~/.claude/shell-snapshots/snapshot-zsh-*.sh` may update its `function grep`. Run:

```sh
sh scripts/check-claude-snapshot.sh
```

- **`known` (exit 0)**: `function grep` matches `GREP_FUNCTION_HASH`; in-process `grep` acceleration is active.
- **`not known` (exit 1)**: `rush` safely falls back all `grep` calls to `zsh` (correctness preserved, speed reduced). Follow the printed `README.md` ("Claude Code 改版後") steps to update `tests/fixtures/claude_grep_function.txt`, update `GREP_FUNCTION_HASH` in `src/agent.rs`, and re-run `cargo test --test agent_prefix grep_function_of_claude_code`.

## 5. Instant Rollback

Rollback restores the **exact** pre-`rush` `env.CLAUDE_CODE_SHELL_PREFIX` state (either restoring a previous custom string or removing the key if it was absent) and deletes the backup state file:

```sh
# Preview rollback (dry-run)
rush agent off

# Apply instant rollback
rush agent off --apply
```

For single-command debugging only (never as a permanent off switch), `RUSH_EXTERNAL=1` disables in-process tools while keeping `rush` active.

## 6. Other Coding Agents (`codex`, `agy` CLI, Antigravity IDE)

See [docs/agent-interception-codex-agy.md](agent-interception-codex-agy.md) for the empirical macOS evaluation of shell interception entry points, Seatbelt sandbox limits, `RUSH_SHIM_DIR` integration/rollback paths, and `C` / `en_US.UTF-8` locale parity findings for Codex CLI, Antigravity CLI (`agy`), and Antigravity IDE.

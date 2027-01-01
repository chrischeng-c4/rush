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
- Prioritize requests that run without falling back to zsh, bash or sh. Check `M1(no-shell)` alongside per-shell counts, blocked calls and nested shims. The original trial milestone was >= 99% non-zsh, then 0 zsh fallbacks for 14 days. Use `M2(in-proc)` to identify optimization opportunities. Rush can directly run an external CLI and still meet the shell goal.

### Comparing CPU cost during a trial

Check the actual prefix or shim target before comparing builds. Keep shadow comparison for correctness checks and turn it off for timing runs. Record two `rush stats --json` snapshots from the same daemon around a representative interval. If Hangar manages the daemon, use its runtime directory, for example `rush stats --dir "/tmp/hangar-rush-$(id -u)" --json`. Leave shared counters intact.

Use the [route counters](daemon.md#interpreting-cpu-and-route-counters) to pick common cases. For each case, multiply the number of affected calls by the measured change in mean CPU time per call. Account for new costs shared by all commands. Report elapsed time and throughput separately. See [performance and REPL priorities](performance.md) for the comparison method.

## 4. Snapshot Version Check (After Claude Code Upgrades)

Check the invocation format separately from snapshot contents. If `the form of the invocation is not known` increases, compare the outer login shell and inner prefix independently. The outer `zsh` has its own reason, `the outer shell of a tool request`, so the first reason now means a form that rush cannot read ([records of one tool request](daemon.md#records-of-one-tool-request)). The [Claude Code 2.1.348 example](issues/020-claude-prefix-fallbacks.md) uses `--agent-coverage` on synthetic inputs and shows how one request can appear in multiple fallback counters.

When Claude Code updates, `~/.claude/shell-snapshots/snapshot-zsh-*.sh` may update its `function grep`. Run:

```sh
sh scripts/check-claude-snapshot.sh
```

- **`known` (exit 0)**: `function grep` matches a verified entry in `KNOWN_GREP_VERSIONS`; in-process `grep` acceleration is active.
- **`function not known: strict candidate` (exit 1)**: `rush` safely falls back all `grep` calls to `zsh` (correctness preserved, speed reduced). The printed hash passed strict verification (`grep_function_hash`). To register it: (1) save the anonymized function to `tests/fixtures/claude_grep_function_v<version>.txt`; (2) add a version-specific parity test (e.g., `tests/snapshot_<version>.rs`, modeled on `tests/snapshot_2_1_358.rs`) that loads that candidate fixture directly and asserts stdout/stderr/status/fallbacks match `/bin/zsh` in both `C` and `en_US.UTF-8` locales, asserts `RUSH_AGENT_TRACE` routes supported commands to `rush`, and asserts a mutated copy falls back to `zsh` with `function not known`; (3) add a `KnownGrepVersion` entry (version, strict hash, fixture path, `opt_guard`) to `KNOWN_GREP_VERSIONS` in `src/agent.rs` and run `cargo test --locked --test snapshot_<version> -- --nocapture` (confirming it fails if the candidate fixture is wrong); (4) run `cargo test --locked --test agent_prefix grep_function_of_claude_code` only as a **ugrep regression check** (it reads the fixed legacy 2.1.346 fixture `tests/fixtures/claude_grep_function.txt` and does **not** test the new candidate fixture).
- **`function not known: diagnostic only; ...` (exit 1)**: `function grep` is duplicated or failed strict verification (`grep_function_hash`). This hash is for diagnostics only and **cannot** be added directly to `KNOWN_GREP_VERSIONS`. Check for duplicate definitions or update the strict verification rules in `src/agent.rs` first, then re-run `sh scripts/check-claude-snapshot.sh` to obtain a strict candidate hash.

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

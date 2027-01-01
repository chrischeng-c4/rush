# `rush --daemon` Architecture (protocol 2, compatible with v1.1)

`rush --daemon` is a single-process, `kqueue`-driven background service that powers zero-blocking telemetry, deadlock-free heavy-command concurrency gating, and HTTP/2 connection-pooled `gh` read acceleration across hundreds of concurrent coding agents.

The service adds no Rust crates beyond `libc = "0.2"`; on macOS the package also depends on `ring` for `gws` credentials. Normal `rush` invocations link only `/usr/lib/libSystem.B.dylib`.

### Which process runs an agent command?

A Rusterm (formerly Hangar) session can outlive the GUI. The `rustermd` process (`hangard` before the rename) owns the PTY and [injects Rush settings](https://github.com/faberline/hangar/blob/main/src/rush_bridge.rs) for eligible sessions. Each invocation of `rush-agent`, `rush --agent-prefix` or a non-interactive shell shim still starts a fresh process. Rush may [combine adjacent stages](issues/023-partial-pipeline-fusion.md) inside that invocation. A shell handoff can replace the process with `execve`.

The telemetry channel reports activity. The RPC endpoints accept specific control operations and requests for `gh`, `gcloud` and `glab`. They have no general shell execution operation.

## Build identity, service upgrades and history

Use `rush --version --json` to inspect the executable. Compare its full `build_id` with `build.build_id` from live daemon status. A dirty suffix marks local changes. Old clients without identity appear as `unknown`. A clean release requires a Git checkout.

```sh
rush stats --since 30m
rush stats --since 1h
rush stats --since 24h --json
rush stats --since 7d --by-version
rush stats --since-upgrade
rush stats --compare 30m
```

History queries require a live daemon. Explicit `--dir` and RUSH_DAEMON_DIR take precedence. Without both, a read-only window query (`--since`, `--compare`, `--since-upgrade`, `--by-version`) uses the first running daemon of [this list](#which-daemon-answers-a-history-query). Pass `--dir` for administrative commands against a Rusterm or Hangar daemon. `--reset` requires a live daemon and resets cumulative counters only. Offline resets fail without deleting the last snapshot. `--clear-history` erases the window history and starts a fresh interval.

The history RPC takes `{"op":"history","minutes":30}`. Zero selects the current daemon build since upgrade, capped at one week. Each response includes current and previous windows, sorted reason counts, client/daemon breakdowns and up to 30 trend points. Points contain UTC start minute, M1, M2, observed minutes, requested minutes and a build transition flag. The interval includes the partial current minute. An observed minute can have zero calls. Empty percentages are null and rendered as N/A. Coverage counts observed minute buckets, not guaranteed event delivery. The week-long window has no retained preceding week.

On macOS, persistent state lives under `~/Library/Application Support/Rush/{hangar,standalone}`. Custom runtimes default to their own state subdirectory. Supply `--daemon --state-dir PATH` to override. Use a dedicated directory with mode 0700. The service locks it and restores schema 1 before publishing status. State files have mode 0600. The previous valid checkpoint protects against a damaged primary. An unsupported schema stops startup. Historical daily JSONL files contain completed UTC minutes, keyed by minute and build pair. The active minute lives in state.json. [When each file is written](#when-the-daemon-writes) is below. A legacy status snapshot can seed cumulative totals only. Session handles, debug opt-ins and sockets restart empty, and so do running commands, unless the daemon before [handed them over](#running-commands-across-a-handover). An explicit --gate-limit overrides the saved value.

### Which daemon answers a history query

Without `--dir` and `RUSH_DAEMON_DIR`, a window query asks each of these folders for `status` and uses the first one that answers within 1 s. It never adds up two daemons. So when your own daemon does not answer, the query shows the next one.

1. Its own default folder (`$TMPDIR/rush-<uid>`).
2. `~/Library/Application Support/rusterm/rush`.
3. `~/.rusterm/rush`, the folder of Rusterm when the socket path of the second one is too long.
4. `/tmp/hangar-rush-<uid>`, for a Hangar installation that still runs.

`--clear-history` and `--reset` never search: they act on `--dir`, `RUSH_DAEMON_DIR` or the default folder. `~/Library/Application Support/hangar/rush` is not searched; pass it with `--dir`.

Only the supervisor coordinates replacement. It sends prepare_upgrade with the daemon PID after a build mismatch. The daemon answers `busy` only while some work waits for its reply: a gate slot in use or queued, or a `gh`, `glab`, `gcloud`, `gws` or `kubectl` request over HTTP. A running command does not count, and there is no quiet time to wait for: a command that starts or ends during preparation is recorded and does not cancel it ([#352](https://github.com/chrischeng-c4/rush/issues/352)). Then it checkpoints and restricts admission. The supervisor may send cancel_upgrade or shutdown_for_upgrade with the expected PID. A candidate accepts status and activate until validation. Abandoned preparation expires after 10 seconds. Gate clients retry for up to 6 seconds during the switch before using the existing fail-open behavior, only while the [`upgrading` marker](#the-upgrading-marker) is valid. No running commands or HTTP writes are replayed. A request that waits, unread, when the daemon stops gets `{"ok":false,"error":"upgrading"}`, so its client knows that it was not run. A request that the daemon did not take when it stops is answered that way too, also one that is still being sent: the daemon reads for up to 500 ms more. A request that finds no daemon or is refused with `upgrading` did not run, so a heavy command and a `gh`, `glab`, `gcloud`, `gws`, `gsutil` or `kubectl` request send it again for up to 6 s while the [`upgrading` marker](#the-upgrading-marker) is valid, and the successor runs it. A request that left and got no reply may have run and is never sent again. Without a marker there is no wait. `gsutil cat` asks for one block at a time, so a handover can start between two blocks. During transition, best-effort telemetry can have gaps.

A gate that is always in use, for example by one build after another, still delays the handover: the slot belongs to a connection of the old daemon.

### Running commands across a handover

A daemon that stops on purpose (`shutdown_for_upgrade`, `SIGTERM` or `SIGINT`) writes the commands that are still running into the optional `running` field of `state.json`. The next daemon takes them over. The schema and the protocol are unchanged, and an older rush ignores the field.

- Each entry has the pid, the start time of the process (in microseconds, from `sysctl`), and what the daemon knew about the command. Pid and start time together name one process.
- The next daemon watches a command that replaced itself with `execve` through `EVFILT_PROC`, and waits for the `end` of each other command, as the daemon before did. The `active_cmds` of the session counts them again. The `debug` setting of a session is not kept.
- A command that ended between the two daemons, or whose pid belongs to another process now, is counted once when the list is read. Its wall time ends when the daemon before wrote the list, and its CPU time is 0, because neither value is known. An `end` that already waits is read first, and then its CPU time counts.
- At most 512 commands and 256 KiB of their texts are handed over. The daemon that stops counts the rest as ended at that moment, so each command is counted once.
- The field is read from `state.json` only, never from `state.previous.json`, and a daemon that serves does not write it. So after `SIGKILL` or a crash, an old list is never taken for running commands: like before, commands that were running are not counted. A candidate that is not activated keeps the field, for the daemon that starts after it.

### The first switch from 0.9.1 or older

A daemon of rush 0.9.1 or older refuses `prepare_upgrade` while any command runs, and also for 10 seconds after the last one. A new version cannot change that: the daemon that runs decides. Such a daemon hands over by itself only when nothing has run for 10 seconds.

To replace it earlier, without stopping or repeating any command:

1. Pick a quiet moment and read `rush stats --dir <runtime folder> --json`. Go on only when `gate_active`, `gate_queued` and `http_pending` are all 0, and `ps` shows no `gsutil cat` of rush: it has no request in flight between two blocks, and `SIGTERM` leaves no marker that it would wait for. `SIGTERM` would cut an HTTP request in flight, and the next daemon would not know about a gate slot in use.
2. Send `SIGTERM` to the process `daemon_pid`, after checking with `ps` that it is that daemon. Commands do not depend on the daemon and keep running. A request that starts between step 1 and this one can still be cut; that is why the moment has to be quiet.
3. Open a new Rusterm tab, which starts the installed rush as the daemon when none runs, or start `rush --daemon --dir <runtime folder>` in the same way as before.

The old daemon does not write the list, so the commands that run at this switch are not counted. Telemetry sent while no daemon runs is lost, and a heavy command starts without a slot. From then on the handover keeps running commands.

### The upgrading marker

A heavy command that gets no gate slot, and an HTTP request that certainly did not run, look at `upgrading` in the runtime folder. A valid marker means that a switch is in progress, so they try again. Otherwise a heavy command runs at once, without a slot, and a request is left to the original program ([#61](https://github.com/chrischeng-c4/rush/issues/61)).

| Content | Written by | Valid while |
|---|---|---|
| `pid <n>` | a daemon at `prepare_upgrade`, and a candidate when it starts and finds a marker | process `n` exists |
| `handoff` | a daemon that ends after `shutdown_for_upgrade` | less than 2 seconds old |
| anything else | rush 0.8.1 and older | no extra condition |

- A marker 10 seconds old or older is never valid, whatever it says.
- Only a regular file counts. The daemon removes it on `activate`, on `cancel_upgrade`, when a candidate ends without `activate`, and when a daemon that is not a candidate starts.
- So a daemon or a candidate that was killed leaves a marker that no command waits for. A killed process that its parent has not yet reaped still counts until the 10 seconds end.
- After `shutdown_for_upgrade` no daemon runs until the candidate starts. A command cannot see whether one will come, so it waits until the `handoff` marker is 2 seconds old. A supervisor has to start the candidate within that time.

### Reproduce the CPU comparison

Run `python3 scripts/bench-daemon-v1.py OLD_RELEASE NEW_RELEASE 1000`. Each release runs four batches of 1,000 invocations of `echo hello | wc -c` in alternating order. The script uses wait4 for separate client and daemon CPU and validates event counts. `python3 scripts/bench-daemon-state.py OLD_RELEASE NEW_RELEASE` measures what the daemon costs to keep its state: CPU, logical writes, wakeups and context switches, idle and with telemetry. On the development Mac, comparing f6f95ba (/tmp/rv1-old/release/rush) with 1ea186d (/tmp/rv1-final/release/rush) yielded the following per-batch medians.

| Revision | Client CPU s | Daemon CPU s | Combined CPU s | Calls/s | p50 ms | p95 ms |
|---|---:|---:|---:|---:|---:|---:|
| f6f95ba | 2.4384 | 0.0252 | 2.4634 | 126.94 | 7.74 | 9.65 |
| 1ea186d | 2.3529 | 0.0331 | 2.3861 | 140.87 | 6.47 | 9.35 |

Combined CPU was within the 2% overhead target for this short workload. Daemon CPU rose about 8 ms per batch. Host load varies. This test does not measure a full week of history or concurrent dashboard reads.

## Names of the terminal app

Hangar is renamed to Rusterm. rush accepts both sets of variables. The [names are shared with the app](https://github.com/chrischeng-c4/rush/issues/157).

| New | Old | Meaning |
|---|---|---|
| `RUSTERM_SESSION_ID` | `HANGAR_SESSION_ID` | Session number of the tab |
| `RUSTERM_SOCKET` | `HANGAR_SOCKET` | Control socket; rush only checks that it is set |
| `RUSTERM_AGENT_BRIEF` | `HANGAR_AGENT_BRIEF` | Text for the agent |
| `RUSTERM_AGENT_CONTEXT` | `HANGAR_AGENT_CONTEXT` | `0` turns the text, settings and agent arguments off |
| `RUSTERM_CLAUDE_SETTINGS` | none | [Settings for `claude`](#settings-for-claude) |
| `RUSTERM_AGENT_ARGS` | none | [Arguments for other agents](#arguments-for-other-agents) |
| `RUSTERM_START_HOOK` | none | Tab id when a start hook gives `claude` its text ([#366](https://github.com/chrischeng-c4/rush/issues/366)) |

- The new set is used when `RUSTERM_SESSION_ID` and `RUSTERM_SOCKET` are both set and not empty. No `HANGAR_*` value is read then, also not for a missing brief or switch.
- Otherwise the old set is used, with the rules of v0.7.0. No `RUSTERM_*` value is read then.
- The text for the agent, its switch and the session of the telemetry follow the same choice. An interactive shell makes the choice for the text once, when it starts.
- The text needs a whole number as the session id. Telemetry accepts any value that is not empty.
- With the new set, the shell removes both `*_AGENT_BRIEF` variables from the environment of child programs, also when the session id is not a number.
- With the old set, it removes them only when the session id is a number and the socket is set, as v0.7.0 does. Otherwise it leaves them as they are.
- As in v0.7.0, only the start of an interactive shell removes them. `rush -c`, a script, a shim and `rush-agent` pass them on.
- The built-in text (when the app gives none) names Rusterm and `rusterm` for the new set. For the old set it is unchanged, because an old tab has only the `hangar` command.

The runtime folder of Rusterm is `~/Library/Application Support/rusterm/rush`, or `~/.rusterm/rush` when the socket path is too long. The app passes it with `--dir`, so the state is `<dir>/state`. rush has no special case for it.

### Settings for claude

Rusterm shows the cost and the context of a conversation from the status line of Claude. It puts a JSON text in `RUSTERM_CLAUDE_SETTINGS`, and an interactive rush passes it to `claude` as one `--settings` argument ([#211](https://github.com/chrischeng-c4/rush/issues/211)). rush does not read the JSON.

- It is used with the new set only. The shell reads it once, when it starts. Child programs still get it: `rusterm wt exec` starts `claude` without rush and adds the argument itself.
- The conditions are the ones of the text for the agent: standard input and output are terminals, the session id is a whole number, the switch is not `0`, and rush knows every option on the command line. `-p`, a prompt option such as `--append-system-prompt`, and an unknown option leave the command as it is.
- A command name equal to the value of `RUSTERM_CLAUDE` at the start of the shell counts as `claude`: Rusterm uses `"$RUSTERM_CLAUDE"` in a tab with a profile. The text for the agent is not added there, as before.
- A task does not prevent it, unlike the text for the agent: `claude "fix this"` gets the settings only. The task must be the only argument that is not an option or its value. An argument is a task when it has a character other than an ASCII letter, a digit, `-` or `_`. One plain word can be a command, as in `claude mcp`, so nothing is added.
- With `--settings` on the command line nothing is added: the choice of the user counts.
- An empty variable adds nothing.
- When `RUSTERM_START_HOOK` equals `RUSTERM_SESSION_ID` at the start of the shell, rush takes the start text as an empty string and adds no `--append-system-prompt`, even when `RUSTERM_AGENT_BRIEF` is absent (for example in a second interactive rush started inside the tab). `--settings` is not affected. `RUSTERM_START_HOOK` stays in the environment of child programs.

### Arguments for other agents

Rusterm passes per-agent startup arguments (such as isolation flags and start hooks for `agy` and `codex`) as a JSON object in `RUSTERM_AGENT_ARGS` ([#366](https://github.com/chrischeng-c4/rush/issues/366)). Each top-level key is a plain program name (`[a-z][a-z0-9_-]{0,31}`).

- **Read once, new set only:** `RUSTERM_AGENT_ARGS` and `RUSTERM_START_HOOK` are read once when an interactive rush starts, before profile files, only when the new `RUSTERM_*` set is active and `RUSTERM_SESSION_ID` is a whole number. Later changes in the shell have no effect. Both variables stay in the environment of child programs. `rush -c`, scripts, shims and `rush-agent` do not read them and add nothing.
- **Entry fields:** `args` (required strings), `flags` (strings), `once_flags` (optional strings: standalone flags that also appear in both `flags` and `args`; when the full parse recognizes one as a user flag anywhere on the line, including before or after a subcommand, rush omits only that flag from the injected `args` without modifying the original `argv`, while remaining `args` and `more` still follow their rules), `values` (strings: next argument, or `--name=value` for a long option), `task` (boolean, default `false`: allows one task argument with the same rule as `claude`), `more` (`{ args, unless }`: adds `more.args` after `args` unless any option value on the line, without its leading spaces, starts with one of `unless`), and `commands` (object of subcommand words `[a-z][a-z0-9_-]{0,31}`, each with optional `flags`, `values` added to the program's lists, and `words` integer `0..=8` for non-option arguments after the subcommand).
- **When rush adds them:** after alias expansion, the command is the plain program name without `/` (a shell function of that name runs first and gets nothing; a matching external command invoked inside a function gets them); stdin and stdout are terminals after pipes and redirections; `RUSTERM_SESSION_ID` is a whole number, `RUSTERM_SOCKET` is set, and `RUSTERM_AGENT_CONTEXT` is not `0` (including temporary assignments on the command); and every argument on the line is recognized (option values are non-empty and do not start with `-`; unknown options, `--`, and unrecognized words add nothing).
- **Placement and quoting:** inserted directly after the program name without a subcommand, or directly after the subcommand word with a subcommand. `RUSTERM_AGENT_ARGS` is restored from its original environment bytes and validated as UTF-8 before parsing; decoded JSON strings (including `U+10FE80..=U+10FEFF`) are passed verbatim as their UTF-8 bytes in `argv` with no shell expansion, splitting, or internal raw-byte translation, and option/value matching compares against restored UTF-8 `argv` bytes. Conservatively, if any user command argument contains raw non-UTF-8 bytes, the line is treated as unrecognized and passed through verbatim without adding arguments.
- **Limits and errors:** at most 16 KiB total, 8 programs, 16 entries in `args`, `more.args` or `once_flags` (`args` and `more.args` entries at most 4 KiB, no NUL byte; `once_flags` entries must be standalone flags present in both `flags` and `args`), 64 entries in `flags`, `values` or `more.unless` (no empty string in `unless`), 8 commands, `words` in `0..=8`. Invalid UTF-8, invalid JSON (including non-standard numbers such as leading-zero `01`), duplicate keys anywhere, invalid names, limit breaches or wrong types ignore the whole variable silently.
- **Per-program ignore:** a program that rush implements itself or guards (such as `git`, `gh`, `glab`, `rm`, `sudo`, builtins, in-process tools, shells, wrappers, `claude`), or an entry (or its `more` / `commands.<word>`) containing an unknown key, is ignored on its own without discarding other programs.

### Leaving shims out of PATH for `agy`

The macOS sandbox of `agy` 1.6.x does not allow executing Rush shims from `~/.<channel>/rush` unless the user's `~/.gemini/antigravity-cli/settings.json` allows reading both the shims folder and the real `rush` binary folder behind its symlinks ([#379](https://github.com/chrischeng-c4/rush/issues/379), matching Rusterm's rule for `wt exec`). Without those rules, `agy` picks up the `zsh` shim from `PATH` and commands fail with exit 71 (`sandbox-exec: execvp() … Operation not permitted`).

- **When it applies:** only when an interactive Rush (or a subshell forked from it) inside a new `RUSTERM_*` tab (`RUSTERM_SESSION_ID` is a whole number and `RUSTERM_SOCKET` is non-empty) starts the plain command name `agy` (after alias expansion) and `RUSH_SHIM_DIR` is non-empty. The settings file is read only when `agy` is actually being launched, and Rush never writes to it. Non-interactive paths (`rush -c`, scripts, `rush-agent`, `--agent-prefix`, shell shims) and legacy `HANGAR_*` tabs do nothing and do not read `agy`'s settings.
- **Covered forms:** `agy`, `agy --conversation=…`, `agy --settings …`, `command agy`, `exec agy`, temporary `PATH=… agy` / `SHELL=… agy`, aliases expanding to `agy`, functions invoking `agy` or `command agy`, compound commands (`if`, `for`, `eval`), pipelines and redirections (`agy | cat`, `echo x | agy`, `x=$(agy)`, `agy < /dev/null`), and subshells forked from the interactive shell (`agy &`, `(agy)`, `(cd . && agy)`, `{ agy; } | cat`, `f() { agy; }; f | cat`). Unlike `RUSTERM_AGENT_ARGS` injection, this check runs even when `RUSTERM_AGENT_ARGS` is absent or does not list `agy`, when `RUSTERM_AGENT_CONTEXT=0`, or when stdin/stdout are redirected or piped.
- **Not covered forms:** paths containing `/` (such as `/opt/homebrew/bin/agy` or `./agy`), and `agy` started indirectly through another program (such as `env agy`, `nohup agy`, `time agy` via `/usr/bin/time`, wrapper scripts, `sh -c agy`, or `xargs agy`). Rush does not implement a built-in `time` keyword (`time agy` runs external `/usr/bin/time`), nor the zsh precommand/keyword `noglob` or `coproc` (both fail with `command not found`).
- **Decision rule (same as Rusterm):** Rush follows symlinks when opening `~/.gemini/antigravity-cli/settings.json` (using `O_NONBLOCK | O_CLOEXEC` and an `fstat` regular-file check, so broken symlinks, FIFOs, and directories count as unreadable), applies duplicate JSON keys using the last value at every level (matching `serde_json`), and keeps `RUSH_SHIM_DIR` on `PATH` only when either:
  1. `permissions.allow` covers both `RUSH_SHIM_DIR` and the real folder resolved from its symlinks (`zsh`, `rush`, `sh`, `bash`) via `read_file(...)` or `write_file(...)` (absolute path without `..`, or `*`, matched on path component boundaries), and no `permissions.deny` or `permissions.ask` `read_file(...)` rule matches or conservatively covers either folder (any `*`, `?`, `[`, `~`, relative path, or `..`); or
  2. the sandbox is surely off (`enableTerminalSandbox: false`, `agentMode` present and not `"auto"`, and neither `--sandbox` nor `--mode` in the arguments before `--`).
  Passing `--settings` or `--settings=` before `--`, a missing/unreadable/non-regular/oversized/non-UTF-8 settings file, invalid JSON, or unexpected field types all count as not allowed.
- **Effect:** when not allowed, Rush removes every entry matching `RUSH_SHIM_DIR` (exact or canonical path; an empty `PATH` entry represents the current working directory only while splitting `PATH`, so it is removed when the current directory is `RUSH_SHIM_DIR` and kept in place elsewhere) from `PATH` for that single `agy` process while preserving the order of all other entries. If no `PATH` entries remain after filtering, Rush uses `/usr/bin:/bin:/usr/sbin:/sbin` instead of an empty string so child processes do not treat an empty `PATH` as the current directory and find the shims again; an empty entry that was intentionally kept outside `RUSH_SHIM_DIR` stays empty. If `SHELL` has a directory component pointing into `RUSH_SHIM_DIR`, Rush replaces it with `RUSH_LOGIN_SHELL` (when non-empty) or `/bin/zsh`; a bare `SHELL` name without a directory component (such as `SHELL=fish`) is kept as-is. Only `PATH` and `SHELL` that would already be exported (or are temporarily assigned on that command, such as `PATH=… agy` or `SHELL=… agy`) are overridden; unexported shell variables are never passed to `agy`. Rush itself, later commands, Claude Code, and Codex keep their `PATH` and `SHELL`.
- **What is lost without the two rules:** when Rush leaves its shims out of `PATH`, commands run by `agy` do not go through Rush, so Rush's deletion guard does not apply to `agy`. To keep `agy` going through Rush inside its sandbox, add both rules to `permissions.allow` in `~/.gemini/antigravity-cli/settings.json` (example with a made-up home folder):

  ```json
  "read_file(/Users/alice/.rusterm/rush/shims)",
  "read_file(/Users/alice/.rusterm/rush/bin)"
  ```

- **Differences from Rusterm:** Rush implements the rule locally with a dedicated non-recursive strict JSON parser in `src/shell/agy_shell.rs` (instead of `crate::ipc::Json` or `serde_json`) and `libc::open` (`O_RDONLY | O_NONBLOCK | O_CLOEXEC`, following symlinks, plus `fstat` regular-file check). It enforces the same 1 MiB settings file size limit, the same 128 recursion limit as `serde_json` (up to 127 open containers, without risking stack overflow), the same strict RFC 8259 syntax checks (numbers, Unicode escapes, surrogates, control characters, whitespace/BOM, and trailing content), and last-value-wins duplicate keys at every level. Remaining differences are that Rush checks the final `argv` after `#366` argument injection and honors command-scoped temporary assignments such as `PATH=… agy` and `SHELL=… agy`.

## Import the state of an old installation

```sh
rush --daemon --dir <new runtime folder> --import-state <folder>
```

`<folder>` is an old state folder (`state.json`, `state.previous.json`, `history/`) or an old runtime folder that has only `stats.json`. The daemon copies: it never writes to, renames or removes a file of the source. It may create the lock file there.

- The import happens only when the daemon has no state of its own: no `state.json`, `state.previous.json` or `legacy.json` in its state folder and no `stats.json` in its runtime folder. A damaged state of its own still stops the start.
- The source must be a real directory of this user that no other user can write to. rush follows no symbolic link in it. A file over 64 MiB is invalid.
- The daemon holds the old lock while it reads: `state.lock` for a state folder, `daemon.lock` for a runtime folder. Stop the old daemon first.
- The history files are written first and `state.json` last, which marks the import as complete. After an interruption the next start imports again and counts nothing twice: the file `importing` in the state folder marks the copied history, and a start that finds it without a state file removes all history files of that folder.
- The imported gate limit applies, unless `--gate-limit` is given. Minutes of another build keep their build id.

`status` reports the result of this start in `import`:

| Value | Meaning |
|---|---|
| `ok` | The state was imported |
| `none` | Nothing to import: the daemon has its own state, or the source folder or its files do not exist |
| `locked` | A process holds the lock of the source |
| `invalid` | A damaged file, an unknown schema, a symbolic link, another owner or a folder that others can write to |

A problem of the source is not a failed start: the daemon starts with an empty state and says it once on stderr. That is final, because the daemon then has its own state. The field is not saved in the checkpoint.

`--import-state` without a value or given twice ends with code 2. With `--state-dir`, the import goes into that folder. rush 0.7.0 and older end with code 2 on this option.

## 1. Runtime Directory & Lifecycle

Default runtime directory: `RUSH_DAEMON_DIR` (falls back to `$TMPDIR/rush-<uid>` or `/tmp/rush-<uid>`, mode `0700`).

The directory must be a real directory (not a symlink) owned by the effective user, with no group or other write permission. The daemon creates a missing directory with mode `0700` and refuses to start in any other directory. Clients check the same before they send a request, telemetry or a log line, and they accept a socket peer only when it runs as the same user. Otherwise the command runs through the original program, as when no daemon is running.

| File | Mode | Purpose |
|---|---:|---|
| `daemon.lock` | `0600` | Exclusive non-blocking `flock`; a second `rush --daemon` on the same dir exits `0` cleanly. |
| `daemon.pid` | `0600` | PID of the active daemon; removed on clean shutdown. |
| `rpc.sock` / `rpc.fifo` | `0600` | Primary `AF_UNIX SOCK_STREAM` RPC socket + Seatbelt POSIX FIFO fallback. |
| `telem.sock` / `telem.fifo` | `0600` | Primary `AF_UNIX SOCK_DGRAM` telemetry socket + Seatbelt POSIX FIFO fallback. |
| `stats.json`, `stats.next` | `0600` | Copy of the `status` reply, written at most 2 s after a change and on `SIGTERM`/`SIGINT`. The daemon writes `stats.next` and swaps the two names; `stats.next` then holds the copy before. A reader that opens `stats.json` and reads it at once gets one whole copy. One that holds it open over two writes, 2 s apart as a rule, can get a mix. |
| `debug-<sid>.log` | `0600` | Opt-in per-session redacted debug trace (max 256 KiB ring/truncation). Never created unless `set_debug` is enabled for `<sid>`. |

CLI entry points:
- `rush --daemon [--dir <path>] [--gate-limit <N>] [--import-state <folder>]`: starts the `kqueue` service; default `gate_limit = max(2, ncpu * 3 / 4)`.
- `rush stats [--dir <path>] [--json] [--reset]`: queries `status` RPC (falling back to offline `stats.json` when no daemon is running) and prints either single-line JSON or a human summary table.

## 2. Dual-Transport v1.1 (UDS Primary + Seatbelt POSIX FIFO Fallback)

Headless subagents running under macOS Seatbelt (`no-network`) receive `EPERM` on `AF_UNIX connect()` / `sendto()`, whereas POSIX FIFOs (`mkfifo`) and `kqueue` work natively.

- **Telemetry**: `rush` sends a non-blocking datagram to `telem.sock`. On `EPERM`/`EACCES`/`ENOENT`, it automatically falls back to an atomic (`<= 512`-byte `PIPE_BUF`) `\n`-terminated write to `telem.fifo` (`O_WRONLY | O_NONBLOCK | O_CLOEXEC`).
- **RPC & Gate**: Clients connect to `rpc.sock` first. On `EPERM`/`ENOENT`, they create `<dir>/reply-<pid>-<seq>.fifo` (`0600`), open it `O_RDONLY | O_NONBLOCK | O_CLOEXEC` *before* writing, write a `\n`-terminated JSON request containing `"reply":"reply-<pid>-<seq>.fifo"` to `rpc.fifo`, poll for the single-line JSON response, then close and `unlink` the reply FIFO.
- The daemon opens both `telem.fifo` and `rpc.fifo` with `O_RDWR | O_NONBLOCK | O_CLOEXEC` (preventing sticky `EOF` on `kqueue`), validates `!reply.contains('/') && !reply.contains("..")`, and unlinks all sockets and FIFOs on shutdown.

## 3. Zero-Blocking Telemetry & `EVFILT_PROC` Tracking

- `rush` emits anonymized command shapes from `src/form.rs` (never raw arguments, paths, or tokens) tagged with the session id of the [terminal app](#names-of-the-terminal-app) (default `"0"`), route (`rush_inproc`, `rush_daemon`, `rush_ext`, `fallback_zsh`, `fallback_bash`, `fallback_sh`, `blocked`), and monotonic timestamps (`CLOCK_UPTIME_RAW`).
- In-process and `wait_pid` executions emit `Start` + `End` (including `getrusage(RUSAGE_SELF)` + `RUSAGE_CHILDREN` CPU microseconds).
- For `execve` handoffs, the client sets `exec: true` or sends an `exec` upgrade event. The daemon watches the PID with `EVFILT_PROC` / `NOTE_EXIT` and samples `proc_pid_rusage` on exit. This avoids keeping a wrapper process alive. If the process exits before registration or the usage query fails, the recorded CPU value can be zero.
- All log and telemetry strings pass through `ipc::redact_secrets`, redacting `TOKEN=`, `Bearer `, `ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`, `glpat-`, and `ya29.`.

### Telemetry at shutdown

A clean stop (`SIGTERM`, `SIGINT` or `shutdown_for_upgrade`) keeps the telemetry that already reached the daemon. It removes `telem.sock` and `telem.fifo`, reads what both queues hold for at most 500 ms, then writes the checkpoint. Samples sent after the paths are gone are dropped, as when no daemon is running. Delivery stays best effort: `SIGKILL` loses unread and [unsaved](#when-the-daemon-writes) samples, and a command that is still running is then not counted. A clean stop [hands running commands to the next daemon](#running-commands-across-a-handover). The clients do not wait for a reply.

A telemetry datagram has no acknowledgement, and an RPC on another descriptor can be handled first. A test that needs a sample in `status` polls for it.

### When the daemon writes

The full checkpoint (`state.json` and its backup) grows with the number of command forms, so it is written less often than the small `stats.json` ([#351](https://github.com/chrischeng-c4/rush/issues/351)).

| File | Written |
|---|---|
| `stats.json` | At most 2 s after a change, with the fields of `status`. While the daemon runs, `top_forms` and `top_fallbacks` have 10 rows, which `rush stats` prints. A checkpoint, also the one at a stop, writes 50, as `status` returns |
| `state.json`, `state.previous.json` | At start. After a change: within 2 s when the last write for a change is 60 s or more old, otherwise when those 60 s end. Always before the daemon ends (`SIGTERM`, `SIGINT`, `shutdown_for_upgrade`), at `prepare_upgrade`, and at `reset_stats` and `clear_history` |
| `history/<day>.jsonl` | Each completed minute is appended once. A day file is removed when its whole day is more than a week old |

- `stats.json` is not synced to the disk. After a power loss it can be empty or damaged until a daemon writes it again. A restart reads `state.json`. Without any checkpoint, a damaged `stats.json` that has a `stats.next` beside it is skipped, and the daemon starts empty.
- `stats.json` is also the last source of a start without a checkpoint, and of `--import-state` from a runtime folder. The copy of a running daemon gives at most 10 forms and 10 reasons there; the counters are complete.
- Nothing is written when nothing changed, except that each minute in which the daemon runs is appended to the history.
- `state.previous.json` is the checkpoint before the current one. The daemon makes it a second name (hard link) of the old file, so its content is not written again. On a file system without hard links it is a copy.
- After `SIGKILL`, a crash or a power loss, the counters and the current minute can be up to about 62 s old: the 60 s between two checkpoints and the 2 s delay. Completed minutes that are already in `history/` stay.
- When a history file and the `current` minute of `state.json` hold the same minute, the one with more calls counts. If a file has two lines for one minute, the later line counts. A damaged line, such as a part of an append that did not finish, is skipped.
- rush 0.9.1 and older let `current` count over the file. After a `SIGKILL` of a newer daemon and a downgrade, the history of one minute can lose its later calls.
- A checkpoint that cannot be written (a full disk) leaves the files as they were, sets `state_ok` to `false` and is tried again after 2 s.
- The daemon sleeps until the next of these: a message, the end of a watched process, a signal, a due write, the next minute, or a deadline (a slow reader, `prepare_upgrade`, a candidate). While a command without `execve` is open, it looks every 2 s for a killed process (for a command that was taken over, also for a pid that another process has now).

### The limit of command forms

The daemon keeps at most 2,000 pairs of form and route. When there are more, it merges the pairs with the smallest counts into one row per route, with the form `(other)`, until 1,800 are left. The row adds their `count`, `total_cpu_us` and `total_wall_us` and keeps the largest `max_wall_us`, so the sums over all rows do not change. The `(other)` rows are not merged away and do not count towards the limit. A form that was merged and comes back starts again from zero. A checkpoint of an older version with more forms is merged in the same way when it is read. The schema is unchanged, and an older rush reads `(other)` as one more form.

### Why native git left a command to git

When native git gives a command to the official git, the client sends one more datagram: `{"ev":"git","command":"status","reason":"config-include"}`. `rush stats` lists the counts, and `status` returns them as `git_fallbacks` (`[{command, reason, count}]`). They are saved with the cumulative counters and cleared by `--reset`. They stay on this machine.

- Both values come from fixed lists in [`src/git/fallback.rs`](../src/git/fallback.rs). A word that is not in the list, such as an alias, is `other`; no subcommand is `none`. Arguments, paths, refs and repository names are never sent.
- A command that rush runs itself sends nothing more. Without a daemon, or when the send fails, the command runs as before.
- Only the first reason that stops rush is counted. A repository with `include` and `filter` settings counts as `config-include`, so to remove one reason can make another one appear.
- Counted is that native git gave up. If there is then no `git` to run, the command is counted too. A script that rush runs is counted as well.
- Not counted, because native git is never asked: a command in the interactive shell, `command git` (except as the only command of `$( )`, without `set -u` or `set -x`), `exec git`, and a `git` that another program starts, such as another shell, `env`, `xargs`, `find -exec`, `time`, `timeout` or `nohup`. The same for a command with an argument that has a byte that is not UTF-8. The same for a `git` at a path that rush does not take over. Strict mode (`RUSH_TOOL_STRICT`) runs no git and is not counted.
- There is no time window. For a rate, compare two readings and check for a reset between them.

| Reason | Meaning |
|---|---|
| `paused` | A native write that is off until it is fixed ([epic #193](https://github.com/chrischeng-c4/rush/issues/193)) |
| `command` | Rush has no native form of the subcommand |
| `substitution` | A write that rush does not run inside a command substitution with one command, except in strict mode ([014](issues/014-git-read-commands.md)) |
| `global-option` | An option before the subcommand, such as `-c` |
| `arguments` | An option or argument that the native form does not take, including most revisions that it does not resolve |
| `state` | The content or state of the repository, or an argument that can be checked only against it, such as a start point or a remote |
| `terminal` | The output is a terminal |
| `no-repository`, `repository` | Not in a repository; a repository layout that rush does not read |
| `bare`, `hook`, `attributes` | A command that a bare repository does not have in rush, or `core.bare` in the settings of a `.git`; a hook (file or `hook.*` setting) that git must run; a `.gitattributes` rule that can change the result |
| `mailmap` | `log` or `show` would print a name that `.mailmap` can change, or git cannot read `.mailmap` ([014](issues/014-git-read-commands.md)) |
| `git-env`, `external-env` | An environment variable of git that rush does not know; a relative `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM`, `XDG_CONFIG_HOME` or `HOME`; a command after `unset` of one of these, of `GIT_CONFIG_NOSYSTEM` or of `PWD`; `RUSH_EXTERNAL=1` |
| `bytes` | The working directory or an exported variable has a byte that is not UTF-8 ([029](issues/029-non-utf8-bytes.md)) |
| `config-*` | A setting: `include` (an `include` or `includeIf` that rush does not expand itself; see [014](issues/014-git-read-commands.md#include-與-includeif198)), `fsmonitor`, `diff-external`, `show-signature`, `quote-path`, `extensions`, `diff`, `status`, `log`, `mailmap` (`mailmap.file` or `mailmap.blob`), `grep`, `branch-sort`, `column`, `hooks-path`, `filter`, `crlf`, `attributes`, `excludes`, `stat`, `file-mode`, `abbrev`, `color`, `commit` (`commit.*`, the comment character, or an `i18n.*` encoding), `worktree` (`worktree.useRelativePaths`), `shared`, `push` (`protocol.*.allow`, `safe.bareRepository`, two upstreams of the branch, a `remote./` setting, a `.git/remotes` or `.git/branches` file, or a setting of the remote for its reflog, its `core.worktree`, `receive.*` or `transfer.*`), `core-worktree` (`core.worktree` is not the folder of the `.git`; see [014](issues/014-git-read-commands.md)); `config-file` is a file that rush cannot read or parse as git does (a `url` without a value, a CR inside a line), or one with a byte that is not UTF-8 ([029](issues/029-non-utf8-bytes.md)); `value` is a boolean, a number, a fixed word or a color that git may not accept, a string setting without `=`, or `diff.orderFile` ([014](issues/014-git-read-commands.md), [#290](https://github.com/chrischeng-c4/rush/issues/290)) |
| `panic` | A fault in native git |

### Records of one tool request

Claude Code starts one tool request through several shells, and each start of rush is one record. So `total_calls`, M1 and M2 count starts of rush, not requests ([#262](https://github.com/chrischeng-c4/rush/issues/262)). The client marks the start event with the part that the process has in the request, in the field `layer`:

| `layer` | Process | Record |
|---|---|---|
| `request` | `rush-agent`, or a `zsh` or `bash` shim when `CLAUDE_CODE_SHELL_PREFIX` does not name rush, that gets the command of a tool request. Also the shim that `rush-agent` hands it to when no outer shell set the bypass: same PID, so still one request | One for each request |
| `outer` | The `zsh`, `bash` or `sh` shim that only starts `rush-agent`. It restores the working directory. The `zsh` shim always gives it to the login shell. The `bash` and `sh` shims do so when [the whole text is known](issues/020-claude-prefix-fallbacks.md#2026-12-24外層是-bash-或-sh284), and look at any other text with their usual rules | At most one for each request |
| `bypass` | A shim that sees `RUSH_SHIM_BYPASS=1`. Mostly the second half of a fallback, when `SHELL` is the shim | None, or one or more |
| absent | All other starts: a hook, the status line, a script, a shim that a tool starts, and every client before this field | |

`status` and each window of `history` return the counts as `requests`:

```json
{"total":10,"rush_inproc":2,"rush_daemon":0,"rush_ext":6,"blocked":1,"fallback":1,"m1":90.0,"m2":20.0,"outer":10,"bypass":1}
```

- `total` is the sum of the five fields after it. `m1` and `m2` are the same shares as M1 and M2, but of `total`. `outer` and `bypass` are not in `total`. The login shell of the outer layer still starts for a request that counts as `rush_ext`.
- The object is absent when the window has no record with a layer, for example with an old client or an old daemon. `rush stats` then shows `requests: N/A`. An old client is never counted as a request, so in a mixed period the shares are those of the new clients only.
- M1, M2 and all other fields are as before. They still count every record.
- A request that replaces itself keeps its PID. If a second record with `request` arrives for a PID whose first one is still open, the last one counts. A forked child, such as a subshell, sends no layer. The child that runs the request for `RUSH_AGENT_COMPARE=1` does.
- When the guard stops the outer shell, the prefix never starts, so that record is a `blocked` request and not an `outer` one.
- Two setups that Claude Code and Rusterm do not make count a request twice: a prefix that is another program and starts `rush-agent` as a child, and `RUSH_AGENT_COMPARE=1` without an outer shell while `SHELL` is the shim.
- The field has one of three fixed names. The daemon ignores any other value. No command, path or argument is added.
- The reason of the outer record of the `zsh` shim is `the outer shell of a tool request`. Before, it was `the form of the invocation is not known`. That one now means a form that rush cannot read, or an outer shell whose prefix is not rush.

### Interpreting CPU and route counters

Use these counters to find work worth measuring under the [P0 agent performance policy](performance.md). Compare deltas over the same interval and check for daemon restarts or counter resets.

- `total_calls` counts finalized Rush invocations. If another start arrives for the same PID, `record_start` finalizes the previous entry with zero CPU. A [single Claude request](issues/020-claude-prefix-fallbacks.md) can therefore produce three fallback entries while executing its command once; [`requests`](#records-of-one-tool-request) counts it once. Session counters advance at start, so their sum can include calls still in progress.
- `total_cpu_us` can include work done by child processes or the program that replaced Rush. It cannot isolate shell overhead. `total_wall_us` sums overlapping durations and can exceed the elapsed observation time.
- `estimated_saved_cpu_us` uses fixed allowances per route in [`finalize_cmd`](../src/daemon.rs). Validate savings by measuring the same workload before and after a change. Include daemon CPU when work moves into the service.
- Both daemon coverage percentages use `total_calls` as the denominator. M1 includes `rush_inproc`, `rush_daemon`, `rush_ext` and `blocked`. M2 includes `rush_inproc` and `rush_daemon`. The [roadmap](roadmap.md) also reports coverage over eligible command forms, which excludes some external tools.
- Prioritize shell fallbacks. A direct call to Git or jq is a valid outcome. A `rush_ext` entry alone cannot identify every stage or child in a pipeline. To report how many requests completed without a shell, use [`requests`](#records-of-one-tool-request), not M1.

### RPC Schema (`rpc.sock` / `rpc.fifo`)

- `{"op":"status"}` returns single-line JSON. The original fields are listed below. Protocol 2 adds build, state_ok, legacy, candidate, upgrading, active_commands and http_pending.
  `ok`, `daemon_pid`, `uptime_secs`, `total_calls`, `rush_inproc_calls`, `rush_daemon_calls`, `rush_ext_calls`, `fallback_zsh_calls`, `fallback_bash_calls`, `fallback_sh_calls`, `blocked_calls`, `m1_no_shell_pct`, `m2_inproc_pct`, `total_cpu_us`, `total_wall_us`, `estimated_saved_cpu_us`, `gate_limit`, `gate_active`, `gate_queued`, `total_gate_wait_us`, `sessions` (`[{id, active_cmds, total_calls, debug_trace}]`), `top_forms` (`[{form, count, route, total_cpu_us, total_wall_us, max_wall_us}]`), `top_fallbacks` (`[{reason, count}]`), [`git_fallbacks`](#why-native-git-left-a-command-to-git), `forge_fallbacks` (see [No login](#5-dlopen-libcurl-http2-pooled-gh-read-subset-issues-012--013)), and [`requests`](#records-of-one-tool-request) when there are any.
  A daemon that was started with `--import-state` also reports [`import`](#import-the-state-of-an-old-installation). Without the option the field is absent. Clients ignore unknown fields.
- Control RPCs:
  - `{"op":"set_gate","limit":<N>}` — adjusts `gate_limit` live and drains queued waiters.
  - `{"op":"set_debug","session_id":"<id>","enabled":<bool>}` — toggles per-session `debug-<id>.log`.
  - `{"op":"reset_stats"}` — clears cumulative counters and writes the checkpoint and `stats.json`.
  - `{"op":"gate_acquire","pid":<pid>,"session_id":"<id>","tool":"<name>","weight":1,"group":"<id>","join":"<id>","lease":<n>}` / `{"op":"gate_release","pid":<pid>,"lease":<n>}` (`group`, `join`, and `lease` are optional for backward compatibility; replies include `"group":true` and `"active_group":"<id>"` when bound to a group).
  - `{"op":"gh_read",...}` — dispatched to a 4-worker thread pool so HTTP I/O never blocks `kqueue`.

## 4. Deadlock-Free Heavy-Command Concurrency Gate

Gated non-interactive tools: `cargo`, `rustc`, `tsc`, `pytest`, `xcodebuild`, `swift`, `go` (`build`/`test`), and `npm`/`pnpm`/`yarn`/`bun` (`run`/`test`/`build`).

- **Bypass, Live Lease Verification & Fail-Open**:
  - Immediately bypassed if interactive (`isatty(0) && isatty(1)`), if `RUSH_GATE_HELD=1` is set manually without `RUSH_GATE_GROUP`, or if the daemon is unreachable.
  - When Rush acquires a gate slot against a daemon that reports `"group":true`, it binds the slot to a unique group token `<id>` and exports `RUSH_GATE_GROUP=j:<id>` (join-only) alongside `RUSH_GATE_HELD=1` on the heavy command. When a descendant `rush` sees `RUSH_GATE_GROUP`, it does **not** blindly bypass on `RUSH_GATE_HELD=1`; instead it sends `"join":"<id>"` in `gate_acquire`. If `<id>` is still actively held in the daemon, the daemon immediately admits the descendant as a co-holder of that same slot (`gate_active` unchanged). Once all holders of `<id>` exit and release the slot, `<id>` is removed from the daemon's active group table; any orphaned background child (from either a pipeline stage or a single heavy command) that later runs a gated tool finds `<id>` inactive and queues normally behind `gate_limit` instead of bypassing the concurrency limit.
  - **Cross-version compatibility (rolling upgrades)**:
    - **Both sides must be upgraded for full pipeline guarantees**: preventing circular waits across multiple gated stages in one pipeline and keeping the gate slot held until the entire pipeline finishes (including over `rpc.fifo`) require **both** the client and the daemon to support gate groups (`"group":true`).
    - *New client against an older daemon* (omitting `"group":true`): when a pipeline pre-acquire receives a reply without `"group":true`, the parent immediately releases that probe slot, skips `pipe_gate_depth` and `RUSH_GATE_GROUP` propagation, and falls back to the pre-upgrade per-stage behavior (with no wait timeout); when a single heavy command acquires a slot from an older daemon, Rush exports `RUSH_GATE_HELD=1` and clears any inherited `RUSH_GATE_GROUP`. Single-heavy-stage pipelines (including nested shells) continue to complete without deadlocking, while multi-heavy-stage pipelines and slot retention across stages behave the same as before the upgrade until the daemon is replaced.
    - *Older client against a new daemon*: `gate_acquire` without `group`/`join`/`lease` allocates a standalone ungrouped slot (FIFO lease `0`), `gate_release` without `lease` releases all leases for that PID, and older clients ignore the extra `"group":true` reply field. Multi-heavy-stage pipeline sharing and per-lease FIFO retention do not apply to older clients; behavior matches pre-upgrade Rush until the client is upgraded.
    - *When the running daemon switches to the new version*: clients do not replace a running daemon on their own. Under a supervisor (such as Rusterm), detection of a `build_id` mismatch triggers `prepare_upgrade` → `shutdown_for_upgrade` → `--candidate` → `activate`. A daemon of 0.9.2 or newer accepts `prepare_upgrade` as soon as no gate slot is active or queued and no daemon HTTP request (`gh`/`glab`/`gcloud`/`gws`/`kubectl`) is in flight (ordinary running commands do not delay it). A daemon of 0.9.1 or older waits until no command has run for 10 seconds unless replaced manually per [The first switch from 0.9.1 or older](#the-first-switch-from-091-or-older). A standalone daemon started without a supervisor switches only when restarted.
- **Pipelines (Shared Group Slot per Pipeline, [#59](https://github.com/chrischeng-c4/rush/issues/59))**:
  - The pipeline guarantees below apply when both the client and `rush --daemon` support gate groups (`"group":true`); see [Cross-version compatibility](#4-deadlock-free-heavy-command-concurrency-gate) above for mixed-version windows during upgrades.
  - Stages in the same pipeline can block on each other through pipes, so letting each stage acquire an independent gate slot causes a circular wait whenever `gate_limit` is smaller than the number of gated stages. Over `rpc.fifo`, stages launched by the same parent PID also need per-lease tracking (`lease`) so dropping one stage's guard does not release another stage's active lease.
  - **Design comparison for dynamic and opaque pipelines** (`cmd=cargo; $cmd emit | $cmd consume`, `rush -c "$s" | rush -c "$t"`, or external wrapper scripts):
    1. *Static AST pre-acquire only*: handles literal pipelines and wrapper prefixes (`command`, `env`, `nice`, `nohup`, `time`, `exec`, `timeout`, etc.), but cannot determine dynamic variable commands or non-literal `-c` scripts without pessimistically gating every dynamic pipeline (which would force lightweight pipelines such as `cmd=echo; $cmd hi | wc -c` to perform daemon RPCs and queue).
    2. *Parent-side local coordinator*: having the parent shell serve gate requests over a private pipe/socket while waiting on stages would require an event loop inside every shell invocation and inherited non-`CLOEXEC` descriptors across arbitrary `execve` boundaries (such as `/bin/sh` or `rush -c`).
    3. *Wait timeout / fail-open*: stalls pipelines for the timeout duration and violates `gate_limit` under real contention.
    4. *Daemon-tracked pipeline gate groups + static wrapper recognition (chosen)*: all gated stages already contact the same `rush --daemon`. Before launching a non-fused non-interactive pipeline (`cmds.len() >= 2`), Rush performs a zero-allocation in-memory AST scan (recognizing direct heavy commands, wrapper prefixes such as `command`/`env`/`nice`/`nohup`/`time`/`exec`/`timeout`/`caffeinate`/`stdbuf`/`setsid`/`noglob`/`nocorrect`/`arch`, compound commands, shell functions with cycle protection, command substitutions, and literal `-c` scripts).
       - Fully fused in-process pipelines (`plan_group` covering every stage) return immediately without scanning or touching the gate.
       - Against a daemon reporting `"group":true`, if the static scan finds a heavy command and this shell does not already hold a pipeline lease, the parent acquires **one** slot under group `<id>`, holds it for the full duration of `run_pipe_groups`, and exports `RUSH_GATE_GROUP=j:<id>` to stages. `RUSH_GATE_HELD=1` is exported **only** to heavy commands, never to non-heavy stages (such as `/bin/sh` or `cat`).
       - If the static scan finds no heavy command (including dynamic `$cmd` or `rush -c "$s"` pipelines), Rush performs **no** daemon RPC upfront and never queues lightweight pipelines. Instead, when a daemon directory is active, `run_pipe_groups` attaches a local cooperative pipeline token `RUSH_GATE_GROUP=p:<id>` (preserving any inherited ancestor `j:<anc>` as `p:<id>,<anc>`) to spawned stages. Lightweight stages never contact the daemon. If two or more stages turn out to run gated tools at runtime, the first acquires one slot for group `<id>` and later stages sending `"group":"<id>"` immediately join that active group without consuming another slot; if multiple stages of the same pipeline queue while another pipeline holds the gate, `drain_gate_queue` wakes all queued waiters of `<id>` (across both UDS and FIFO) together when `<id>` receives its slot.
       - Background jobs forked inside a pipeline (`&`) reset `pipe_gate_depth` and demote any cooperative `p:<id>` token to join-only `j:<id>`, so a background job that outlives its pipeline cannot reuse the pipeline's released slot.
  - Separate pipelines and background pipelines (`a | b &`) receive distinct group tokens and still acquire their own slot, so `gate_limit` continues to bound concurrency across pipelines.
  - Single gated commands never enter `run_pipe`, and ungated pipelines perform zero daemon RPCs and never wait on the gate.
- **`SIGKILL`-Proof Release**:
  - When holding a slot, `rush` exports `RUSH_GATE_HELD=1` (plus `RUSH_GATE_GROUP=j:<id>` when supported) to the heavy child and skips tail-`execve` so it holds the lease until `wait_pid` completes.
  - Over `rpc.sock`, the client holds an `FD_CLOEXEC` socket; `SIGKILL` closes the fd and `rush --daemon` decrements the group's active holder count on `EV_EOF`, releasing the slot when the last holder of the group exits.
  - Over `rpc.fifo`, `rush --daemon` registers `kqueue(EVFILT_PROC, EV_ADD | EV_ONESHOT, NOTE_EXIT)` on the holder PID and tracks individual `(pid, lease)` entries; normal exit sends `gate_release` for that specific `lease`, while `SIGKILL` triggers `NOTE_EXIT` to release all leases of that PID and wake the next queued waiter.

## 5. `dlopen` `libcurl` HTTP/2 Pooled `gh` Read Subset (Issues 012 & 013)

- **Planned change for native `gh` / `glab`** ([026](issues/026-gh-glab-native.md)): the client process will also load `libcurl` for login, transfers, long-running commands or when the daemon is unavailable, and login and OAuth refresh will write the credential stores shared with the original tools. The daemon's token cache stays in RAM only.
- **Dynamic Loading (D4)**: `src/curl_ffi.rs` loads `/usr/lib/libcurl.4.dylib` via `libc::dlopen(..., RTLD_LAZY | RTLD_LOCAL)` strictly inside `rush --daemon`'s 4-worker `GhPool`. Each worker maintains a persistent `curl_multi` handle (`CURLMOPT_PIPELINING = CURLPIPE_MULTIPLEX`, `CURLOPT_HTTP_VERSION = CURL_HTTP_VERSION_2TLS`, `CURLOPT_PIPEWAIT = 1`) inheriting macOS system CA certificates and proxy settings.
- **Auth (D5)**: Follows gh's token rules. github.com uses the caller's `GH_TOKEN`/`GITHUB_TOKEN`; any other host uses only `GH_ENTERPRISE_TOKEN`/`GITHUB_ENTERPRISE_TOKEN`. Without an environment token the client sends its gh config directory (`GH_CONFIG_DIR`, `$XDG_CONFIG_HOME/gh` or `~/.config/gh`, made absolute against the caller's working directory), and the daemon runs `gh auth token --hostname <host>` with that directory and without token variables of its own. The token is cached strictly in daemon RAM (never disk, logs, traces, or errors), keyed by config directory, host, [the program](#which-program-the-daemon-runs-for-a-login) and the modification time of `hosts.yml` (not cached when `hosts.yml` is missing), for at most 10 minutes and 32 entries. glab tokens from the caller's `config.yml` or `glab auth status` (run with the caller's `GLAB_CONFIG_DIR` and without the daemon's token variables) use the same limits, keyed by the program and the modification time of `config.yml`.
- **Hosts**: The repository host from `-R`, `GH_REPO` or the `origin` remote must equal `GH_HOST` (default github.com); otherwise, and for GHE.com tenancy hosts, the command goes to real `gh`. `glab` likewise runs natively only for a known host: with `GITLAB_HOST` set, only that host; otherwise gitlab.com or a host listed in the glab `config.yml`.
- **Origins and redirects**: An absolute URL endpoint or a `Link: rel="next"` URL is used only on the API origin (scheme, host, port); otherwise the command goes to the real tool. libcurl does not follow redirects; rush follows up to 10 with Go's method rules, sends no credentials or caller headers to another origin, and never sends a write to another origin; such a write goes to the real tool when nothing was written yet.
- **Which `gh` / `glab` runs**: `rush` answers a command itself only when the caller's `PATH` gives a file in a standard directory that is not a `#!` script, or when no directory of `PATH` has the name. The `PATH` is the one of the command: a value changed or exported in the shell, or a temporary `PATH=... gh` (of two, the last one). Otherwise `rush` starts the resolved program, before it sends a request, asks the daemon or reads a token.

  | Case | Who runs |
  |---|---|
  | The name resolves to a file in a standard directory (the list of the Google CLIs: `/usr/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, the Cloud SDK `bin` directories) that does not start with `#!` | `rush` |
  | A bare name that no directory of `PATH` has | `rush` |
  | The name resolves to a file in another directory (also through `PATH=... gh` or `hash`) | That file |
  | A path with `/` to a file in a standard directory that does not start with `#!` | `rush` |
  | A path with `/` to any other file, or to no file | That path |
  | A file in a standard directory that starts with `#!` (a wrapper script) | That file |
  | A shell function or alias with the name | As before: before the lookup |

  `rush` does not know whether a file is the program of GitHub or GitLab: a compiled wrapper in a standard directory looks the same, and `rush` answers in its place. The guard checks the command before this decision, with the same result for both. When the program is in a standard directory, `rush` reads its first two bytes, also for a form that it then leaves to the program; not when stdout is a terminal or with `RUSH_EXTERNAL=1`.
- <a id="which-program-the-daemon-runs-for-a-login"></a>**Which program the daemon runs for a login** ([#341](https://github.com/chrischeng-c4/rush/issues/341)): a daemon can have a much shorter `PATH` than its callers. One that an app starts may have only `/usr/bin:/bin:/usr/sbin:/sbin`, without the directory of Homebrew. So when a request has no token from the environment, the client adds `program`: the absolute path of the `gh` or `glab` that it found and checked in the step above. The daemon checks it again before it starts it: the file name is `gh` (or `glab`), the directory is a standard one (the same list, without the directory below `HOME`), and it is a file that does not start with `#!`.

  | Request | The daemon runs |
  |---|---|
  | `program` passes the check | That file |
  | `program` fails the check | Nothing: there is no login from a program. It does not look in its own `PATH` instead |
  | No `program`: an older client, or no directory of the caller's `PATH` has the name | `gh` / `glab` from the `PATH` of the daemon, as before |

  An older daemon ignores the field, so both mixes of versions behave as before; `protocol_version` is the same. A token in the `config.yml` of `glab` is read from the file and needs no program. `gh` and `glab` start `/usr/bin/security` for the keychain by its full path, so the short `PATH` does not matter to them.
- **No login** ([#341](https://github.com/chrischeng-c4/rush/issues/341)): when the daemon finds no token for a request, its reply says `{"fallback":true,"reason":"login"}`, the original program runs, and the client sends `{"ev":"forge","command":"gh","reason":"login"}` (or `glab`). `rush stats` lists the counts under `gh / glab left to the original`, and `status` returns them as `forge_fallbacks` (`[{command, reason, count}]`). They are saved and cleared with the cumulative counters and stay on this machine. Both values are fixed words; no argument, path or token is sent. A client or a daemon of an older version counts nothing.
- **Proven Non-TTY Read Subset (`src/gh.rs`)**:
  - `gh api <path>` (GET only; `--paginate` via `Link: rel="next"`; rejects `-f`/`-F`/`--input`/non-GET `-X`; allows `graphql` only when confirmed read-only `query`, rejecting `mutation`/`subscription`).
  - `--json <fields>` forms of `gh issue view`, `gh issue list` (filtering out PRs), `gh pr view`, `gh pr list`, `gh pr checks`, and `gh pr diff`.
  - Supports `RUSH_GH_API_BASE` in the daemon for localhost mock-server testing.
  - TTY stdout, an unrecognized flag or `--template` stays with real `gh`. A GraphQL document with a `mutation` definition is not a read, whatever definition comes first.

### A native read is complete or it is not answered

A `gh` / `glab` read that `rush` answers with status 0 holds everything the command asked for. Otherwise `rush` runs the original program (nothing was printed yet, and a read may run again), or the command fails with a nonzero status when a request failed.

| Command | Native read | Left to the original program |
|---|---|---|
| `gh api`, `glab api` | One page as it is. `--paginate` follows every page. | More than 50 pages, output over 16 MiB, a next page on another origin |
| `gh issue list` | Pages of 100 until `--limit` items that are not pull requests, or the last page | More than 20 pages, `--limit` below 1 |
| `gh pr list` | Pages until `--limit` items; `--state merged` skips closed pull requests | More than 20 pages, `--limit` below 1, `--json additions,deletions,changedFiles` |
| `gh pr checks` | Check runs and commit statuses, every page (20 at most each) | No checks, two check runs with one name, fewer entries than `total_count`, 403 on the commit status, fields `event` / `workflow` |
| `gh issue view`, `gh pr view` | One object | Fields that rush does not project, among them `comments`, `files` and `reviews` |
| `gh pr diff` | The diff GitHub returns; GitHub refuses one that is too large with an error | |
| `glab mr list`, `glab issue list` | One page, at most 100 items, as `glab` reads it (GitLab caps `per_page`) | |
| `glab mr view`, `glab issue view` | One object | |

Every reply over 16 MiB is replaced by the fallback. A page that fails after the first one fails the command and prints no partial list. The client waits 35 s; after that it runs the original program, also while the daemon is still reading pages, which stops at the page limits above.

`gh pr checks --json` exits 0 for failed and pending checks, as `gh` does; the result is in `bucket` (`pass`, `fail`, `pending`, `skipping`, `cancel`). `gh` keeps one check run per name, workflow and event. The REST API names neither the workflow nor the event, so equal names go to `gh`.

### GraphQL errors in a successful response

As `gh api` does (checked against `gh` 2.72.0, `pkg/cmd/api/api.go`), `rush` reads the body of a successful response when the endpoint argument is exactly `graphql` and the `Content-Type` is JSON. Only the top-level `message` and `errors` count:

| Body | Result |
|---|---|
| `errors` is a non-empty string | `gh: <errors>`, or `gh: <errors> (<message>)`; status 1 |
| `message` is a non-empty string | `gh: <message> (HTTP <status>)`; status 1 |
| `errors` is an array | The `message` of each object and each string element, one per line, after `gh: `; status 1 when that text is not empty. An object without `message` repeats the one before it, as `gh` does |
| Anything else (`[]`, `null`, an object, `errors` only inside `data` or a string) | Status 0 |

With status 1 the body is still written to stdout as received (not with `--silent`), and `--jq` is not applied. Queries and mutations follow the same rule, and neither is sent again or handed to the external `gh`. For a mutation the daemon adds the `the write may already have happened` line (see below): GraphQL can apply a part of a mutation and report an error for the rest. `gh` prints no such line. `rush` does not use the absence of `data` to prove that nothing was written.

A body that `rush` cannot read (not JSON, not an object or `null`, a `message` that is not a string) gives status 1 and no stdout, as `gh` does; the error text is from `rush`. The endpoint `/graphql` is not checked, as in `gh`: status 0 also with `errors`. REST responses are not read. The check is one scan of the body in the daemon; the client does no extra work.

### A write is successful only when the reply confirms it

`gh pr merge --auto` sends the `enablePullRequestAutoMerge` mutation. It exits 0 only for HTTP 200 with no `errors` and with `data.enablePullRequestAutoMerge.pullRequest.number`. Checked against `gh` 2.72.0 (`pkg/cmd/pr/merge/http.go`, `cli/shurcooL-graphql` v0.0.4):

| Reply | `gh` stderr, status | `rush` stderr, status |
|---|---|---|
| Confirmed | empty, 0 | the same |
| `errors` with one or more entries, with or without `data` | `GraphQL: m1 (a.0.b), m2`, 1 | the same line (the path in brackets when there is one) |
| Empty, cut off, not JSON, `errors` of another shape | a Go decode error, 1 | `rush: cannot read the GraphQL response: …`, 1 |
| `null`, `{}`, no or `null` result, text after the JSON | empty, **0** | `rush: auto-merge was not confirmed …`, 1 |
| Another 2xx or 3xx status | `non-200 OK status code: …`, 1 | `rush: auto-merge was not confirmed: HTTP <status>`, 1 |

stdout is empty in every row. `rush` differs on purpose for a reply without a result: status 0 must mean that auto-merge is on. After a 2xx reply, each failure also has the `the write may already have happened` line.

The same rule covers the other writes whose output comes from the reply. `gh issue comment`, `gh issue create` and `gh pr create` need `html_url`; a direct `gh pr merge` needs `"merged": true`, and without it the head branch is not deleted. The status is then 1 and stderr is `rush: the write was not confirmed …`.

Known differences from `gh pr merge --auto`: for a pull request that can be merged now (`CLEAN`, `HAS_HOOKS`, `UNSTABLE`), `gh` merges it directly and `-d` deletes the branch; `rush` still asks for auto-merge. `gh` also sends nothing for a merged pull request, and has its own path for a merge queue.

### A `gh` / `glab` write runs at most once

The write operations are `gh_write` (`gh issue comment|create|edit|close`, `gh pr create|merge`, `gh api` with a method other than `GET`, also when `-f`, `-F` or `--input` implies `POST`, and GraphQL mutations) and `glab_write` (`glab mr create|merge`, `glab issue create|close|note`, `glab api` with a method other than `GET`, also when implied).

`rush` runs the original program only when the write was certainly not sent: it cannot reach the daemon, the request is not written in full, or the daemon answers that it did not run it (`fallback`, or `ok:false` from an old, busy or upgrading daemon). Reads keep falling back after any daemon failure.

After the request left, a timeout (35 s), an empty, incomplete or unrecognized reply is an error with exit status 1:

```text
rush: no complete reply from rush --daemon (<reason>)
rush: the write may already have happened; check the result before you retry
```

In the daemon, the second line is added to the error of a write command when one of its writes may have taken effect: the request failed after it started, the API answered 2xx, 303 or 5xx to one of the writes, then the command failed. A first write refused with a 4xx carries no such line. A request other than `GET` of a write command uses a new connection, because libcurl sends a request again when a reused connection closes without an answer. The daemon does not retry a write.

The line is cautious. It also appears when the daemon could not connect to the API at all.

## 6. Google CLI reads (Issues 017 and 022)

The macOS pool accepts `gcloud_read` (including the Cloud SDK gsutil adapter), `gws_read` and `kubectl_read` over the socket and FIFO. Supported reads return the existing `ok`, `fallback`, `exit_code`, `stdout` and `stderr` fields. An old daemon can decline a new operation. `gws_read` carries a URL, an optional access token and quota project; the daemon sends it only to `https://*.googleapis.com` without following redirects, and returns the HTTP status in `exit_code`, the body in `stdout` and the content type in `stderr`. An incomplete reply after dispatch is a failure. The client suppresses automatic replay in that case. Clients verify the socket peer UID for every request. The request and reply FIFO descriptors must be private pipes owned by the caller. Google requests larger than the FIFO's atomic write limit require the socket. Replies remain limited to 16 MiB. Filtered project queries use the distinct `projects_filtered` operation, so a prior daemon cannot silently discard the filter. Resource Manager and IAM page sizes follow the remaining limit. Compute keeps the requested page size separate from its match limit. The gsutil adapter requests metadata before fetching binary media in blocks of at most 1 MiB. It pins the generation, verifies each range, and checks the full-object CRC32C before releasing the last block. A slow consumer blocks the client between RPCs.

- The Google adapters use each invocation’s `RUSH_DAEMON_DIR` and `TMPDIR` overrides. When either the caller or daemon configures HTTP proxies or custom certificate stores through the environment, network operations stay with the original CLI.
- Credentials stay out of statistics. `rush_daemon_auth` identifies reads that used a credential helper and contributes to the existing `rush_daemon_calls` aggregate. The ordinary cached and environment-token route is `rush_daemon`.
- **Native `gcloud` credentials ([#345](https://github.com/chrischeng-c4/rush/issues/345), [#393](https://github.com/chrischeng-c4/rush/issues/393))**: When `credentials.db` exists in the caller's `config_dir`, the daemon reads and refreshes the account's OAuth/service-account token directly via Rush's own `gcloud::store` (`dlopen` `libsqlite3`) and `gcloud::token` without spawning `gcloud` — so reads keep working even when the daemon's `PATH` contains only system directories or when `gcloud` is not installed. `auth_invalidate` evicts the daemon's RAM cache for a `config_dir` immediately after `auth revoke` or `auth activate-service-account`. When no native credential and no helper token are available, the daemon replies `{"ok":true,"fallback":true,"reason":"login"}` and the client records `{"ev":"forge","command":"gcloud","reason":"login"}` in `forge_fallbacks` (fixed strings only, never secrets or paths). When no daemon is reachable, the client executes the same read in-process if no external `gcloud` is installed.
- Cloud SDK tokens have a 15-minute RAM lifetime. Concurrent misses for a profile share the refresh. A rejected cached value may be refreshed once. Explicit caller tokens are never cached.
- Workspace reads check the selected service, API version and GET template. Public Discovery lookups have no authorization header. The CLI disk cache and the daemon's private Discovery cache have a 24-hour lifetime. The client requests one page per RPC for `--page-all` and stops on interrupted output or repeated page tokens. Model Armor and unsupported credential settings use the original CLI.
- Kubernetes uses the selected context. API discovery confirms the resource group, namespace scope and verb. Inline CA certificates use a private curl connection pool. A recognized noninteractive GKE exec credential can be obtained by the calling client. Other exec programs remain with kubectl. Additional reads use the same origin and credential scope. Resource discovery validates group and version before constructing paths. Metrics require matching complete lists. A zero-timeout wait only checks the named object once and never opens a watch.
- The test-only daemon overrides `RUSH_GCLOUD_API_BASE` and `RUSH_GWS_API_BASE` accept HTTP loopback socket addresses. Tests supply fake tokens. Google and Kubernetes reads use GET, except for Cloud Logging's fixed `/v2/entries:list` read-only POST. All authenticated requests disable redirects and keep certificate and hostname checks enabled.

An HTTP failure can carry completed rows in the same RPC. The command-specific printer decides how to display them, including whether to suppress unfinished totals or sorted output. Transport failures and invalid pages do not qualify. Error handling sanitizes nested keys and values before formatting. An explicit token is never resent after a 401. The daemon can refresh a rejected cached SDK token once for the same identity. A rate-limited read returns immediately. The Resource Manager diagnostic uses a fixed set of public headers and query parameters. Unknown headers, filters and page tokens cause a shorter message.

For exact supported CLI forms and the offline comparison tools see [022](issues/022-google-cli.md).

### Paired release compatibility

- The server resumes partially written status and history replies when the socket becomes writable. A slow dashboard must not delay Gate admission for another client (#58).
- Authenticated daemon calls use the same daemon bucket in both cumulative and minute counters (#60).
- A handoff marker only affects the short live upgrade window. Abandoned or expired markers must not delay later heavy commands (#61).
- Each standalone runtime has its own persistent directory below the standalone root. `/tmp/hangar-rush-<uid>` keeps its dedicated store. An explicit state directory still selects one exclusive writer (#62).
- Skip damaged history records independently. Report the number skipped on startup and keep adjacent valid minutes. Unsupported checkpoint schemas still stop startup (#63).
- Claude prompt injection requires an interactive shell with terminal stdin and stdout. Leave pipes, file redirection and command substitutions alone (#64).

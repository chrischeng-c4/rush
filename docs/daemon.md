# `rush --daemon` Architecture (Frozen Contract v1.1)

`rush --daemon` is a single-process, `kqueue`-driven background service that powers zero-blocking telemetry, deadlock-free heavy-command concurrency gating, and HTTP/2 connection-pooled `gh` read acceleration across hundreds of concurrent coding agents.

Zero external Rust crates are added (`Cargo.toml` depends only on `libc = "0.2"`). Normal `rush` invocations link only `/usr/lib/libSystem.B.dylib`.

## 1. Runtime Directory & Lifecycle

Default runtime directory: `RUSH_DAEMON_DIR` (falls back to `$TMPDIR/rush-<uid>` or `/tmp/rush-<uid>`, mode `0700`).

| File | Mode | Purpose |
|---|---:|---|
| `daemon.lock` | `0600` | Exclusive non-blocking `flock`; a second `rush --daemon` on the same dir exits `0` cleanly. |
| `daemon.pid` | `0600` | PID of the active daemon; removed on clean shutdown. |
| `rpc.sock` / `rpc.fifo` | `0600` | Primary `AF_UNIX SOCK_STREAM` RPC socket + Seatbelt POSIX FIFO fallback. |
| `telem.sock` / `telem.fifo` | `0600` | Primary `AF_UNIX SOCK_DGRAM` telemetry socket + Seatbelt POSIX FIFO fallback. |
| `stats.json` | `0600` | Atomic temp-file + `rename` snapshot flushed every 2s when dirty and on `SIGTERM`/`SIGINT`. |
| `debug-<sid>.log` | `0600` | Opt-in per-session redacted debug trace (max 256 KiB ring/truncation). Never created unless `set_debug` is enabled for `<sid>`. |

CLI entry points:
- `rush --daemon [--dir <path>] [--gate-limit <N>]`: starts the `kqueue` service; default `gate_limit = max(2, ncpu * 3 / 4)`.
- `rush stats [--dir <path>] [--json] [--reset]`: queries `status` RPC (falling back to offline `stats.json` when no daemon is running) and prints either single-line JSON or a human summary table.

## 2. Dual-Transport v1.1 (UDS Primary + Seatbelt POSIX FIFO Fallback)

Headless subagents running under macOS Seatbelt (`no-network`) receive `EPERM` on `AF_UNIX connect()` / `sendto()`, whereas POSIX FIFOs (`mkfifo`) and `kqueue` work natively.

- **Telemetry**: `rush` sends a non-blocking datagram to `telem.sock`. On `EPERM`/`EACCES`/`ENOENT`, it automatically falls back to an atomic (`<= 512`-byte `PIPE_BUF`) `\n`-terminated write to `telem.fifo` (`O_WRONLY | O_NONBLOCK | O_CLOEXEC`).
- **RPC & Gate**: Clients connect to `rpc.sock` first. On `EPERM`/`ENOENT`, they create `<dir>/reply-<pid>-<seq>.fifo` (`0600`), open it `O_RDONLY | O_NONBLOCK | O_CLOEXEC` *before* writing, write a `\n`-terminated JSON request containing `"reply":"reply-<pid>-<seq>.fifo"` to `rpc.fifo`, poll for the single-line JSON response, then close and `unlink` the reply FIFO.
- The daemon opens both `telem.fifo` and `rpc.fifo` with `O_RDWR | O_NONBLOCK | O_CLOEXEC` (preventing sticky `EOF` on `kqueue`), validates `!reply.contains('/') && !reply.contains("..")`, and unlinks all sockets and FIFOs on shutdown.

## 3. Zero-Blocking Telemetry & `EVFILT_PROC` Tracking

- `rush` emits anonymized command shapes from `src/form.rs` (never raw arguments, paths, or tokens) tagged with `HANGAR_SESSION_ID` (default `"0"`), route (`rush_inproc`, `rush_daemon`, `rush_ext`, `fallback_zsh`, `fallback_bash`, `fallback_sh`, `blocked`), and monotonic timestamps (`CLOCK_UPTIME_RAW`).
- In-process and `wait_pid` executions emit `Start` + `End` (including `getrusage(RUSAGE_SELF)` + `RUSAGE_CHILDREN` CPU microseconds).
- `execve` handoffs (shell fallbacks and tail-`execve` external commands) set `exec: true` (or send an `exec` upgrade event). `rush --daemon` registers `kqueue(EVFILT_PROC, EV_ADD | EV_ONESHOT, NOTE_EXIT)` on the PID (handling `ESRCH` races immediately) and records exact wall time and `proc_pid_rusage` CPU on exit with zero wrapper process overhead.
- All log and telemetry strings pass through `ipc::redact_secrets`, redacting `TOKEN=`, `Bearer `, `ghp_`, `github_pat_`, `glpat-`, and `ya29.`.

### RPC Schema (`rpc.sock` / `rpc.fifo`)

- `{"op":"status"}` returns single-line JSON with 23 top-level keys:
  `ok`, `daemon_pid`, `uptime_secs`, `total_calls`, `rush_inproc_calls`, `rush_daemon_calls`, `rush_ext_calls`, `fallback_zsh_calls`, `fallback_bash_calls`, `fallback_sh_calls`, `blocked_calls`, `m1_no_shell_pct`, `m2_inproc_pct`, `total_cpu_us`, `total_wall_us`, `estimated_saved_cpu_us`, `gate_limit`, `gate_active`, `gate_queued`, `total_gate_wait_us`, `sessions` (`[{id, active_cmds, total_calls, debug_trace}]`), `top_forms` (`[{form, count, route, total_cpu_us, total_wall_us, max_wall_us}]`), `top_fallbacks` (`[{reason, count}]`).
- Control RPCs:
  - `{"op":"set_gate","limit":<N>}` — adjusts `gate_limit` live and drains queued waiters.
  - `{"op":"set_debug","session_id":"<id>","enabled":<bool>}` — toggles per-session `debug-<id>.log`.
  - `{"op":"reset_stats"}` — clears cumulative counters and flushes `stats.json`.
  - `{"op":"gate_acquire","pid":<pid>,"session_id":"<id>","tool":"<name>","weight":1}` / `{"op":"gate_release","pid":<pid>}`.
  - `{"op":"gh_read",...}` — dispatched to a 4-worker thread pool so HTTP I/O never blocks `kqueue`.

## 4. Deadlock-Free Heavy-Command Concurrency Gate

Gated non-interactive tools: `cargo`, `rustc`, `tsc`, `pytest`, `xcodebuild`, `swift`, `go` (`build`/`test`), and `npm`/`pnpm`/`yarn`/`bun` (`run`/`test`/`build`).

- **Bypass & Fail-Open**: Immediately bypassed if interactive (`isatty(0) && isatty(1)`), if `RUSH_GATE_HELD=1` is already set in the environment (preventing nested build deadlocks), or if the daemon is unreachable.
- **`SIGKILL`-Proof Release**:
  - When holding a slot, `rush` exports `RUSH_GATE_HELD=1` to the child and skips tail-`execve` so it holds the lease until `wait_pid` completes.
  - Over `rpc.sock`, the client holds an `FD_CLOEXEC` socket; `SIGKILL` closes the fd and `rush --daemon` releases the slot on `EV_EOF`.
  - Over `rpc.fifo`, `rush --daemon` registers `kqueue(EVFILT_PROC, EV_ADD | EV_ONESHOT, NOTE_EXIT)` on the holder PID; normal exit sends idempotent `gate_release`, while `SIGKILL` triggers `NOTE_EXIT` to release the slot and wake the next queued waiter.

## 5. `dlopen` `libcurl` HTTP/2 Pooled `gh` Read Subset (Issues 012 & 013)

- **Dynamic Loading (D4)**: `src/curl_ffi.rs` loads `/usr/lib/libcurl.4.dylib` via `libc::dlopen(..., RTLD_LAZY | RTLD_LOCAL)` strictly inside `rush --daemon`'s 4-worker `GhPool`. Each worker maintains a persistent `curl_multi` handle (`CURLMOPT_PIPELINING = CURLPIPE_MULTIPLEX`, `CURLOPT_HTTP_VERSION = CURL_HTTP_VERSION_2TLS`, `CURLOPT_PIPEWAIT = 1`) inheriting macOS system CA certificates and proxy settings.
- **Auth (D5)**: Uses caller `GH_TOKEN`/`GITHUB_TOKEN` when present; otherwise runs `gh auth token --hostname <host>` once per host and caches the token strictly in daemon RAM (never disk, logs, traces, or errors).
- **Proven Non-TTY Read Subset (`src/gh.rs`)**:
  - `gh api <path>` (GET only; `--paginate` via `Link: rel="next"`; rejects `-f`/`-F`/`--input`/non-GET `-X`; allows `graphql` only when confirmed read-only `query`, rejecting `mutation`/`subscription`).
  - `--json <fields>` forms of `gh issue view`, `gh issue list` (filtering out PRs), `gh pr view`, `gh pr list`, `gh pr checks`, and `gh pr diff`.
  - Supports `RUSH_GH_API_BASE` in the daemon for localhost mock-server testing.
  - Any TTY stdout, unrecognized flag, write command, or `--jq`/`--template` returns `{"ok":true,"fallback":true}` so `rush` executes real `gh` transparently.

## 6. Google CLI reads (Issues 017 and 022)

The macOS pool accepts `gcloud_read` (including the Cloud SDK gsutil adapter), `gws_read` and `kubectl_read` over the socket and FIFO. Supported reads return the existing `ok`, `fallback`, `exit_code`, `stdout` and `stderr` fields. An old daemon can decline a new operation. An incomplete reply after dispatch is a failure. The client suppresses automatic replay in that case. Clients verify the macOS socket peer UID. The request and reply FIFO descriptors must be private pipes owned by the caller. Google requests larger than the FIFO's atomic write limit require the socket. Replies remain limited to 16 MiB. Filtered project queries use the distinct `projects_filtered` operation, so a prior daemon cannot silently discard the filter. Resource Manager and IAM page sizes follow the remaining limit. Compute keeps the requested page size separate from its match limit. The gsutil adapter requests metadata before fetching binary media in blocks of at most 1 MiB. It pins the generation, verifies each range, and checks the full-object CRC32C before releasing the last block. A slow consumer blocks the client between RPCs.

- The Google adapters use each invocation’s `RUSH_DAEMON_DIR` and `TMPDIR` overrides. When either the caller or daemon configures HTTP proxies or custom certificate stores through the environment, network operations stay with the original CLI.
- Credentials stay out of statistics. `rush_daemon_auth` identifies reads that used a credential helper and contributes to the existing `rush_daemon_calls` aggregate. The ordinary cached and environment-token route is `rush_daemon`.
- Cloud SDK tokens have a 15-minute RAM lifetime. Concurrent misses for a profile share the refresh. A rejected cached value may be refreshed once. Explicit caller tokens are never cached.
- Workspace reads check the selected service, API version and GET template. Public Discovery lookups have no authorization header. The CLI disk cache and the daemon's private Discovery cache have a 24-hour lifetime. The client requests one page per RPC for `--page-all` and stops on interrupted output or repeated page tokens. Model Armor and unsupported credential settings use the original CLI.
- Kubernetes uses the selected context. API discovery confirms the resource group, namespace scope and verb. Inline CA certificates use a private curl connection pool. A recognized noninteractive GKE exec credential can be obtained by the calling client. Other exec programs remain with kubectl. Additional reads use the same origin and credential scope. Resource discovery validates group and version before constructing paths. Metrics require matching complete lists. A zero-timeout wait only checks the named object once and never opens a watch.
- The test-only daemon overrides `RUSH_GCLOUD_API_BASE` and `RUSH_GWS_API_BASE` accept HTTP loopback socket addresses. Tests supply fake tokens. Google and Kubernetes reads use GET, except for Cloud Logging's fixed `/v2/entries:list` read-only POST. All authenticated requests disable redirects and keep certificate and hostname checks enabled.

An HTTP failure can carry completed rows in the same RPC. The command-specific printer decides how to display them, including whether to suppress unfinished totals or sorted output. Transport failures and invalid pages do not qualify. Error handling sanitizes nested keys and values before formatting. An explicit token is never resent after a 401. The daemon can refresh a rejected cached SDK token once for the same identity. A rate-limited read returns immediately. The Resource Manager diagnostic uses a fixed set of public headers and query parameters. Unknown headers, filters and page tokens cause a shorter message.

For exact supported CLI forms and the offline comparison tools see [022](issues/022-google-cli.md).

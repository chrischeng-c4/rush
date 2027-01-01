//! Persistent `rush --daemon` service driven by `kqueue`:
//! - `telem.sock` (`SOCK_DGRAM`, `O_NONBLOCK`) zero-blocking telemetry ingestion
//! - `EVFILT_PROC | NOTE_EXIT` tracking for `execve` handoffs with zero wrapper overhead
//! - `rpc.sock` (`SOCK_STREAM`) deadlock-free heavy-command concurrency gate (`SIGKILL`-proof)
//! - `status`, `set_gate`, `set_debug`, `reset_stats`, and pooled `gh_read`/`gh_write` RPCs
//! - Atomic `stats.json` persistence and per-session opt-in redacted `debug-<sid>.log`

#[cfg(target_os = "macos")]
pub use imp::run_daemon;

#[cfg(not(target_os = "macos"))]
pub fn run_daemon(_args: &[String]) -> i32 {
    crate::sys::err("--daemon is only supported on macOS");
    1
}

#[cfg(target_os = "macos")]
mod imp {
    use std::collections::{HashMap, VecDeque};
    use std::fs::OpenOptions;
    use std::io::Write as IoWrite;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};

    use crate::curl_ffi::CurlClient;
    use crate::gcloud;
    use crate::gh;
    use crate::glab;
    use crate::ipc::{self, Json, Layer};
    use crate::sys;

    static SHUTDOWN: AtomicBool = AtomicBool::new(false);
    /// The longest a stopping daemon spends on queued telemetry, and on requests that are still
    /// being sent.
    const STOP_READ_NS: u64 = 500_000_000;
    /// The delay of a scheduled write, and of a look for killed processes.
    const TICK_NS: u64 = 2_000_000_000;
    /// The shortest time between two checkpoints that changes ask for (#351).
    const CHECKPOINT_NS: u64 = 60_000_000_000;
    /// The most pairs of form and route that are kept, and how many are left when they
    /// are merged, so that not every new form sorts them all.
    const FORM_LIMIT: usize = 2000;
    const FORM_KEEP: usize = 1800;
    /// The form of the row of a route that holds the merged forms.
    const OTHER_FORMS: &str = "(other)";
    /// The rows of forms and reasons in `status`, and in the copy that is written while
    /// the daemon runs: what `rush stats` prints.
    const STATUS_ROWS: usize = 50;
    const RUNNING_ROWS: usize = 10;

    extern "C" fn handle_signal(_sig: libc::c_int) {
        SHUTDOWN.store(true, Ordering::SeqCst);
    }

    #[cfg(target_os = "macos")]
    extern "C" {
        fn proc_pid_rusage(
            pid: libc::c_int,
            flavor: libc::c_int,
            buffer: *mut libc::c_void,
        ) -> libc::c_int;
    }

    /// Best-effort CPU microseconds (user + system) for a process on macOS via `proc_pid_rusage`.
    #[cfg(target_os = "macos")]
    fn query_pid_cpu_us(pid: u32) -> u64 {
        // RUSAGE_INFO_V2 = 2; struct rusage_info_v2 is 296 bytes (we use a 512-byte buffer).
        // Fields: [0..16] uuid, [16..24] ri_user_time (Mach abs time), [24..32] ri_system_time.
        // On Apple Silicon Mach timebase is 125/3 ns per tick; on x86_64 it's 1/1.
        let mut buf = [0u64; 64];
        let rc = unsafe {
            proc_pid_rusage(pid as libc::c_int, 2, buf.as_mut_ptr() as *mut libc::c_void)
        };
        if rc != 0 {
            return 0;
        }
        let user_ticks = buf[2].saturating_add(buf[12]);
        let sys_ticks = buf[3].saturating_add(buf[13]);
        let total_ticks = user_ticks.saturating_add(sys_ticks);
        mach_ticks_to_us(total_ticks)
    }

    #[cfg(target_os = "macos")]
    fn mach_ticks_to_us(ticks: u64) -> u64 {
        #[repr(C)]
        struct MachTimebaseInfo {
            numer: u32,
            denom: u32,
        }
        extern "C" {
            fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::c_int;
        }
        let mut info = MachTimebaseInfo { numer: 1, denom: 1 };
        unsafe {
            let _ = mach_timebase_info(&mut info);
        }
        if info.denom == 0 {
            return 0;
        }
        let ns = (ticks as u128).saturating_mul(info.numer as u128) / (info.denom as u128);
        (ns / 1000) as u64
    }

    #[cfg(not(target_os = "macos"))]
    fn query_pid_cpu_us(_pid: u32) -> u64 {
        0
    }

    // ---------------------------------------------------------------------------
    // Daemon State
    // ---------------------------------------------------------------------------

    struct ActiveCmd {
        build: String,
        pid: u32,
        session_id: String,
        start_mono_ns: u64,
        route: String,
        reason: String,
        form: String,
        exec_handoff: bool,
        layer: Option<Layer>,
        /// When its process started, for a command that was taken over from the daemon
        /// before.
        born: Option<u64>,
    }

    #[derive(Default)]
    struct SessionStats {
        active_cmds: u64,
        total_calls: u64,
        debug_trace: bool,
    }

    #[derive(Default)]
    struct FormStats {
        route: String,
        count: u64,
        total_cpu_us: u64,
        total_wall_us: u64,
        max_wall_us: u64,
    }

    struct PendingReply {
        line: String,
        offset: usize,
        deadline: std::time::Instant,
    }

    struct RpcClient {
        read_buf: Vec<u8>,
        holding_gate: bool,
        queued_gate: bool,
        gate_enqueued_ns: u64,
        gate_group: Option<String>,
        /// A request of this connection was taken from `read_buf`.
        served: bool,
    }

    impl RpcClient {
        fn new() -> Self {
            RpcClient {
                read_buf: Vec::with_capacity(256),
                holding_gate: false,
                queued_gate: false,
                gate_enqueued_ns: 0,
                gate_group: None,
                served: false,
            }
        }
    }

    struct FifoGateWaiter {
        pid: u32,
        lease: u64,
        reply_name: String,
        enqueued_ns: u64,
        group: Option<String>,
    }

    fn is_gate_group(s: &str) -> bool {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }

    fn format_gate_ok(wait_us: u64, active_group: Option<&str>) -> String {
        match active_group {
            Some(g) => {
                format!("{{\"ok\":true,\"wait_us\":{wait_us},\"group\":true,\"active_group\":\"{g}\"}}\n")
            }
            None => format!("{{\"ok\":true,\"wait_us\":{wait_us},\"group\":true}}\n"),
        }
    }

    enum ReplyTarget {
        Fd(i32),
        Fifo(PathBuf),
    }

    struct GhPool {
        pending: std::sync::atomic::AtomicUsize,
        queue: Mutex<VecDeque<(ReplyTarget, Json)>>,
        cv: Condvar,
        shutdown: AtomicBool,
        token_cache: Arc<Mutex<HashMap<String, String>>>,
        gcloud_token_cache: Arc<Mutex<HashMap<String, gcloud::GcloudTokenEntry>>>,
        glab_token_cache: Arc<Mutex<HashMap<String, String>>>,
        started: AtomicBool,
    }

    impl GhPool {
        fn new() -> Arc<Self> {
            Arc::new(GhPool {
                pending: Default::default(),
                queue: Mutex::new(VecDeque::new()),
                cv: Condvar::new(),
                shutdown: AtomicBool::new(false),
                token_cache: Arc::new(Mutex::new(HashMap::new())),
                gcloud_token_cache: Arc::new(Mutex::new(HashMap::new())),
                glab_token_cache: Arc::new(Mutex::new(HashMap::new())),
                started: AtomicBool::new(false),
            })
        }

        fn ensure_started(self: &Arc<Self>) {
            if self.started.swap(true, Ordering::SeqCst) {
                return;
            }
            let workers = 4usize;
            for _ in 0..workers {
                let pool = Arc::clone(self);
                let _ = std::thread::Builder::new()
                    .name("rushd-gh".into())
                    .spawn(move || {
                        let mut curl_client: Option<CurlClient> = None;
                        loop {
                            let job = {
                                let mut q = pool.queue.lock().unwrap();
                                while q.is_empty() && !pool.shutdown.load(Ordering::SeqCst) {
                                    q = pool.cv.wait(q).unwrap();
                                }
                                if pool.shutdown.load(Ordering::SeqCst) && q.is_empty() {
                                    return;
                                }
                                q.pop_front()
                            };
                            let Some((target, req)) = job else { continue };
                            if curl_client.is_none() {
                                curl_client = CurlClient::new().ok();
                            }
                            let op = req.get_str("op").unwrap_or("");
                            let resp = if matches!(op, "gws_read" | "kubectl_read" | "gcloud_read")
                                && !crate::google::daemon_transport_supported()
                            {
                                crate::google::http::fallback()
                            } else if matches!(op, "gws_read" | "kubectl_read") {
                                crate::google::handle_read(&req, curl_client.as_mut())
                            } else if op == "gcloud_read" {
                                gcloud::handle_gcloud_read(
                                    &req,
                                    curl_client.as_mut(),
                                    &pool.gcloud_token_cache,
                                )
                            } else {
                                match curl_client.as_mut() {
                                    Some(c) if op == "gh_write" => {
                                        gh::handle_gh_write(&req, c, &pool.token_cache)
                                    }
                                    Some(c) if op == "glab_read" => {
                                        glab::handle_glab_read(&req, c, &pool.glab_token_cache)
                                    }
                                    Some(c) if op == "glab_write" => {
                                        glab::handle_glab_write(&req, c, &pool.glab_token_cache)
                                    }
                                    Some(c) => gh::handle_gh_read(&req, c, &pool.token_cache),
                                    None => Json::Object(vec![
                                        ("ok".into(), Json::Bool(true)),
                                        ("fallback".into(), Json::Bool(true)),
                                    ]),
                                }
                            };
                            let mut line = resp.to_json_string();
                            if line.len() > ipc::RPC_LIMIT
                                && matches!(op, "gcloud_read" | "kubectl_read" | "gws_read")
                            {
                                line = crate::google::http::result(
                                    1,
                                    String::new(),
                                    "rush: API result exceeds daemon response limit\n".into(),
                                )
                                .to_json_string();
                            }
                            // The client cannot take it; a read may run again.
                            if line.len() > ipc::RPC_LIMIT && matches!(op, "gh_read" | "glab_read")
                            {
                                line = r#"{"ok":true,"fallback":true}"#.into();
                            }
                            line.push('\n');
                            match target {
                                ReplyTarget::Fd(fd) => {
                                    let _ = sys::write_all(fd, line.as_bytes());
                                    sys::close(fd);
                                }
                                ReplyTarget::Fifo(path) => {
                                    write_fifo_path(&path, line.as_bytes());
                                }
                            }
                            pool.pending.fetch_sub(1, Ordering::SeqCst);
                        }
                    });
            }
        }

        fn submit(self: &Arc<Self>, target: ReplyTarget, req: Json) {
            self.ensure_started();
            if let Ok(mut q) = self.queue.lock() {
                self.pending.fetch_add(1, Ordering::SeqCst);
                q.push_back((target, req));
                self.cv.notify_one();
            } else if let ReplyTarget::Fd(fd) = target {
                sys::close(fd);
            }
        }

        fn stop(&self) {
            self.shutdown.store(true, Ordering::SeqCst);
            self.cv.notify_all();
        }
    }

    include!("checkpoint.rs");
    include!("import.rs");
    include!("history.rs");
    include!("upgrade.rs");
    include!("handover.rs");

    /// A subcommand or reason of `git_fallbacks`: only a short name, from a message or the file.
    fn git_name(j: &Json, key: &str) -> Option<String> {
        j.get_str(key)
            .filter(|v| (1..=32).contains(&v.len()))
            .filter(|v| v.bytes().all(|c| c.is_ascii_lowercase() || c == b'-'))
            .map(str::to_string)
    }

    /// The counts of `git_fallbacks` or `forge_fallbacks`, the largest first.
    fn fallback_rows(map: &HashMap<(String, String), u64>) -> Vec<Json> {
        let mut list: Vec<_> = map.iter().collect();
        list.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        list.into_iter()
            .map(|((command, reason), &count)| {
                Json::Object(vec![
                    ("command".into(), Json::Str(command.clone())),
                    ("reason".into(), Json::Str(reason.clone())),
                    ("count".into(), number(count)),
                ])
            })
            .collect()
    }

    struct DaemonState {
        candidate: bool,
        /// The daemon stops: the last checkpoint is for the next one.
        stopping: bool,
        inherited: Option<Inherited>,
        /// `shutdown_for_upgrade` was accepted: a successor is expected.
        handoff: bool,
        prepared: Option<u64>,
        history: History,
        store: PathBuf,
        state_lock: Option<fs::File>,
        primary_valid: bool,
        legacy: bool,
        state_ok: bool,
        /// The folder of `--import-state` until it is read, then the result.
        import_source: Option<PathBuf>,
        import: Option<&'static str>,
        dir: PathBuf,
        pid: u32,
        start_mono_ns: u64,
        total_calls: u64,
        rush_inproc_calls: u64,
        rush_daemon_calls: u64,
        rush_ext_calls: u64,
        fallback_zsh_calls: u64,
        fallback_bash_calls: u64,
        fallback_sh_calls: u64,
        blocked_calls: u64,
        requests: Requests,
        total_cpu_us: u64,
        total_wall_us: u64,
        estimated_saved_cpu_us: u64,
        gate_limit: usize,
        gate_active: usize,
        gate_groups: HashMap<String, usize>,
        gate_queue: VecDeque<i32>,
        fifo_gate_holders: HashMap<(u32, u64), Option<String>>,
        fifo_gate_queue: VecDeque<FifoGateWaiter>,
        total_gate_wait_us: u64,
        sessions: HashMap<String, SessionStats>,
        forms: HashMap<(String, String), FormStats>, // (form, route) -> stats
        /// (subcommand, reason) -> count of commands that native git left to git
        git_fallbacks: HashMap<(String, String), u64>,
        /// (`gh` or `glab`, reason) -> count of requests left to the original program
        forge_fallbacks: HashMap<(String, String), u64>,
        fallbacks: HashMap<String, u64>, // reason -> count
        active_cmds: HashMap<u32, ActiveCmd>,
        clients: HashMap<i32, RpcClient>,
        replies: HashMap<i32, PendingReply>,
        /// Something that `status` shows changed since `stats.json` was written.
        dirty: bool,
        /// The first change that `stats.json` and the checkpoint do not have yet.
        stats_since: Option<u64>,
        unsaved_since: Option<u64>,
        /// The last checkpoint that changes asked for, and the last one that failed.
        saved_ns: Option<u64>,
        failed_ns: u64,
        /// The next look for processes that were killed.
        reap_at: Option<u64>,
        gh_pool: Arc<GhPool>,
    }

    impl DaemonState {
        fn new(dir: PathBuf, gate_limit: usize) -> Self {
            DaemonState {
                dir: dir.clone(),
                pid: unsafe { libc::getpid() } as u32,
                candidate: false,
                stopping: false,
                inherited: None,
                handoff: false,
                prepared: None,
                history: History::default(),
                store: dir.join("state"),
                state_lock: None,
                primary_valid: false,
                legacy: false,
                state_ok: true,
                import_source: None,
                import: None,
                start_mono_ns: ipc::mono_ns(),
                total_calls: 0,
                rush_inproc_calls: 0,
                rush_daemon_calls: 0,
                rush_ext_calls: 0,
                fallback_zsh_calls: 0,
                fallback_bash_calls: 0,
                fallback_sh_calls: 0,
                blocked_calls: 0,
                requests: Requests::default(),
                total_cpu_us: 0,
                total_wall_us: 0,
                estimated_saved_cpu_us: 0,
                gate_limit: gate_limit.max(1),
                gate_active: 0,
                gate_groups: HashMap::new(),
                gate_queue: VecDeque::new(),
                fifo_gate_holders: HashMap::new(),
                fifo_gate_queue: VecDeque::new(),
                total_gate_wait_us: 0,
                sessions: HashMap::new(),
                forms: HashMap::new(),
                git_fallbacks: HashMap::new(),
                forge_fallbacks: HashMap::new(),
                fallbacks: HashMap::new(),
                active_cmds: HashMap::new(),
                clients: HashMap::new(),
                replies: HashMap::new(),
                dirty: false,
                stats_since: None,
                unsaved_since: None,
                saved_ns: None,
                failed_ns: 0,
                reap_at: None,
                gh_pool: GhPool::new(),
            }
        }

        fn status_json(&self) -> Json {
            self.summary(STATUS_ROWS)
        }
        fn summary(&self, limit: usize) -> Json {
            let now = ipc::mono_ns();
            let uptime_secs = now.saturating_sub(self.start_mono_ns) / 1_000_000_000;
            let non_fallback = self
                .rush_inproc_calls
                .saturating_add(self.rush_daemon_calls)
                .saturating_add(self.rush_ext_calls)
                .saturating_add(self.blocked_calls);
            let inproc_total = self
                .rush_inproc_calls
                .saturating_add(self.rush_daemon_calls);
            let m1_no_shell_pct = if self.total_calls > 0 {
                ((non_fallback as f64) * 100.0 / (self.total_calls as f64) * 10.0).round() / 10.0
            } else {
                0.0
            };
            let m2_inproc_pct = if self.total_calls > 0 {
                ((inproc_total as f64) * 100.0 / (self.total_calls as f64) * 10.0).round() / 10.0
            } else {
                0.0
            };

            let mut sess_list: Vec<(&String, &SessionStats)> = self.sessions.iter().collect();
            sess_list.sort_by(|a, b| a.0.cmp(b.0));
            let sessions_json = sess_list
                .into_iter()
                .map(|(id, s)| {
                    Json::Object(vec![
                        ("id".into(), Json::Str(id.clone())),
                        ("active_cmds".into(), Json::Int(s.active_cmds as i64)),
                        ("total_calls".into(), Json::Int(s.total_calls as i64)),
                        ("debug_trace".into(), Json::Bool(s.debug_trace)),
                    ])
                })
                .collect();

            let mut form_list: Vec<(&(String, String), &FormStats)> = self.forms.iter().collect();
            form_list.sort_by(|a, b| b.1.count.cmp(&a.1.count).then_with(|| a.0.cmp(b.0)));
            let top_forms_json = form_list
                .into_iter()
                .take(limit)
                .map(|((form, _), st)| {
                    Json::Object(vec![
                        ("form".into(), Json::Str(form.clone())),
                        ("count".into(), Json::Int(st.count as i64)),
                        ("route".into(), Json::Str(st.route.clone())),
                        ("total_cpu_us".into(), Json::Int(st.total_cpu_us as i64)),
                        ("total_wall_us".into(), Json::Int(st.total_wall_us as i64)),
                        ("max_wall_us".into(), Json::Int(st.max_wall_us as i64)),
                    ])
                })
                .collect();

            let mut fb_list: Vec<(&String, &u64)> = self.fallbacks.iter().collect();
            fb_list.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
            let top_fallbacks_json = fb_list
                .into_iter()
                .take(limit)
                .map(|(reason, &count)| {
                    Json::Object(vec![
                        ("reason".into(), Json::Str(reason.clone())),
                        ("count".into(), Json::Int(count as i64)),
                    ])
                })
                .collect();

            let git_fallbacks_json = fallback_rows(&self.git_fallbacks);
            let forge_fallbacks_json = fallback_rows(&self.forge_fallbacks);

            let mut summary = Json::Object(vec![
                ("ok".into(), Json::Bool(true)),
                ("build".into(), ipc::identity()),
                ("legacy".into(), Json::Bool(self.legacy)),
                ("state_ok".into(), Json::Bool(self.state_ok)),
                ("history_skipped".into(), number(self.history.skipped)),
                (
                    "active_commands".into(),
                    number(self.active_cmds.len() as u64),
                ),
                (
                    "http_pending".into(),
                    number(self.gh_pool.pending.load(Ordering::SeqCst) as u64),
                ),
                ("upgrading".into(), Json::Bool(self.prepared.is_some())),
                ("candidate".into(), Json::Bool(self.candidate)),
                ("daemon_pid".into(), Json::Int(self.pid as i64)),
                ("uptime_secs".into(), Json::Int(uptime_secs as i64)),
                ("total_calls".into(), Json::Int(self.total_calls as i64)),
                (
                    "rush_inproc_calls".into(),
                    Json::Int(self.rush_inproc_calls as i64),
                ),
                (
                    "rush_daemon_calls".into(),
                    Json::Int(self.rush_daemon_calls as i64),
                ),
                (
                    "rush_ext_calls".into(),
                    Json::Int(self.rush_ext_calls as i64),
                ),
                (
                    "fallback_zsh_calls".into(),
                    Json::Int(self.fallback_zsh_calls as i64),
                ),
                (
                    "fallback_bash_calls".into(),
                    Json::Int(self.fallback_bash_calls as i64),
                ),
                (
                    "fallback_sh_calls".into(),
                    Json::Int(self.fallback_sh_calls as i64),
                ),
                ("blocked_calls".into(), Json::Int(self.blocked_calls as i64)),
                ("m1_no_shell_pct".into(), Json::Float(m1_no_shell_pct)),
                ("m2_inproc_pct".into(), Json::Float(m2_inproc_pct)),
                ("total_cpu_us".into(), Json::Int(self.total_cpu_us as i64)),
                ("total_wall_us".into(), Json::Int(self.total_wall_us as i64)),
                (
                    "estimated_saved_cpu_us".into(),
                    Json::Int(self.estimated_saved_cpu_us as i64),
                ),
                ("gate_limit".into(), Json::Int(self.gate_limit as i64)),
                ("gate_active".into(), Json::Int(self.gate_active as i64)),
                (
                    "gate_queued".into(),
                    Json::Int((self.gate_queue.len() + self.fifo_gate_queue.len()) as i64),
                ),
                (
                    "total_gate_wait_us".into(),
                    Json::Int(self.total_gate_wait_us as i64),
                ),
                ("sessions".into(), Json::Array(sessions_json)),
                ("top_forms".into(), Json::Array(top_forms_json)),
                ("top_fallbacks".into(), Json::Array(top_fallbacks_json)),
                ("git_fallbacks".into(), Json::Array(git_fallbacks_json)),
                ("forge_fallbacks".into(), Json::Array(forge_fallbacks_json)),
            ]);
            if let Json::Object(fields) = &mut summary {
                self.requests.write(fields);
                if let Some(result) = self.import {
                    fields.push(("import".into(), Json::Str(result.into())));
                }
            }
            summary
        }

        /// Writes the checkpoint and `stats.json` now.
        fn flush_stats_atomic(&mut self) {
            self.state_ok = self.state_lock.is_none()
                || self
                    .checkpoint()
                    .map_err(|e| sys::err(&format!("rush checkpoint: {e}")))
                    .is_ok();
            if self.state_ok {
                self.unsaved_since = None;
            } else {
                self.failed_ns = ipc::mono_ns();
                self.unsaved_since.get_or_insert(self.failed_ns);
            }
            self.write_stats(STATUS_ROWS);
        }

        fn write_stats(&mut self, rows: usize) {
            self.dirty = false;
            let written = swap_in(
                &self.dir.join("stats.json"),
                format!("{}\n", self.summary(rows).to_json_string()).as_bytes(),
            );
            // A failed write is tried again. It is no change for the checkpoint.
            self.stats_since = written.is_err().then(ipc::mono_ns);
        }

        /// The time of the next checkpoint, when there is one to write.
        fn checkpoint_due(&self) -> Option<u64> {
            let since = self.unsaved_since?;
            if !self.state_ok {
                return Some(self.failed_ns + TICK_NS);
            }
            let after = self.saved_ns.map_or(0, |t| t + CHECKPOINT_NS);
            Some((since + TICK_NS).max(after))
        }

        /// Closes slow readers, counts killed processes and writes what is due.
        fn run_due(&mut self, kq: i32, now: u64) {
            let clock = std::time::Instant::now();
            let expired: Vec<_> = self
                .replies
                .iter()
                .filter_map(|(&fd, r)| (clock >= r.deadline).then_some(fd))
                .collect();
            for fd in expired {
                self.close_client(kq, fd);
            }

            // Reap any active_cmds whose process was SIGKILLed without sending End
            if !self.active_cmds.values().any(|cmd| !cmd.exec_handoff) {
                self.reap_at = None;
            } else if now >= *self.reap_at.get_or_insert(now + TICK_NS) {
                // Set before the loop sleeps: some of the others can be alive.
                self.reap_at = Some(now + TICK_NS);
                let dead_pids: Vec<u32> = self
                    .active_cmds
                    .iter()
                    .filter(|(_, cmd)| !cmd.exec_handoff)
                    .filter(|(&pid, cmd)| {
                        let gone = unsafe { libc::kill(pid as libc::pid_t, 0) } != 0
                            && sys::errno() == libc::ESRCH;
                        // The pid of a command that was taken over can be used again.
                        gone || cmd.born.is_some_and(|b| process_start(pid) != Some(b))
                    })
                    .map(|(&pid, _)| pid)
                    .collect();
                for pid in dead_pids {
                    self.record_proc_exit(pid);
                }
            }

            if self.dirty {
                self.stats_since.get_or_insert(now);
                self.unsaved_since.get_or_insert(now);
            }
            if self.checkpoint_due().is_some_and(|t| now >= t) {
                self.saved_ns = Some(now);
                self.flush_stats_atomic();
                return;
            }
            // Every minute that the daemon runs is in the history, also an idle one.
            let minute = minute();
            if self.state_lock.is_some() && self.history.last_saved != minute {
                if let Err(e) = self.history.save(minute) {
                    sys::err(&format!("rush history: {e}"));
                    self.state_ok = false;
                    self.failed_ns = now;
                    self.unsaved_since.get_or_insert(now);
                }
            }
            if self.stats_since.is_some_and(|t| now >= t + TICK_NS) {
                self.write_stats(RUNNING_ROWS);
            }
        }

        /// How long the event loop may sleep when no message and no signal comes.
        fn sleep_ns(&self, now: u64) -> u64 {
            let clock = std::time::Instant::now();
            let wall = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            // To the start of the next minute.
            let minute = 60_000_000_000 - (wall.as_nanos() % 60_000_000_000) as u64;
            let replies = self
                .replies
                .values()
                .map(|r| now + r.deadline.saturating_duration_since(clock).as_nanos() as u64);
            [
                self.candidate.then(|| self.start_mono_ns + 10_000_000_000),
                self.prepared.map(|t| t + 10_000_000_000),
                self.reap_at,
                self.stats_since.map(|t| t + TICK_NS),
                self.checkpoint_due(),
            ]
            .into_iter()
            .flatten()
            .chain(replies)
            // One millisecond more: the checks above must see the time as passed.
            .map(|t| t.saturating_sub(now) + 1_000_000)
            .fold(minute + 1_000_000, u64::min)
        }

        /// Merges the least used forms into one row for each route, so that the sums
        /// over all rows stay.
        fn limit_forms(&mut self) {
            if self.forms.len() <= FORM_LIMIT {
                return;
            }
            let mut own: Vec<(u64, (String, String))> = self
                .forms
                .iter()
                .filter(|((form, _), _)| form != OTHER_FORMS)
                .map(|(key, st)| (st.count, key.clone()))
                .collect();
            own.sort_unstable();
            let merged = own.len().saturating_sub(FORM_KEEP);
            for (_, key) in own.into_iter().take(merged) {
                let Some(old) = self.forms.remove(&key) else {
                    continue;
                };
                // A route is a known word, so there are only a few of these rows.
                let route = KEYS[route_index(&key.1)];
                let row = self
                    .forms
                    .entry((OTHER_FORMS.into(), route.into()))
                    .or_insert_with(|| FormStats {
                        route: route.into(),
                        ..Default::default()
                    });
                row.count = row.count.saturating_add(old.count);
                row.total_cpu_us = row.total_cpu_us.saturating_add(old.total_cpu_us);
                row.total_wall_us = row.total_wall_us.saturating_add(old.total_wall_us);
                row.max_wall_us = row.max_wall_us.max(old.max_wall_us);
            }
        }

        /// Reads the telemetry socket and FIFO in turn until both are empty or
        /// `stop` says so. A sender can fill them as fast as they are read.
        fn read_telemetry(
            &mut self,
            kq: i32,
            [sock, fifo]: [i32; 2],
            lines: &mut Vec<u8>,
            stop: impl Fn() -> bool,
        ) {
            let mut buf = [0u8; 8192];
            loop {
                // `sock` is -1 when the sandbox denied the bind.
                let datagram = unsafe {
                    libc::recv(sock, buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT)
                };
                if datagram > 0 {
                    self.record_telemetry(kq, &buf[..datagram as usize]);
                }
                let chunk = sys::read_fd(fifo, &mut buf);
                if chunk > 0 {
                    lines.extend_from_slice(&buf[..chunk as usize]);
                    while let Some(pos) = lines.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = lines.drain(..=pos).collect();
                        self.record_telemetry(kq, &line);
                    }
                }
                if (datagram <= 0 && chunk <= 0) || stop() {
                    return;
                }
            }
        }

        fn record_telemetry(&mut self, kq: i32, data: &[u8]) {
            let Ok(msg) = Json::parse(String::from_utf8_lossy(data).trim()) else {
                return;
            };
            match msg.get_str("ev") {
                Some("start") => self.record_start(kq, &msg),
                Some("exec") => self.record_exec_upgrade(kq, &msg),
                Some("end") => self.record_end(&msg),
                Some("git") => self.record_git(&msg),
                Some("forge") => self.record_forge(&msg),
                _ => {}
            }
        }

        fn record_start(&mut self, kq: i32, msg: &Json) {
            let pid = msg.get_u64("pid").unwrap_or(0) as u32;
            if pid == 0 {
                return;
            }
            let sid = msg.get_str("sid").unwrap_or("0").to_string();
            let ts = msg.get_u64("ts").unwrap_or_else(ipc::mono_ns);
            let route = msg.get_str("route").unwrap_or("rush_inproc").to_string();
            let reason = ipc::redact_secrets(msg.get_str("reason").unwrap_or(""));
            let form = ipc::redact_secrets(msg.get_str("form").unwrap_or(""));
            let exec_handoff = msg.get_bool("exec").unwrap_or(false);
            let layer = msg.get_str("layer").and_then(Layer::from_name);

            // If an earlier command for the same pid was never closed, finalize it first.
            if let Some(mut prev) = self.active_cmds.remove(&pid) {
                // The same request again: the process gave it to another shell, or the
                // guard stopped it. How it ends is in the new record.
                if layer == Some(Layer::Request) && prev.layer == layer {
                    prev.layer = None;
                }
                self.finalize_cmd(prev, ts, 0, 0);
            }

            let sess = self.sessions.entry(sid.clone()).or_default();
            sess.active_cmds = sess.active_cmds.saturating_add(1);
            sess.total_calls = sess.total_calls.saturating_add(1);
            let debug_on = sess.debug_trace;

            if debug_on {
                append_debug_log(
                &self.dir,
                &sid,
                &format!("start pid={pid} route={route} exec={exec_handoff} form={form} reason={reason}\n"),
            );
            }

            let cmd = ActiveCmd {
                build: msg
                    .get_str("build")
                    .filter(|b| {
                        !b.is_empty()
                            && b.len() <= 64
                            && b.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                    })
                    .unwrap_or("unknown")
                    .into(),
                pid,
                session_id: sid,
                start_mono_ns: ts,
                route,
                reason,
                form,
                exec_handoff,
                layer,
                born: None,
            };

            if exec_handoff {
                // Watch process exit via kqueue EVFILT_PROC | NOTE_EXIT
                let registered = kq_watch_proc(kq, pid);
                if registered {
                    self.active_cmds.insert(pid, cmd);
                } else {
                    // Process already exited before we could register (ESRCH race)
                    self.finalize_cmd(cmd, ipc::mono_ns(), 0, 0);
                }
            } else {
                self.active_cmds.insert(pid, cmd);
            }
            self.dirty = true;
        }

        fn record_git(&mut self, msg: &Json) {
            let (Some(command), Some(reason)) = (git_name(msg, "command"), git_name(msg, "reason"))
            else {
                return;
            };
            let key = (command, reason);
            // the real names are far fewer
            if self.git_fallbacks.len() < 1000 || self.git_fallbacks.contains_key(&key) {
                *self.git_fallbacks.entry(key).or_insert(0) += 1;
                self.dirty = true;
            }
        }

        /// A `gh` / `glab` / `gcloud` request that was left to the original program.
        fn record_forge(&mut self, msg: &Json) {
            let command = msg.get_str("command").unwrap_or("");
            // fixed words only: nothing of the user is kept
            if matches!(command, "gh" | "glab" | "gcloud") && msg.get_str("reason") == Some("login")
            {
                *self
                    .forge_fallbacks
                    .entry((command.into(), "login".into()))
                    .or_insert(0) += 1;
                self.dirty = true;
            }
        }

        fn record_exec_upgrade(&mut self, kq: i32, msg: &Json) {
            let pid = msg.get_u64("pid").unwrap_or(0) as u32;
            if pid == 0 {
                return;
            }
            if let Some(cmd) = self.active_cmds.get_mut(&pid) {
                if let Some(r) = msg.get_str("route") {
                    cmd.route = r.to_string();
                }
                cmd.exec_handoff = true;
                if !kq_watch_proc(kq, pid) {
                    if let Some(cmd) = self.active_cmds.remove(&pid) {
                        self.finalize_cmd(cmd, ipc::mono_ns(), 0, 0);
                    }
                }
            }
        }

        fn record_end(&mut self, msg: &Json) {
            let pid = msg.get_u64("pid").unwrap_or(0) as u32;
            let end_ts = msg.get_u64("ts").unwrap_or_else(ipc::mono_ns);
            let cpu_us = msg.get_u64("cpu_us").unwrap_or(0);
            let gate_wait_us = msg.get_u64("gate_wait_us").unwrap_or(0);
            if let Some(mut cmd) = self.active_cmds.remove(&pid) {
                if let Some(r) = msg.get_str("route") {
                    cmd.route = r.to_string();
                }
                self.finalize_cmd(cmd, end_ts, cpu_us, gate_wait_us);
            }
        }

        fn record_proc_exit(&mut self, pid: u32) {
            let end_ts = ipc::mono_ns();
            let mut cpu_us = query_pid_cpu_us(pid);
            if let Some(cmd) = self.active_cmds.remove(&pid) {
                // The CPU time of another process with the same pid is not of this one.
                if cmd
                    .born
                    .is_some_and(|b| process_start(pid).is_some_and(|now| now != b))
                {
                    cpu_us = 0;
                }
                self.finalize_cmd(cmd, end_ts, cpu_us, 0);
            }
            self.release_fifo_gate(pid, None);
        }

        fn release_gate_slot(&mut self, group: Option<String>) {
            match group {
                Some(g) => {
                    if let Some(cnt) = self.gate_groups.get_mut(&g) {
                        *cnt = cnt.saturating_sub(1);
                        if *cnt == 0 {
                            self.gate_groups.remove(&g);
                            self.gate_active = self.gate_active.saturating_sub(1);
                        }
                    }
                }
                None => {
                    self.gate_active = self.gate_active.saturating_sub(1);
                }
            }
        }

        fn release_fifo_gate(&mut self, pid: u32, lease: Option<u64>) {
            let mut changed = false;
            match lease {
                Some(l) => {
                    if let Some(group) = self.fifo_gate_holders.remove(&(pid, l)) {
                        self.release_gate_slot(group);
                        changed = true;
                    }
                    let before = self.fifo_gate_queue.len();
                    self.fifo_gate_queue
                        .retain(|w| !(w.pid == pid && w.lease == l));
                    if self.fifo_gate_queue.len() != before {
                        changed = true;
                    }
                }
                None => {
                    let keys: Vec<(u32, u64)> = self
                        .fifo_gate_holders
                        .keys()
                        .copied()
                        .filter(|(p, _)| *p == pid)
                        .collect();
                    for k in keys {
                        if let Some(group) = self.fifo_gate_holders.remove(&k) {
                            self.release_gate_slot(group);
                            changed = true;
                        }
                    }
                    let before = self.fifo_gate_queue.len();
                    self.fifo_gate_queue.retain(|w| w.pid != pid);
                    if self.fifo_gate_queue.len() != before {
                        changed = true;
                    }
                }
            }
            if changed {
                self.dirty = true;
                self.drain_gate_queue();
            }
        }

        fn finalize_cmd(&mut self, cmd: ActiveCmd, end_ts: u64, cpu_us: u64, gate_wait_us: u64) {
            let wall_us = end_ts.saturating_sub(cmd.start_mono_ns) / 1000;
            self.history
                .record(minute(), &cmd, cpu_us, wall_us, gate_wait_us);
            if let Some(sess) = self.sessions.get_mut(&cmd.session_id) {
                sess.active_cmds = sess.active_cmds.saturating_sub(1);
                if sess.debug_trace {
                    append_debug_log(
                        &self.dir,
                        &cmd.session_id,
                        &format!(
                            "end pid={} route={} wall_us={} cpu_us={} form={}\n",
                            cmd.pid, cmd.route, wall_us, cpu_us, cmd.form
                        ),
                    );
                }
            }

            self.requests.record(&cmd);
            self.total_calls = self.total_calls.saturating_add(1);
            match cmd.route.as_str() {
                "rush_inproc" => {
                    self.rush_inproc_calls += 1;
                    // Estimated CPU saved vs spawning zsh + external tool (~8 ms)
                    self.estimated_saved_cpu_us = self.estimated_saved_cpu_us.saturating_add(8_000);
                }
                "rush_daemon" | "rush_daemon_auth" => {
                    self.rush_daemon_calls += 1;
                    // Estimated CPU saved vs spawning `gh` Go binary (~54 ms)
                    self.estimated_saved_cpu_us =
                        self.estimated_saved_cpu_us.saturating_add(54_000);
                }
                "rush_ext" => {
                    self.rush_ext_calls += 1;
                    // Estimated CPU saved vs spawning zsh wrapper (~4 ms)
                    self.estimated_saved_cpu_us = self.estimated_saved_cpu_us.saturating_add(4_000);
                }
                "fallback_zsh" => self.fallback_zsh_calls += 1,
                "fallback_bash" => self.fallback_bash_calls += 1,
                "fallback_sh" => self.fallback_sh_calls += 1,
                "blocked" => self.blocked_calls += 1,
                _ => self.rush_ext_calls += 1,
            }

            self.total_cpu_us = self.total_cpu_us.saturating_add(cpu_us);
            self.total_wall_us = self.total_wall_us.saturating_add(wall_us);
            if gate_wait_us > 0 {
                // Note: gate wait is already accounted in drain_gate_queue; avoid double counting
            }

            if !cmd.form.is_empty() {
                let entry = self
                    .forms
                    .entry((cmd.form.clone(), cmd.route.clone()))
                    .or_insert_with(|| FormStats {
                        route: cmd.route.clone(),
                        ..Default::default()
                    });
                entry.count += 1;
                entry.total_cpu_us = entry.total_cpu_us.saturating_add(cpu_us);
                entry.total_wall_us = entry.total_wall_us.saturating_add(wall_us);
                if wall_us > entry.max_wall_us {
                    entry.max_wall_us = wall_us;
                }
                self.limit_forms();
            }

            if !cmd.reason.is_empty() && cmd.route.starts_with("fallback_") {
                *self.fallbacks.entry(cmd.reason).or_insert(0) += 1;
            }

            self.dirty = true;
        }

        fn wake_group_waiters(&mut self, group: &str) {
            let mut keep_uds = VecDeque::with_capacity(self.gate_queue.len());
            let mut match_uds = Vec::new();
            while let Some(fd) = self.gate_queue.pop_front() {
                let matches = self
                    .clients
                    .get(&fd)
                    .is_some_and(|c| c.queued_gate && c.gate_group.as_deref() == Some(group));
                if matches {
                    match_uds.push(fd);
                } else {
                    keep_uds.push_back(fd);
                }
            }
            self.gate_queue = keep_uds;

            for fd in match_uds {
                let Some(client) = self.clients.get_mut(&fd) else {
                    continue;
                };
                if !client.queued_gate {
                    continue;
                }
                client.queued_gate = false;
                let wait_us = ipc::mono_ns().saturating_sub(client.gate_enqueued_ns) / 1000;
                let resp = format_gate_ok(wait_us, Some(group));
                if sys::write_all(fd, resp.as_bytes()) {
                    client.holding_gate = true;
                    *self.gate_groups.entry(group.to_string()).or_insert(0) += 1;
                    self.total_gate_wait_us = self.total_gate_wait_us.saturating_add(wait_us);
                    self.dirty = true;
                } else {
                    self.clients.remove(&fd);
                    sys::close(fd);
                }
            }

            let mut keep_fifo = VecDeque::with_capacity(self.fifo_gate_queue.len());
            let mut match_fifo = Vec::new();
            while let Some(w) = self.fifo_gate_queue.pop_front() {
                if w.group.as_deref() == Some(group) {
                    match_fifo.push(w);
                } else {
                    keep_fifo.push_back(w);
                }
            }
            self.fifo_gate_queue = keep_fifo;

            for w in match_fifo {
                if unsafe { libc::kill(w.pid as libc::pid_t, 0) } != 0
                    && sys::errno() == libc::ESRCH
                {
                    continue;
                }
                let wait_us = ipc::mono_ns().saturating_sub(w.enqueued_ns) / 1000;
                let resp = format_gate_ok(wait_us, Some(group));
                if write_fifo_reply(&self.dir, &w.reply_name, resp.as_bytes()) {
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        self.fifo_gate_holders.entry((w.pid, w.lease))
                    {
                        e.insert(Some(group.to_string()));
                        *self.gate_groups.entry(group.to_string()).or_insert(0) += 1;
                    }
                    self.total_gate_wait_us = self.total_gate_wait_us.saturating_add(wait_us);
                    self.dirty = true;
                }
            }
        }

        fn drain_gate_queue(&mut self) {
            while self.gate_active < self.gate_limit {
                if let Some(fd) = self.gate_queue.pop_front() {
                    let Some(client) = self.clients.get_mut(&fd) else {
                        continue;
                    };
                    if !client.queued_gate {
                        continue;
                    }
                    client.queued_gate = false;
                    let group = client.gate_group.clone();
                    let wait_us = ipc::mono_ns().saturating_sub(client.gate_enqueued_ns) / 1000;
                    let resp = format_gate_ok(wait_us, group.as_deref());
                    if sys::write_all(fd, resp.as_bytes()) {
                        client.holding_gate = true;
                        match &group {
                            Some(g) => {
                                if let Some(cnt) = self.gate_groups.get_mut(g) {
                                    *cnt += 1;
                                } else {
                                    self.gate_groups.insert(g.clone(), 1);
                                    self.gate_active += 1;
                                }
                            }
                            None => self.gate_active += 1,
                        }
                        self.total_gate_wait_us = self.total_gate_wait_us.saturating_add(wait_us);
                        self.dirty = true;
                        if let Some(g) = group {
                            self.wake_group_waiters(&g);
                        }
                    } else {
                        self.clients.remove(&fd);
                        sys::close(fd);
                    }
                    continue;
                }
                if let Some(w) = self.fifo_gate_queue.pop_front() {
                    // Verify process is still alive before granting slot
                    if unsafe { libc::kill(w.pid as libc::pid_t, 0) } != 0
                        && sys::errno() == libc::ESRCH
                    {
                        continue;
                    }
                    let wait_us = ipc::mono_ns().saturating_sub(w.enqueued_ns) / 1000;
                    let resp = format_gate_ok(wait_us, w.group.as_deref());
                    if write_fifo_reply(&self.dir, &w.reply_name, resp.as_bytes()) {
                        let mut activated_group = None;
                        if let std::collections::hash_map::Entry::Vacant(e) =
                            self.fifo_gate_holders.entry((w.pid, w.lease))
                        {
                            e.insert(w.group.clone());
                            match w.group {
                                Some(g) => {
                                    if let Some(cnt) = self.gate_groups.get_mut(&g) {
                                        *cnt += 1;
                                    } else {
                                        self.gate_groups.insert(g.clone(), 1);
                                        self.gate_active += 1;
                                        activated_group = Some(g);
                                    }
                                }
                                None => self.gate_active += 1,
                            }
                        }
                        self.total_gate_wait_us = self.total_gate_wait_us.saturating_add(wait_us);
                        self.dirty = true;
                        if let Some(g) = activated_group {
                            self.wake_group_waiters(&g);
                        }
                    }
                    continue;
                }
                break;
            }
        }

        fn close_client(&mut self, kq: i32, fd: i32) {
            self.replies.remove(&fd);
            kq_del_read(kq, fd);
            if let Some(c) = self.clients.remove(&fd) {
                if c.holding_gate {
                    self.release_gate_slot(c.gate_group);
                    self.dirty = true;
                }
                if c.queued_gate {
                    self.gate_queue.retain(|&x| x != fd);
                    self.dirty = true;
                }
            }
            sys::close(fd);
            self.drain_gate_queue();
        }

        // Pause this client only. A stalled reader must never hold up
        // telemetry or gate releases. Keep pipelined replies in request order.
        fn send_reply(&mut self, kq: i32, fd: i32, line: String) -> bool {
            let reply = PendingReply {
                line,
                offset: 0,
                deadline: std::time::Instant::now() + std::time::Duration::from_secs(5),
            };
            self.flush_reply(kq, fd, reply)
        }

        // True means this client has been closed or is waiting for EVFILT_WRITE.
        fn flush_reply(&mut self, kq: i32, fd: i32, mut reply: PendingReply) -> bool {
            let bytes = reply.line.as_bytes();
            while reply.offset < bytes.len() {
                let part = &bytes[reply.offset..];
                let n = unsafe { libc::write(fd, part.as_ptr().cast(), part.len()) };
                if n > 0 {
                    reply.offset += n as usize;
                    continue;
                }
                if n < 0 && sys::errno() == libc::EINTR {
                    continue;
                }
                if n < 0 && sys::errno() == libc::EAGAIN {
                    kq_del_read(kq, fd);
                    let event = libc::kevent {
                        ident: fd as libc::uintptr_t,
                        filter: libc::EVFILT_WRITE,
                        flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_ONESHOT,
                        fflags: 0,
                        data: 0,
                        udata: std::ptr::null_mut(),
                    };
                    if unsafe {
                        libc::kevent(kq, &event, 1, std::ptr::null_mut(), 0, std::ptr::null())
                    } >= 0
                    {
                        self.replies.insert(fd, reply);
                        return true;
                    }
                }
                self.close_client(kq, fd);
                return true;
            }
            false
        }

        fn dispatch_lines(&mut self, kq: i32, fd: i32) -> bool {
            loop {
                let line = self.clients.get_mut(&fd).and_then(|c| {
                    let pos = c.read_buf.iter().position(|&b| b == b'\n')?;
                    c.served = true;
                    let bytes: Vec<_> = c.read_buf.drain(..=pos).collect();
                    Some(String::from_utf8_lossy(&bytes).into_owned())
                });
                let Some(line) = line else { return false };
                if !line.trim().is_empty() && self.handle_rpc_line(kq, fd, line.trim()) {
                    return true;
                }
            }
        }

        fn handle_rpc_line(&mut self, kq: i32, fd: i32, line: &str) -> bool {
            // Stop consuming requests when the fd is paused, detached or closed.
            let Ok(req) = Json::parse(line) else {
                let _ = sys::write_all(fd, b"{\"ok\":false,\"error\":\"invalid json\"}\n");
                return false;
            };
            let op = req.get_str("op").unwrap_or("");
            if let Some(line) = self.extra_rpc(op, &req) {
                return self.send_reply(kq, fd, line);
            }
            match op {
                "status" => {
                    let mut resp = self.status_json().to_json_string();
                    resp.push('\n');
                    self.send_reply(kq, fd, resp)
                }
                "set_gate" => {
                    if let Some(lim) = req.get_u64("limit") {
                        self.gate_limit = (lim as usize).max(1);
                        self.drain_gate_queue();
                        self.dirty = true;
                        let resp = format!("{{\"ok\":true,\"gate_limit\":{}}}\n", self.gate_limit);
                        let _ = sys::write_all(fd, resp.as_bytes());
                    } else {
                        let _ = sys::write_all(fd, b"{\"ok\":false,\"error\":\"missing limit\"}\n");
                    }
                    false
                }
                "set_debug" => {
                    let sid = req.get_str("session_id").unwrap_or("0").to_string();
                    let enabled = req.get_bool("enabled").unwrap_or(false);
                    self.sessions.entry(sid).or_default().debug_trace = enabled;
                    self.dirty = true;
                    let _ = sys::write_all(fd, b"{\"ok\":true}\n");
                    false
                }
                "reset_stats" => {
                    self.legacy = false;
                    self.total_calls = 0;
                    self.rush_inproc_calls = 0;
                    self.rush_daemon_calls = 0;
                    self.rush_ext_calls = 0;
                    self.fallback_zsh_calls = 0;
                    self.fallback_bash_calls = 0;
                    self.fallback_sh_calls = 0;
                    self.blocked_calls = 0;
                    self.requests = Requests::default();
                    self.total_cpu_us = 0;
                    self.total_wall_us = 0;
                    self.estimated_saved_cpu_us = 0;
                    self.total_gate_wait_us = 0;
                    self.forms.clear();
                    self.fallbacks.clear();
                    self.git_fallbacks.clear();
                    self.forge_fallbacks.clear();
                    for s in self.sessions.values_mut() {
                        s.total_calls = 0;
                    }
                    self.flush_stats_atomic();
                    let _ = sys::write_all(fd, b"{\"ok\":true}\n");
                    false
                }
                "gate_acquire" => {
                    let join = req
                        .get_str("join")
                        .filter(|s| is_gate_group(s))
                        .map(str::to_owned);
                    let group = req
                        .get_str("group")
                        .filter(|s| is_gate_group(s))
                        .map(str::to_owned);
                    let join_active = join.filter(|j| self.gate_groups.contains_key(j));
                    let group_active = if join_active.is_none() {
                        group
                            .as_ref()
                            .filter(|g| self.gate_groups.contains_key(*g))
                            .cloned()
                    } else {
                        None
                    };
                    if let Some(client) = self.clients.get_mut(&fd) {
                        if client.holding_gate || client.queued_gate {
                            let resp = format_gate_ok(0, client.gate_group.as_deref());
                            let _ = sys::write_all(fd, resp.as_bytes());
                            return false;
                        }
                        if let Some(active_g) = join_active.or(group_active) {
                            client.holding_gate = true;
                            client.gate_group = Some(active_g.clone());
                            *self.gate_groups.entry(active_g.clone()).or_insert(0) += 1;
                            self.dirty = true;
                            let resp = format_gate_ok(0, Some(&active_g));
                            let _ = sys::write_all(fd, resp.as_bytes());
                        } else if self.gate_active < self.gate_limit {
                            client.holding_gate = true;
                            client.gate_group = group.clone();
                            if let Some(ref g) = group {
                                self.gate_groups.insert(g.clone(), 1);
                            }
                            self.gate_active += 1;
                            self.dirty = true;
                            let resp = format_gate_ok(0, group.as_deref());
                            let _ = sys::write_all(fd, resp.as_bytes());
                        } else {
                            client.queued_gate = true;
                            client.gate_enqueued_ns = ipc::mono_ns();
                            client.gate_group = group;
                            self.gate_queue.push_back(fd);
                            self.dirty = true;
                        }
                    }
                    false
                }
                "gh_read" | "gh_write" | "gcloud_read" | "glab_read" | "glab_write"
                | "kubectl_read" | "gws_read" => {
                    // Detach fd from kqueue and hand off to worker pool so HTTP never blocks kqueue
                    kq_del_read(kq, fd);
                    self.clients.remove(&fd);
                    // Clear O_NONBLOCK so worker can write large JSON responses cleanly
                    unsafe {
                        let fl = libc::fcntl(fd, libc::F_GETFL);
                        if fl >= 0 {
                            libc::fcntl(fd, libc::F_SETFL, fl & !libc::O_NONBLOCK);
                        }
                    }
                    self.gh_pool.submit(ReplyTarget::Fd(fd), req);
                    true
                }
                "gate_release" => {
                    if let Some(pid) = req.get_u64("pid") {
                        self.release_fifo_gate(pid as u32, req.get_u64("lease"));
                    }
                    let _ = sys::write_all(fd, b"{\"ok\":true}\n");
                    false
                }
                _ => {
                    let _ = sys::write_all(fd, b"{\"ok\":false,\"error\":\"unknown op\"}\n");
                    false
                }
            }
        }

        fn handle_fifo_rpc_line(&mut self, kq: i32, line: &str) {
            let Ok(req) = Json::parse(line) else {
                return;
            };
            let op = req.get_str("op").unwrap_or("");
            if op == "gate_release" {
                if let Some(pid) = req.get_u64("pid") {
                    self.release_fifo_gate(pid as u32, req.get_u64("lease"));
                }
                return;
            }
            let reply_name = req.get_str("reply").unwrap_or("");
            if !is_reply_name(reply_name) {
                return;
            }
            if let Some(line) = self.extra_rpc(op, &req) {
                let _ = write_fifo_reply(&self.dir, reply_name, line.as_bytes());
                return;
            }
            match op {
                "status" => {
                    let mut resp = self.status_json().to_json_string();
                    resp.push('\n');
                    let _ = write_fifo_reply(&self.dir, reply_name, resp.as_bytes());
                }
                "set_gate" => {
                    if let Some(lim) = req.get_u64("limit") {
                        self.gate_limit = (lim as usize).max(1);
                        self.drain_gate_queue();
                        self.dirty = true;
                        let resp = format!("{{\"ok\":true,\"gate_limit\":{}}}\n", self.gate_limit);
                        let _ = write_fifo_reply(&self.dir, reply_name, resp.as_bytes());
                    } else {
                        let _ = write_fifo_reply(
                            &self.dir,
                            reply_name,
                            b"{\"ok\":false,\"error\":\"missing limit\"}\n",
                        );
                    }
                }
                "set_debug" => {
                    let sid = req.get_str("session_id").unwrap_or("0").to_string();
                    let enabled = req.get_bool("enabled").unwrap_or(false);
                    self.sessions.entry(sid).or_default().debug_trace = enabled;
                    self.dirty = true;
                    let _ = write_fifo_reply(&self.dir, reply_name, b"{\"ok\":true}\n");
                }
                "reset_stats" => {
                    self.legacy = false;
                    self.total_calls = 0;
                    self.rush_inproc_calls = 0;
                    self.rush_daemon_calls = 0;
                    self.rush_ext_calls = 0;
                    self.fallback_zsh_calls = 0;
                    self.fallback_bash_calls = 0;
                    self.fallback_sh_calls = 0;
                    self.blocked_calls = 0;
                    self.requests = Requests::default();
                    self.total_cpu_us = 0;
                    self.total_wall_us = 0;
                    self.estimated_saved_cpu_us = 0;
                    self.total_gate_wait_us = 0;
                    self.forms.clear();
                    self.fallbacks.clear();
                    self.git_fallbacks.clear();
                    self.forge_fallbacks.clear();
                    for s in self.sessions.values_mut() {
                        s.total_calls = 0;
                    }
                    self.flush_stats_atomic();
                    let _ = write_fifo_reply(&self.dir, reply_name, b"{\"ok\":true}\n");
                }
                "gate_acquire" => {
                    let pid = req.get_u64("pid").unwrap_or(0) as u32;
                    if pid == 0 {
                        let _ = write_fifo_reply(
                            &self.dir,
                            reply_name,
                            b"{\"ok\":false,\"error\":\"missing pid\"}\n",
                        );
                        return;
                    }
                    let lease = req.get_u64("lease").unwrap_or(0);
                    if let Some(existing_group) = self.fifo_gate_holders.get(&(pid, lease)) {
                        let resp = format_gate_ok(0, existing_group.as_deref());
                        let _ = write_fifo_reply(&self.dir, reply_name, resp.as_bytes());
                        return;
                    }
                    // Watch process exit via kqueue EVFILT_PROC | NOTE_EXIT (SIGKILL-proof!)
                    if !kq_watch_proc(kq, pid) {
                        // Process already exited (ESRCH)
                        return;
                    }
                    let join = req
                        .get_str("join")
                        .filter(|s| is_gate_group(s))
                        .map(str::to_owned);
                    let group = req
                        .get_str("group")
                        .filter(|s| is_gate_group(s))
                        .map(str::to_owned);
                    let join_active = join.filter(|j| self.gate_groups.contains_key(j));
                    let group_active = if join_active.is_none() {
                        group
                            .as_ref()
                            .filter(|g| self.gate_groups.contains_key(*g))
                            .cloned()
                    } else {
                        None
                    };
                    if let Some(active_g) = join_active.or(group_active) {
                        self.fifo_gate_holders
                            .insert((pid, lease), Some(active_g.clone()));
                        *self.gate_groups.entry(active_g.clone()).or_insert(0) += 1;
                        self.dirty = true;
                        let resp = format_gate_ok(0, Some(&active_g));
                        let _ = write_fifo_reply(&self.dir, reply_name, resp.as_bytes());
                    } else if self.gate_active < self.gate_limit {
                        self.fifo_gate_holders.insert((pid, lease), group.clone());
                        if let Some(ref g) = group {
                            self.gate_groups.insert(g.clone(), 1);
                        }
                        self.gate_active += 1;
                        self.dirty = true;
                        let resp = format_gate_ok(0, group.as_deref());
                        let _ = write_fifo_reply(&self.dir, reply_name, resp.as_bytes());
                    } else {
                        self.fifo_gate_queue.push_back(FifoGateWaiter {
                            pid,
                            lease,
                            reply_name: reply_name.to_string(),
                            enqueued_ns: ipc::mono_ns(),
                            group,
                        });
                        self.dirty = true;
                    }
                }
                "gh_read" | "gh_write" | "gcloud_read" | "glab_read" | "glab_write"
                | "kubectl_read" | "gws_read" => {
                    let reply_path = self.dir.join(reply_name);
                    self.gh_pool.submit(ReplyTarget::Fifo(reply_path), req);
                }
                _ => {
                    let _ = write_fifo_reply(
                        &self.dir,
                        reply_name,
                        b"{\"ok\":false,\"error\":\"unknown op\"}\n",
                    );
                }
            }
        }
    }

    /// The name of a reply FIFO of a client, in the daemon folder.
    fn is_reply_name(name: &str) -> bool {
        !name.is_empty() && !name.contains('/') && !name.contains("..")
    }

    // ---------------------------------------------------------------------------
    // Debug Log (0600, max 256 KiB ring/truncation, secret-redacted)
    // ---------------------------------------------------------------------------

    fn append_debug_log(dir: &Path, sid: &str, line: &str) {
        let safe_sid: String = sid
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .take(64)
            .collect();
        let name = if safe_sid.is_empty() {
            "debug-0.log".to_string()
        } else {
            format!("debug-{safe_sid}.log")
        };
        let path = dir.join(name);
        let redacted = ipc::redact_secrets(line);

        const MAX_BYTES: u64 = 256 * 1024;
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len().saturating_add(redacted.len() as u64) > MAX_BYTES {
                // Keep the newest 128 KiB
                if let Ok(existing) = std::fs::read(&path) {
                    let keep = existing.len().min(128 * 1024);
                    let tail = &existing[existing.len() - keep..];
                    if let Ok(mut f) = OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .mode(0o600)
                        .open(&path)
                    {
                        let _ = f.write_all(tail);
                        let _ = f.write_all(redacted.as_bytes());
                    }
                    return;
                }
            }
        }

        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)
        {
            let _ = f.write_all(redacted.as_bytes());
        }
    }

    // ---------------------------------------------------------------------------
    // kqueue Helpers
    // ---------------------------------------------------------------------------

    fn kq_add_read(kq: i32, fd: i32) -> bool {
        let ev = libc::kevent {
            ident: fd as libc::uintptr_t,
            filter: libc::EVFILT_READ,
            flags: libc::EV_ADD | libc::EV_ENABLE,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        unsafe { libc::kevent(kq, &ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) >= 0 }
    }

    fn kq_del_read(kq: i32, fd: i32) {
        let ev = libc::kevent {
            ident: fd as libc::uintptr_t,
            filter: libc::EVFILT_READ,
            flags: libc::EV_DELETE,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        unsafe {
            let _ = libc::kevent(kq, &ev, 1, std::ptr::null_mut(), 0, std::ptr::null());
        }
    }

    fn kq_watch_proc(kq: i32, pid: u32) -> bool {
        let ev = libc::kevent {
            ident: pid as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        unsafe { libc::kevent(kq, &ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) >= 0 }
    }

    /// A signal wakes the loop, also one that comes just before the loop sleeps or that
    /// another thread takes.
    fn kq_watch_signal(kq: i32, signal: libc::c_int) {
        let ev = libc::kevent {
            ident: signal as libc::uintptr_t,
            filter: libc::EVFILT_SIGNAL,
            flags: libc::EV_ADD | libc::EV_ENABLE,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        unsafe {
            let _ = libc::kevent(kq, &ev, 1, std::ptr::null_mut(), 0, std::ptr::null());
        }
    }

    // ---------------------------------------------------------------------------
    // Entry Point: `rush --daemon [--dir <path>] [--gate-limit <N>] [--import-state <folder>]`
    // ---------------------------------------------------------------------------

    pub fn run_daemon(args: &[String]) -> i32 {
        let mut dir_override: Option<String> = None;
        let mut storage = None;
        let mut import = None;
        let ncpu = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let mut gate_limit = ((ncpu * 3) / 4).max(2);

        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--dir" => {
                    i += 1;
                    if let Some(d) = args.get(i) {
                        dir_override = Some(d.clone());
                    } else {
                        sys::err("--daemon: --dir requires a path");
                        return 2;
                    }
                }
                "--candidate" => {}
                "--import-state" => {
                    i += 1;
                    let path = args.get(i).filter(|p| !p.is_empty());
                    let Some(path) = path.filter(|_| import.is_none()) else {
                        sys::err("--daemon: --import-state takes one folder, once");
                        return 2;
                    };
                    import = Some(PathBuf::from(path));
                }
                "--state-dir" => {
                    i += 1;
                    let Some(path) = args.get(i) else { return 2 };
                    storage = Some(PathBuf::from(path));
                }
                "--gate-limit" => {
                    i += 1;
                    if let Some(v) = args.get(i).and_then(|s| s.parse::<usize>().ok()) {
                        gate_limit = v.max(1);
                    } else {
                        sys::err("--daemon: --gate-limit requires a positive integer");
                        return 2;
                    }
                }
                other => {
                    sys::err(&format!("--daemon: unknown option '{other}'"));
                    return 2;
                }
            }
            i += 1;
        }

        let dir = ipc::daemon_dir(dir_override.as_deref());
        if let Err(e) = prepare_private_dir(&dir) {
            sys::err(&format!("--daemon: cannot use {}: {e}", dir.display()));
            return 1;
        }

        // Exclusive flock on daemon.lock — if another live daemon holds it, exit 0 cleanly!
        let lock_path = dir.join("daemon.lock");
        let lock_fd = sys::open_plain(
            &lock_path.to_string_lossy(),
            libc::O_CREAT | libc::O_RDWR,
            0o600,
        );
        if lock_fd < 0 {
            sys::err(&format!(
                "--daemon: cannot open {}: {}",
                lock_path.display(),
                sys::strerror(sys::errno())
            ));
            return 1;
        }
        sys::set_cloexec(lock_fd);
        if unsafe { libc::flock(lock_fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = sys::errno();
            sys::close(lock_fd);
            if e == libc::EWOULDBLOCK || e == libc::EAGAIN {
                return 0;
            }
            sys::err(&format!("--daemon: flock failed: {}", sys::strerror(e)));
            return 1;
        }

        let mut state = DaemonState::new(dir.clone(), gate_limit);
        let store = storage.unwrap_or_else(|| {
            let hangar =
                dir == Path::new(&format!("/tmp/hangar-rush-{}", unsafe { libc::getuid() }));
            if hangar || (dir_override.is_none() && std::env::var_os("RUSH_DAEMON_DIR").is_none()) {
                if let Some(home) = std::env::var_os("HOME") {
                    let root = PathBuf::from(home).join("Library/Application Support/Rush");
                    if hangar {
                        return root.join("hangar");
                    }
                    // Multiple sandboxed TMPDIRs can share a HOME. Use a stable
                    // path key, including for differently spelled symlinks.
                    use std::os::unix::ffi::OsStrExt;
                    let runtime = dir.canonicalize().unwrap_or_else(|_| dir.clone());
                    let digest =
                        ring::digest::digest(&ring::digest::SHA256, runtime.as_os_str().as_bytes());
                    let id: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
                    return root.join("standalone").join(id);
                }
            }
            dir.join("state")
        });
        state.import_source = import;
        if let Err(e) = state.restore(store) {
            sys::err(&format!("rush restore: {e}"));
            sys::close(lock_fd);
            return 1;
        }
        if args.iter().any(|a| a == "--gate-limit") {
            state.gate_limit = gate_limit;
        }
        // Write daemon.pid
        let pid = unsafe { libc::getpid() } as u32;
        let pid_path = dir.join("daemon.pid");
        let _ = std::fs::write(&pid_path, format!("{pid}\n"));

        // Setup signal handlers
        SHUTDOWN.store(false, Ordering::SeqCst);
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            libc::signal(
                libc::SIGTERM,
                handle_signal as *const () as libc::sighandler_t,
            );
            libc::signal(
                libc::SIGINT,
                handle_signal as *const () as libc::sighandler_t,
            );
        }

        // Bind telem.sock (SOCK_DGRAM, O_NONBLOCK) — tolerate EPERM under Seatbelt
        let telem_path = dir.join("telem.sock");
        let _ = std::fs::remove_file(&telem_path);
        let telem_fd = bind_unix_dgram(&telem_path).unwrap_or(-1);

        // Bind rpc.sock (SOCK_STREAM, O_NONBLOCK) — tolerate EPERM under Seatbelt
        let rpc_path = dir.join("rpc.sock");
        let _ = std::fs::remove_file(&rpc_path);
        let rpc_fd = bind_unix_stream(&rpc_path).unwrap_or(-1);

        // Dual-transport v1.1: always create POSIX FIFOs (`telem.fifo` and `rpc.fifo`)
        // opened O_RDWR | O_NONBLOCK so Seatbelt-sandboxed subagents work natively!
        let telem_fifo_path = dir.join("telem.fifo");
        let telem_fifo_fd = match open_fifo_rdwr(&telem_fifo_path) {
            Ok(fd) => fd,
            Err(e) => {
                sys::err(&format!("--daemon: telem.fifo: {e}"));
                if rpc_fd >= 0 {
                    sys::close(rpc_fd);
                }
                if telem_fd >= 0 {
                    sys::close(telem_fd);
                }
                sys::close(lock_fd);
                return 1;
            }
        };
        let rpc_fifo_path = dir.join("rpc.fifo");
        let rpc_fifo_fd = match open_fifo_rdwr(&rpc_fifo_path) {
            Ok(fd) => fd,
            Err(e) => {
                sys::err(&format!("--daemon: rpc.fifo: {e}"));
                sys::close(telem_fifo_fd);
                if rpc_fd >= 0 {
                    sys::close(rpc_fd);
                }
                if telem_fd >= 0 {
                    sys::close(telem_fd);
                }
                sys::close(lock_fd);
                return 1;
            }
        };

        let kq = unsafe { libc::kqueue() };
        if kq < 0 {
            sys::err(&format!(
                "--daemon: kqueue failed: {}",
                sys::strerror(sys::errno())
            ));
            sys::close(rpc_fifo_fd);
            sys::close(telem_fifo_fd);
            if rpc_fd >= 0 {
                sys::close(rpc_fd);
            }
            if telem_fd >= 0 {
                sys::close(telem_fd);
            }
            sys::close(lock_fd);
            return 1;
        }
        sys::set_cloexec(kq);

        if telem_fd >= 0 {
            kq_add_read(kq, telem_fd);
        }
        if rpc_fd >= 0 {
            kq_add_read(kq, rpc_fd);
        }
        kq_add_read(kq, telem_fifo_fd);
        kq_add_read(kq, rpc_fifo_fd);
        kq_watch_signal(kq, libc::SIGTERM);
        kq_watch_signal(kq, libc::SIGINT);

        state.candidate = args.iter().any(|a| a == "--candidate");
        if !state.candidate {
            let _ = fs::remove_file(dir.join("upgrading"));
        } else if dir.join("upgrading").exists() {
            // If this write fails, the handoff marker expires by itself.
            let _ = state.claim_marker();
        }
        let mut telem_fifo_buf: Vec<u8> = Vec::with_capacity(4096);
        state.adopt(kq, [telem_fd, telem_fifo_fd], &mut telem_fifo_buf);
        // Write initial stats.json so readers see the daemon immediately
        state.flush_stats_atomic();

        let mut events: [libc::kevent; 64] = unsafe { std::mem::zeroed() };
        let mut read_buf = [0u8; 4096];
        let mut rpc_fifo_buf: Vec<u8> = Vec::with_capacity(4096);

        while !SHUTDOWN.load(Ordering::SeqCst) {
            if state.candidate
                && ipc::mono_ns().saturating_sub(state.start_mono_ns) > 10_000_000_000
            {
                break;
            }
            if state
                .prepared
                .is_some_and(|t| ipc::mono_ns().saturating_sub(t) > 10_000_000_000)
            {
                state.cancel()
            }
            let now = ipc::mono_ns();
            state.run_due(kq, now);
            let sleep = state.sleep_ns(now);
            let timeout = libc::timespec {
                tv_sec: (sleep / 1_000_000_000) as libc::time_t,
                tv_nsec: (sleep % 1_000_000_000) as libc::c_long,
            };
            let n = unsafe {
                libc::kevent(
                    kq,
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as libc::c_int,
                    &timeout,
                )
            };
            if n < 0 {
                if sys::errno() == libc::EINTR {
                    continue;
                }
                break;
            }
            for ev in &events[..n as usize] {
                if SHUTDOWN.load(Ordering::SeqCst) {
                    break;
                }
                if ev.filter == libc::EVFILT_WRITE {
                    let fd = ev.ident as i32;
                    if let Some(reply) = state.replies.remove(&fd) {
                        if state.flush_reply(kq, fd, reply) {
                            continue;
                        }
                        if !kq_add_read(kq, fd) {
                            state.close_client(kq, fd);
                            continue;
                        }
                        state.dispatch_lines(kq, fd);
                    }
                    continue;
                }
                if ev.filter == libc::EVFILT_SIGNAL {
                    // The handler may not have run yet on the thread that has the signal.
                    SHUTDOWN.store(true, Ordering::SeqCst);
                    break;
                }

                if ev.filter == libc::EVFILT_PROC {
                    let exited_pid = ev.ident as u32;
                    state.record_proc_exit(exited_pid);
                    continue;
                }

                if ev.filter == libc::EVFILT_READ {
                    let fd = ev.ident as i32;
                    if (telem_fd >= 0 && fd == telem_fd) || fd == telem_fifo_fd {
                        state.read_telemetry(
                            kq,
                            [telem_fd, telem_fifo_fd],
                            &mut telem_fifo_buf,
                            || SHUTDOWN.load(Ordering::SeqCst),
                        );
                    } else if fd == rpc_fifo_fd {
                        loop {
                            let r = sys::read_fd(rpc_fifo_fd, &mut read_buf);
                            if r > 0 {
                                rpc_fifo_buf.extend_from_slice(&read_buf[..r as usize]);
                            } else {
                                break;
                            }
                        }
                        while let Some(pos) = rpc_fifo_buf.iter().position(|&b| b == b'\n') {
                            let line_bytes: Vec<u8> = rpc_fifo_buf.drain(..=pos).collect();
                            let s = String::from_utf8_lossy(&line_bytes[..line_bytes.len() - 1]);
                            if !s.trim().is_empty() {
                                state.handle_fifo_rpc_line(kq, s.trim());
                            }
                        }
                    } else if rpc_fd >= 0 && fd == rpc_fd {
                        // Accept all pending RPC connections
                        loop {
                            let cfd = unsafe {
                                libc::accept(rpc_fd, std::ptr::null_mut(), std::ptr::null_mut())
                            };
                            if cfd < 0 {
                                break;
                            }
                            if !ipc::peer_is_self(ipc::peer_uid(cfd), unsafe { libc::geteuid() }) {
                                sys::close(cfd);
                                continue;
                            }
                            ipc::set_nonblock(cfd);
                            sys::set_cloexec(cfd);
                            kq_add_read(kq, cfd);
                            state.clients.insert(cfd, RpcClient::new());
                        }
                    } else {
                        // Existing RPC client fd
                        let mut closed = false;
                        if state.replies.contains_key(&fd) {
                            continue;
                        }
                        loop {
                            let r = sys::read_fd(fd, &mut read_buf);
                            if r > 0 {
                                if let Some(c) = state.clients.get_mut(&fd) {
                                    c.read_buf.extend_from_slice(&read_buf[..r as usize]);
                                }
                            } else if r == 0 {
                                closed = true;
                                break;
                            } else {
                                let e = sys::errno();
                                if e == libc::EAGAIN || e == libc::EWOULDBLOCK {
                                    break;
                                }
                                closed = true;
                                break;
                            }
                        }

                        let detached = state.dispatch_lines(kq, fd);
                        if !detached && (closed || (ev.flags & libc::EV_EOF) != 0) {
                            state.close_client(kq, fd);
                        }
                    }
                }
            }
        }

        // No new client finds these paths, and each one that waits is told that its
        // request did not run.
        let _ = std::fs::remove_file(&rpc_path);
        let _ = std::fs::remove_file(&rpc_fifo_path);
        state.refuse_waiting(rpc_fd, rpc_fifo_fd, &mut rpc_fifo_buf);
        // Read what clients delivered before the stop. Removing the paths first
        // keeps new senders out, and the time limit covers those already connected.
        let _ = std::fs::remove_file(&telem_path);
        let _ = std::fs::remove_file(&telem_fifo_path);
        // These samples are not new work, so they must not cancel a handoff.
        state.prepared = None;
        let until = ipc::mono_ns() + STOP_READ_NS;
        state.read_telemetry(kq, [telem_fd, telem_fifo_fd], &mut telem_fifo_buf, || {
            ipc::mono_ns() >= until
        });
        // An unactivated candidate has no successor to clear its marker.
        if state.candidate {
            let _ = fs::remove_file(state.dir.join("upgrading"));
        } else if state.handoff {
            // A new write, so that the time for the candidate to start begins now.
            let _ = atomic(&state.dir.join("upgrading"), ipc::MARKER_HANDOFF.as_bytes());
        }
        // Clean shutdown
        state.gh_pool.stop();
        state.stopping = true;
        state.trim_running();
        state.flush_stats_atomic();
        let fds: Vec<i32> = state.clients.keys().copied().collect();
        for cfd in fds {
            sys::close(cfd);
        }
        sys::close(kq);
        sys::close(rpc_fifo_fd);
        sys::close(telem_fifo_fd);
        if rpc_fd >= 0 {
            sys::close(rpc_fd);
        }
        if telem_fd >= 0 {
            sys::close(telem_fd);
        }
        let _ = std::fs::remove_file(&pid_path);
        // A successor takes `daemon.lock` first and then `state.lock`, so free that first.
        state.state_lock = None;
        sys::close(lock_fd);
        0
    }

    /// Create the runtime directory with mode 0700, or accept an existing
    /// one only when it is a real directory that this user owns and no
    /// other user can write to. Files that another user could have placed
    /// there are never trusted.
    fn prepare_private_dir(dir: &Path) -> Result<(), String> {
        use std::os::unix::fs::DirBuilderExt;
        if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
        if !ipc::trusted_daemon_dir(dir) {
            return Err("not a private directory owned by this user".into());
        }
        let dir_c = sys::plain(&dir.to_string_lossy());
        unsafe {
            libc::chmod(dir_c.as_ptr(), 0o700);
        }
        Ok(())
    }

    fn open_fifo_rdwr(path: &Path) -> Result<i32, String> {
        let _ = std::fs::remove_file(path);
        let c = sys::plain(&path.to_string_lossy());
        if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
            return Err(format!("mkfifo failed: {}", sys::strerror(sys::errno())));
        }
        unsafe {
            libc::chmod(c.as_ptr(), 0o600);
        }
        let fd = sys::open_plain(
            &path.to_string_lossy(),
            libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0,
        );
        if fd < 0 {
            return Err(format!("open fifo failed: {}", sys::strerror(sys::errno())));
        }
        Ok(fd)
    }

    fn write_fifo_reply(dir: &Path, reply_name: &str, data: &[u8]) -> bool {
        if reply_name.is_empty() || reply_name.contains('/') || reply_name.contains("..") {
            return false;
        }
        write_fifo_path(&dir.join(reply_name), data)
    }

    fn write_fifo_path(path: &Path, data: &[u8]) -> bool {
        let Ok(fd) = ipc::fifo_writer(path) else {
            return false;
        };
        // Clear O_NONBLOCK after non-blocking open succeeded so large replies write completely
        unsafe {
            let fl = libc::fcntl(fd, libc::F_GETFL);
            if fl >= 0 {
                libc::fcntl(fd, libc::F_SETFL, fl & !libc::O_NONBLOCK);
            }
        }
        let ok = sys::write_all(fd, data);
        sys::close(fd);
        ok
    }

    fn bind_unix_dgram(path: &Path) -> Result<i32, String> {
        let (addr, len) = ipc::make_sockaddr_un(path)?;
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_DGRAM, 0) };
        if fd < 0 {
            return Err(format!("socket failed: {}", sys::strerror(sys::errno())));
        }
        ipc::set_nonblock(fd);
        sys::set_cloexec(fd);
        // Bump receive buffer to 1 MiB for high-concurrency telemetry bursts (150+ workers)
        let rcvbuf: libc::c_int = 1024 * 1024;
        unsafe {
            let _ = libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                &rcvbuf as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
        if unsafe {
            libc::bind(
                fd,
                &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                len,
            )
        } < 0
        {
            let e = sys::errno();
            sys::close(fd);
            return Err(format!("bind failed: {}", sys::strerror(e)));
        }
        let c = sys::plain(&path.to_string_lossy());
        unsafe {
            libc::chmod(c.as_ptr(), 0o600);
        }
        Ok(fd)
    }

    fn bind_unix_stream(path: &Path) -> Result<i32, String> {
        let (addr, len) = ipc::make_sockaddr_un(path)?;
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        if fd < 0 {
            return Err(format!("socket failed: {}", sys::strerror(sys::errno())));
        }
        ipc::set_nonblock(fd);
        sys::set_cloexec(fd);
        if unsafe {
            libc::bind(
                fd,
                &addr as *const libc::sockaddr_un as *const libc::sockaddr,
                len,
            )
        } < 0
        {
            let e = sys::errno();
            sys::close(fd);
            return Err(format!("bind failed: {}", sys::strerror(e)));
        }
        if unsafe { libc::listen(fd, 128) } < 0 {
            let e = sys::errno();
            sys::close(fd);
            return Err(format!("listen failed: {}", sys::strerror(e)));
        }
        let c = sys::plain(&path.to_string_lossy());
        unsafe {
            libc::chmod(c.as_ptr(), 0o600);
        }
        Ok(fd)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering as AtomOrd};

        static TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

        fn temp_dir(tag: &str) -> PathBuf {
            let n = TMP_SEQ.fetch_add(1, AtomOrd::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("rush-unit-daemon-{}-{tag}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        fn make_socketpair() -> (i32, i32) {
            let mut sp = [0i32; 2];
            assert_eq!(
                unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, sp.as_mut_ptr()) },
                0
            );
            (sp[0], sp[1])
        }

        #[test]
        fn daemon_state_telemetry_routes_and_debug_log_rotation() {
            let dir = temp_dir("state");
            let kq = unsafe { libc::kqueue() };
            assert!(kq >= 0);

            let mut st = DaemonState::new(dir.clone(), 2);
            // Enable debug trace for session s1
            st.sessions.entry("s1".into()).or_default().debug_trace = true;

            // pid=0 ignored
            st.record_start(kq, &Json::Object(vec![("pid".into(), Json::Int(0))]));
            st.record_exec_upgrade(kq, &Json::Object(vec![("pid".into(), Json::Int(0))]));

            // Exercise all routes through start -> end (and duplicate pid finalize + exec_handoff ESRCH)
            let routes = [
                ("rush_inproc", ""),
                ("rush_daemon", ""),
                ("rush_ext", ""),
                ("fallback_zsh", "zsh_only"),
                ("fallback_bash", "bash_only"),
                ("fallback_sh", "sh_only"),
                ("blocked", ""),
                ("custom_route", ""),
            ];
            for (idx, (route, reason)) in routes.iter().enumerate() {
                let pid = (1000 + idx) as i64;
                let start = Json::Object(vec![
                    ("pid".into(), Json::Int(pid)),
                    ("sid".into(), Json::Str("s1".into())),
                    ("ts".into(), Json::Int(1000)),
                    ("route".into(), Json::Str((*route).into())),
                    ("reason".into(), Json::Str((*reason).into())),
                    ("form".into(), Json::Str(format!("form-{idx}"))),
                    ("exec".into(), Json::Bool(false)),
                ]);
                st.record_start(kq, &start);
                if idx == 0 {
                    // Starting same pid again finalizes previous
                    st.record_start(kq, &start);
                }
                let end = Json::Object(vec![
                    ("pid".into(), Json::Int(pid)),
                    ("ts".into(), Json::Int(5_000_000)),
                    ("cpu_us".into(), Json::Int(250)),
                    ("gate_wait_us".into(), Json::Int(10)),
                    ("route".into(), Json::Str((*route).into())),
                ]);
                st.record_end(&end);
            }

            // exec_handoff on dead pid -> ESRCH immediate finalize
            let dead_pid = 999_999i64;
            st.record_start(
                kq,
                &Json::Object(vec![
                    ("pid".into(), Json::Int(dead_pid)),
                    ("sid".into(), Json::Str("s1".into())),
                    ("route".into(), Json::Str("rush_ext".into())),
                    ("exec".into(), Json::Bool(true)),
                ]),
            );
            assert!(!st.active_cmds.contains_key(&(dead_pid as u32)));

            // exec_upgrade on dead pid -> ESRCH immediate finalize
            st.record_start(
                kq,
                &Json::Object(vec![
                    ("pid".into(), Json::Int(dead_pid)),
                    ("sid".into(), Json::Str("s1".into())),
                    ("route".into(), Json::Str("rush_inproc".into())),
                    ("exec".into(), Json::Bool(false)),
                ]),
            );
            st.record_exec_upgrade(
                kq,
                &Json::Object(vec![
                    ("pid".into(), Json::Int(dead_pid)),
                    ("route".into(), Json::Str("fallback_zsh".into())),
                ]),
            );
            assert!(!st.active_cmds.contains_key(&(dead_pid as u32)));

            // `query_pid_cpu_us` for self and invalid pid
            let _ = query_pid_cpu_us(std::process::id());
            assert_eq!(query_pid_cpu_us(999_999), 0);

            // `record_proc_exit` on active cmd
            let my_pid = std::process::id();
            st.record_start(
                kq,
                &Json::Object(vec![
                    ("pid".into(), Json::Int(my_pid as i64)),
                    ("sid".into(), Json::Str("s1".into())),
                    ("route".into(), Json::Str("rush_ext".into())),
                    ("exec".into(), Json::Bool(true)),
                ]),
            );
            st.record_proc_exit(my_pid);

            let status = st.status_json();
            assert!(status.get_u64("total_calls").unwrap() >= 10);
            assert_eq!(status.get_u64("fallback_zsh_calls").unwrap(), 2);
            assert_eq!(status.get_u64("fallback_bash_calls").unwrap(), 1);
            assert_eq!(status.get_u64("fallback_sh_calls").unwrap(), 1);
            assert_eq!(status.get_u64("blocked_calls").unwrap(), 1);

            st.flush_stats_atomic();
            assert!(dir.join("stats.json").exists());

            // Debug log rotation (> 256 KiB) + empty safe_sid -> debug-0.log
            append_debug_log(&dir, "!!!", "hello\n");
            assert!(dir.join("debug-0.log").exists());
            let big = "x".repeat(200 * 1024) + "\n";
            append_debug_log(&dir, "rot", &big);
            append_debug_log(&dir, "rot", &big);
            let meta = std::fs::metadata(dir.join("debug-rot.log")).unwrap();
            assert!(meta.len() > 256 * 1024 && meta.len() < 360 * 1024);

            sys::close(kq);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn daemon_uds_and_fifo_rpc_gate_and_pool() {
            let dir = temp_dir("rpc");
            let kq = unsafe { libc::kqueue() };
            assert!(kq >= 0);
            let mut st = DaemonState::new(dir.clone(), 1);

            let (s1, c1) = make_socketpair();
            let (s2, c2) = make_socketpair();
            st.clients.insert(s1, RpcClient::new());
            st.clients.insert(s2, RpcClient::new());

            // Invalid JSON, unknown op, status, set_gate (missing + valid), set_debug, reset_stats, gate_release
            assert!(!st.handle_rpc_line(kq, s1, "{bad"));
            assert!(ipc::read_line_fd(c1).unwrap().contains("invalid json"));
            assert!(!st.handle_rpc_line(kq, s1, r#"{"op":"nope"}"#));
            assert!(ipc::read_line_fd(c1).unwrap().contains("unknown op"));
            assert!(!st.handle_rpc_line(kq, s1, r#"{"op":"status"}"#));
            assert!(ipc::read_line_fd(c1).unwrap().contains("daemon_pid"));
            assert!(!st.handle_rpc_line(kq, s1, r#"{"op":"set_gate"}"#));
            assert!(ipc::read_line_fd(c1).unwrap().contains("missing limit"));
            assert!(!st.handle_rpc_line(kq, s1, r#"{"op":"set_gate","limit":1}"#));
            assert!(ipc::read_line_fd(c1).unwrap().contains("gate_limit"));
            assert!(!st.handle_rpc_line(
                kq,
                s1,
                r#"{"op":"set_debug","session_id":"s1","enabled":true}"#
            ));
            assert!(ipc::read_line_fd(c1).unwrap().contains("\"ok\":true"));
            assert!(!st.handle_rpc_line(kq, s1, r#"{"op":"reset_stats"}"#));
            assert!(ipc::read_line_fd(c1).unwrap().contains("\"ok\":true"));
            assert!(!st.handle_rpc_line(kq, s1, r#"{"op":"gate_release","pid":999}"#));
            assert!(ipc::read_line_fd(c1).unwrap().contains("\"ok\":true"));

            // Gate acquire: c1 gets slot, c1 duplicate immediate ok, c2 queues, closing c1 drains c2!
            assert!(!st.handle_rpc_line(kq, s1, r#"{"op":"gate_acquire"}"#));
            assert!(ipc::read_line_fd(c1).unwrap().contains("\"ok\":true"));
            assert!(!st.handle_rpc_line(kq, s1, r#"{"op":"gate_acquire"}"#));
            assert!(ipc::read_line_fd(c1).unwrap().contains("\"ok\":true"));
            assert!(!st.handle_rpc_line(kq, s2, r#"{"op":"gate_acquire"}"#));
            assert_eq!(st.gate_queue.len(), 1);
            st.close_client(kq, s1);
            assert!(ipc::read_line_fd(c2).unwrap().contains("\"ok\":true"));
            st.close_client(kq, s2);
            sys::close(c1);
            sys::close(c2);

            // Detached worker pool dispatch (offline fallback, zero network): gh_read, gh_write, glab_read, glab_write, gcloud_read
            for op in [
                "gh_read",
                "gh_write",
                "glab_read",
                "glab_write",
                "gcloud_read",
            ] {
                let (sa, ca) = make_socketpair();
                st.clients.insert(sa, RpcClient::new());
                let req = format!(r#"{{"op":"{op}","argv":[]}}"#);
                assert!(st.handle_rpc_line(kq, sa, &req));
                let reply = ipc::read_line_fd(ca).unwrap();
                assert!(reply.contains("\"ok\""));
                sys::close(ca);
            }

            // FIFO RPC coverage
            let make_reply_fifo = |name: &str| -> i32 {
                let p = dir.join(name);
                let c = sys::plain(&p.to_string_lossy());
                let _ = std::fs::remove_file(&p);
                assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
                let rfd = sys::open_plain(&p.to_string_lossy(), libc::O_RDWR | libc::O_CLOEXEC, 0);
                assert!(rfd >= 0);
                rfd
            };
            st.handle_fifo_rpc_line(kq, "{bad");
            st.handle_fifo_rpc_line(kq, r#"{"op":"status","reply":"../escape"}"#);
            assert!(!write_fifo_reply(&dir, "../bad", b"x"));
            assert!(!write_fifo_path(&dir.join("no-such-fifo"), b"x"));

            let rf = make_reply_fifo("r1.fifo");
            st.handle_fifo_rpc_line(kq, r#"{"op":"set_gate","reply":"r1.fifo"}"#);
            assert!(ipc::read_line_fd(rf).unwrap().contains("missing limit"));
            st.handle_fifo_rpc_line(kq, r#"{"op":"set_gate","limit":1,"reply":"r1.fifo"}"#);
            assert!(ipc::read_line_fd(rf).unwrap().contains("gate_limit"));
            st.handle_fifo_rpc_line(
                kq,
                r#"{"op":"set_debug","session_id":"f1","enabled":false,"reply":"r1.fifo"}"#,
            );
            assert!(ipc::read_line_fd(rf).unwrap().contains("\"ok\":true"));
            st.handle_fifo_rpc_line(kq, r#"{"op":"reset_stats","reply":"r1.fifo"}"#);
            assert!(ipc::read_line_fd(rf).unwrap().contains("\"ok\":true"));
            st.handle_fifo_rpc_line(kq, r#"{"op":"status","reply":"r1.fifo"}"#);
            assert!(ipc::read_line_fd(rf).unwrap().contains("daemon_pid"));
            st.handle_fifo_rpc_line(kq, r#"{"op":"unknown","reply":"r1.fifo"}"#);
            assert!(ipc::read_line_fd(rf).unwrap().contains("unknown op"));
            st.handle_fifo_rpc_line(kq, r#"{"op":"gate_acquire","pid":0,"reply":"r1.fifo"}"#);
            assert!(ipc::read_line_fd(rf).unwrap().contains("missing pid"));

            let my_pid = std::process::id();
            st.handle_fifo_rpc_line(
                kq,
                &format!(r#"{{"op":"gate_acquire","pid":{my_pid},"reply":"r1.fifo"}}"#),
            );
            assert!(ipc::read_line_fd(rf).unwrap().contains("\"ok\":true"));
            // Duplicate acquire on same pid
            st.handle_fifo_rpc_line(
                kq,
                &format!(r#"{{"op":"gate_acquire","pid":{my_pid},"reply":"r1.fifo"}}"#),
            );
            assert!(ipc::read_line_fd(rf).unwrap().contains("\"ok\":true"));
            // Dead pid queued directly -> skipped in drain_gate_queue
            st.fifo_gate_queue.push_back(FifoGateWaiter {
                pid: 999_999,
                lease: 0,
                reply_name: "r1.fifo".into(),
                enqueued_ns: 0,
                group: None,
            });
            st.handle_fifo_rpc_line(kq, &format!(r#"{{"op":"gate_release","pid":{my_pid}}}"#));
            assert_eq!(st.gate_active, 0);

            // Gate group sharing, queued group wake-up, join-only verification, and FIFO per-lease release
            let (g1s, g1c) = make_socketpair();
            let (g2s, g2c) = make_socketpair();
            let (g3s, g3c) = make_socketpair();
            st.clients.insert(g1s, RpcClient::new());
            st.clients.insert(g2s, RpcClient::new());
            st.clients.insert(g3s, RpcClient::new());
            // g1 acquires group "grpA"; g2 joins "grpA" without consuming a second slot
            assert!(!st.handle_rpc_line(kq, g1s, r#"{"op":"gate_acquire","group":"grpA"}"#));
            let r_g1 = ipc::read_line_fd(g1c).unwrap();
            assert!(r_g1.contains("\"group\":true") && r_g1.contains("\"active_group\":\"grpA\""));
            assert_eq!(st.gate_active, 1);
            assert!(!st.handle_rpc_line(kq, g2s, r#"{"op":"gate_acquire","group":"grpA"}"#));
            assert!(ipc::read_line_fd(g2c)
                .unwrap()
                .contains("\"active_group\":\"grpA\""));
            assert_eq!(st.gate_active, 1);
            // g3 with a different group queues; another FIFO waiter in "grpB" also queues
            assert!(!st.handle_rpc_line(kq, g3s, r#"{"op":"gate_acquire","group":"grpB"}"#));
            st.handle_fifo_rpc_line(
                kq,
                &format!(
                    r#"{{"op":"gate_acquire","pid":{my_pid},"lease":42,"group":"grpB","reply":"r1.fifo"}}"#
                ),
            );
            assert_eq!(st.gate_queue.len(), 1);
            assert_eq!(st.fifo_gate_queue.len(), 1);
            // Closing g1 leaves g2 holding "grpA", so gate_active stays 1 and grpB stays queued
            st.close_client(kq, g1s);
            assert_eq!(st.gate_active, 1);
            assert_eq!(st.gate_queue.len(), 1);
            // Closing g2 frees "grpA" and wakes BOTH g3 (UDS) and FIFO lease 42 in "grpB"
            st.close_client(kq, g2s);
            assert!(ipc::read_line_fd(g3c)
                .unwrap()
                .contains("\"active_group\":\"grpB\""));
            assert!(ipc::read_line_fd(rf)
                .unwrap()
                .contains("\"active_group\":\"grpB\""));
            assert_eq!(st.gate_active, 1);
            assert_eq!(st.gate_queue.len(), 0);
            assert_eq!(st.fifo_gate_queue.len(), 0);
            // A second FIFO lease on the same pid joins "grpB"; releasing lease 42 keeps lease 43 active
            st.handle_fifo_rpc_line(
                kq,
                &format!(
                    r#"{{"op":"gate_acquire","pid":{my_pid},"lease":43,"join":"grpB","reply":"r1.fifo"}}"#
                ),
            );
            assert!(ipc::read_line_fd(rf)
                .unwrap()
                .contains("\"active_group\":\"grpB\""));
            st.close_client(kq, g3s);
            assert_eq!(st.gate_active, 1);
            st.handle_fifo_rpc_line(
                kq,
                &format!(r#"{{"op":"gate_release","pid":{my_pid},"lease":42}}"#),
            );
            assert_eq!(st.gate_active, 1);
            st.handle_fifo_rpc_line(
                kq,
                &format!(r#"{{"op":"gate_release","pid":{my_pid},"lease":43}}"#),
            );
            assert_eq!(st.gate_active, 0);
            assert!(st.gate_groups.is_empty());
            // Stale join after "grpB" released must NOT bypass when slot is held by "grpC"
            let (g4s, g4c) = make_socketpair();
            let (g5s, g5c) = make_socketpair();
            st.clients.insert(g4s, RpcClient::new());
            st.clients.insert(g5s, RpcClient::new());
            assert!(!st.handle_rpc_line(kq, g4s, r#"{"op":"gate_acquire","group":"grpC"}"#));
            assert!(ipc::read_line_fd(g4c)
                .unwrap()
                .contains("\"active_group\":\"grpC\""));
            assert!(!st.handle_rpc_line(
                kq,
                g5s,
                r#"{"op":"gate_acquire","join":"grpB","group":"grpD"}"#
            ));
            assert_eq!(st.gate_queue.len(), 1);
            st.close_client(kq, g4s);
            assert!(ipc::read_line_fd(g5c)
                .unwrap()
                .contains("\"active_group\":\"grpD\""));
            st.close_client(kq, g5s);
            assert_eq!(st.gate_active, 0);
            for fd in [g1c, g2c, g3c, g4c, g5c] {
                sys::close(fd);
            }

            // FIFO pool dispatch
            st.handle_fifo_rpc_line(kq, r#"{"op":"gcloud_read","argv":[],"reply":"r1.fifo"}"#);
            assert!(ipc::read_line_fd(rf).unwrap().contains("\"ok\""));

            sys::close(rf);
            st.gh_pool.stop();
            sys::close(kq);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn daemon_cli_errors_and_live_loop_shutdown() {
            assert_eq!(run_daemon(&["--dir".into()]), 2);
            assert_eq!(run_daemon(&["--gate-limit".into(), "nope".into()]), 2);
            assert_eq!(run_daemon(&["--bogus".into()]), 2);
            // Uncreatable daemon dir (`cannot create`)
            assert_eq!(
                run_daemon(&["--dir".into(), "/dev/null/sub_rush_d".into()]),
                1
            );
            // `telem.fifo` and `rpc.fifo` creation failures (pre-existing directory at fifo path)
            let bad_tf = PathBuf::from(format!("/tmp/rd-{}-badtf", std::process::id()));
            let _ = std::fs::remove_dir_all(&bad_tf);
            std::fs::create_dir_all(bad_tf.join("telem.fifo")).unwrap();
            assert_eq!(
                run_daemon(&["--dir".into(), bad_tf.to_string_lossy().into_owned()]),
                1
            );
            let _ = std::fs::remove_dir_all(&bad_tf);

            let bad_rf = PathBuf::from(format!("/tmp/rd-{}-badrf", std::process::id()));
            let _ = std::fs::remove_dir_all(&bad_rf);
            std::fs::create_dir_all(bad_rf.join("rpc.fifo")).unwrap();
            assert_eq!(
                run_daemon(&["--dir".into(), bad_rf.to_string_lossy().into_owned()]),
                1
            );
            let _ = std::fs::remove_dir_all(&bad_rf);

            // Use a short `/tmp/rd-<pid>` path so macOS 104-byte sockaddr_un never truncates on CI!
            let dir = PathBuf::from(format!("/tmp/rd-{}-live", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let dir_s = dir.to_string_lossy().into_owned();
            let dir_client = dir.clone();
            let t = std::thread::spawn(move || {
                run_daemon(&["--dir".into(), dir_s, "--gate-limit".into(), "1".into()])
            });

            // Wait until stats.json appears
            for _ in 0..50 {
                if dir_client.join("stats.json").exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(dir_client.join("stats.json").exists());

            // Second daemon instance sees flock busy and exits 0 immediately
            assert_eq!(
                run_daemon(&["--dir".into(), dir_client.to_string_lossy().into_owned()]),
                0
            );

            // Send status RPC (over UDS if permitted, else FIFO)
            let resp = ipc::rpc_call(
                &dir_client,
                &Json::Object(vec![("op".into(), Json::Str("status".into()))]),
                1000,
            )
            .unwrap();
            assert_eq!(resp.get_bool("ok"), Some(true));

            // Exercise UDS `telem.sock` + chunked UDS `rpc.sock` + gate queueing + EOF release when UDS is permitted (CI/non-sandbox)
            let telem_sock = dir_client.join("telem.sock");
            if telem_sock.exists() {
                if let Ok(sock) = std::os::unix::net::UnixDatagram::unbound() {
                    let pkt = format!(
                        "{{\"ev\":\"start\",\"pid\":{},\"sid\":\"u\",\"route\":\"rush_inproc\",\"form\":\"uds_test\"}}\n",
                        std::process::id()
                    );
                    let _ = sock.send_to(pkt.as_bytes(), &telem_sock);
                }
            }
            let rpc_sock = dir_client.join("rpc.sock");
            if rpc_sock.exists() {
                if let Ok(fd1) = ipc::connect_unix_stream(&rpc_sock, 500) {
                    // Send a chunked RPC line in 2 writes to exercise `read_buf` assembly + gate_acquire
                    let req = format!(
                        "{{\"op\":\"gate_acquire\",\"pid\":{},\"session_id\":\"u\",\"tool\":\"cargo\",\"weight\":1}}\n",
                        std::process::id()
                    );
                    let half = req.len() / 2;
                    sys::write_all(fd1, &req.as_bytes()[..half]);
                    std::thread::sleep(std::time::Duration::from_millis(15));
                    sys::write_all(fd1, &req.as_bytes()[half..]);
                    let line1 = ipc::read_line_fd(fd1).unwrap_or_default();
                    assert!(line1.contains("\"ok\":true"));

                    // Second client queues behind fd1, then wakes when fd1 closes (EOF release -> drain_gate_queue!)
                    if let Ok(fd2) = ipc::connect_unix_stream(&rpc_sock, 500) {
                        let req2 = format!(
                            "{{\"op\":\"gate_acquire\",\"pid\":{},\"session_id\":\"u2\",\"tool\":\"cargo\",\"weight\":1}}\n",
                            std::process::id()
                        );
                        sys::write_all(fd2, req2.as_bytes());
                        std::thread::sleep(std::time::Duration::from_millis(25));
                        sys::close(fd1); // triggers EOF cleanup + drain_gate_queue!
                        let line2 = ipc::read_line_fd(fd2).unwrap_or_default();
                        assert!(line2.contains("\"ok\":true"));
                        sys::close(fd2);
                    } else {
                        sys::close(fd1);
                    }
                }
            }

            // Exercise FIFO gate acquire + queued FIFO gate acquire + release (covers `fifo_gate_queue` & `drain_gate_queue`)
            let my_pid = std::process::id();
            let ppid = unsafe { libc::getppid() as u32 };
            let g1 = ipc::rpc_call_fifo(
                &dir_client,
                &Json::Object(vec![
                    ("op".into(), Json::Str("gate_acquire".into())),
                    ("pid".into(), Json::Int(my_pid as i64)),
                    ("session_id".into(), Json::Str("f1".into())),
                    ("tool".into(), Json::Str("cargo".into())),
                    ("weight".into(), Json::Int(1)),
                ]),
                1000,
            );
            assert!(g1.is_ok());
            let dir_q = dir_client.clone();
            let q_thread = std::thread::spawn(move || {
                ipc::rpc_call_fifo(
                    &dir_q,
                    &Json::Object(vec![
                        ("op".into(), Json::Str("gate_acquire".into())),
                        ("pid".into(), Json::Int(ppid as i64)),
                        ("session_id".into(), Json::Str("f2".into())),
                        ("tool".into(), Json::Str("cargo".into())),
                        ("weight".into(), Json::Int(1)),
                    ]),
                    2000,
                )
            });
            std::thread::sleep(std::time::Duration::from_millis(60));
            let _ = ipc::rpc_call_fifo(
                &dir_client,
                &Json::Object(vec![
                    ("op".into(), Json::Str("gate_release".into())),
                    ("pid".into(), Json::Int(my_pid as i64)),
                ]),
                1000,
            );
            let g2 = q_thread.join().unwrap();
            assert!(g2.is_ok());
            let _ = ipc::rpc_call_fifo(
                &dir_client,
                &Json::Object(vec![
                    ("op".into(), Json::Str("gate_release".into())),
                    ("pid".into(), Json::Int(ppid as i64)),
                ]),
                1000,
            );
            let _ = ipc::rpc_call_fifo(
                &dir_client,
                &Json::Object(vec![
                    ("op".into(), Json::Str("set_gate".into())),
                    ("limit".into(), Json::Int(2)),
                ]),
                1000,
            );

            // Send telemetry via FIFO (including a dead pid to exercise EVFILT_TIMER reaping)
            let tf = dir_client.join("telem.fifo");
            let tfd = sys::open_plain(&tf.to_string_lossy(), libc::O_WRONLY | libc::O_NONBLOCK, 0);
            if tfd >= 0 {
                let msg = format!(
                    "{{\"ev\":\"start\",\"pid\":{},\"sid\":\"t\",\"route\":\"rush_inproc\",\"form\":\"echo\"}}\n{{\"ev\":\"end\",\"pid\":{},\"cpu_us\":5}}\n{{\"ev\":\"start\",\"pid\":999998,\"sid\":\"t\",\"route\":\"rush_inproc\",\"form\":\"dead\"}}\n",
                    std::process::id(),
                    std::process::id()
                );
                sys::write_all(tfd, msg.as_bytes());
                sys::close(tfd);
            }
            std::thread::sleep(std::time::Duration::from_millis(2150));

            // Error paths on helpers
            assert!(open_fifo_rdwr(&dir_client.join("no_dir/x.fifo")).is_err());
            assert!(bind_unix_dgram(&dir_client.join("no_dir/x.sock")).is_err());
            assert!(bind_unix_stream(&dir_client.join("no_dir/x.sock")).is_err());

            // Trigger clean shutdown via signal handler helper
            handle_signal(libc::SIGTERM);
            assert_eq!(t.join().unwrap(), 0);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

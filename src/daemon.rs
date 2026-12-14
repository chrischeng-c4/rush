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
    use std::collections::{HashMap, HashSet, VecDeque};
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
    use crate::ipc::{self, Json};
    use crate::sys;

    static SHUTDOWN: AtomicBool = AtomicBool::new(false);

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
        pid: u32,
        session_id: String,
        start_mono_ns: u64,
        route: String,
        reason: String,
        form: String,
        #[allow(dead_code)]
        exec_handoff: bool,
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

    struct RpcClient {
        read_buf: Vec<u8>,
        holding_gate: bool,
        queued_gate: bool,
        gate_enqueued_ns: u64,
    }

    enum ReplyTarget {
        Fd(i32),
        Fifo(PathBuf),
    }

    struct GhPool {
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
                            let resp = if op == "gcloud_read" {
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
                        }
                    });
            }
        }

        fn submit(self: &Arc<Self>, target: ReplyTarget, req: Json) {
            self.ensure_started();
            if let Ok(mut q) = self.queue.lock() {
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

    struct DaemonState {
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
        total_cpu_us: u64,
        total_wall_us: u64,
        estimated_saved_cpu_us: u64,
        gate_limit: usize,
        gate_active: usize,
        gate_queue: VecDeque<i32>,
        fifo_gate_holders: HashSet<u32>,
        fifo_gate_queue: VecDeque<(u32, String, u64)>,
        total_gate_wait_us: u64,
        sessions: HashMap<String, SessionStats>,
        forms: HashMap<(String, String), FormStats>, // (form, route) -> stats
        fallbacks: HashMap<String, u64>,             // reason -> count
        active_cmds: HashMap<u32, ActiveCmd>,
        clients: HashMap<i32, RpcClient>,
        dirty: bool,
        gh_pool: Arc<GhPool>,
    }

    impl DaemonState {
        fn new(dir: PathBuf, gate_limit: usize) -> Self {
            DaemonState {
                dir,
                pid: unsafe { libc::getpid() } as u32,
                start_mono_ns: ipc::mono_ns(),
                total_calls: 0,
                rush_inproc_calls: 0,
                rush_daemon_calls: 0,
                rush_ext_calls: 0,
                fallback_zsh_calls: 0,
                fallback_bash_calls: 0,
                fallback_sh_calls: 0,
                blocked_calls: 0,
                total_cpu_us: 0,
                total_wall_us: 0,
                estimated_saved_cpu_us: 0,
                gate_limit: gate_limit.max(1),
                gate_active: 0,
                gate_queue: VecDeque::new(),
                fifo_gate_holders: HashSet::new(),
                fifo_gate_queue: VecDeque::new(),
                total_gate_wait_us: 0,
                sessions: HashMap::new(),
                forms: HashMap::new(),
                fallbacks: HashMap::new(),
                active_cmds: HashMap::new(),
                clients: HashMap::new(),
                dirty: false,
                gh_pool: GhPool::new(),
            }
        }

        fn status_json(&self) -> Json {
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
                .take(50)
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
                .take(50)
                .map(|(reason, &count)| {
                    Json::Object(vec![
                        ("reason".into(), Json::Str(reason.clone())),
                        ("count".into(), Json::Int(count as i64)),
                    ])
                })
                .collect();

            Json::Object(vec![
                ("ok".into(), Json::Bool(true)),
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
            ])
        }

        fn flush_stats_atomic(&mut self) {
            let mut content = self.status_json().to_json_string();
            content.push('\n');
            let tmp_path = self.dir.join(format!("stats.json.tmp.{}", self.pid));
            let final_path = self.dir.join("stats.json");
            if let Ok(mut f) = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp_path)
            {
                if f.write_all(content.as_bytes()).is_ok() {
                    drop(f);
                    let _ = std::fs::rename(&tmp_path, &final_path);
                    self.dirty = false;
                }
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

            // If an earlier command for the same pid was never closed, finalize it first.
            if let Some(prev) = self.active_cmds.remove(&pid) {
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
                pid,
                session_id: sid,
                start_mono_ns: ts,
                route,
                reason,
                form,
                exec_handoff,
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
            let cpu_us = query_pid_cpu_us(pid);
            if let Some(cmd) = self.active_cmds.remove(&pid) {
                self.finalize_cmd(cmd, end_ts, cpu_us, 0);
            }
            self.release_fifo_gate(pid);
        }

        fn release_fifo_gate(&mut self, pid: u32) {
            let mut changed = false;
            if self.fifo_gate_holders.remove(&pid) {
                self.gate_active = self.gate_active.saturating_sub(1);
                changed = true;
            }
            let before = self.fifo_gate_queue.len();
            self.fifo_gate_queue.retain(|(p, _, _)| *p != pid);
            if self.fifo_gate_queue.len() != before {
                changed = true;
            }
            if changed {
                self.dirty = true;
                self.drain_gate_queue();
            }
        }

        fn finalize_cmd(&mut self, cmd: ActiveCmd, end_ts: u64, cpu_us: u64, gate_wait_us: u64) {
            let wall_us = end_ts.saturating_sub(cmd.start_mono_ns) / 1000;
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

            self.total_calls = self.total_calls.saturating_add(1);
            match cmd.route.as_str() {
                "rush_inproc" => {
                    self.rush_inproc_calls += 1;
                    // Estimated CPU saved vs spawning zsh + external tool (~8 ms)
                    self.estimated_saved_cpu_us = self.estimated_saved_cpu_us.saturating_add(8_000);
                }
                "rush_daemon" => {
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
            }

            if !cmd.reason.is_empty() && cmd.route.starts_with("fallback_") {
                *self.fallbacks.entry(cmd.reason).or_insert(0) += 1;
            }

            self.dirty = true;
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
                    let wait_us = ipc::mono_ns().saturating_sub(client.gate_enqueued_ns) / 1000;
                    let resp = format!("{{\"ok\":true,\"wait_us\":{wait_us}}}\n");
                    if sys::write_all(fd, resp.as_bytes()) {
                        client.holding_gate = true;
                        self.gate_active += 1;
                        self.total_gate_wait_us = self.total_gate_wait_us.saturating_add(wait_us);
                        self.dirty = true;
                    } else {
                        self.clients.remove(&fd);
                        sys::close(fd);
                    }
                    continue;
                }
                if let Some((pid, reply_name, enqueued_ns)) = self.fifo_gate_queue.pop_front() {
                    // Verify process is still alive before granting slot
                    if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0
                        && sys::errno() == libc::ESRCH
                    {
                        continue;
                    }
                    let wait_us = ipc::mono_ns().saturating_sub(enqueued_ns) / 1000;
                    let resp = format!("{{\"ok\":true,\"wait_us\":{wait_us}}}\n");
                    if write_fifo_reply(&self.dir, &reply_name, resp.as_bytes()) {
                        if self.fifo_gate_holders.insert(pid) {
                            self.gate_active += 1;
                        }
                        self.total_gate_wait_us = self.total_gate_wait_us.saturating_add(wait_us);
                        self.dirty = true;
                    }
                    continue;
                }
                break;
            }
        }

        fn close_client(&mut self, kq: i32, fd: i32) {
            kq_del_read(kq, fd);
            if let Some(c) = self.clients.remove(&fd) {
                if c.holding_gate {
                    self.gate_active = self.gate_active.saturating_sub(1);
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

        fn handle_rpc_line(&mut self, kq: i32, fd: i32, line: &str) -> bool {
            // Returns true if fd was detached (handed off to gh worker pool) or closed.
            let Ok(req) = Json::parse(line) else {
                let _ = sys::write_all(fd, b"{\"ok\":false,\"error\":\"invalid json\"}\n");
                return false;
            };
            let op = req.get_str("op").unwrap_or("");
            match op {
                "status" => {
                    let mut resp = self.status_json().to_json_string();
                    resp.push('\n');
                    let _ = sys::write_all(fd, resp.as_bytes());
                    false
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
                    self.total_calls = 0;
                    self.rush_inproc_calls = 0;
                    self.rush_daemon_calls = 0;
                    self.rush_ext_calls = 0;
                    self.fallback_zsh_calls = 0;
                    self.fallback_bash_calls = 0;
                    self.fallback_sh_calls = 0;
                    self.blocked_calls = 0;
                    self.total_cpu_us = 0;
                    self.total_wall_us = 0;
                    self.estimated_saved_cpu_us = 0;
                    self.total_gate_wait_us = 0;
                    self.forms.clear();
                    self.fallbacks.clear();
                    for s in self.sessions.values_mut() {
                        s.total_calls = 0;
                    }
                    self.flush_stats_atomic();
                    let _ = sys::write_all(fd, b"{\"ok\":true}\n");
                    false
                }
                "gate_acquire" => {
                    if let Some(client) = self.clients.get_mut(&fd) {
                        if client.holding_gate || client.queued_gate {
                            let _ = sys::write_all(fd, b"{\"ok\":true,\"wait_us\":0}\n");
                            return false;
                        }
                        if self.gate_active < self.gate_limit {
                            client.holding_gate = true;
                            self.gate_active += 1;
                            self.dirty = true;
                            let _ = sys::write_all(fd, b"{\"ok\":true,\"wait_us\":0}\n");
                        } else {
                            client.queued_gate = true;
                            client.gate_enqueued_ns = ipc::mono_ns();
                            self.gate_queue.push_back(fd);
                            self.dirty = true;
                        }
                    }
                    false
                }
                "gh_read" | "gh_write" | "gcloud_read" | "glab_read" | "glab_write" => {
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
                        self.release_fifo_gate(pid as u32);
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
                    self.release_fifo_gate(pid as u32);
                }
                return;
            }
            let reply_name = req.get_str("reply").unwrap_or("");
            if reply_name.is_empty() || reply_name.contains('/') || reply_name.contains("..") {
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
                    self.total_calls = 0;
                    self.rush_inproc_calls = 0;
                    self.rush_daemon_calls = 0;
                    self.rush_ext_calls = 0;
                    self.fallback_zsh_calls = 0;
                    self.fallback_bash_calls = 0;
                    self.fallback_sh_calls = 0;
                    self.blocked_calls = 0;
                    self.total_cpu_us = 0;
                    self.total_wall_us = 0;
                    self.estimated_saved_cpu_us = 0;
                    self.total_gate_wait_us = 0;
                    self.forms.clear();
                    self.fallbacks.clear();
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
                    if self.fifo_gate_holders.contains(&pid) {
                        let _ = write_fifo_reply(
                            &self.dir,
                            reply_name,
                            b"{\"ok\":true,\"wait_us\":0}\n",
                        );
                        return;
                    }
                    // Watch process exit via kqueue EVFILT_PROC | NOTE_EXIT (SIGKILL-proof!)
                    if !kq_watch_proc(kq, pid) {
                        // Process already exited (ESRCH)
                        return;
                    }
                    if self.gate_active < self.gate_limit {
                        if self.fifo_gate_holders.insert(pid) {
                            self.gate_active += 1;
                        }
                        self.dirty = true;
                        let _ = write_fifo_reply(
                            &self.dir,
                            reply_name,
                            b"{\"ok\":true,\"wait_us\":0}\n",
                        );
                    } else {
                        self.fifo_gate_queue.push_back((
                            pid,
                            reply_name.to_string(),
                            ipc::mono_ns(),
                        ));
                        self.dirty = true;
                    }
                }
                "gh_read" | "gh_write" | "gcloud_read" | "glab_read" | "glab_write" => {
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

    fn kq_add_timer(kq: i32, ident: usize, ms: isize) {
        let ev = libc::kevent {
            ident,
            filter: libc::EVFILT_TIMER,
            flags: libc::EV_ADD | libc::EV_ENABLE,
            fflags: 0,
            data: ms,
            udata: std::ptr::null_mut(),
        };
        unsafe {
            let _ = libc::kevent(kq, &ev, 1, std::ptr::null_mut(), 0, std::ptr::null());
        }
    }

    // ---------------------------------------------------------------------------
    // Entry Point: `rush --daemon [--dir <path>] [--gate-limit <N>]`
    // ---------------------------------------------------------------------------

    pub fn run_daemon(args: &[String]) -> i32 {
        let mut dir_override: Option<String> = None;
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
        if let Err(e) = std::fs::create_dir_all(&dir) {
            sys::err(&format!("--daemon: cannot create {}: {e}", dir.display()));
            return 1;
        }
        let dir_c = sys::cstr(&dir.to_string_lossy());
        unsafe {
            libc::chmod(dir_c.as_ptr(), 0o700);
        }

        // Exclusive flock on daemon.lock — if another live daemon holds it, exit 0 cleanly!
        let lock_path = dir.join("daemon.lock");
        let lock_fd = sys::open(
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
        const TIMER_IDENT: usize = 1;
        kq_add_timer(kq, TIMER_IDENT, 2000);

        let mut state = DaemonState::new(dir.clone(), gate_limit);
        // Write initial stats.json so readers see the daemon immediately
        state.flush_stats_atomic();

        let mut events: [libc::kevent; 64] = unsafe { std::mem::zeroed() };
        let mut dgram_buf = [0u8; 8192];
        let mut read_buf = [0u8; 4096];
        let mut telem_fifo_buf: Vec<u8> = Vec::with_capacity(4096);
        let mut rpc_fifo_buf: Vec<u8> = Vec::with_capacity(4096);

        while !SHUTDOWN.load(Ordering::SeqCst) {
            let timeout = libc::timespec {
                tv_sec: 0,
                tv_nsec: 250_000_000,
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
                if ev.filter == libc::EVFILT_TIMER {
                    // Reap any active_cmds whose process was SIGKILLed without sending End
                    let dead_pids: Vec<u32> = state
                        .active_cmds
                        .iter()
                        .filter(|(_, cmd)| !cmd.exec_handoff)
                        .filter(|(&pid, _)| unsafe {
                            libc::kill(pid as libc::pid_t, 0) != 0 && sys::errno() == libc::ESRCH
                        })
                        .map(|(&pid, _)| pid)
                        .collect();
                    for pid in dead_pids {
                        state.record_proc_exit(pid);
                    }
                    if state.dirty {
                        state.flush_stats_atomic();
                    }
                    continue;
                }

                if ev.filter == libc::EVFILT_PROC {
                    let exited_pid = ev.ident as u32;
                    state.record_proc_exit(exited_pid);
                    continue;
                }

                if ev.filter == libc::EVFILT_READ {
                    let fd = ev.ident as i32;
                    if telem_fd >= 0 && fd == telem_fd {
                        // Drain all queued telemetry datagrams
                        loop {
                            let r = unsafe {
                                libc::recvfrom(
                                    telem_fd,
                                    dgram_buf.as_mut_ptr() as *mut libc::c_void,
                                    dgram_buf.len(),
                                    libc::MSG_DONTWAIT,
                                    std::ptr::null_mut(),
                                    std::ptr::null_mut(),
                                )
                            };
                            if r <= 0 {
                                break;
                            }
                            if let Ok(s) = std::str::from_utf8(&dgram_buf[..r as usize]) {
                                if let Ok(msg) = Json::parse(s.trim()) {
                                    match msg.get_str("ev") {
                                        Some("start") => state.record_start(kq, &msg),
                                        Some("exec") => state.record_exec_upgrade(kq, &msg),
                                        Some("end") => state.record_end(&msg),
                                        _ => {}
                                    }
                                }
                            }
                        }
                    } else if fd == telem_fifo_fd {
                        loop {
                            let r = sys::read_fd(telem_fifo_fd, &mut read_buf);
                            if r > 0 {
                                telem_fifo_buf.extend_from_slice(&read_buf[..r as usize]);
                            } else {
                                break;
                            }
                        }
                        while let Some(pos) = telem_fifo_buf.iter().position(|&b| b == b'\n') {
                            let line_bytes: Vec<u8> = telem_fifo_buf.drain(..=pos).collect();
                            let s = String::from_utf8_lossy(&line_bytes[..line_bytes.len() - 1]);
                            if let Ok(msg) = Json::parse(s.trim()) {
                                match msg.get_str("ev") {
                                    Some("start") => state.record_start(kq, &msg),
                                    Some("exec") => state.record_exec_upgrade(kq, &msg),
                                    Some("end") => state.record_end(&msg),
                                    _ => {}
                                }
                            }
                        }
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
                            ipc::set_nonblock(cfd);
                            sys::set_cloexec(cfd);
                            kq_add_read(kq, cfd);
                            state.clients.insert(
                                cfd,
                                RpcClient {
                                    read_buf: Vec::with_capacity(256),
                                    holding_gate: false,
                                    queued_gate: false,
                                    gate_enqueued_ns: 0,
                                },
                            );
                        }
                    } else {
                        // Existing RPC client fd
                        let mut closed = false;
                        let mut detached = false;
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

                        // Process any complete lines
                        loop {
                            let line_opt = state.clients.get_mut(&fd).and_then(|c| {
                                let pos = c.read_buf.iter().position(|&b| b == b'\n')?;
                                let line_bytes: Vec<u8> = c.read_buf.drain(..=pos).collect();
                                Some(
                                    String::from_utf8_lossy(&line_bytes[..line_bytes.len() - 1])
                                        .into_owned(),
                                )
                            });
                            let Some(line) = line_opt else { break };
                            if !line.trim().is_empty() && state.handle_rpc_line(kq, fd, line.trim())
                            {
                                detached = true;
                                break;
                            }
                        }

                        if !detached && (closed || (ev.flags & libc::EV_EOF) != 0) {
                            state.close_client(kq, fd);
                        }
                    }
                }
            }
        }

        // Clean shutdown
        state.gh_pool.stop();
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
        let _ = std::fs::remove_file(&rpc_fifo_path);
        let _ = std::fs::remove_file(&telem_fifo_path);
        let _ = std::fs::remove_file(&rpc_path);
        let _ = std::fs::remove_file(&telem_path);
        let _ = std::fs::remove_file(&pid_path);
        sys::close(lock_fd);
        0
    }

    fn open_fifo_rdwr(path: &Path) -> Result<i32, String> {
        let _ = std::fs::remove_file(path);
        let c = sys::cstr(&path.to_string_lossy());
        if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
            return Err(format!("mkfifo failed: {}", sys::strerror(sys::errno())));
        }
        unsafe {
            libc::chmod(c.as_ptr(), 0o600);
        }
        let fd = sys::open(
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
        let fd = sys::open(
            &path.to_string_lossy(),
            libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0,
        );
        if fd < 0 {
            return false;
        }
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
        let c = sys::cstr(&path.to_string_lossy());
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
        let c = sys::cstr(&path.to_string_lossy());
        unsafe {
            libc::chmod(c.as_ptr(), 0o600);
        }
        Ok(fd)
    }
}

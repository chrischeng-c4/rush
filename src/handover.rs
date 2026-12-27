// The commands that are running while one daemon stops and the next one starts (#352).
//
// A daemon that stops on purpose writes them into the `running` field of `state.json`, and
// the next daemon takes them over. A checkpoint of a daemon that serves does not have the
// field, so a restart after a crash never takes an old list for running commands.

/// The most commands, and bytes of their texts, that one daemon hands to the next. What is
/// over the limit is counted as ended by the daemon that stops.
const CARRY_LIMIT: usize = 512;
const CARRY_BYTES: usize = 256 * 1024;

/// The list of `state.json`, between `restore` and `adopt`.
struct Inherited {
    /// When its writer wrote it, on the monotonic clock.
    at: u64,
    cmds: Vec<ActiveCmd>,
}

/// When the process `pid` started, in microseconds of the wall clock: together they name
/// one process, also after a pid is used again. `None` when there is no such process.
fn process_start(pid: u32) -> Option<u64> {
    let mut mib = [
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_PID,
        libc::c_int::try_from(pid).ok()?,
    ];
    // `struct kinfo_proc`, which starts with `p_starttime`. Unlike `proc_pidinfo`, this
    // also answers for the process of another user.
    let mut info = [0u64; 81];
    let mut size = std::mem::size_of_val(&info);
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            info.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    // The second word holds `tv_usec`, an `i32`, and padding.
    (rc == 0 && size > 0).then(|| info[0] * 1_000_000 + (info[1] & 0xffff_ffff))
}

fn text_len(cmd: &ActiveCmd) -> usize {
    cmd.build.len() + cmd.session_id.len() + cmd.route.len() + cmd.reason.len() + cmd.form.len()
}

fn carried(cmd: &ActiveCmd) -> Json {
    // A command that was taken over keeps its own value: its pid may be used by now.
    // 0 says that the process is gone.
    let born = cmd
        .born
        .or_else(|| process_start(cmd.pid))
        .unwrap_or_default();
    let mut fields = vec![
        ("pid".into(), number(cmd.pid.into())),
        ("born".into(), number(born)),
        ("build".into(), Json::Str(cmd.build.clone())),
        ("sid".into(), Json::Str(cmd.session_id.clone())),
        ("start".into(), number(cmd.start_mono_ns)),
        ("route".into(), Json::Str(cmd.route.clone())),
        ("reason".into(), Json::Str(cmd.reason.clone())),
        ("form".into(), Json::Str(cmd.form.clone())),
        ("exec".into(), Json::Bool(cmd.exec_handoff)),
    ];
    if let Some(layer) = cmd.layer {
        fields.push(("layer".into(), Json::Str(layer.name().into())));
    }
    Json::Object(fields)
}

fn read_carried(j: &Json) -> Option<ActiveCmd> {
    let text = |key| j.get_str(key).map(str::to_string);
    Some(ActiveCmd {
        pid: u32::try_from(j.get_u64("pid")?).ok().filter(|&p| p > 0)?,
        born: Some(j.get_u64("born")?),
        build: text("build")?,
        session_id: text("sid")?,
        start_mono_ns: j.get_u64("start")?,
        route: text("route")?,
        reason: text("reason")?,
        form: text("form")?,
        exec_handoff: j.get_bool("exec")?,
        layer: j.get_str("layer").and_then(Layer::from_name),
    })
}

/// Reads what waits on `fd`. `true` when nothing more can come.
fn read_waiting(fd: i32, into: &mut Vec<u8>) -> bool {
    let mut buf = [0u8; 4096];
    while into.len() <= ipc::RPC_LIMIT {
        let n = sys::read_fd(fd, &mut buf);
        if n <= 0 {
            return n == 0 || sys::errno() != libc::EAGAIN;
        }
        into.extend_from_slice(&buf[..n as usize]);
    }
    true
}

impl DaemonState {
    /// The `running` field, for a checkpoint that the next daemon takes over from.
    fn running_json(&self) -> Option<Json> {
        // A candidate has not served yet: if it is killed, the next one needs the list.
        if !(self.stopping || self.candidate) || self.active_cmds.is_empty() {
            return None;
        }
        Some(Json::Object(vec![
            ("at".into(), number(ipc::mono_ns())),
            (
                "commands".into(),
                Json::Array(self.active_cmds.values().map(carried).collect()),
            ),
        ]))
    }

    fn read_running(&mut self, state: &Json) {
        let Some(running) = state.get("running") else {
            return;
        };
        let Some(at) = running.get_u64("at") else {
            return;
        };
        let cmds = rows(running, "commands")
            .iter()
            .filter_map(read_carried)
            .collect();
        self.inherited = Some(Inherited { at, cmds });
    }

    /// Counts what is over the limit as ended now, so that it is counted once.
    fn trim_running(&mut self) {
        let mut bytes = 0;
        let mut over = Vec::new();
        for (kept, (&pid, cmd)) in self.active_cmds.iter().enumerate() {
            bytes += text_len(cmd);
            if kept >= CARRY_LIMIT || bytes > CARRY_BYTES {
                over.push(pid);
            }
        }
        for pid in over {
            if let Some(cmd) = self.active_cmds.remove(&pid) {
                self.finalize_cmd(cmd, ipc::mono_ns(), 0, 0);
            }
        }
    }

    /// Tracks the commands of the daemon before. One that ended since is counted here,
    /// with the time until that daemon wrote the list: when it ended is not known.
    fn adopt(&mut self, kq: i32, telem: [i32; 2], lines: &mut Vec<u8>) {
        let Some(Inherited { at, cmds }) = self.inherited.take() else {
            return;
        };
        let mut taken = Vec::with_capacity(cmds.len());
        for cmd in cmds {
            let session = self.sessions.entry(cmd.session_id.clone()).or_default();
            session.active_cmds = session.active_cmds.saturating_add(1);
            session.total_calls = session.total_calls.saturating_add(1);
            taken.push((cmd.pid, cmd.born));
            self.active_cmds.insert(cmd.pid, cmd);
        }
        // An `end` that already waits has the CPU time of its command.
        let until = ipc::mono_ns() + STOP_READ_NS;
        self.read_telemetry(kq, telem, lines, || ipc::mono_ns() >= until);
        for (pid, born) in taken {
            let Some(cmd) = self.active_cmds.get(&pid).filter(|c| c.born == born) else {
                continue;
            };
            let exec = cmd.exec_handoff;
            // Watch before the look at the start time, so that no exit comes between.
            let watched = !exec || kq_watch_proc(kq, pid);
            if watched && process_start(pid) == born {
                continue;
            }
            if let Some(cmd) = self.active_cmds.remove(&pid) {
                self.finalize_cmd(cmd, at, 0, 0);
            }
        }
        self.dirty = true;
    }

    /// Answers the requests that wait at a stop with "not run". A client whose request is
    /// only closed cannot tell whether it ran, and must not run it again.
    fn refuse_waiting(&mut self, rpc_fd: i32, rpc_fifo_fd: i32, fifo_lines: &mut Vec<u8>) {
        const REFUSED: &[u8] = b"{\"ok\":false,\"error\":\"upgrading\"}\n";
        // Fails at once when the sandbox denied the bind and `rpc_fd` is -1.
        loop {
            let fd = unsafe { libc::accept(rpc_fd, std::ptr::null_mut(), std::ptr::null_mut()) };
            if fd < 0 {
                break;
            }
            if !ipc::peer_is_self(ipc::peer_uid(fd), unsafe { libc::geteuid() }) {
                sys::close(fd);
                continue;
            }
            ipc::set_nonblock(fd);
            self.clients.insert(fd, RpcClient::new());
        }
        // A client with a request that was not taken, also one that still sends it. A
        // connection whose requests are all answered gets no further line, and neither
        // does one whose reply is half sent.
        let mut open: Vec<i32> = Vec::new();
        for (&fd, client) in &mut self.clients {
            if !self.replies.contains_key(&fd) {
                read_waiting(fd, &mut client.read_buf);
                if !client.served || !client.read_buf.is_empty() {
                    open.push(fd);
                }
            }
        }
        // A request that does not fit into the socket buffer arrives only as it is read.
        let until = ipc::mono_ns() + STOP_READ_NS;
        loop {
            open.retain(|fd| {
                let Some(client) = self.clients.get_mut(fd) else {
                    return false;
                };
                let ended = read_waiting(*fd, &mut client.read_buf);
                let whole = client.read_buf.contains(&b'\n');
                if whole {
                    let _ = sys::write_all(*fd, REFUSED);
                }
                !whole && !ended
            });
            if open.is_empty() || ipc::mono_ns() >= until {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        // None of these was run, also when the request never arrived in full.
        for fd in open {
            let _ = sys::write_all(fd, REFUSED);
        }
        // Their requests are read, and nothing else would ever answer them.
        for (_, name, _) in std::mem::take(&mut self.fifo_gate_queue) {
            let _ = write_fifo_reply(&self.dir, &name, REFUSED);
        }
        read_waiting(rpc_fifo_fd, fifo_lines);
        for line in fifo_lines.split(|&b| b == b'\n') {
            let Ok(req) = Json::parse(String::from_utf8_lossy(line).trim()) else {
                continue;
            };
            if let Some(name) = req.get_str("reply").filter(|n| is_reply_name(n)) {
                let _ = write_fifo_reply(&self.dir, name, REFUSED);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn a_long_list_is_cut_and_the_rest_is_counted() {
    let mut state = DaemonState::new(PathBuf::from("/nonexistent"), 1);
    for pid in 1..=CARRY_LIMIT as u32 + 3 {
        state.active_cmds.insert(
            pid,
            ActiveCmd {
                build: "b".into(),
                pid,
                born: None,
                session_id: "s".into(),
                start_mono_ns: ipc::mono_ns(),
                route: "rush_ext".into(),
                reason: String::new(),
                form: String::new(),
                exec_handoff: true,
                layer: None,
            },
        );
    }
    state.trim_running();
    assert_eq!(state.active_cmds.len(), CARRY_LIMIT);
    assert_eq!(state.total_calls, 3);
}

#[cfg(test)]
#[test]
fn a_taken_over_command_whose_pid_is_used_again_is_counted_once() {
    let mut state = DaemonState::new(PathBuf::from("/nonexistent"), 1);
    // As if this process started later than the command that had its pid.
    let pid = unsafe { libc::getpid() } as u32;
    state.active_cmds.insert(
        pid,
        ActiveCmd {
            build: "b".into(),
            pid,
            born: Some(1),
            session_id: "s".into(),
            start_mono_ns: ipc::mono_ns(),
            route: "rush_ext".into(),
            reason: String::new(),
            form: String::new(),
            exec_handoff: false,
            layer: None,
        },
    );
    let now = ipc::mono_ns();
    // The first look sets the time of the next one.
    state.run_due(-1, now);
    state.run_due(-1, now + TICK_NS + 1);
    state.run_due(-1, now + 2 * TICK_NS + 2);
    assert!(state.active_cmds.is_empty());
    assert_eq!(state.total_calls, 1);
}

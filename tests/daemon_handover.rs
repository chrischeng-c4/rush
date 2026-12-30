//! Issue 352: the handover to a new daemon does not wait for running commands, and the
//! new daemon takes them over. Every daemon here has its own temporary folders, and the
//! "commands" are `sleep` processes of the test.
#![cfg(target_os = "macos")]

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

struct Daemon {
    dir: PathBuf,
    child: Option<Child>,
    env: Vec<(&'static str, String)>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.kill();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Daemon {
    fn new(name: &str) -> Self {
        // The path of a socket must be short.
        let dir = PathBuf::from(format!("/tmp/rdh-{}-{name}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        Daemon {
            dir,
            child: None,
            env: Vec::new(),
        }
    }

    fn start(&mut self) {
        self.start_with(&[]);
    }

    fn start_with(&mut self, args: &[&str]) {
        let mut cmd = common::forge_command(common::RUSH);
        cmd.args(["--daemon", "--dir"])
            .arg(&self.dir)
            .arg("--state-dir")
            .arg(self.dir.join("store"))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        for (name, value) in &self.env {
            cmd.env(name, value);
        }
        // Kept before the wait, so that `drop` stops it also when no reply comes.
        let child = self.child.insert(cmd.spawn().unwrap());
        common::daemon::wait_for_reply(child, &self.dir);
    }

    fn pid(&self) -> u32 {
        self.child.as_ref().unwrap().id()
    }

    fn connect(&self) -> UnixStream {
        let stream = UnixStream::connect(self.dir.join("rpc.sock")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
    }

    fn rpc(&self, request: &str) -> String {
        let mut stream = self.connect();
        writeln!(stream, "{request}").unwrap();
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).unwrap();
        reply
    }

    fn status(&self) -> String {
        self.rpc(r#"{"op":"status"}"#)
    }

    fn wait_status(&self, wanted: &str) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let status = self.status();
            if status.contains(wanted) {
                return;
            }
            assert!(Instant::now() < end, "no {wanted} in {status}");
            sleep(Duration::from_millis(20));
        }
    }

    fn send(&self, event: &str) {
        UnixDatagram::unbound()
            .unwrap()
            .send_to(event.as_bytes(), self.dir.join("telem.sock"))
            .unwrap();
    }

    /// Reports `command` as a running command of session `s1`.
    fn begin(&self, command: &Running, exec: bool) {
        self.send(&format!(
            r#"{{"ev":"start","pid":{},"sid":"s1","route":"rush_ext","form":"tool","build":"abc","exec":{exec}}}"#,
            command.pid()
        ));
    }

    fn end(&self, command: &Running, cpu_us: u64) {
        self.send(&format!(
            r#"{{"ev":"end","pid":{},"cpu_us":{cpu_us}}}"#,
            command.pid()
        ));
    }

    fn state(&self) -> String {
        fs::read_to_string(self.dir.join("store/state.json")).unwrap()
    }

    fn wait_exit(&mut self) {
        let mut child = self.child.take().unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "the daemon did not stop");
            sleep(Duration::from_millis(10));
        }
    }

    fn signal(&self, signal: libc::c_int) {
        assert_eq!(unsafe { libc::kill(self.pid() as libc::pid_t, signal) }, 0);
    }

    fn terminate(&mut self) {
        self.signal(libc::SIGTERM);
        self.wait_exit();
    }

    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn prepare(&self) -> String {
        self.rpc(r#"{"op":"prepare_upgrade"}"#)
    }

    /// What a supervisor does, without any wait.
    fn hand_over(&mut self) {
        let reply = self.prepare();
        assert!(reply.contains("\"ok\":true"), "prepare: {reply}");
        self.shut_down();
    }

    fn shut_down(&mut self) {
        let pid = self.pid();
        let reply = self.rpc(&format!(r#"{{"op":"shutdown_for_upgrade","pid":{pid}}}"#));
        assert!(reply.contains("\"ok\":true"), "shutdown: {reply}");
        self.wait_exit();
    }

    fn successor(&mut self) {
        self.start_with(&["--candidate"]);
        let pid = self.pid();
        let reply = self.rpc(&format!(r#"{{"op":"activate","pid":{pid}}}"#));
        assert!(reply.contains("\"ok\":true"), "activate: {reply}");
    }
}

/// A process of this test that stands for a running command.
struct Running(Child);

impl Running {
    fn new() -> Self {
        Running(
            common::command("/bin/sleep")
                .arg("120")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn finish(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.finish();
    }
}

/// `calls` finished commands, `active` running ones, the same in the session.
fn assert_counts(daemon: &Daemon, calls: u64, active: u64) {
    daemon.wait_status(&format!("\"total_calls\":{calls},\"rush_inproc_calls\""));
    daemon.wait_status(&format!("\"active_commands\":{active},"));
    let status = daemon.status();
    if active > 0 {
        assert!(
            status.contains(&format!("\"id\":\"s1\",\"active_cmds\":{active},")),
            "{status}"
        );
    } else {
        assert!(
            !status.contains("\"id\":\"s1\"")
                || status.contains("\"id\":\"s1\",\"active_cmds\":0,"),
            "{status}"
        );
    }
}

#[test]
fn a_running_exec_program_does_not_block_the_handover() {
    let mut daemon = Daemon::new("exec");
    let mut program = Running::new();
    daemon.start();
    daemon.begin(&program, true);
    daemon.wait_status("\"active_commands\":1,");
    daemon.hand_over();
    daemon.successor();
    assert_counts(&daemon, 0, 1);
    program.finish();
    assert_counts(&daemon, 1, 0);
    // The record has what the old daemon knew about it.
    let history = daemon.rpc(r#"{"op":"history","minutes":30}"#);
    assert!(
        history.contains("\"rush_ext\":1") && history.contains("abc"),
        "{history}"
    );
}

#[test]
fn the_successor_takes_the_end_of_a_running_shell_command() {
    let mut daemon = Daemon::new("shell");
    let command = Running::new();
    daemon.start();
    daemon.begin(&command, false);
    daemon.wait_status("\"active_commands\":1,");
    daemon.hand_over();
    daemon.successor();
    assert_counts(&daemon, 0, 1);
    daemon.end(&command, 37);
    assert_counts(&daemon, 1, 0);
    assert!(daemon.status().contains("\"total_cpu_us\":37,"));
}

#[test]
fn a_killed_shell_command_is_counted_by_the_successor() {
    let mut daemon = Daemon::new("reap");
    let mut command = Running::new();
    daemon.start();
    daemon.begin(&command, false);
    daemon.wait_status("\"active_commands\":1,");
    daemon.hand_over();
    daemon.successor();
    command.finish();
    assert_counts(&daemon, 1, 0);
}

#[test]
fn commands_that_start_and_end_do_not_cancel_a_prepared_handover() {
    let mut daemon = Daemon::new("busy-tabs");
    let first = Running::new();
    let second = Running::new();
    daemon.start();
    daemon.begin(&first, false);
    daemon.wait_status("\"active_commands\":1,");
    let reply = daemon.prepare();
    assert!(reply.contains("\"ok\":true"), "{reply}");
    daemon.begin(&second, false);
    daemon.end(&first, 1);
    daemon.wait_status("\"total_calls\":1,");
    daemon.shut_down();
    daemon.successor();
    assert_counts(&daemon, 1, 1);
}

#[test]
fn a_gate_in_use_blocks_the_handover() {
    let mut daemon = Daemon::new("gate");
    daemon.start();
    let mut holder = daemon.connect();
    writeln!(holder, r#"{{"op":"gate_acquire","pid":1}}"#).unwrap();
    let mut reply = String::new();
    BufReader::new(&holder).read_line(&mut reply).unwrap();
    assert!(reply.contains("\"ok\":true"), "{reply}");
    assert!(daemon.prepare().contains("busy"));
    drop(holder);
    daemon.wait_status("\"gate_active\":0,");
    daemon.hand_over();
}

#[test]
fn an_http_request_in_flight_blocks_the_handover() {
    // A server that accepts and never answers.
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let mut daemon = Daemon::new("http");
    daemon.env.push(("RUSH_GH_API_BASE", base));
    daemon.env.push(("NO_PROXY", "127.0.0.1".into()));
    daemon.env.push(("no_proxy", "127.0.0.1".into()));
    daemon.start();
    let mut client = daemon.connect();
    writeln!(
        client,
        r#"{{"op":"gh_read","kind":"api","endpoint":"rate_limit","token":"test"}}"#
    )
    .unwrap();
    daemon.wait_status("\"http_pending\":1,");
    assert!(daemon.prepare().contains("busy"));
    // The request fails when the server goes away, and then nothing blocks.
    let connection = server.accept().unwrap();
    drop((connection, server));
    daemon.wait_status("\"http_pending\":0,");
    daemon.hand_over();
}

#[test]
fn a_command_that_ends_between_the_daemons_is_counted_once() {
    let mut daemon = Daemon::new("gap");
    let mut program = Running::new();
    let mut command = Running::new();
    daemon.start();
    daemon.begin(&program, true);
    daemon.begin(&command, false);
    daemon.wait_status("\"active_commands\":2,");
    daemon.hand_over();
    program.finish();
    command.finish();
    daemon.successor();
    assert_counts(&daemon, 2, 0);
    daemon.hand_over();
    daemon.successor();
    assert_counts(&daemon, 2, 0);
}

#[test]
fn another_process_with_the_same_pid_is_not_taken_over() {
    let mut daemon = Daemon::new("reuse");
    let program = Running::new();
    daemon.start();
    daemon.begin(&program, true);
    daemon.wait_status("\"active_commands\":1,");
    daemon.hand_over();
    // As if the command ended and its pid went to a process that started at another time.
    let state = daemon.state();
    let at = state.find("\"born\":").expect("a start time") + "\"born\":".len();
    let end = at + state[at..].find(|c: char| !c.is_ascii_digit()).unwrap();
    let changed = format!("{}1{}", &state[..at], &state[end..]);
    fs::write(daemon.dir.join("store/state.json"), changed).unwrap();
    daemon.successor();
    assert_counts(&daemon, 1, 0);
}

#[test]
fn sigterm_keeps_the_running_commands_for_the_next_daemon() {
    let mut daemon = Daemon::new("term");
    let mut program = Running::new();
    daemon.start();
    daemon.begin(&program, true);
    daemon.wait_status("\"active_commands\":1,");
    daemon.terminate();
    daemon.start();
    assert_counts(&daemon, 0, 1);
    program.finish();
    assert_counts(&daemon, 1, 0);
}

#[test]
fn a_killed_daemon_leaves_no_running_commands() {
    let mut daemon = Daemon::new("crash");
    let program = Running::new();
    daemon.start();
    daemon.begin(&program, true);
    daemon.wait_status("\"active_commands\":1,");
    daemon.hand_over();
    // The successor takes it over, saves a checkpoint and dies.
    daemon.successor();
    let end = Instant::now() + Duration::from_secs(10);
    while daemon.state().contains("\"running\":") {
        assert!(Instant::now() < end, "the list stays: {}", daemon.state());
        sleep(Duration::from_millis(50));
    }
    daemon.kill();
    // The checkpoint before has the list. It is only for the successor of its writer.
    let previous = daemon.dir.join("store/state.previous.json");
    let with_list = fs::read_to_string(&previous).unwrap();
    assert!(with_list.contains("\"running\":"));
    daemon.start();
    assert_counts(&daemon, 0, 0);
    daemon.kill();
    // The primary is damaged, and the backup is the one with the list.
    fs::write(daemon.dir.join("store/state.json"), "{").unwrap();
    fs::write(&previous, with_list).unwrap();
    daemon.start();
    assert_counts(&daemon, 0, 0);
}

#[test]
fn a_candidate_that_is_killed_leaves_the_list_for_the_next_daemon() {
    let mut daemon = Daemon::new("rollback");
    let program = Running::new();
    daemon.start();
    daemon.begin(&program, true);
    daemon.wait_status("\"active_commands\":1,");
    daemon.hand_over();
    daemon.start_with(&["--candidate"]);
    daemon.wait_status("\"active_commands\":1,");
    daemon.kill();
    daemon.start();
    assert_counts(&daemon, 0, 1);
}

#[test]
fn a_request_that_waits_at_the_stop_is_refused_and_not_dropped() {
    let mut daemon = Daemon::new("queued");
    let (base, count) = api();
    use_api(&mut daemon, base);
    daemon.start();
    daemon.signal(libc::SIGSTOP);
    let mut state = 0;
    assert_eq!(
        unsafe { libc::waitpid(daemon.pid() as libc::pid_t, &mut state, libc::WUNTRACED) },
        daemon.pid() as libc::pid_t
    );
    let mut client = daemon.connect();
    writeln!(
        client,
        r#"{{"op":"gh_write","kind":"api_write","token":"test"}}"#
    )
    .unwrap();
    daemon.signal(libc::SIGTERM);
    daemon.signal(libc::SIGCONT);
    let mut reply = String::new();
    BufReader::new(client).read_line(&mut reply).unwrap();
    // "Not run": the client may run the original program, and nothing is left unsure.
    assert!(reply.contains("\"ok\":false"), "{reply:?}");
    daemon.wait_exit();
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[test]
fn a_queued_gate_request_of_the_fifo_is_answered_at_a_stop() {
    let mut daemon = Daemon::new("fifo-gate");
    daemon.start_with(&["--gate-limit", "1"]);
    let mut holder = daemon.connect();
    writeln!(holder, r#"{{"op":"gate_acquire","pid":1}}"#).unwrap();
    let mut reply = String::new();
    BufReader::new(&holder).read_line(&mut reply).unwrap();
    assert!(reply.contains("\"ok\":true"), "{reply}");
    // A sandboxed client: the request goes through `rpc.fifo` and waits without a limit.
    let answers = daemon.dir.join("answer");
    let path = std::ffi::CString::new(answers.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let mut answers = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(answers)
        .unwrap();
    let waiter = Running::new();
    let request = format!(
        "{{\"op\":\"gate_acquire\",\"pid\":{},\"reply\":\"answer\"}}\n",
        waiter.pid()
    );
    fs::OpenOptions::new()
        .write(true)
        .open(daemon.dir.join("rpc.fifo"))
        .unwrap()
        .write_all(request.as_bytes())
        .unwrap();
    daemon.wait_status("\"gate_queued\":1,");
    daemon.terminate();
    let mut reply = [0u8; 256];
    let n = answers.read(&mut reply).unwrap_or_default();
    let reply = String::from_utf8_lossy(&reply[..n]);
    assert!(reply.contains("\"ok\":false"), "{reply:?}");
}

/// `gsutil cat` asks for one block at a time, so no request is in flight between two
/// blocks and a handover can start there. The daemon here is a stand-in that refuses the
/// second block once, as a daemon does while it hands over.
#[test]
fn a_download_in_blocks_asks_again_during_a_handover() {
    const BLOCK: usize = 1024 * 1024;
    let daemon = Daemon::new("blocks");
    let data: Vec<u8> = (0..BLOCK + 7).map(|i| i as u8).collect();
    let block = |range: &[u8]| {
        let file = daemon.dir.join("block");
        fs::write(&file, range).unwrap();
        let out = common::command("/usr/bin/base64")
            .arg("-i")
            .arg(file)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let ok = |stdout: String| format!(r#"{{"ok":true,"exit_code":0,"stdout":"{stdout}"}}"#);
    let refused = r#"{"ok":false,"error":"upgrading"}"#.to_string();
    // CRC32C of `data`.
    let metadata = format!(
        r#"{{\"size\":\"{}\",\"generation\":\"42\",\"crc32c\":\"4z8q0A==\"}}"#,
        data.len()
    );
    let replies = [
        ok(metadata),
        ok(block(&data[..BLOCK])),
        refused,
        ok(block(&data[BLOCK..])),
    ];
    let marker = daemon.dir.join("upgrading");
    fs::write(&marker, format!("pid {}", std::process::id())).unwrap();
    let listener = UnixListener::bind(daemon.dir.join("rpc.sock")).unwrap();
    let server = std::thread::spawn(move || {
        for reply in replies {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            writeln!(reader.get_mut(), "{reply}").unwrap();
        }
    });
    let out = common::command(common::RUSH)
        .env_clear()
        .env("HOME", &daemon.dir)
        .env("RUSH_DAEMON_DIR", &daemon.dir)
        .env("PATH", &daemon.dir)
        .args(["-c", "gsutil cat gs://bucket/object"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    assert!(out.status.success() && out.stdout == data);
    server.join().unwrap();
}

/// Suspends the daemon, so that what follows waits for it.
fn suspend(daemon: &Daemon) {
    daemon.signal(libc::SIGSTOP);
    let pid = daemon.pid() as libc::pid_t;
    let mut state = 0;
    assert_eq!(
        unsafe { libc::waitpid(pid, &mut state, libc::WUNTRACED) },
        pid
    );
}

/// Sends a request whose end comes only after the daemon was told to stop, as a large
/// one does that does not fit into the socket buffer. Returns all that the client reads.
fn finish_a_request_at_the_stop(daemon: &mut Daemon, mut client: UnixStream) -> String {
    suspend(daemon);
    client
        .write_all(br#"{"op":"gh_write","kind":"api_write","token":"test","body":""#)
        .unwrap();
    daemon.signal(libc::SIGTERM);
    daemon.signal(libc::SIGCONT);
    sleep(Duration::from_millis(100));
    // The daemon that reads no more has closed, and then this fails.
    let _ = client.write_all(b"text\"}\n");
    let mut replies = String::new();
    let _ = client.read_to_string(&mut replies);
    daemon.wait_exit();
    replies
}

#[test]
fn a_request_that_is_still_being_sent_at_the_stop_is_refused() {
    let mut daemon = Daemon::new("large-request");
    let (base, count) = api();
    use_api(&mut daemon, base);
    daemon.start();
    let client = daemon.connect();
    let replies = finish_a_request_at_the_stop(&mut daemon, client);
    assert_eq!(replies, "{\"ok\":false,\"error\":\"upgrading\"}\n");
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[test]
fn a_second_request_that_is_still_being_sent_at_the_stop_is_refused() {
    let mut daemon = Daemon::new("second-request");
    let (base, count) = api();
    use_api(&mut daemon, base);
    daemon.start();
    let mut client = daemon.connect();
    writeln!(client, r#"{{"op":"set_gate","limit":3}}"#).unwrap();
    let mut first = String::new();
    BufReader::new(&client).read_line(&mut first).unwrap();
    assert!(first.contains("\"ok\":true"), "{first}");
    let replies = finish_a_request_at_the_stop(&mut daemon, client);
    assert_eq!(replies, "{\"ok\":false,\"error\":\"upgrading\"}\n");
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

/// A connection whose requests are all answered gets no further line: the reply to
/// `shutdown_for_upgrade` and a gate slot are such connections.
#[test]
fn an_answered_connection_gets_no_other_reply_at_the_stop() {
    let mut daemon = Daemon::new("answered");
    daemon.start();
    let mut holder = daemon.connect();
    writeln!(holder, r#"{{"op":"gate_acquire","pid":1}}"#).unwrap();
    let mut reader = BufReader::new(holder.try_clone().unwrap());
    let mut reply = String::new();
    reader.read_line(&mut reply).unwrap();
    assert!(reply.contains("\"ok\":true"), "{reply}");
    daemon.terminate();
    let mut rest = String::new();
    reader.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "");
}

/// A server for the daemon in place of the GitHub API. Counts its requests.
fn api() -> (String, Arc<AtomicUsize>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let mut stream = stream.unwrap();
            let mut head = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while head.read_line(&mut line).unwrap_or_default() > 2 {
                line.clear();
            }
            seen.fetch_add(1, Ordering::SeqCst);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 17\r\nConnection: close\r\n\r\n{\"from\":\"daemon\"}",
            );
        }
    });
    (base, count)
}

fn use_api(daemon: &mut Daemon, base: String) {
    daemon.env.push(("RUSH_GH_API_BASE", base));
    daemon.env.push(("NO_PROXY", "127.0.0.1".into()));
    daemon.env.push(("no_proxy", "127.0.0.1".into()));
}

/// `gh` of rush, on a `PATH` that has no original `gh`.
fn gh(daemon: &Daemon, base: &str, script: &str) -> Child {
    assert!(base.starts_with("http://127.0.0.1:"));
    common::command(common::RUSH)
        .env_clear()
        .env("HOME", &daemon.dir)
        .env("RUSH_DAEMON_DIR", &daemon.dir)
        .env("PATH", &daemon.dir)
        .env("GH_TOKEN", "test")
        .env("RUSH_GH_API_BASE", base)
        .env("GH_CONFIG_DIR", daemon.dir.join("gh"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// The request was sent while no daemon could take it, and the successor runs it.
fn assert_served_once(client: Child, count: &AtomicUsize) {
    let out = client.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    assert_eq!(String::from_utf8_lossy(&out.stdout), r#"{"from":"daemon"}"#);
    assert!(out.status.success());
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[test]
fn a_gh_request_to_a_prepared_daemon_waits_for_the_successor() {
    let (base, count) = api();
    let mut daemon = Daemon::new("gh-prepared");
    use_api(&mut daemon, base);
    daemon.start();
    assert!(daemon.prepare().contains("\"ok\":true"));
    let (caller_base, caller_count) = api();
    let mut client = gh(&daemon, &caller_base, "gh api rate_limit");
    sleep(Duration::from_millis(300));
    assert!(client.try_wait().unwrap().is_none(), "it did not wait");
    daemon.shut_down();
    daemon.successor();
    assert_served_once(client, &count);
    assert_eq!(caller_count.load(Ordering::SeqCst), 0);
}

#[test]
fn a_gh_request_between_the_daemons_waits_for_the_successor() {
    let (base, count) = api();
    let mut daemon = Daemon::new("gh-gap");
    use_api(&mut daemon, base);
    daemon.start();
    daemon.hand_over();
    let (caller_base, caller_count) = api();
    let mut client = gh(&daemon, &caller_base, "gh api rate_limit");
    sleep(Duration::from_millis(300));
    assert!(client.try_wait().unwrap().is_none(), "it did not wait");
    daemon.successor();
    assert_served_once(client, &count);
    assert_eq!(caller_count.load(Ordering::SeqCst), 0);
}

#[test]
fn a_gh_request_without_a_handover_does_not_wait() {
    let daemon = Daemon::new("gh-alone");
    let (base, count) = api();
    let start = Instant::now();
    assert_served_once(gh(&daemon, &base, "gh api rate_limit"), &count);
    assert!(start.elapsed() < Duration::from_secs(3));

    let (base, count) = api();
    let start = Instant::now();
    let out = gh(&daemon, &base, "gh api --slurp rate_limit")
        .wait_with_output()
        .unwrap();
    assert_eq!(out.status.code(), Some(127));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("command not found"));
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert!(start.elapsed() < Duration::from_secs(3));
}

/// A write whose reply is lost may have happened, also during a handover.
#[test]
fn a_write_without_a_reply_is_not_sent_again() {
    let daemon = Daemon::new("gh-lost");
    let (api_base, api_count) = api();
    let marker = daemon.dir.join("upgrading");
    fs::write(&marker, format!("pid {}", std::process::id())).unwrap();
    let listener = UnixListener::bind(daemon.dir.join("rpc.sock")).unwrap();
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut line = String::new();
            BufReader::new(stream.unwrap())
                .read_line(&mut line)
                .unwrap();
            seen.lock().unwrap().push(line);
        }
    });
    let out = common::command(common::RUSH)
        .env_clear()
        .env("HOME", &daemon.dir)
        .env("RUSH_DAEMON_DIR", &daemon.dir)
        .env("PATH", &daemon.dir)
        .env("GH_TOKEN", "test")
        .env("RUSH_GH_API_BASE", &api_base)
        .env("GH_CONFIG_DIR", daemon.dir.join("gh"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "gh issue comment 1 -R owner/repo --body text"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("may already have happened"), "{error}");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains(r#""op":"gh_write_v2""#));
    assert!(requests[0].contains(r#""kind":"issue_comment""#));
    assert_ne!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
    assert_eq!(api_count.load(Ordering::SeqCst), 0);
}

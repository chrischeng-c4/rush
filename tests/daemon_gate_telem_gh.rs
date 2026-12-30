//! Integration tests for Phase B:
//! - `rush --daemon` flock single-instance lock, `telem.sock` + `EVFILT_PROC`
//! - `rush stats` (`--json`, human, `--reset`, offline `stats.json` fallback)
//! - Deadlock-free heavy-command concurrency gate (`RUSH_GATE_HELD=1`, `SIGKILL` recovery)
//! - Per-session `debug-<sid>.log` opt-in + secret redaction across entire `RUSH_DAEMON_DIR`
//! - `dlopen` `libcurl` HTTP/2 pooled `gh` read subset against a localhost mock HTTP server
//! - Zero static `libcurl` linkage in `rush` (`otool -L`)

mod common;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

fn rush_bin() -> &'static str {
    env!("CARGO_BIN_EXE_rush")
}

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = PathBuf::from(format!("/tmp/rd-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

struct DaemonGuard {
    child: Child,
    dir: PathBuf,
}

impl DaemonGuard {
    fn start(dir: &Path, gate_limit: usize, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = common::forge_command(rush_bin());
        cmd.args(["--daemon", "--dir"])
            .arg(dir)
            .args(["--gate-limit", &gate_limit.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            // no `gh` on PATH: the daemon and the client never start the real one
            .env("PATH", "/usr/bin:/bin");
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn rush --daemon");
        let sock = dir.join("rpc.sock");
        let fifo = dir.join("rpc.fifo");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if (sock.exists() && UnixStream::connect(&sock).is_ok()) || fifo.exists() {
                // Confirm daemon responds to status RPC over whichever transport works
                let guard = DaemonGuard {
                    child,
                    dir: dir.to_path_buf(),
                };
                let resp = guard.rpc("{\"op\":\"status\"}");
                if resp.contains("\"ok\":true") {
                    return guard;
                }
                std::mem::forget(guard);
                unreachable!();
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("rush --daemon did not create rpc.sock or rpc.fifo in time");
    }

    fn rpc(&self, req_line: &str) -> String {
        if let Ok(mut stream) = UnixStream::connect(self.dir.join("rpc.sock")) {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream.write_all(req_line.as_bytes()).unwrap();
            stream.write_all(b"\n").unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            return line;
        }
        // Dual-transport v1.1 FIFO fallback (works under macOS Seatbelt!)
        static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let reply_name = format!("reply-test-{}-{seq}.fifo", std::process::id());
        let reply_path = self.dir.join(&reply_name);
        let _ = std::fs::remove_file(&reply_path);
        let c_reply = std::ffi::CString::new(reply_path.to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe { libc::mkfifo(c_reply.as_ptr(), 0o600) },
            0,
            "mkfifo failed"
        );
        let rfd = unsafe {
            libc::open(
                c_reply.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        assert!(rfd >= 0, "open reply fifo failed");

        // Inject `"reply":"..."` before final `}`
        let trimmed = req_line.trim();
        let injected = format!(
            "{},\"reply\":\"{}\"}}\n",
            trimmed.trim_end_matches('}'),
            reply_name
        );
        let c_rpc = std::ffi::CString::new(self.dir.join("rpc.fifo").to_str().unwrap()).unwrap();
        let wfd = unsafe {
            libc::open(
                c_rpc.as_ptr(),
                libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        assert!(wfd >= 0, "open rpc.fifo failed");
        let wrote = unsafe {
            libc::write(
                wfd,
                injected.as_ptr() as *const libc::c_void,
                injected.len(),
            )
        };
        unsafe { libc::close(wfd) };
        assert_eq!(wrote as usize, injected.len(), "write rpc.fifo failed");

        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let n = unsafe { libc::read(rfd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n > 0 {
                let chunk = &buf[..n as usize];
                if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
                    out.extend_from_slice(&chunk[..pos]);
                    break;
                }
                out.extend_from_slice(chunk);
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        unsafe { libc::close(rfd) };
        let _ = std::fs::remove_file(&reply_path);
        String::from_utf8(out).unwrap()
    }

    fn stop(mut self) {
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let _ = self.child.wait();
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let _ = self.child.wait();
    }
}

#[test]
fn daemon_lock_idempotent_and_stats_schema_contract() {
    let dir = unique_dir("schema");
    let daemon = DaemonGuard::start(&dir, 4, &[]);

    // Second `rush --daemon` on same dir must exit 0 cleanly via flock!
    let dup = common::command(rush_bin())
        .args(["--daemon", "--dir"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(
        dup.status.success(),
        "duplicate daemon should exit 0, got {:?}",
        dup.status
    );

    // Run a few in-proc and external commands with telemetry pointing at `dir`
    for _ in 0..3 {
        let out = common::command(rush_bin())
            .args(["-c", "echo hello | wc -c"])
            .env("RUSH_DAEMON_DIR", &dir)
            .env("HANGAR_SESSION_ID", "sess-42")
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    // External tail-execve command (EVFILT_PROC path)
    let ext = common::command(rush_bin())
        .args(["-c", "/usr/bin/true"])
        .env("RUSH_DAEMON_DIR", &dir)
        .env("HANGAR_SESSION_ID", "sess-42")
        .output()
        .unwrap();
    assert!(ext.status.success());

    thread::sleep(Duration::from_millis(120));

    // Query via `rush stats --dir <dir> --json`
    let st = common::command(rush_bin())
        .args(["stats", "--dir"])
        .arg(&dir)
        .arg("--json")
        .output()
        .unwrap();
    assert!(st.status.success());
    let json = String::from_utf8(st.stdout).unwrap();

    // Verify every Frozen Contract v1 field is present!
    for field in [
        "\"ok\":true",
        "\"daemon_pid\":",
        "\"uptime_secs\":",
        "\"total_calls\":",
        "\"rush_inproc_calls\":",
        "\"rush_daemon_calls\":",
        "\"rush_ext_calls\":",
        "\"fallback_zsh_calls\":",
        "\"fallback_bash_calls\":",
        "\"fallback_sh_calls\":",
        "\"blocked_calls\":",
        "\"m1_no_shell_pct\":",
        "\"m2_inproc_pct\":",
        "\"total_cpu_us\":",
        "\"total_wall_us\":",
        "\"estimated_saved_cpu_us\":",
        "\"gate_limit\":4",
        "\"gate_active\":0",
        "\"gate_queued\":0",
        "\"total_gate_wait_us\":",
        "\"sessions\":[",
        "\"top_forms\":[",
        "\"top_fallbacks\":[",
        "\"id\":\"sess-42\"",
    ] {
        assert!(
            json.contains(field),
            "missing field {field} in stats JSON:\n{json}"
        );
    }

    // Human-readable `rush stats`
    let human = common::command(rush_bin())
        .args(["stats", "--dir"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(human.status.success());
    let htxt = String::from_utf8(human.stdout).unwrap();
    assert!(
        htxt.contains("rush daemon:"),
        "unexpected human stats:\n{htxt}"
    );
    assert!(htxt.contains("M1(no-shell)="));

    // `set_gate` RPC
    let sg = daemon.rpc("{\"op\":\"set_gate\",\"limit\":7}");
    assert!(sg.contains("\"gate_limit\":7"), "set_gate failed: {sg}");

    // `rush stats --reset --json`
    let rst = common::command(rush_bin())
        .args(["stats", "--dir"])
        .arg(&dir)
        .args(["--reset", "--json"])
        .output()
        .unwrap();
    assert!(rst.status.success());
    let rst_json = String::from_utf8(rst.stdout).unwrap();
    assert!(
        rst_json.contains("\"total_calls\":0"),
        "reset failed: {rst_json}"
    );

    // Stop daemon and verify offline fallback to stats.json still works!
    daemon.stop();
    let offline = common::command(rush_bin())
        .args(["stats", "--dir"])
        .arg(&dir)
        .arg("--json")
        .output()
        .unwrap();
    assert!(offline.status.success());
    assert!(String::from_utf8(offline.stdout)
        .unwrap()
        .contains("\"ok\":true"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn concurrency_gate_serializes_heavy_cmds_and_recovers_from_sigkill() {
    let dir = unique_dir("gate");
    let daemon = DaemonGuard::start(&dir, 1, &[]);

    // Create a fake `cargo` script on PATH that sleeps 250ms and checks RUSH_GATE_HELD=1
    let bin_dir = dir.join("fakebin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let fake_cargo = bin_dir.join("cargo");
    std::fs::write(
        &fake_cargo,
        "#!/bin/sh\necho \"HELD=${RUSH_GATE_HELD:-0}\"\n/bin/sleep 0.25\n",
    )
    .unwrap();
    unsafe {
        let c = std::ffi::CString::new(fake_cargo.to_str().unwrap()).unwrap();
        libc::chmod(c.as_ptr(), 0o755);
    }
    let path_env = format!("{}:/usr/bin:/bin", bin_dir.display());

    // Launch 2 concurrent `cargo` commands with gate_limit = 1
    let t0 = Instant::now();
    let c1 = common::command(rush_bin())
        .args(["-c", "cargo build"])
        .env("PATH", &path_env)
        .env("RUSH_DAEMON_DIR", &dir)
        .env("HANGAR_SESSION_ID", "g1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let c2 = common::command(rush_bin())
        .args(["-c", "cargo test"])
        .env("PATH", &path_env)
        .env("RUSH_DAEMON_DIR", &dir)
        .env("HANGAR_SESSION_ID", "g2")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let o1 = c1.wait_with_output().unwrap();
    let o2 = c2.wait_with_output().unwrap();
    let elapsed = t0.elapsed();
    assert!(o1.status.success());
    assert!(o2.status.success());
    assert_eq!(String::from_utf8_lossy(&o1.stdout).trim(), "HELD=1");
    assert_eq!(String::from_utf8_lossy(&o2.stdout).trim(), "HELD=1");
    // Serialized by gate_limit=1: total time must be >= 420ms (2 x 250ms)
    assert!(
        elapsed >= Duration::from_millis(420),
        "expected serialized gate >= 420ms, got {:?}",
        elapsed
    );

    // Nested RUSH_GATE_HELD=1 must bypass gate immediately without deadlocking!
    let nested = common::command(rush_bin())
        .args(["-c", "cargo --version"])
        .env("PATH", &path_env)
        .env("RUSH_DAEMON_DIR", &dir)
        .env("RUSH_GATE_HELD", "1")
        .output()
        .unwrap();
    assert!(nested.status.success());

    // SIGKILL recovery test: start a long-sleeping fake `cargo`, wait until gate_active == 1,
    // SIGKILL the `rush` process, then verify `gate_active` drops to 0 and next `cargo` runs!
    let long_cargo = bin_dir.join("rustc");
    std::fs::write(&long_cargo, "#!/bin/sh\n/bin/sleep 30\n").unwrap();
    unsafe {
        let c = std::ffi::CString::new(long_cargo.to_str().unwrap()).unwrap();
        libc::chmod(c.as_ptr(), 0o755);
    }
    let mut victim = common::command(rush_bin())
        .args(["-c", "rustc main.rs"])
        .env("PATH", &path_env)
        .env("RUSH_DAEMON_DIR", &dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_active = false;
    while Instant::now() < deadline {
        let s = daemon.rpc("{\"op\":\"status\"}");
        if s.contains("\"gate_active\":1") {
            saw_active = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(saw_active, "victim did not acquire gate slot");

    // SIGKILL the rush process holding the gate!
    unsafe {
        libc::kill(victim.id() as libc::pid_t, libc::SIGKILL);
    }
    let _ = victim.wait();

    // Gate must drop back to 0 immediately (FD_CLOEXEC socket EOF)
    let deadline2 = Instant::now() + Duration::from_secs(2);
    let mut released = false;
    while Instant::now() < deadline2 {
        let s = daemon.rpc("{\"op\":\"status\"}");
        if s.contains("\"gate_active\":0") {
            released = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(released, "gate_active did not return to 0 after SIGKILL");

    // Next heavy command must succeed immediately
    let after = common::command(rush_bin())
        .args(["-c", "cargo check"])
        .env("PATH", &path_env)
        .env("RUSH_DAEMON_DIR", &dir)
        .output()
        .unwrap();
    assert!(after.status.success());

    daemon.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn secret_redaction_and_opt_in_debug_log() {
    let dir = unique_dir("secrets");
    let daemon = DaemonGuard::start(&dir, 4, &[]);

    // Enable debug trace ONLY for session "dbg1"
    let resp = daemon.rpc("{\"op\":\"set_debug\",\"session_id\":\"dbg1\",\"enabled\":true}");
    assert!(resp.contains("\"ok\":true"));

    // Run commands with fake secrets in env and args
    let out = common::command(rush_bin())
        .args(["-c", "echo ghp_INLINE_SECRET_888 Bearer secret_tok_777"])
        .env("RUSH_DAEMON_DIR", &dir)
        .env("HANGAR_SESSION_ID", "dbg1")
        .env("GH_TOKEN", "ghp_SUPERSECRET999")
        .output()
        .unwrap();
    assert!(out.status.success());

    // Run another session without debug enabled
    let out2 = common::command(rush_bin())
        .args(["-c", "echo github_pat_SHOULD_NOT_LEAK"])
        .env("RUSH_DAEMON_DIR", &dir)
        .env("HANGAR_SESSION_ID", "nodbg")
        .output()
        .unwrap();
    assert!(out2.status.success());

    thread::sleep(Duration::from_millis(120));
    // Force stats.json flush by querying and stopping
    let st_json = daemon.rpc("{\"op\":\"status\"}");
    daemon.stop();

    assert!(
        dir.join("debug-dbg1.log").exists(),
        "debug-dbg1.log should exist"
    );
    assert!(
        !dir.join("debug-nodbg.log").exists(),
        "debug-nodbg.log must NOT exist"
    );

    // Verify ZERO secret occurrences in status JSON and every file in RUSH_DAEMON_DIR!
    let forbidden = [
        "ghp_SUPERSECRET999",
        "ghp_INLINE_SECRET_888",
        "github_pat_SHOULD_NOT_LEAK",
    ];
    for s in forbidden {
        assert!(!st_json.contains(s), "secret {s} leaked into status JSON");
    }
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let content = std::fs::read_to_string(&path).unwrap_or_default();
            for s in forbidden {
                assert!(
                    !content.contains(s),
                    "secret {s} leaked into {}",
                    path.display()
                );
            }
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn gh_pooled_read_subset_against_localhost_mock_server() {
    // Try starting a localhost HTTP/1.1 mock GitHub API server and probing loopback connect;
    // if Seatbelt blocks TCP bind or connect, still verify live `gh_read` RPC dispatch &
    // GraphQL mutation rejection over `rpc.fifo`.
    let loopback_listener = TcpListener::bind("127.0.0.1:0").ok().filter(|l| {
        let addr = l.local_addr().ok();
        addr.is_some_and(|a| std::net::TcpStream::connect(a).is_ok())
    });
    let Some(listener) = loopback_listener else {
        let dir = unique_dir("gh-sandbox");
        let daemon = DaemonGuard::start(&dir, 4, &[("RUSH_GH_API_BASE", "http://127.0.0.1:1")]);
        let mut_resp = daemon.rpc(
            r#"{"op":"gh_read","kind":"api_graphql","host":"github.com","query":"mutation { addComment(input:{}) { clientMutationId } }"}"#,
        );
        assert!(
            mut_resp.contains("\"fallback\":true"),
            "mutation must fallback: {mut_resp}"
        );
        let unk_resp = daemon.rpc(r#"{"op":"gh_read","kind":"pr_create","host":"github.com"}"#);
        assert!(
            unk_resp.contains("\"fallback\":true"),
            "unknown kind must fallback: {unk_resp}"
        );
        daemon.stop();
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let base_url = format!("http://{addr}");
    let base_url_bg = base_url.clone();

    let server = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        continue;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    let (status, extra_hdr, body) = match (method, path) {
                        ("GET", "/repos/acme/demo/issues/42") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"{"number":42,"title":"Fix bug","state":"open","html_url":"https://github.com/acme/demo/issues/42","user":{"login":"alice"},"labels":[]}"#.to_string(),
                        ),
                        ("GET", p) if p.starts_with("/repos/acme/demo/issues") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"[{"number":1,"title":"Issue one","state":"open","html_url":"https://github.com/acme/demo/issues/1","user":{"login":"bob"},"labels":[]},{"number":2,"title":"A PR","state":"open","pull_request":{}}]"#.to_string(),
                        ),
                        ("GET", "/repos/acme/demo/pulls/7") if req.contains("application/vnd.github.v3.diff") => (
                            "200 OK",
                            "Content-Type: text/plain\r\n".to_string(),
                            "diff --git a/a.rs b/a.rs\n+fn fast() {}\n".to_string(),
                        ),
                        ("GET", "/repos/acme/demo/pulls/7") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"{"number":7,"title":"Fast PR","state":"open","draft":false,"html_url":"https://github.com/acme/demo/pull/7","user":{"login":"carol"},"base":{"ref":"main"},"head":{"ref":"feat","sha":"deadbeef"},"labels":[]}"#.to_string(),
                        ),
                        ("GET", p) if p.starts_with("/repos/acme/demo/pulls") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"[{"number":7,"title":"Fast PR","state":"open","draft":false,"html_url":"https://github.com/acme/demo/pull/7","user":{"login":"carol"},"base":{"ref":"main"},"head":{"ref":"feat","sha":"deadbeef"},"labels":[]}]"#.to_string(),
                        ),
                        ("GET", "/repos/acme/demo/commits/deadbeef/status?per_page=100") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"{"total_count":0,"statuses":[]}"#.to_string(),
                        ),
                        ("GET", "/repos/acme/demo/commits/deadbeef/check-runs?per_page=100") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"{"check_runs":[{"name":"ci","status":"completed","conclusion":"success","html_url":"https://ci/1"}]}"#.to_string(),
                        ),
                        ("GET", "/page1") => (
                            "200 OK",
                            format!(
                                "Content-Type: application/json\r\nLink: <{base_url_bg}/page2>; rel=\"next\"\r\n"
                            ),
                            "[1]".to_string(),
                        ),
                        ("GET", "/page2") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            "[2]".to_string(),
                        ),
                        ("POST", "/graphql") => (
                            "200 OK",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"{"data":{"viewer":{"login":"alice"}}}"#.to_string(),
                        ),
                        _ => (
                            "404 Not Found",
                            "Content-Type: application/json\r\n".to_string(),
                            r#"{"message":"Not Found"}"#.to_string(),
                        ),
                    };

                    let resp = format!(
                        "HTTP/1.1 {status}\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let dir = unique_dir("gh");
    let daemon = DaemonGuard::start(
        &dir,
        4,
        &[
            ("RUSH_GH_API_BASE", &base_url),
            ("NO_PROXY", "127.0.0.1,localhost"),
            ("no_proxy", "127.0.0.1,localhost"),
        ],
    );

    // 1. `gh issue view 42 --repo acme/demo --json number,title,state`
    let r1 = common::forge_command(rush_bin())
        .args([
            "-c",
            "gh issue view 42 --repo acme/demo --json number,title,state",
        ])
        .env("RUSH_DAEMON_DIR", &dir)
        .env("RUSH_GH_API_BASE", &base_url)
        .env("PATH", "/usr/bin:/bin")
        .env("GH_TOKEN", "ghp_MOCKTOKEN_12345")
        .output()
        .unwrap();
    assert!(
        r1.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&r1.stderr)
    );
    let s1 = String::from_utf8(r1.stdout).unwrap();
    assert!(
        s1.contains("\"number\":42")
            && s1.contains("\"title\":\"Fix bug\"")
            && s1.contains("\"state\":\"OPEN\""),
        "got: {s1}"
    );

    // 2. `gh issue list --repo acme/demo --json number,title` (filters out PR item #2!)
    let r2 = common::forge_command(rush_bin())
        .args(["-c", "gh issue list --repo acme/demo --json number,title"])
        .env("RUSH_DAEMON_DIR", &dir)
        .env("RUSH_GH_API_BASE", &base_url)
        .env("PATH", "/usr/bin:/bin")
        .env("GH_TOKEN", "ghp_MOCKTOKEN_12345")
        .output()
        .unwrap();
    assert!(r2.status.success());
    let s2 = String::from_utf8(r2.stdout).unwrap();
    assert!(
        s2.contains("\"number\":1") && !s2.contains("\"number\":2"),
        "got: {s2}"
    );

    // 3. `gh pr list --repo acme/demo --json number,title,headRefName`
    let r3 = common::forge_command(rush_bin())
        .args([
            "-c",
            "gh pr list --repo acme/demo --json number,title,headRefName",
        ])
        .env("RUSH_DAEMON_DIR", &dir)
        .env("RUSH_GH_API_BASE", &base_url)
        .env("PATH", "/usr/bin:/bin")
        .env("GH_TOKEN", "ghp_MOCKTOKEN_12345")
        .output()
        .unwrap();
    assert!(r3.status.success());
    let s3 = String::from_utf8(r3.stdout).unwrap();
    assert!(s3.contains("\"headRefName\":\"feat\""), "got: {s3}");

    // 4. `gh pr checks 7 --repo acme/demo --json name,bucket,state`
    let r4 = common::forge_command(rush_bin())
        .args([
            "-c",
            "gh pr checks 7 --repo acme/demo --json name,bucket,state",
        ])
        .env("RUSH_DAEMON_DIR", &dir)
        .env("RUSH_GH_API_BASE", &base_url)
        .env("PATH", "/usr/bin:/bin")
        .env("GH_TOKEN", "ghp_MOCKTOKEN_12345")
        .output()
        .unwrap();
    assert!(r4.status.success());
    let s4 = String::from_utf8(r4.stdout).unwrap();
    assert!(
        s4.contains("\"name\":\"ci\"") && s4.contains("\"bucket\":\"pass\""),
        "got: {s4}"
    );

    // 5. `gh pr diff 7 --repo acme/demo`
    let r5 = common::forge_command(rush_bin())
        .args(["-c", "gh pr diff 7 --repo acme/demo"])
        .env("RUSH_DAEMON_DIR", &dir)
        .env("RUSH_GH_API_BASE", &base_url)
        .env("PATH", "/usr/bin:/bin")
        .env("GH_TOKEN", "ghp_MOCKTOKEN_12345")
        .output()
        .unwrap();
    assert!(
        r5.status.success(),
        "r5 failed: status={:?} stdout={:?} stderr={:?}",
        r5.status,
        String::from_utf8_lossy(&r5.stdout),
        String::from_utf8_lossy(&r5.stderr)
    );
    let s5 = String::from_utf8(r5.stdout).unwrap();
    assert!(s5.contains("+fn fast() {}"), "got: {s5}");

    // 6. `gh api /page1 --paginate`
    let r6 = common::forge_command(rush_bin())
        .args(["-c", "gh api /page1 --paginate"])
        .env("RUSH_DAEMON_DIR", &dir)
        .env("RUSH_GH_API_BASE", &base_url)
        .env("PATH", "/usr/bin:/bin")
        .env("GH_TOKEN", "ghp_MOCKTOKEN_12345")
        .output()
        .unwrap();
    assert!(r6.status.success());
    assert_eq!(String::from_utf8(r6.stdout).unwrap(), "[1][2]");

    // 7. `gh api graphql -f query='query { viewer { login } }'` (read-only query allowed)
    let r7 = common::forge_command(rush_bin())
        .args(["-c", "gh api graphql -f query='query { viewer { login } }'"])
        .env("RUSH_DAEMON_DIR", &dir)
        .env("RUSH_GH_API_BASE", &base_url)
        .env("PATH", "/usr/bin:/bin")
        .env("GH_TOKEN", "ghp_MOCKTOKEN_12345")
        .output()
        .unwrap();
    assert!(r7.status.success());
    assert!(String::from_utf8(r7.stdout)
        .unwrap()
        .contains("\"login\":\"alice\""));

    // 7b. `gh api graphql` mutation MUST NOT be handled by daemon (returns fallback:true)
    let mut_resp = daemon.rpc(
        r#"{"op":"gh_read","kind":"api_graphql","host":"github.com","query":"mutation { addComment(input:{}) { clientMutationId } }"}"#,
    );
    assert!(
        mut_resp.contains("\"fallback\":true"),
        "mutation must fallback: {mut_resp}"
    );

    // 8. Verify `rush_daemon_calls` incremented and ZERO token leak in stats/files
    thread::sleep(Duration::from_millis(120));
    let st = daemon.rpc("{\"op\":\"status\"}");
    assert!(
        !st.contains("ghp_MOCKTOKEN_12345"),
        "token leaked into status!"
    );
    assert!(
        !st.contains("\"rush_daemon_calls\":0"),
        "expected rush_daemon_calls > 0: {st}"
    );

    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
    daemon.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "macos")]
#[test]
fn rush_binary_does_not_statically_link_libcurl() {
    let out = common::command("otool")
        .args(["-L", rush_bin()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let txt = String::from_utf8_lossy(&out.stdout);
    assert!(
        !txt.contains("libcurl"),
        "rush binary must NOT link libcurl directly (must use dlopen in --daemon only):\n{txt}"
    );
}

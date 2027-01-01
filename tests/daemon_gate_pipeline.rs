//! Integration tests for issue #59: multiple gated commands in a pipeline
//! must not deadlock when `gate_limit` is smaller than the number of gated stages.

mod common;

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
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
    let p = PathBuf::from(format!("/tmp/rgp-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        Self(unique_dir(tag))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct DaemonGuard {
    child: Child,
    dir: PathBuf,
    stopped: bool,
}

impl DaemonGuard {
    fn start(dir: &Path, gate_limit: usize) -> Self {
        let mut cmd = common::command(rush_bin());
        cmd.args(["--daemon", "--dir"])
            .arg(dir)
            .args(["--gate-limit", &gate_limit.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .env("PATH", "/usr/bin:/bin");
        let mut child = cmd.spawn().expect("spawn rush --daemon");
        let sock = dir.join("rpc.sock");
        let fifo = dir.join("rpc.fifo");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if (sock.exists() && UnixStream::connect(&sock).is_ok()) || fifo.exists() {
                let guard = DaemonGuard {
                    child,
                    dir: dir.to_path_buf(),
                    stopped: false,
                };
                let resp = guard.rpc("{\"op\":\"status\"}");
                if resp.contains("\"ok\":true") {
                    return guard;
                }
                std::mem::forget(guard);
                panic!("daemon status failed: {resp}");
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
        self.rpc_fifo(req_line)
    }

    fn rpc_fifo(&self, req_line: &str) -> String {
        static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let reply_name = format!("reply-gp-{}-{seq}.fifo", std::process::id());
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

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn status(&self) -> String {
        self.rpc_fifo("{\"op\":\"status\"}")
    }

    fn gate_counts(&self) -> (u64, u64) {
        let s = self.status();
        let active = extract_u64(&s, "\"gate_active\":").unwrap_or(999);
        let queued = extract_u64(&s, "\"gate_queued\":").unwrap_or(999);
        (active, queued)
    }

    fn total_gate_wait_us(&self) -> u64 {
        let s = self.status();
        extract_u64(&s, "\"total_gate_wait_us\":").unwrap_or(0)
    }

    fn wait_gate_idle(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.gate_counts() == (0, 0) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let (a, q) = self.gate_counts();
        panic!("gate did not return to idle (0, 0) within {timeout:?}: active={a} queued={q}");
    }

    fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

fn extract_u64(json: &str, key: &str) -> Option<u64> {
    let rest = json.split_once(key)?.1;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Write an executable fake `cargo` script into `bin_dir`.
/// Modes:
/// - `emit`: prints 256 KiB (> macOS 64 KiB pipe buffer) of lines to stdout
/// - `emit_err`: prints 256 KiB of lines to stderr
/// - `mid`: reads all stdin, verifies non-empty, passes through to stdout
/// - `consume`: reads all stdin, prints byte count and HELD state
/// - `short_exit`: reads 1 line then exits 0 (triggers SIGPIPE upstream)
/// - `slow`: sleeps 0.30s then consumes stdin (or emits if arg 2 == emit)
/// - `hold`: writes its pid to `$2` (if given) and sleeps 30s
fn write_fake_cargo(bin_dir: &Path) -> String {
    std::fs::create_dir_all(bin_dir).unwrap();
    let script = bin_dir.join("cargo");
    let body = r#"#!/bin/sh
mode="${1:-}"
case "$mode" in
  emit)
    i=0
    while [ "$i" -lt 4096 ]; do
      printf "LINE-%04d-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n" "$i"
      i=$((i + 1))
    done
    ;;
  emit_err)
    i=0
    while [ "$i" -lt 4096 ]; do
      printf "ERR-%04d-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n" "$i" >&2
      i=$((i + 1))
    done
    ;;
  mid)
    cat
    ;;
  consume)
    bytes=$(wc -c | tr -d ' ')
    printf "HELD=%s BYTES=%s\n" "${RUSH_GATE_HELD:-0}" "$bytes"
    ;;
  short_exit)
    IFS= read -r _ || true
    printf "SHORT HELD=%s\n" "${RUSH_GATE_HELD:-0}"
    ;;
  slow_emit)
    /bin/sleep 0.30
    printf "SLOW_EMIT HELD=%s\n" "${RUSH_GATE_HELD:-0}"
    ;;
  slow_consume)
    cat >/dev/null
    /bin/sleep 0.30
    printf "SLOW_CONSUME HELD=%s\n" "${RUSH_GATE_HELD:-0}"
    ;;
  fast_emit)
    printf "FAST_EMIT\n"
    ;;
  hold)
    if [ -n "${2:-}" ]; then
      printf "%s\n" "$$" > "$2"
    fi
    exec /bin/sleep 30
    ;;
  mark)
    if [ -n "${2:-}" ]; then
      printf "MARK HELD=%s\n" "${RUSH_GATE_HELD:-0}" > "$2"
    fi
    printf "MARK HELD=%s\n" "${RUSH_GATE_HELD:-0}"
    ;;
  spawn_bg)
    (/bin/sleep 0.6; rush -c "cargo mark $2") </dev/null >/dev/null 2>&1 &
    ;;
  nested)
    rush -c "cargo version"
    ;;
  wait_file)
    cat >/dev/null
    if [ -n "${3:-}" ]; then
      printf "READY\n" > "$3"
    fi
    while [ ! -f "$2" ]; do
      /bin/sleep 0.02
    done
    printf "WAIT_DONE HELD=%s\n" "${RUSH_GATE_HELD:-0}"
    ;;
  version|--version)
    printf "fake-cargo 1.0 HELD=%s\n" "${RUSH_GATE_HELD:-0}"
    ;;
  *)
    printf "DEFAULT HELD=%s\n" "${RUSH_GATE_HELD:-0}"
    ;;
esac
"#;
    std::fs::write(&script, body).unwrap();
    unsafe {
        let c = std::ffi::CString::new(script.to_str().unwrap()).unwrap();
        libc::chmod(c.as_ptr(), 0o755);
    }
    format!("{}:/usr/bin:/bin", bin_dir.display())
}

struct CmdOutput {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

fn spawn_rush_pgrp(cmd: &mut Command) -> Child {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    unsafe {
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    cmd.spawn().expect("spawn rush")
}

fn kill_pgrp(pid: u32, sig: i32) {
    unsafe {
        libc::kill(-(pid as libc::pid_t), sig);
        libc::kill(pid as libc::pid_t, sig);
    }
}

fn run_rush_timeout(
    daemon_dir: &Path,
    path_env: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<CmdOutput, String> {
    let mut cmd = common::command(rush_bin());
    cmd.args(args)
        .env("PATH", path_env)
        .env("RUSH_DAEMON_DIR", daemon_dir)
        .env("HANGAR_SESSION_ID", "gp59");
    let mut child = spawn_rush_pgrp(&mut cmd);
    let pid = child.id();
    let mut stdout_pipe = child.stdout.take().unwrap();
    let mut stderr_pipe = child.stderr.take().unwrap();
    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().expect("try_wait") {
            Some(st) => break st,
            None if Instant::now() >= deadline => {
                kill_pgrp(pid, libc::SIGKILL);
                let _ = child.wait();
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err(format!("command timed out after {timeout:?}: {args:?}"));
            }
            None => thread::sleep(Duration::from_millis(15)),
        }
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok(CmdOutput {
        status,
        stdout,
        stderr,
    })
}

fn assert_pipeline_ok(
    daemon: &DaemonGuard,
    path_env: &str,
    script: &str,
    expected_substr: &str,
    label: &str,
) {
    let res = run_rush_timeout(
        &daemon.dir,
        path_env,
        &["-c", script],
        Duration::from_secs(5),
    );
    let out = match res {
        Ok(o) => o,
        Err(msg) => {
            let (a, q) = daemon.gate_counts();
            panic!("[{label}] {msg} (gate_active={a}, gate_queued={q})");
        }
    };
    assert!(
        out.status.success(),
        "[{label}] failed: status={:?}\nstdout={}\nstderr={}",
        out.status,
        out.stdout,
        out.stderr
    );
    assert!(
        out.stdout.contains(expected_substr),
        "[{label}] expected {expected_substr:?} in stdout, got:\n{}",
        out.stdout
    );
    daemon.wait_gate_idle(Duration::from_secs(2));
}

fn expected_emit_bytes() -> &'static str {
    // 4096 lines * 66 bytes ("LINE-0000-" (10) + 55 'x' + "\n" (1)) = 270336
    "BYTES=270336"
}

fn rush_in_path(bin_dir: &Path) -> String {
    let link = bin_dir.join("rush");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(rush_bin(), &link).unwrap();
    format!("{}:/usr/bin:/bin", bin_dir.display())
}

#[test]
fn two_stage_pipeline_large_output_uds() {
    let tmp = TempDir::new("2stage-uds");
    let path_env = write_fake_cargo(&tmp.path().join("bin"));
    let daemon = DaemonGuard::start(tmp.path(), 1);
    assert_pipeline_ok(
        &daemon,
        &path_env,
        "cargo emit | cargo consume",
        expected_emit_bytes(),
        "2-stage UDS",
    );
}

#[test]
fn two_stage_pipeline_large_output_fifo() {
    let tmp = TempDir::new("2stage-fifo");
    let path_env = write_fake_cargo(&tmp.path().join("bin"));
    let daemon = DaemonGuard::start(tmp.path(), 1);
    // Force FIFO fallback by removing rpc.sock
    std::fs::remove_file(tmp.path().join("rpc.sock")).unwrap();

    assert_pipeline_ok(
        &daemon,
        &path_env,
        "cargo emit | cargo consume",
        expected_emit_bytes(),
        "2-stage FIFO",
    );
}

#[test]
fn three_stage_and_position_pipelines() {
    let tmp = TempDir::new("3stage");
    let path_env = write_fake_cargo(&tmp.path().join("bin"));
    let daemon = DaemonGuard::start(tmp.path(), 1);

    assert_pipeline_ok(
        &daemon,
        &path_env,
        "cargo emit | cargo mid | cargo consume",
        expected_emit_bytes(),
        "3-stage all gated",
    );
    assert_pipeline_ok(
        &daemon,
        &path_env,
        "cargo emit | cat | wc -c",
        "270336",
        "gated front",
    );
    assert_pipeline_ok(
        &daemon,
        &path_env,
        "printf 'abcdef\\n' | cargo mid | cat",
        "abcdef",
        "gated middle",
    );
    assert_pipeline_ok(
        &daemon,
        &path_env,
        "printf 'abcdef\\n' | cargo consume",
        "BYTES=7",
        "gated back",
    );
    assert_pipeline_ok(
        &daemon,
        &path_env,
        "cargo emit | cat | cargo consume",
        expected_emit_bytes(),
        "gated front and back",
    );
}

#[test]
fn pipe_stderr_pipelines() {
    let tmp = TempDir::new("pipe-err");
    let path_env = write_fake_cargo(&tmp.path().join("bin"));
    let daemon = DaemonGuard::start(tmp.path(), 1);

    // 4096 lines * 66 bytes = 270336
    assert_pipeline_ok(
        &daemon,
        &path_env,
        "cargo emit_err 2>&1 | cargo consume",
        "BYTES=270336",
        "2>&1 |",
    );
    // In plain `rush -c`, `|&` is rejected with exit 2 (never hangs or leaks gate).
    let pipe_amp = run_rush_timeout(
        &daemon.dir,
        &path_env,
        &["-c", "cargo emit_err |& cargo consume"],
        Duration::from_secs(5),
    )
    .expect("|& timed out");
    assert_eq!(
        pipe_amp.status.code(),
        Some(2),
        "stderr: {}",
        pipe_amp.stderr
    );
    assert!(
        pipe_amp.stderr.contains("2>&1 |"),
        "unexpected stderr: {}",
        pipe_amp.stderr
    );
    daemon.wait_gate_idle(Duration::from_secs(2));
}

#[test]
fn brace_group_and_subshell_pipelines() {
    let tmp = TempDir::new("group-subshell");
    let path_env = write_fake_cargo(&tmp.path().join("bin"));
    let daemon = DaemonGuard::start(tmp.path(), 1);

    for (label, script) in [
        ("brace left", "{ cargo emit; } | cargo consume"),
        ("brace right", "cargo emit | { cargo consume; }"),
        ("subshell left", "(cargo emit) | cargo consume"),
        ("subshell right", "cargo emit | (cargo consume)"),
        ("subshell wrap", "(cargo emit | cargo consume)"),
        ("both subshells", "(cargo emit) | (cargo consume)"),
    ] {
        assert_pipeline_ok(&daemon, &path_env, script, expected_emit_bytes(), label);
    }
}

#[test]
fn brace_group_and_subshell_pipelines_fifo() {
    let tmp = TempDir::new("group-fifo");
    let path_env = write_fake_cargo(&tmp.path().join("bin"));
    let daemon = DaemonGuard::start(tmp.path(), 1);
    std::fs::remove_file(tmp.path().join("rpc.sock")).unwrap();

    for (label, script) in [
        ("subshell left FIFO", "(cargo emit) | cargo consume"),
        ("subshell right FIFO", "cargo emit | (cargo consume)"),
        ("both subshells FIFO", "(cargo emit) | (cargo consume)"),
    ] {
        assert_pipeline_ok(&daemon, &path_env, script, expected_emit_bytes(), label);
    }
}

#[test]
fn function_and_cmdsub_pipelines() {
    let tmp = TempDir::new("fn-cmdsub");
    let path_env = write_fake_cargo(&tmp.path().join("bin"));
    let daemon = DaemonGuard::start(tmp.path(), 1);

    assert_pipeline_ok(
        &daemon,
        &path_env,
        "f() { cargo \"$@\"; }; f emit | f consume",
        expected_emit_bytes(),
        "function both stages",
    );
    assert_pipeline_ok(
        &daemon,
        &path_env,
        "f() { cargo emit; }; g() { cargo consume; }; f | g",
        expected_emit_bytes(),
        "two functions",
    );
    assert_pipeline_ok(
        &daemon,
        &path_env,
        "echo \"$(cargo emit | cargo consume)\"",
        expected_emit_bytes(),
        "pipeline inside cmdsub",
    );
    assert_pipeline_ok(
        &daemon,
        &path_env,
        "cargo emit | { out=$(cargo consume); printf '%s\\n' \"$out\"; }",
        expected_emit_bytes(),
        "cmdsub inside pipeline",
    );
}

#[test]
fn nested_rush_pipeline() {
    let tmp = TempDir::new("nested-rush");
    let bin_dir = tmp.path().join("bin");
    let _ = write_fake_cargo(&bin_dir);
    let path_env = rush_in_path(&bin_dir);
    let daemon = DaemonGuard::start(tmp.path(), 1);

    assert_pipeline_ok(
        &daemon,
        &path_env,
        "cargo emit | rush -c 'cargo consume'",
        expected_emit_bytes(),
        "cargo | nested rush",
    );
    assert_pipeline_ok(
        &daemon,
        &path_env,
        "rush -c 'cargo emit' | rush -c 'cargo consume'",
        expected_emit_bytes(),
        "nested rush | nested rush",
    );
}

#[test]
fn background_pipeline_and_concurrent_pipelines() {
    let tmp = TempDir::new("bg-conc");
    let path_env = write_fake_cargo(&tmp.path().join("bin"));
    let daemon = DaemonGuard::start(tmp.path(), 1);

    assert_pipeline_ok(
        &daemon,
        &path_env,
        "cargo emit | cargo consume & wait",
        expected_emit_bytes(),
        "background pipeline",
    );

    // Two separate pipelines competing for gate_limit=1 must both complete
    // and be serialized (>= 500ms for two 300ms pipelines).
    let d1 = tmp.path().to_path_buf();
    let d2 = tmp.path().to_path_buf();
    let p1 = path_env.clone();
    let p2 = path_env.clone();
    let t0 = Instant::now();
    let h1 = thread::spawn(move || {
        run_rush_timeout(
            &d1,
            &p1,
            &["-c", "cargo emit | cargo slow_consume"],
            Duration::from_secs(6),
        )
    });
    let h2 = thread::spawn(move || {
        run_rush_timeout(
            &d2,
            &p2,
            &["-c", "cargo emit | cargo slow_consume"],
            Duration::from_secs(6),
        )
    });
    let r1 = h1.join().unwrap().expect("pipeline 1 timed out");
    let r2 = h2.join().unwrap().expect("pipeline 2 timed out");
    let elapsed = t0.elapsed();
    assert!(r1.status.success(), "p1 failed: {}", r1.stderr);
    assert!(r2.status.success(), "p2 failed: {}", r2.stderr);
    assert!(
        elapsed >= Duration::from_millis(500),
        "expected serialized pipelines >= 500ms, got {elapsed:?}"
    );
    daemon.wait_gate_idle(Duration::from_secs(2));
}

#[test]
fn early_exit_keeps_gate_until_all_stages_finish() {
    let tmp = TempDir::new("early-exit");
    let path_env = write_fake_cargo(&tmp.path().join("bin"));
    let daemon = DaemonGuard::start(tmp.path(), 1);

    // Stage 0 finishes quickly while Stage 1 stays alive waiting on go1.
    // `ready1` is written only after `cat >/dev/null` sees EOF from Stage 0,
    // so Stage 0 has definitely exited while Stage 1 still runs.
    let go1 = tmp.path().join("early-go1");
    let ready1 = tmp.path().join("early-ready1");
    let script1 = format!(
        "cargo fast_emit | cargo wait_file {} {}",
        go1.display(),
        ready1.display()
    );
    let mut cmd = common::command(rush_bin());
    cmd.args(["-c", &script1])
        .env("PATH", &path_env)
        .env("RUSH_DAEMON_DIR", tmp.path());
    let mut child = spawn_rush_pgrp(&mut cmd);
    let ready_dl = Instant::now() + Duration::from_secs(3);
    while Instant::now() < ready_dl && !ready1.exists() {
        thread::sleep(Duration::from_millis(15));
    }
    assert!(ready1.exists(), "stage 1 did not observe stage 0 EOF");
    thread::sleep(Duration::from_millis(60));
    let (active_mid, _) = daemon.gate_counts();
    assert_eq!(
        active_mid, 1,
        "gate released too early while stage 1 still running"
    );
    std::fs::write(&go1, "go").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let st = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() >= deadline {
            kill_pgrp(child.id(), libc::SIGKILL);
            let _ = child.wait();
            panic!("early_exit pipeline timed out");
        }
        thread::sleep(Duration::from_millis(15));
    };
    assert!(st.success());
    let _ = child.wait();
    daemon.wait_gate_idle(Duration::from_secs(2));

    // Stage 0 is SIGKILLed while Stage 1 stays alive waiting on go2:
    // gate must remain held (1) until Stage 1 exits.
    let pid_file = tmp.path().join("stage0.pid");
    let go2 = tmp.path().join("early-go2");
    let ready2 = tmp.path().join("early-ready2");
    let script = format!(
        "cargo hold {} | cargo wait_file {} {}",
        pid_file.display(),
        go2.display(),
        ready2.display()
    );
    let mut cmd_k = common::command(rush_bin());
    cmd_k
        .args(["-c", &script])
        .env("PATH", &path_env)
        .env("RUSH_DAEMON_DIR", tmp.path());
    let mut child_k = spawn_rush_pgrp(&mut cmd_k);
    let pid_dl = Instant::now() + Duration::from_secs(3);
    let mut stage0_pid: Option<i32> = None;
    while Instant::now() < pid_dl {
        if let Ok(s) = std::fs::read_to_string(&pid_file) {
            if let Ok(p) = s.trim().parse::<i32>() {
                stage0_pid = Some(p);
                break;
            }
        }
        thread::sleep(Duration::from_millis(15));
    }
    let stage0_pid = stage0_pid.expect("stage 0 did not write pid file");
    unsafe {
        libc::kill(stage0_pid, libc::SIGKILL);
    }
    let ready2_dl = Instant::now() + Duration::from_secs(3);
    while Instant::now() < ready2_dl && !ready2.exists() {
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        ready2.exists(),
        "stage 1 did not observe stage 0 SIGKILL EOF"
    );
    thread::sleep(Duration::from_millis(60));
    let (active_after_k, _) = daemon.gate_counts();
    assert_eq!(
        active_after_k, 1,
        "gate released before stage 1 finished after stage 0 SIGKILL"
    );
    std::fs::write(&go2, "go").unwrap();
    let wait_dl_k = Instant::now() + Duration::from_secs(5);
    loop {
        if child_k.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() >= wait_dl_k {
            kill_pgrp(child_k.id(), libc::SIGKILL);
            let _ = child_k.wait();
            panic!("stage0-SIGKILL pipeline timed out");
        }
        thread::sleep(Duration::from_millis(15));
    }
    let _ = child_k.wait();
    daemon.wait_gate_idle(Duration::from_secs(2));

    // Stage 1 exits early (SIGPIPE on upstream emit)
    let short = run_rush_timeout(
        tmp.path(),
        &path_env,
        &["-c", "cargo emit | cargo short_exit"],
        Duration::from_secs(5),
    )
    .expect("short_exit pipeline timed out");
    assert!(short.stdout.contains("SHORT"), "stdout: {}", short.stdout);
    daemon.wait_gate_idle(Duration::from_secs(2));
}

#[test]
fn sigint_and_sigkill_release_gate_uds_and_fifo() {
    for use_fifo in [false, true] {
        let tag = if use_fifo { "sig-fifo" } else { "sig-uds" };
        let tmp = TempDir::new(tag);
        let path_env = write_fake_cargo(&tmp.path().join("bin"));
        let daemon = DaemonGuard::start(tmp.path(), 1);
        if use_fifo {
            std::fs::remove_file(tmp.path().join("rpc.sock")).unwrap();
        }

        // 1. SIGINT (Ctrl-C)
        let mut cmd = common::command(rush_bin());
        cmd.args(["-c", "cargo hold | cargo hold"])
            .env("PATH", &path_env)
            .env("RUSH_DAEMON_DIR", tmp.path());
        let mut child = spawn_rush_pgrp(&mut cmd);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw = false;
        while Instant::now() < deadline {
            if daemon.gate_counts().0 == 1 {
                saw = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(saw, "[{tag}] SIGINT victim did not acquire gate");
        kill_pgrp(child.id(), libc::SIGINT);
        let wait_dl = Instant::now() + Duration::from_secs(3);
        let mut exited_on_sigint = false;
        while Instant::now() < wait_dl {
            if child.try_wait().unwrap().is_some() {
                exited_on_sigint = true;
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        if !exited_on_sigint {
            kill_pgrp(child.id(), libc::SIGKILL);
            let _ = child.wait();
            panic!("[{tag}] pipeline did not exit on SIGINT within 3s");
        }
        daemon.wait_gate_idle(Duration::from_secs(3));
        kill_pgrp(child.id(), libc::SIGKILL);
        let _ = child.wait();

        // 2. SIGKILL
        let mut cmd2 = common::command(rush_bin());
        cmd2.args(["-c", "cargo hold | cargo hold"])
            .env("PATH", &path_env)
            .env("RUSH_DAEMON_DIR", tmp.path());
        let mut child2 = spawn_rush_pgrp(&mut cmd2);
        let deadline2 = Instant::now() + Duration::from_secs(3);
        let mut saw2 = false;
        while Instant::now() < deadline2 {
            if daemon.gate_counts().0 == 1 {
                saw2 = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(saw2, "[{tag}] SIGKILL victim did not acquire gate");
        let victim_pid = child2.id();
        unsafe {
            libc::kill(victim_pid as libc::pid_t, libc::SIGKILL);
        }
        let _ = child2.wait();
        daemon.wait_gate_idle(Duration::from_secs(3));
        // Clean up any orphaned fake cargo children from the killed shell
        kill_pgrp(victim_pid, libc::SIGKILL);

        // Next pipeline must succeed immediately
        assert_pipeline_ok(
            &daemon,
            &path_env,
            "cargo emit | cargo consume",
            expected_emit_bytes(),
            &format!("{tag} after signals"),
        );
    }
}

#[test]
fn daemon_stop_and_upgrade_mid_pipeline() {
    let tmp = TempDir::new("daemon-stop");
    let path_env = write_fake_cargo(&tmp.path().join("bin"));
    let mut daemon = DaemonGuard::start(tmp.path(), 1);
    let go1 = tmp.path().join("go1");
    let script1 = format!("cargo emit | cargo wait_file {}", go1.display());

    let d_dir = tmp.path().to_path_buf();
    let p_env = path_env.clone();
    let handle = thread::spawn(move || {
        run_rush_timeout(&d_dir, &p_env, &["-c", &script1], Duration::from_secs(6))
    });

    // Wait until gate is acquired, then stop the daemon mid-pipeline
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_active = false;
    while Instant::now() < deadline {
        if daemon.gate_counts().0 == 1 {
            saw_active = true;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        saw_active,
        "pipeline did not acquire gate before daemon stop"
    );
    daemon.stop();
    std::fs::write(&go1, "go").unwrap();

    let out = handle
        .join()
        .unwrap()
        .expect("pipeline hung after daemon stop");
    assert!(out.status.success(), "pipeline failed: {}", out.stderr);
    assert!(out.stdout.contains("WAIT_DONE"), "stdout: {}", out.stdout);

    // Upgrade busy check: while pipeline holds gate, prepare_upgrade must report busy
    // and pipeline still completes cleanly.
    let tmp2 = TempDir::new("daemon-upgrade");
    let path_env2 = write_fake_cargo(&tmp2.path().join("bin"));
    let daemon2 = DaemonGuard::start(tmp2.path(), 1);
    let go2 = tmp2.path().join("go2");
    let script2 = format!("cargo emit | cargo wait_file {}", go2.display());
    let d_dir2 = tmp2.path().to_path_buf();
    let p_env2 = path_env2.clone();
    let handle2 = thread::spawn(move || {
        run_rush_timeout(&d_dir2, &p_env2, &["-c", &script2], Duration::from_secs(6))
    });
    let dl2 = Instant::now() + Duration::from_secs(3);
    let mut saw_active2 = false;
    while Instant::now() < dl2 {
        if daemon2.gate_counts().0 == 1 {
            saw_active2 = true;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        saw_active2,
        "pipeline2 did not acquire gate before prepare_upgrade"
    );
    let prep = daemon2.rpc(&format!(
        "{{\"op\":\"prepare_upgrade\",\"pid\":{}}}",
        daemon2.pid()
    ));
    assert!(
        prep.contains("\"error\":\"busy\""),
        "prepare_upgrade must report busy while pipeline holds gate, got: {prep}"
    );
    std::fs::write(&go2, "go").unwrap();
    let out2 = handle2
        .join()
        .unwrap()
        .expect("pipeline hung during upgrade");
    assert!(out2.status.success(), "pipeline2 failed: {}", out2.stderr);
    assert!(out2.stdout.contains("WAIT_DONE"), "stdout: {}", out2.stdout);
    daemon2.wait_gate_idle(Duration::from_secs(2));
    let prep_after = daemon2.rpc(&format!(
        "{{\"op\":\"prepare_upgrade\",\"pid\":{}}}",
        daemon2.pid()
    ));
    assert!(
        prep_after.contains("\"ok\":true"),
        "prepare_upgrade should succeed once gate is idle, got: {prep_after}"
    );
    let _ = daemon2.rpc(&format!(
        "{{\"op\":\"cancel_upgrade\",\"pid\":{}}}",
        daemon2.pid()
    ));
}

#[test]
fn single_ungated_and_no_daemon_unchanged() {
    let tmp = TempDir::new("unchanged");
    let path_env = write_fake_cargo(&tmp.path().join("bin"));
    let daemon = DaemonGuard::start(tmp.path(), 1);

    // Single gated command still gets HELD=1
    let single = run_rush_timeout(
        tmp.path(),
        &path_env,
        &["-c", "cargo version"],
        Duration::from_secs(5),
    )
    .unwrap();
    assert!(single.status.success());
    assert!(
        single.stdout.contains("HELD=1"),
        "stdout: {}",
        single.stdout
    );

    // Non-gated pipeline does not touch gate wait
    let wait_before = daemon.total_gate_wait_us();
    let ungated = run_rush_timeout(
        tmp.path(),
        &path_env,
        &["-c", "echo hello | wc -c"],
        Duration::from_secs(5),
    )
    .unwrap();
    assert!(ungated.status.success());
    assert_eq!(daemon.total_gate_wait_us(), wait_before);
    daemon.wait_gate_idle(Duration::from_secs(2));

    // No daemon directory: runs directly without hanging
    let empty_dir = TempDir::new("no-daemon");
    let nod = run_rush_timeout(
        empty_dir.path(),
        &path_env,
        &["-c", "cargo emit | cargo consume"],
        Duration::from_secs(5),
    )
    .unwrap();
    assert!(nod.status.success());
    assert!(nod.stdout.contains(expected_emit_bytes()));
    assert!(nod.stdout.contains("HELD=0"));
}

#[test]
fn wrapper_prefix_and_dynamic_pipelines_uds_and_fifo() {
    for use_fifo in [false, true] {
        let tag = if use_fifo { "dyn-fifo" } else { "dyn-uds" };
        let tmp = TempDir::new(tag);
        let bin_dir = tmp.path().join("bin");
        let _ = write_fake_cargo(&bin_dir);
        let path_env = rush_in_path(&bin_dir);
        let daemon = DaemonGuard::start(tmp.path(), 1);
        if use_fifo {
            std::fs::remove_file(tmp.path().join("rpc.sock")).unwrap();
        }

        for (label, script) in [
            (
                "command prefix",
                "command cargo emit | command cargo consume",
            ),
            (
                "command and env prefix",
                "command -- cargo emit | env FOO=1 cargo consume",
            ),
            ("var command", "cmd=cargo; $cmd emit | $cmd consume"),
            (
                "dynamic rush -c",
                "s='cargo emit'; t='cargo consume'; rush -c \"$s\" | rush -c \"$t\"",
            ),
        ] {
            assert_pipeline_ok(
                &daemon,
                &path_env,
                script,
                expected_emit_bytes(),
                &format!("{tag} {label}"),
            );
        }
    }
}

#[test]
fn dynamic_non_heavy_pipelines_do_not_queue_and_heavy_still_serialize() {
    let tmp = TempDir::new("dyn-nonheavy");
    let bin_dir = tmp.path().join("bin");
    let _ = write_fake_cargo(&bin_dir);
    let path_env = rush_in_path(&bin_dir);
    let daemon = DaemonGuard::start(tmp.path(), 1);

    // Occupy the single gate slot with `cargo hold`
    let mut hold_cmd = common::command(rush_bin());
    hold_cmd
        .args(["-c", "cargo hold"])
        .env("PATH", &path_env)
        .env("RUSH_DAEMON_DIR", tmp.path());
    let mut holder = spawn_rush_pgrp(&mut hold_cmd);
    let dl = Instant::now() + Duration::from_secs(3);
    let mut saw_held = false;
    while Instant::now() < dl {
        if daemon.gate_counts().0 == 1 {
            saw_held = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(saw_held, "holder did not acquire gate");

    let wait_before = daemon.total_gate_wait_us();
    for (label, script) in [
        ("var echo", "cmd=echo; $cmd hello | wc -c"),
        ("command echo", "command echo hello | command wc -c"),
        (
            "dynamic rush echo",
            "s='echo hello'; t='wc -c'; rush -c \"$s\" | rush -c \"$t\"",
        ),
    ] {
        let out = run_rush_timeout(
            tmp.path(),
            &path_env,
            &["-c", script],
            Duration::from_secs(2),
        )
        .unwrap_or_else(|e| panic!("[{label}] queued unexpectedly while gate busy: {e}"));
        assert!(out.status.success(), "[{label}] failed: {}", out.stderr);
        assert!(
            out.stdout.trim() == "6",
            "[{label}] unexpected stdout: {:?}",
            out.stdout
        );
    }
    assert_eq!(
        daemon.total_gate_wait_us(),
        wait_before,
        "non-heavy dynamic pipelines must not wait on gate"
    );

    kill_pgrp(holder.id(), libc::SIGKILL);
    let _ = holder.wait();
    daemon.wait_gate_idle(Duration::from_secs(3));

    // Two separate dynamic heavy pipelines must still serialize under gate_limit=1
    let d1 = tmp.path().to_path_buf();
    let d2 = tmp.path().to_path_buf();
    let p1 = path_env.clone();
    let p2 = path_env.clone();
    let t0 = Instant::now();
    let h1 = thread::spawn(move || {
        run_rush_timeout(
            &d1,
            &p1,
            &["-c", "cmd=cargo; $cmd emit | $cmd slow_consume"],
            Duration::from_secs(6),
        )
    });
    let h2 = thread::spawn(move || {
        run_rush_timeout(
            &d2,
            &p2,
            &["-c", "cmd=cargo; $cmd emit | $cmd slow_consume"],
            Duration::from_secs(6),
        )
    });
    let r1 = h1.join().unwrap().expect("dynamic pipeline 1 timed out");
    let r2 = h2.join().unwrap().expect("dynamic pipeline 2 timed out");
    let elapsed = t0.elapsed();
    assert!(r1.status.success(), "p1 failed: {}", r1.stderr);
    assert!(r2.status.success(), "p2 failed: {}", r2.stderr);
    assert!(
        elapsed >= Duration::from_millis(500),
        "expected serialized dynamic pipelines >= 500ms, got {elapsed:?}"
    );
    daemon.wait_gate_idle(Duration::from_secs(2));
}

#[test]
fn orphaned_bg_child_after_pipeline_must_queue_uds_and_fifo() {
    for use_fifo in [false, true] {
        let tag = if use_fifo { "bg-fifo" } else { "bg-uds" };
        let tmp = TempDir::new(tag);
        let bin_dir = tmp.path().join("bin");
        let _ = write_fake_cargo(&bin_dir);
        let path_env = rush_in_path(&bin_dir);
        let daemon = DaemonGuard::start(tmp.path(), 1);
        if use_fifo {
            std::fs::remove_file(tmp.path().join("rpc.sock")).unwrap();
        }

        // Non-heavy stage in a gated pipeline must NOT inherit RUSH_GATE_HELD=1
        let stage_held = run_rush_timeout(
            tmp.path(),
            &path_env,
            &[
                "-c",
                "cargo emit | /bin/sh -c 'cat >/dev/null; printf \"STAGE_HELD=%s\\n\" \"${RUSH_GATE_HELD:-0}\"'",
            ],
            Duration::from_secs(5),
        )
        .expect("stage_held check timed out");
        assert!(stage_held.status.success(), "[{tag}] {}", stage_held.stderr);
        assert!(
            stage_held.stdout.contains("STAGE_HELD=0"),
            "[{tag}] non-heavy stage unexpectedly inherited HELD=1: {}",
            stage_held.stdout
        );
        daemon.wait_gate_idle(Duration::from_secs(2));

        // 1. Exact repro: /bin/sh stage spawns background child that runs `rush -c "cargo mark"` after pipeline exits
        // 2. Rush-native background subshell inside pipeline stage
        for (case_label, use_rush_bg) in [("sh-bg", false), ("rush-bg", true)] {
            let mark_file = tmp.path().join(format!("{case_label}.mark"));
            let script = if use_rush_bg {
                format!(
                    "cargo emit | {{ cat >/dev/null; exec </dev/null >/dev/null 2>&1; (/bin/sleep 0.6; cargo mark {}) & }}",
                    mark_file.display()
                )
            } else {
                format!(
                    "cargo emit | /bin/sh -c 'cat >/dev/null; (/bin/sleep 0.6; rush -c \"cargo mark {}\") </dev/null >/dev/null 2>&1 &'",
                    mark_file.display()
                )
            };
            let out = run_rush_timeout(
                tmp.path(),
                &path_env,
                &["-c", &script],
                Duration::from_secs(5),
            )
            .unwrap_or_else(|e| panic!("[{tag} {case_label}] pipeline failed: {e}"));
            assert!(out.status.success(), "[{tag} {case_label}] {}", out.stderr);
            assert!(
                !mark_file.exists(),
                "[{tag} {case_label}] pipeline returned too slowly (mark already exists)"
            );
            daemon.wait_gate_idle(Duration::from_secs(2));

            // Immediately occupy the single gate slot with `cargo hold`
            let mut hold_cmd = common::command(rush_bin());
            hold_cmd
                .args(["-c", "cargo hold"])
                .env("PATH", &path_env)
                .env("RUSH_DAEMON_DIR", tmp.path());
            let mut holder = spawn_rush_pgrp(&mut hold_cmd);
            let dl = Instant::now() + Duration::from_secs(3);
            let mut saw_held = false;
            while Instant::now() < dl {
                if daemon.gate_counts().0 == 1 {
                    saw_held = true;
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            assert!(saw_held, "[{tag} {case_label}] holder did not acquire gate");

            // Wait past the 0.6s delay: orphaned `cargo mark` MUST queue, NOT execute!
            let queue_dl = Instant::now() + Duration::from_millis(1500);
            let mut saw_queued = false;
            while Instant::now() < queue_dl {
                if mark_file.exists() {
                    kill_pgrp(holder.id(), libc::SIGKILL);
                    let _ = holder.wait();
                    let content = std::fs::read_to_string(&mark_file).unwrap_or_default();
                    panic!(
                        "[{tag} {case_label}] orphaned background child bypassed gate while slot held! mark={content:?}"
                    );
                }
                if daemon.gate_counts() == (1, 1) {
                    saw_queued = true;
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
            assert!(
                saw_queued && !mark_file.exists(),
                "[{tag} {case_label}] expected orphaned child queued behind holder, counts={:?}, exists={}",
                daemon.gate_counts(),
                mark_file.exists()
            );

            // Release the holder: now the queued `cargo mark` must run and finish
            kill_pgrp(holder.id(), libc::SIGKILL);
            let _ = holder.wait();
            let mark_dl = Instant::now() + Duration::from_secs(4);
            while Instant::now() < mark_dl && !mark_file.exists() {
                thread::sleep(Duration::from_millis(20));
            }
            assert!(
                mark_file.exists(),
                "[{tag} {case_label}] queued cargo mark did not run after holder released"
            );
            let content = std::fs::read_to_string(&mark_file).unwrap_or_default();
            assert!(
                content.contains("MARK HELD=1"),
                "[{tag} {case_label}] unexpected mark content: {content:?}"
            );
            daemon.wait_gate_idle(Duration::from_secs(3));
        }
    }
}

#[test]
fn single_heavy_cmd_bg_child_and_live_nested_behavior() {
    for use_fifo in [false, true] {
        let tag = if use_fifo {
            "single-fifo"
        } else {
            "single-uds"
        };
        let tmp = TempDir::new(tag);
        let bin_dir = tmp.path().join("bin");
        let _ = write_fake_cargo(&bin_dir);
        let path_env = rush_in_path(&bin_dir);
        let daemon = DaemonGuard::start(tmp.path(), 1);
        if use_fifo {
            std::fs::remove_file(tmp.path().join("rpc.sock")).unwrap();
        }

        // 1. Live nested heavy commands while slot IS held must NOT deadlock
        let live_pipe = run_rush_timeout(
            tmp.path(),
            &path_env,
            &[
                "-c",
                "cargo emit | /bin/sh -c 'cat >/dev/null; rush -c \"cargo version\"'",
            ],
            Duration::from_secs(5),
        )
        .unwrap_or_else(|e| panic!("[{tag}] live nested in pipeline deadlocked: {e}"));
        assert!(live_pipe.status.success(), "[{tag}] {}", live_pipe.stderr);
        assert!(
            live_pipe.stdout.contains("fake-cargo 1.0 HELD=1"),
            "[{tag}] stdout: {}",
            live_pipe.stdout
        );
        daemon.wait_gate_idle(Duration::from_secs(2));

        let live_single = run_rush_timeout(
            tmp.path(),
            &path_env,
            &["-c", "cargo nested"],
            Duration::from_secs(5),
        )
        .unwrap_or_else(|e| panic!("[{tag}] live nested in single heavy cmd deadlocked: {e}"));
        assert!(
            live_single.status.success(),
            "[{tag}] {}",
            live_single.stderr
        );
        assert!(
            live_single.stdout.contains("fake-cargo 1.0 HELD=1"),
            "[{tag}] stdout: {}",
            live_single.stdout
        );
        daemon.wait_gate_idle(Duration::from_secs(2));

        // 2. Single heavy command leaving a background child must NOT bypass gate after parent exits
        let mark_file = tmp.path().join("single-bg.mark");
        let out = run_rush_timeout(
            tmp.path(),
            &path_env,
            &["-c", &format!("cargo spawn_bg {}", mark_file.display())],
            Duration::from_secs(5),
        )
        .expect("single spawn_bg timed out");
        assert!(out.status.success(), "[{tag}] {}", out.stderr);
        daemon.wait_gate_idle(Duration::from_secs(2));

        let mut hold_cmd = common::command(rush_bin());
        hold_cmd
            .args(["-c", "cargo hold"])
            .env("PATH", &path_env)
            .env("RUSH_DAEMON_DIR", tmp.path());
        let mut holder = spawn_rush_pgrp(&mut hold_cmd);
        let dl = Instant::now() + Duration::from_secs(3);
        let mut saw_held = false;
        while Instant::now() < dl {
            if daemon.gate_counts().0 == 1 {
                saw_held = true;
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert!(saw_held, "[{tag}] holder did not acquire gate");

        let queue_dl = Instant::now() + Duration::from_millis(1500);
        let mut saw_queued = false;
        while Instant::now() < queue_dl {
            if mark_file.exists() {
                kill_pgrp(holder.id(), libc::SIGKILL);
                let _ = holder.wait();
                panic!("[{tag}] single heavy cmd bg child bypassed gate while slot held!");
            }
            if daemon.gate_counts() == (1, 1) {
                saw_queued = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            saw_queued && !mark_file.exists(),
            "[{tag}] expected single bg child queued, counts={:?}, exists={}",
            daemon.gate_counts(),
            mark_file.exists()
        );

        kill_pgrp(holder.id(), libc::SIGKILL);
        let _ = holder.wait();
        let mark_dl = Instant::now() + Duration::from_secs(4);
        while Instant::now() < mark_dl && !mark_file.exists() {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            mark_file.exists(),
            "[{tag}] queued single bg child did not run after holder released"
        );
        daemon.wait_gate_idle(Duration::from_secs(3));
    }
}

/// Minimal in-process mock of the pre-group (6ccdee5) protocol-2 daemon with
/// `gate_limit = 1`. Ignores `group`, `join`, and `lease` fields and replies
/// `{"ok":true,"wait_us":0}\n` (omitting `"group":true`) on both UDS and FIFO.
struct LegacyDaemonGuard {
    dir: PathBuf,
    stop: Arc<AtomicBool>,
    active: Arc<AtomicUsize>,
    queued: Arc<AtomicUsize>,
    handle: Option<thread::JoinHandle<()>>,
}

fn extract_json_str<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\":\"");
    let rest = json.split_once(&needle)?.1;
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn write_fifo_reply_raw(dir: &Path, reply_name: &str, data: &[u8]) -> bool {
    let p = dir.join(reply_name);
    let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return false;
    }
    let n = unsafe { libc::write(fd, data.as_ptr() as *const libc::c_void, data.len()) };
    unsafe { libc::close(fd) };
    n as usize == data.len()
}

impl LegacyDaemonGuard {
    fn start(dir: &Path, use_fifo: bool) -> Self {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));
        let queued = Arc::new(AtomicUsize::new(0));

        let stop_bg = Arc::clone(&stop);
        let active_bg = Arc::clone(&active);
        let queued_bg = Arc::clone(&queued);
        let dir_bg = dir.to_path_buf();

        let ready = Arc::new(AtomicBool::new(false));
        let ready_bg = Arc::clone(&ready);

        let handle = thread::spawn(move || {
            let listener = if !use_fifo {
                let l = UnixListener::bind(dir_bg.join("rpc.sock")).expect("bind legacy rpc.sock");
                l.set_nonblocking(true).unwrap();
                Some(l)
            } else {
                None
            };
            let fifo_fd = if use_fifo {
                let p = dir_bg.join("rpc.fifo");
                let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
                let fd = unsafe {
                    libc::open(
                        c.as_ptr(),
                        libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
                    )
                };
                assert!(fd >= 0);
                fd
            } else {
                -1
            };
            ready_bg.store(true, Ordering::Release);

            struct Client {
                stream: UnixStream,
                buf: Vec<u8>,
                holding: bool,
                queued: bool,
            }

            let mut clients: Vec<Option<Client>> = Vec::new();
            let mut uds_queue: VecDeque<usize> = VecDeque::new();
            let mut fifo_holders: HashSet<u32> = HashSet::new();
            let mut fifo_queue: VecDeque<(u32, String)> = VecDeque::new();
            let mut fifo_buf: Vec<u8> = Vec::new();
            let mut gate_active: usize = 0;

            let drain = |gate_active: &mut usize,
                         clients: &mut [Option<Client>],
                         uds_queue: &mut VecDeque<usize>,
                         fifo_holders: &mut HashSet<u32>,
                         fifo_queue: &mut VecDeque<(u32, String)>| {
                while *gate_active < 1 {
                    if let Some(idx) = uds_queue.pop_front() {
                        if let Some(c) = clients.get_mut(idx).and_then(|slot| slot.as_mut()) {
                            if !c.queued {
                                continue;
                            }
                            c.queued = false;
                            if c.stream.write_all(b"{\"ok\":true,\"wait_us\":0}\n").is_ok() {
                                c.holding = true;
                                *gate_active += 1;
                                continue;
                            }
                        }
                        if let Some(slot) = clients.get_mut(idx) {
                            *slot = None;
                        }
                        continue;
                    }
                    if let Some((pid, reply)) = fifo_queue.pop_front() {
                        if write_fifo_reply_raw(&dir_bg, &reply, b"{\"ok\":true,\"wait_us\":0}\n")
                            && fifo_holders.insert(pid)
                        {
                            *gate_active += 1;
                        }
                        continue;
                    }
                    break;
                }
            };

            let mut tmp_buf = [0u8; 4096];
            while !stop_bg.load(Ordering::Relaxed) {
                let mut progressed = false;

                if let Some(ref l) = listener {
                    loop {
                        match l.accept() {
                            Ok((s, _)) => {
                                let _ = s.set_nonblocking(true);
                                clients.push(Some(Client {
                                    stream: s,
                                    buf: Vec::new(),
                                    holding: false,
                                    queued: false,
                                }));
                                progressed = true;
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(_) => break,
                        }
                    }
                }

                for idx in 0..clients.len() {
                    let mut closed = false;
                    let mut lines = Vec::new();
                    if let Some(c) = clients[idx].as_mut() {
                        loop {
                            match c.stream.read(&mut tmp_buf) {
                                Ok(0) => {
                                    closed = true;
                                    break;
                                }
                                Ok(n) => {
                                    c.buf.extend_from_slice(&tmp_buf[..n]);
                                    progressed = true;
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                                Err(_) => {
                                    closed = true;
                                    break;
                                }
                            }
                        }
                        while let Some(pos) = c.buf.iter().position(|&b| b == b'\n') {
                            let raw: Vec<u8> = c.buf.drain(..=pos).collect();
                            lines.push(String::from_utf8_lossy(&raw).trim().to_string());
                        }
                    }
                    for line in lines {
                        if line.is_empty() {
                            continue;
                        }
                        let op = extract_json_str(&line, "op").unwrap_or("");
                        match op {
                            "gate_acquire" => {
                                if let Some(c) = clients[idx].as_mut() {
                                    if c.holding || c.queued {
                                        let _ =
                                            c.stream.write_all(b"{\"ok\":true,\"wait_us\":0}\n");
                                    } else if gate_active < 1 {
                                        c.holding = true;
                                        gate_active += 1;
                                        let _ =
                                            c.stream.write_all(b"{\"ok\":true,\"wait_us\":0}\n");
                                    } else {
                                        c.queued = true;
                                        uds_queue.push_back(idx);
                                    }
                                }
                            }
                            "status" => {
                                if let Some(c) = clients[idx].as_mut() {
                                    let q = uds_queue.len() + fifo_queue.len();
                                    let resp = format!(
                                        "{{\"ok\":true,\"gate_limit\":1,\"gate_active\":{gate_active},\"gate_queued\":{q}}}\n"
                                    );
                                    let _ = c.stream.write_all(resp.as_bytes());
                                }
                            }
                            _ => {
                                if let Some(c) = clients[idx].as_mut() {
                                    let _ = c.stream.write_all(b"{\"ok\":true}\n");
                                }
                            }
                        }
                    }
                    if closed {
                        if let Some(c) = clients[idx].take() {
                            if c.holding {
                                gate_active = gate_active.saturating_sub(1);
                            }
                            if c.queued {
                                uds_queue.retain(|&x| x != idx);
                            }
                            drain(
                                &mut gate_active,
                                &mut clients,
                                &mut uds_queue,
                                &mut fifo_holders,
                                &mut fifo_queue,
                            );
                        }
                        progressed = true;
                    }
                }

                if fifo_fd >= 0 {
                    loop {
                        let n = unsafe {
                            libc::read(
                                fifo_fd,
                                tmp_buf.as_mut_ptr() as *mut libc::c_void,
                                tmp_buf.len(),
                            )
                        };
                        if n > 0 {
                            fifo_buf.extend_from_slice(&tmp_buf[..n as usize]);
                            progressed = true;
                        } else {
                            break;
                        }
                    }
                    while let Some(pos) = fifo_buf.iter().position(|&b| b == b'\n') {
                        let raw: Vec<u8> = fifo_buf.drain(..=pos).collect();
                        let line = String::from_utf8_lossy(&raw).trim().to_string();
                        if line.is_empty() {
                            continue;
                        }
                        let op = extract_json_str(&line, "op").unwrap_or("");
                        match op {
                            "gate_release" => {
                                if let Some(pid) = extract_u64(&line, "\"pid\":") {
                                    let pid = pid as u32;
                                    if fifo_holders.remove(&pid) {
                                        gate_active = gate_active.saturating_sub(1);
                                    }
                                    fifo_queue.retain(|(p, _)| *p != pid);
                                    drain(
                                        &mut gate_active,
                                        &mut clients,
                                        &mut uds_queue,
                                        &mut fifo_holders,
                                        &mut fifo_queue,
                                    );
                                }
                            }
                            "gate_acquire" => {
                                let pid = extract_u64(&line, "\"pid\":").unwrap_or(0) as u32;
                                let Some(reply) = extract_json_str(&line, "reply") else {
                                    continue;
                                };
                                if fifo_holders.contains(&pid) {
                                    let _ = write_fifo_reply_raw(
                                        &dir_bg,
                                        reply,
                                        b"{\"ok\":true,\"wait_us\":0}\n",
                                    );
                                } else if gate_active < 1 {
                                    fifo_holders.insert(pid);
                                    gate_active += 1;
                                    let _ = write_fifo_reply_raw(
                                        &dir_bg,
                                        reply,
                                        b"{\"ok\":true,\"wait_us\":0}\n",
                                    );
                                } else {
                                    fifo_queue.push_back((pid, reply.to_string()));
                                }
                            }
                            "status" => {
                                if let Some(reply) = extract_json_str(&line, "reply") {
                                    let q = uds_queue.len() + fifo_queue.len();
                                    let resp = format!(
                                        "{{\"ok\":true,\"gate_limit\":1,\"gate_active\":{gate_active},\"gate_queued\":{q}}}\n"
                                    );
                                    let _ = write_fifo_reply_raw(&dir_bg, reply, resp.as_bytes());
                                }
                            }
                            _ => {}
                        }
                    }
                }

                active_bg.store(gate_active, Ordering::Relaxed);
                queued_bg.store(uds_queue.len() + fifo_queue.len(), Ordering::Relaxed);
                if !progressed {
                    thread::sleep(Duration::from_millis(2));
                }
            }
            if fifo_fd >= 0 {
                unsafe { libc::close(fifo_fd) };
            }
        });

        let dl = Instant::now() + Duration::from_secs(3);
        while !ready.load(Ordering::Acquire) {
            assert!(
                Instant::now() < dl,
                "legacy mock daemon did not become ready"
            );
            thread::sleep(Duration::from_millis(2));
        }
        Self {
            dir: dir.to_path_buf(),
            stop,
            active,
            queued,
            handle: Some(handle),
        }
    }

    fn gate_counts(&self) -> (usize, usize) {
        (
            self.active.load(Ordering::Relaxed),
            self.queued.load(Ordering::Relaxed),
        )
    }

    fn wait_gate_idle(&self, timeout: Duration) {
        let dl = Instant::now() + timeout;
        while Instant::now() < dl {
            if self.gate_counts() == (0, 0) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let (a, q) = self.gate_counts();
        panic!("legacy daemon gate not idle within {timeout:?}: active={a} queued={q}");
    }
}

impl Drop for LegacyDaemonGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn new_client_against_legacy_daemon_uds_and_fifo() {
    for use_fifo in [false, true] {
        let tag = if use_fifo {
            "legacy-d-fifo"
        } else {
            "legacy-d-uds"
        };
        let tmp = TempDir::new(tag);
        let bin_dir = tmp.path().join("bin");
        let _ = write_fake_cargo(&bin_dir);
        let path_env = rush_in_path(&bin_dir);
        let legacy = LegacyDaemonGuard::start(tmp.path(), use_fifo);

        for (label, script, expected) in [
            ("rush emit | wc", "rush -c 'cargo emit' | wc -c", "270336"),
            (
                "echo | rush consume",
                "echo hello | rush -c 'cargo consume'",
                "BYTES=6",
            ),
            ("echo | cargo consume", "echo hello | cargo consume", "BYTES=6"),
            (
                "dynamic outer + nested heavy",
                "s='cargo nested'; echo hello | rush -c \"$s\"",
                "fake-cargo 1.0 HELD=1",
            ),
            (
                "single nested heavy",
                "cargo nested",
                "fake-cargo 1.0 HELD=1",
            ),
            (
                "non-heavy stage no HELD",
                "cargo emit | /bin/sh -c 'cat >/dev/null; printf \"STAGE_HELD=%s\\n\" \"${RUSH_GATE_HELD:-0}\"'",
                "STAGE_HELD=0",
            ),
        ] {
            let out = run_rush_timeout(
                &legacy.dir,
                &path_env,
                &["-c", script],
                Duration::from_secs(5),
            )
            .unwrap_or_else(|e| {
                let (a, q) = legacy.gate_counts();
                panic!("[{tag} {label}] {e} (active={a}, queued={q})")
            });
            assert!(
                out.status.success(),
                "[{tag} {label}] failed: {:?}\nstdout={}\nstderr={}",
                out.status,
                out.stdout,
                out.stderr
            );
            assert!(
                out.stdout.contains(expected),
                "[{tag} {label}] expected {expected:?}, got:\n{}",
                out.stdout
            );
            legacy.wait_gate_idle(Duration::from_secs(2));
        }
    }
}

#[test]
fn legacy_client_against_new_daemon_uds_and_fifo() {
    // 1. UDS: raw pre-group client (no group/join/lease fields) + interop with new pipeline
    let tmp_u = TempDir::new("legacy-c-uds");
    let path_u = write_fake_cargo(&tmp_u.path().join("bin"));
    let daemon_u = DaemonGuard::start(tmp_u.path(), 1);

    let mut c1 = UnixStream::connect(tmp_u.path().join("rpc.sock")).unwrap();
    c1.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    c1.write_all(b"{\"op\":\"gate_acquire\",\"pid\":1001,\"session_id\":\"old\",\"tool\":\"cargo\",\"weight\":1}\n")
        .unwrap();
    let mut r1 = BufReader::new(c1.try_clone().unwrap());
    let mut l1 = String::new();
    r1.read_line(&mut l1).unwrap();
    assert!(l1.contains("\"ok\":true"), "legacy UDS c1: {l1}");
    assert_eq!(daemon_u.gate_counts(), (1, 0));

    // Second legacy client queues behind c1
    let mut c2 = UnixStream::connect(tmp_u.path().join("rpc.sock")).unwrap();
    c2.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    c2.write_all(b"{\"op\":\"gate_acquire\",\"pid\":1002,\"session_id\":\"old\",\"tool\":\"cargo\",\"weight\":1}\n")
        .unwrap();
    let dl = Instant::now() + Duration::from_secs(2);
    while Instant::now() < dl && daemon_u.gate_counts() != (1, 1) {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(daemon_u.gate_counts(), (1, 1));

    // Drop c1 -> c2 wakes and gets slot
    drop(r1);
    drop(c1);
    let mut r2 = BufReader::new(c2.try_clone().unwrap());
    let mut l2 = String::new();
    r2.read_line(&mut l2).unwrap();
    assert!(l2.contains("\"ok\":true"), "legacy UDS c2: {l2}");
    assert_eq!(daemon_u.gate_counts(), (1, 0));

    // New rush pipeline queues behind legacy client c2, then completes once c2 releases
    let d_u = tmp_u.path().to_path_buf();
    let p_u = path_u.clone();
    let pipe_h = thread::spawn(move || {
        run_rush_timeout(
            &d_u,
            &p_u,
            &["-c", "cargo emit | cargo consume"],
            Duration::from_secs(5),
        )
    });
    let dl2 = Instant::now() + Duration::from_secs(2);
    while Instant::now() < dl2 && daemon_u.gate_counts().1 == 0 {
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(daemon_u.gate_counts(), (1, 1));
    drop(r2);
    drop(c2);
    let pipe_out = pipe_h
        .join()
        .unwrap()
        .expect("new pipeline hung after legacy UDS release");
    assert!(pipe_out.status.success(), "{}", pipe_out.stderr);
    assert!(pipe_out.stdout.contains(expected_emit_bytes()));
    daemon_u.wait_gate_idle(Duration::from_secs(2));

    // 2. FIFO: raw pre-group client (no lease/group fields) + interop with new rush
    let tmp_f = TempDir::new("legacy-c-fifo");
    let path_f = write_fake_cargo(&tmp_f.path().join("bin"));
    let daemon_f = DaemonGuard::start(tmp_f.path(), 1);
    std::fs::remove_file(tmp_f.path().join("rpc.sock")).unwrap();

    let my_pid = std::process::id();
    let g1 = daemon_f.rpc_fifo(&format!(
        "{{\"op\":\"gate_acquire\",\"pid\":{my_pid},\"session_id\":\"old\",\"tool\":\"cargo\",\"weight\":1}}"
    ));
    assert!(g1.contains("\"ok\":true"), "legacy FIFO acquire: {g1}");
    // Duplicate acquire on same pid stays idempotent
    let g1_dup = daemon_f.rpc_fifo(&format!(
        "{{\"op\":\"gate_acquire\",\"pid\":{my_pid},\"session_id\":\"old\",\"tool\":\"cargo\",\"weight\":1}}"
    ));
    assert!(g1_dup.contains("\"ok\":true"), "legacy FIFO dup: {g1_dup}");
    assert_eq!(daemon_f.gate_counts(), (1, 0));

    // New rush command queues behind legacy FIFO holder
    let d_f = tmp_f.path().to_path_buf();
    let p_f = path_f.clone();
    let new_h = thread::spawn(move || {
        run_rush_timeout(&d_f, &p_f, &["-c", "cargo version"], Duration::from_secs(5))
    });
    let dl3 = Instant::now() + Duration::from_secs(2);
    while Instant::now() < dl3 && daemon_f.gate_counts().1 == 0 {
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(daemon_f.gate_counts(), (1, 1));

    // Legacy FIFO release (without `lease`) frees the slot and wakes new client
    let c_rpc = std::ffi::CString::new(tmp_f.path().join("rpc.fifo").to_str().unwrap()).unwrap();
    let wfd = unsafe {
        libc::open(
            c_rpc.as_ptr(),
            libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    assert!(wfd >= 0);
    let rel = format!("{{\"op\":\"gate_release\",\"pid\":{my_pid}}}\n");
    assert_eq!(
        unsafe { libc::write(wfd, rel.as_ptr() as *const libc::c_void, rel.len()) } as usize,
        rel.len()
    );
    unsafe { libc::close(wfd) };

    let new_out = new_h
        .join()
        .unwrap()
        .expect("new client hung after legacy FIFO release");
    assert!(new_out.status.success(), "{}", new_out.stderr);
    assert!(new_out.stdout.contains("fake-cargo 1.0 HELD=1"));
    daemon_f.wait_gate_idle(Duration::from_secs(2));
}

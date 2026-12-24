//! #61：殘留的 `upgrading` 標記不讓重型指令等待，進行中的升級仍等待。
//! daemon 都在自己的暫存目錄，`cargo` 是假的。
#![cfg(target_os = "macos")]

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

/// 遠小於 gate 的 6 秒重試，遠大於跑一次假 `cargo` 的時間。
const NO_WAIT: Duration = Duration::from_millis(1500);

struct Runtime {
    dir: PathBuf,
    daemons: Vec<Child>,
}

impl Runtime {
    fn new(name: &str) -> Self {
        // socket 路徑有長度上限，所以不用 `TMPDIR`
        let dir = PathBuf::from(format!("/tmp/um-{}-{name}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let stub = dir.join("cargo");
        fs::write(&stub, "#!/bin/sh\necho \"held=$RUSH_GATE_HELD\"\n").unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            dir,
            daemons: Vec::new(),
        }
    }
    /// 啟動 daemon，等到它自己回應。
    fn start(&mut self, extra: &[&str]) -> usize {
        let child = common::command(common::RUSH)
            .args(["--daemon", "--dir"])
            .arg(&self.dir)
            .arg("--state-dir")
            .arg(self.dir.join("store"))
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        self.daemons.push(child);
        let i = self.daemons.len() - 1;
        common::daemon::wait_for_reply(&mut self.daemons[i], &self.dir);
        i
    }
    fn rpc(&self, op: &str, i: usize) -> String {
        let mut stream = UnixStream::connect(self.dir.join("rpc.sock")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let pid = self.daemons[i].id();
        writeln!(stream, "{{\"op\":\"{op}\",\"pid\":{pid}}}").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        line
    }
    fn ok(&self, op: &str, i: usize) {
        let reply = self.rpc(op, i);
        assert!(reply.contains("\"ok\":true"), "{op}: {reply}");
    }
    /// `prepare_upgrade` 要求 daemon 先閒置 10 秒。
    fn prepare(&self, i: usize) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.rpc("prepare_upgrade", i).contains("\"ok\":true") {
            assert!(Instant::now() < end, "never prepared");
            sleep(Duration::from_millis(100));
        }
    }
    fn signal(&mut self, i: usize, signal: libc::c_int) {
        let pid = self.daemons[i].id() as libc::pid_t;
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
        self.wait(i);
    }
    fn wait(&mut self, i: usize) {
        let end = Instant::now() + Duration::from_secs(10);
        while self.daemons[i].try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "the daemon did not stop");
            sleep(Duration::from_millis(10));
        }
    }
    fn marker(&self) -> PathBuf {
        self.dir.join("upgrading")
    }
    fn write_marker(&self, content: &str, age: Duration) {
        let mut file = fs::File::create(self.marker()).unwrap();
        file.write_all(content.as_bytes()).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
    }
    fn cargo(&self) -> Child {
        common::command(common::RUSH)
            .env_clear()
            .env("RUSH_DAEMON_DIR", &self.dir)
            .env("PATH", &self.dir)
            .args(["-c", "cargo build"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    }
    /// 跑一次 `cargo`，回傳花費時間。沒有 daemon 時它不持有 gate。
    fn cargo_alone(&self) -> Duration {
        let start = Instant::now();
        let out = self.cargo().wait_with_output().unwrap();
        assert_eq!(out.stdout, b"held=\n");
        start.elapsed()
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        for child in &mut self.daemons {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// 指令仍在重試，之後拿到 gate。
fn assert_waiting(client: &mut Child) {
    assert!(client.try_wait().unwrap().is_none(), "it did not wait");
}

fn assert_gated(client: Child) {
    let out = client.wait_with_output().unwrap();
    assert_eq!(out.stdout, b"held=1\n");
}

#[test]
fn killed_prepared_daemon_is_not_waited_for() {
    let mut rt = Runtime::new("kill");
    let old = rt.start(&[]);
    rt.prepare(old);
    rt.signal(old, libc::SIGKILL);
    assert!(rt.marker().exists());
    let took = rt.cargo_alone();
    assert!(took < NO_WAIT, "{took:?}");
}

#[test]
fn killed_candidate_is_not_waited_for() {
    let mut rt = Runtime::new("cand-kill");
    rt.write_marker("handoff", Duration::ZERO);
    let candidate = rt.start(&["--candidate"]);
    rt.signal(candidate, libc::SIGKILL);
    assert!(rt.marker().exists());
    let took = rt.cargo_alone();
    assert!(took < NO_WAIT, "{took:?}");
}

#[test]
fn candidate_that_ends_without_activate_is_not_waited_for() {
    let mut rt = Runtime::new("cand-term");
    rt.write_marker("handoff", Duration::ZERO);
    let candidate = rt.start(&["--candidate"]);
    rt.signal(candidate, libc::SIGTERM);
    let took = rt.cargo_alone();
    assert!(took < NO_WAIT, "{took:?}");
}

#[test]
fn shutdown_without_a_successor_is_waited_for_at_most_two_seconds() {
    let mut rt = Runtime::new("alone");
    let old = rt.start(&[]);
    rt.prepare(old);
    rt.ok("shutdown_for_upgrade", old);
    rt.wait(old);
    let took = rt.cargo_alone();
    assert!(took < Duration::from_millis(3500), "{took:?}");
    // 之後的指令不等
    let took = rt.cargo_alone();
    assert!(took < NO_WAIT, "{took:?}");
}

#[test]
fn a_candidate_that_starts_later_is_waited_for() {
    let mut rt = Runtime::new("later");
    let old = rt.start(&[]);
    rt.prepare(old);
    rt.ok("shutdown_for_upgrade", old);
    rt.wait(old);
    let mut client = rt.cargo();
    sleep(Duration::from_millis(300));
    assert_waiting(&mut client);
    let candidate = rt.start(&["--candidate"]);
    rt.ok("activate", candidate);
    assert_gated(client);
}

#[test]
fn a_slow_candidate_is_not_taken_for_stale() {
    let mut rt = Runtime::new("slow");
    rt.write_marker("handoff", Duration::from_secs(5));
    let candidate = rt.start(&["--candidate"]);
    let mut client = rt.cargo();
    sleep(Duration::from_millis(2500));
    assert_waiting(&mut client);
    rt.ok("activate", candidate);
    assert_gated(client);
}

#[test]
fn an_old_marker_is_waited_for_as_before() {
    let mut rt = Runtime::new("legacy");
    rt.write_marker("1", Duration::from_secs(3));
    let mut client = rt.cargo();
    sleep(Duration::from_millis(300));
    assert_waiting(&mut client);
    rt.start(&[]);
    assert_gated(client);
}

#[test]
fn a_stale_handoff_is_ignored() {
    let rt = Runtime::new("stale");
    rt.write_marker("handoff", Duration::from_secs(3));
    let took = rt.cargo_alone();
    assert!(took < NO_WAIT, "{took:?}");
}

/// 假的 daemon 在回覆 `upgrading` 之前移除標記：切換剛好在 client 檢查標記前完成。
#[test]
fn a_switch_that_ends_during_an_attempt_is_tried_again() {
    let rt = Runtime::new("race");
    rt.write_marker("1", Duration::ZERO);
    let listener = UnixListener::bind(rt.dir.join("rpc.sock")).unwrap();
    let marker = rt.marker();
    let daemon = std::thread::spawn(move || {
        for reply in [
            r#"{"ok":false,"error":"upgrading"}"#,
            r#"{"ok":true,"wait_us":0}"#,
        ] {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let _ = fs::remove_file(&marker);
            writeln!(reader.get_mut(), "{reply}").unwrap();
            // 拿到 gate 的 client 持有連線到指令結束
            let _ = reader.read_line(&mut line);
        }
    });
    assert_gated(rt.cargo());
    daemon.join().unwrap();
}

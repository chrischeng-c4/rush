//! Issue #54: once a `gh` / `glab` write may have reached the daemon or the API,
//! rush must not run the command again. Every test counts the writes that a
//! loopback mock API receives and the runs of a stand-in `gh` / `glab`.
//! No request leaves the machine and every token is fake.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const NOTE: &str = "may already have happened; check the result before you retry";

struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = PathBuf::from(format!("/tmp/wo-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        Dir(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

// ---------------------------------------------------------------------------
// Mock API
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Answer {
    /// Answer and keep the connection open.
    Reply(u16, &'static str),
    /// Close the connection without any answer.
    Close,
    /// Keep the request unanswered until the test ends.
    Hang,
}

type Route = dyn Fn(&str, &str) -> Answer + Send + Sync;

struct Api {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
    done: Arc<AtomicBool>,
}

impl Api {
    fn start(route: impl Fn(&str, &str) -> Answer + Send + Sync + 'static) -> Api {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let route: Arc<Route> = Arc::new(route);
        let (seen_bg, done_bg) = (Arc::clone(&seen), Arc::clone(&done));
        thread::spawn(move || {
            for stream in listener.incoming() {
                if done_bg.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { break };
                let (seen, done, route) = (seen_bg.clone(), done_bg.clone(), route.clone());
                thread::spawn(move || serve(stream, &seen, &done, &*route));
            }
        });
        Api { base, seen, done }
    }

    /// Requests received, as `METHOD path`, without the reads.
    fn writes(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|r| !r.starts_with("GET "))
            .cloned()
            .collect()
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.base.trim_start_matches("http://"));
    }
}

fn serve(stream: TcpStream, seen: &Mutex<Vec<String>>, done: &AtomicBool, route: &Route) {
    let mut reader = BufReader::new(stream);
    loop {
        let mut first = String::new();
        if reader.read_line(&mut first).unwrap_or(0) == 0 {
            return;
        }
        let mut length = 0;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            if line == "\r\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    length = v.trim().parse().unwrap();
                }
            }
        }
        let mut body = vec![0; length];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let mut words = first.split_whitespace();
        let (method, path) = (words.next().unwrap(), words.next().unwrap());
        seen.lock().unwrap().push(format!("{method} {path}"));
        match route(method, path) {
            Answer::Reply(status, body) => {
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let out = reader.get_mut();
                if out.write_all(format!("{head}{body}").as_bytes()).is_err() {
                    return;
                }
            }
            Answer::Close => {
                let _ = reader.get_mut().shutdown(Shutdown::Both);
                return;
            }
            Answer::Hang => {
                while !done.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(10));
                }
                return;
            }
        }
    }
}

/// Reads succeed; every write is received and then lost.
fn lose_writes(method: &str, _path: &str) -> Answer {
    match method {
        "GET" => Answer::Reply(200, r#"{"default_branch":"main","node_id":"N1"}"#),
        _ => Answer::Close,
    }
}

// ---------------------------------------------------------------------------
// Daemons and the client
// ---------------------------------------------------------------------------

struct Daemon(Child);

impl Daemon {
    fn start(dir: &Path, api: &Api, path: &str) -> Daemon {
        let child = common::forge_command(common::RUSH)
            .args(["--daemon", "--dir"])
            .arg(dir)
            .env("PATH", path)
            .env("HOME", dir)
            .env("RUSH_GH_API_BASE", &api.base)
            .env("RUSH_GLAB_API_BASE", &api.base)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_for("the daemon", || {
            UnixStream::connect(dir.join("rpc.sock")).is_ok() && dir.join("rpc.fifo").exists()
        });
        Daemon(child)
    }

    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A daemon that reads one request and answers with `reply` as it is.
fn fake_daemon(dir: &Path, reply: &'static str) {
    let listener = UnixListener::bind(dir.join("rpc.sock")).unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let _ = reader.get_mut().write_all(reply.as_bytes());
        }
    });
}

/// The socket file of a daemon that is gone: bound, never listening, so that
/// `connect` is always refused. Closing a listener is not enough: a child that
/// another test is starting can hold it for a moment, and then `connect` works.
fn dead_socket(path: &Path) {
    // SAFETY: `addr` is zeroed, the path fits with its final NUL, and the
    // descriptor is used only while it is open.
    unsafe {
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let bytes = path.as_os_str().as_bytes();
        assert!(bytes.len() < addr.sun_path.len(), "{path:?}");
        for (to, from) in addr.sun_path.iter_mut().zip(bytes) {
            *to = *from as libc::c_char;
        }
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
        assert!(fd >= 0);
        let len = std::mem::size_of_val(&addr) as libc::socklen_t;
        assert_eq!(libc::bind(fd, std::ptr::addr_of!(addr).cast(), len), 0);
        libc::close(fd);
    }
}

struct Client {
    dir: Dir,
    stand_ins: common::StandIns,
    local_api: Api,
}

impl Client {
    fn new() -> Client {
        let dir = Dir::new();
        let stand_ins = common::StandIns::install(&dir.0.join("bin"), &["gh", "glab"]);
        std::fs::write(dir.0.join("input.json"), r#"{"a":1}"#).unwrap();
        let local_api = Api::start(|_, _| Answer::Reply(500, "unexpected local request"));
        Client {
            dir,
            stand_ins,
            local_api,
        }
    }

    fn command(&self, script: &str, env: &[(&str, &str)]) -> std::process::Command {
        let mut cmd = common::forge_command(common::RUSH);
        for name in ["GH_HOST", "GH_REPO", "GITHUB_TOKEN", "GITLAB_HOST"] {
            cmd.env_remove(name);
        }
        cmd.args(["-c", script])
            .current_dir(&self.dir.0)
            .env("HOME", &self.dir.0)
            .env("PATH", self.stand_ins.path())
            .env("RUSH_TEST_NATIVE_STUB_DIR", self.stand_ins.dir())
            .env("RUSH_DAEMON_DIR", &self.dir.0)
            .env("RUSH_GH_API_BASE", &self.local_api.base)
            .env("RUSH_GLAB_API_BASE", &self.local_api.base)
            .env("GH_TOKEN", "fake-token")
            .env("GITLAB_TOKEN", "fake-token")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd
    }

    fn run(&self, script: &str) -> Output {
        self.command(script, &[]).output().unwrap()
    }

    fn runs(&self) -> usize {
        self.stand_ins.log().lines().count()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[track_caller]
fn assert_unknown_outcome(client: &Client, out: &Output, what: &str) {
    assert!(
        client.local_api.seen.lock().unwrap().is_empty(),
        "{what}: repeated locally"
    );
    assert_eq!(client.runs(), 0, "{what}: ran the original program again");
    assert_ne!(out.status.code(), Some(0), "{what}");
    assert!(stderr(out).contains(NOTE), "{what}: {}", stderr(out));
}

const GH_WRITES: &[&str] = &[
    "gh issue comment 42 -R acme/demo --body hi",
    "gh issue create -R acme/demo --title t --body b",
    "gh issue edit 42 -R acme/demo --title t",
    "gh issue edit 42 -R acme/demo --add-label bug",
    "gh issue edit 42 -R acme/demo --remove-label bug",
    "gh issue edit 42 -R acme/demo --add-assignee octo",
    "gh issue edit 42 -R acme/demo --remove-assignee octo",
    "gh issue close 42 -R acme/demo",
    "gh issue close 42 -R acme/demo --comment bye",
    "gh pr create -R acme/demo --title t --body b --head feat",
    "gh pr create -R acme/demo --title t --body b --head feat --base main",
    "gh pr merge 17 -R acme/demo --merge",
    "gh pr merge 17 -R acme/demo --squash --auto",
    "gh api -X POST repos/acme/demo/dispatches",
    "gh api -X PATCH repos/acme/demo/releases/5",
    "gh api -X PUT repos/acme/demo/topics",
    "gh api -X DELETE repos/acme/demo/issues/42/lock",
    "gh api repos/acme/demo/issues -f title=t",
    "gh api repos/acme/demo/issues -F draft=true",
    "gh api repos/acme/demo/issues --input input.json",
    "gh api graphql -f query='mutation { a }'",
];

const GLAB_WRITES: &[&str] = &[
    "glab mr create -R acme/demo --title t --description d -s feat -b main",
    "glab mr create -R acme/demo --title t --description d -s feat",
    "glab mr merge 7 -R acme/demo",
    "glab issue create -R acme/demo --title t --description d",
    "glab issue close 3 -R acme/demo",
    "glab issue note 3 -R acme/demo -m hi",
    "glab api -X POST projects/1/issues",
    "glab api -X PUT projects/1",
    "glab api -X PATCH projects/1",
    "glab api -X DELETE projects/1/issues/3",
    "glab api projects/1/issues -f title=t",
    "glab api projects/1/issues -F confidential=true",
    "glab api projects/1/issues --input input.json",
];

/// The API gets each write and drops the connection: one write, no second run.
#[test]
fn a_write_the_api_does_not_answer_is_not_repeated() {
    for script in GH_WRITES.iter().chain(GLAB_WRITES) {
        let client = Client::new();
        let api = Api::start(lose_writes);
        let _daemon = Daemon::start(&client.dir.0, &api, &client.stand_ins.path());
        let out = client.run(script);
        assert_unknown_outcome(&client, &out, script);
        assert_eq!(api.writes().len(), 1, "{script}: {:?}", api.writes());
    }
}

fn reply_timeout(over_fifo: bool) {
    for script in [GH_WRITES[0], GLAB_WRITES[5]] {
        let client = Client::new();
        let api = Api::start(|_, _| Answer::Hang);
        let _daemon = Daemon::start(&client.dir.0, &api, &client.stand_ins.path());
        if over_fifo {
            std::fs::remove_file(client.dir.0.join("rpc.sock")).unwrap();
        }
        let out = client
            .command(script, &[("RUSH_TEST_RPC_TIMEOUT_MS", "1500")])
            .output()
            .unwrap();
        assert_unknown_outcome(&client, &out, script);
        wait_for("the write", || !api.writes().is_empty());
        assert_eq!(api.writes().len(), 1, "{script}");
    }
}

#[test]
fn a_reply_timeout_on_the_socket_does_not_repeat_the_write() {
    reply_timeout(false);
}

#[test]
fn a_reply_timeout_on_the_fifo_does_not_repeat_the_write() {
    reply_timeout(true);
}

#[test]
fn a_daemon_that_stops_after_the_post_does_not_cause_a_second_write() {
    for script in [GH_WRITES[0], GLAB_WRITES[5]] {
        let client = Client::new();
        let api = Api::start(|_, _| Answer::Hang);
        let mut daemon = Daemon::start(&client.dir.0, &api, &client.stand_ins.path());
        let child = client.command(script, &[]).spawn().unwrap();
        wait_for("the write", || !api.writes().is_empty());
        daemon.kill();
        let out = child.wait_with_output().unwrap();
        assert_unknown_outcome(&client, &out, script);
        assert_eq!(api.writes().len(), 1, "{script}");
    }
}

#[test]
fn an_incomplete_reply_does_not_repeat_the_write() {
    for reply in ["", r#"{"ok":true,"fallb"#, "{}\n", "not json\n"] {
        for script in [GH_WRITES[0], GLAB_WRITES[5]] {
            let client = Client::new();
            fake_daemon(&client.dir.0, reply);
            let out = client.run(script);
            assert_unknown_outcome(&client, &out, &format!("{script} {reply:?}"));
        }
    }
}

const READS: &[&str] = &[
    "gh issue view 1 -R acme/demo --json title",
    "glab issue view 3 -R acme/demo",
];

#[test]
fn a_read_does_not_repeat_an_unknown_or_incomplete_reply() {
    for reply in [
        "",
        "{}\n",
        "{\"ok\":true,\"fallback\":true}\n",
        "{\"fallback\":true,\"read_started\":false}\n",
        "{\"ok\":false,\"error\":\"unknown reply\",\"read_started\":false}\n",
        "{\"ok\":true,\"exit_code\":0}\n",
    ] {
        for script in READS {
            let client = Client::new();
            fake_daemon(&client.dir.0, reply);
            let out = client.run(script);
            assert_ne!(out.status.code(), Some(0), "{script}: {}", stderr(&out));
            assert_eq!(client.runs(), 0, "{script}");
            assert!(client.local_api.seen.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn a_known_read_fallback_still_runs_the_original_once() {
    for reply in [
        "{\"ok\":false,\"error\":\"unknown op\"}\n",
        "{\"ok\":false,\"error\":\"busy\"}\n",
        "{\"ok\":true,\"fallback\":true,\"read_started\":false}\n",
        "{\"ok\":true,\"fallback\":true,\"read_started\":true}\n",
    ] {
        for script in READS {
            let client = Client::new();
            fake_daemon(&client.dir.0, reply);
            let out = client.run(script);
            assert_eq!(out.status.code(), Some(0), "{script}: {}", stderr(&out));
            assert_eq!(client.runs(), 1, "{script}");
            assert!(client.local_api.seen.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn a_write_does_not_repeat_an_unproven_fallback() {
    for reply in [
        "{\"ok\":true,\"fallback\":true}\n",
        "{\"ok\":false,\"error\":\"unknown reply\"}\n",
        "{\"fallback\":true,\"write_may_have_happened\":false}\n",
        "{\"ok\":false,\"error\":\"unknown reply\",\"write_may_have_happened\":false}\n",
        "{\"ok\":true,\"fallback\":true,\"write_may_have_happened\":true}\n",
    ] {
        for script in [GH_WRITES[0], GLAB_WRITES[5]] {
            let client = Client::new();
            fake_daemon(&client.dir.0, reply);
            let out = client.run(script);
            assert_unknown_outcome(&client, &out, script);
        }
    }
}

/// An old, busy or upgrading daemon says that it did not run the request.
#[test]
fn a_write_the_daemon_declines_runs_the_original_program_once() {
    for reply in [
        "{\"ok\":false,\"error\":\"unknown op\"}\n",
        "{\"ok\":false,\"error\":\"upgrading\"}\n",
        "{\"ok\":false,\"error\":\"busy\"}\n",
        "{\"ok\":true,\"fallback\":true,\"write_may_have_happened\":false}\n",
    ] {
        for script in [GH_WRITES[0], GLAB_WRITES[5]] {
            let client = Client::new();
            fake_daemon(&client.dir.0, reply);
            let out = client.run(script);
            let err = stderr(&out);
            assert_eq!(out.status.code(), Some(0), "{script} {reply}: {err}");
            assert_eq!(client.runs(), 1, "{script} {reply}");
        }
    }
}

#[test]
fn a_write_that_cannot_be_sent_runs_the_original_program_once() {
    for script in [GH_WRITES[0], GLAB_WRITES[5]] {
        // No daemon at all.
        let client = Client::new();
        let out = client.run(script);
        assert_eq!(out.status.code(), Some(0), "{script}: {}", stderr(&out));
        assert_eq!(client.runs(), 1, "{script}");
        // Files of a daemon that is gone.
        let client = Client::new();
        dead_socket(&client.dir.0.join("rpc.sock"));
        let fifo = common::command("/usr/bin/mkfifo")
            .arg(client.dir.0.join("rpc.fifo"))
            .status()
            .unwrap();
        assert!(fifo.success());
        let out = client.run(script);
        assert_eq!(out.status.code(), Some(0), "{script}: {}", stderr(&out));
        assert_eq!(client.runs(), 1, "{script}");
    }
}

/// The first step leaves a connection open; the second is received and lost.
/// Neither rush nor libcurl may send it again.
#[test]
fn a_later_step_that_is_lost_is_sent_once() {
    for (script, lost) in [
        (
            "gh issue edit 42 -R acme/demo --title t --add-label bug",
            "/labels",
        ),
        ("gh issue close 42 -R acme/demo --comment bye", "/issues/42"),
        (
            "gh pr merge 17 -R acme/demo --merge --delete-branch",
            "/feat",
        ),
    ] {
        let client = Client::new();
        let api = Api::start(move |method, path| {
            if method != "GET" && path.ends_with(lost) {
                Answer::Close
            } else {
                Answer::Reply(
                    200,
                    r#"{"head":{"ref":"feat"},"node_id":"N1","merged":true}"#,
                )
            }
        });
        let _daemon = Daemon::start(&client.dir.0, &api, &client.stand_ins.path());
        let out = client.run(script);
        assert_unknown_outcome(&client, &out, script);
        assert_eq!(api.writes().len(), 2, "{script}: {:?}", api.writes());
    }
}

/// A connection that a read left open must not carry a write: libcurl sends a
/// request again when a reused connection closes without an answer.
#[test]
fn a_write_after_a_read_is_sent_once() {
    let client = Client::new();
    let api = Api::start(lose_writes);
    let _daemon = Daemon::start(&client.dir.0, &api, &client.stand_ins.path());
    for n in 1..=8 {
        assert!(client.run("gh api repos/acme/demo").status.success());
        let out = client.run(GH_WRITES[0]);
        assert_unknown_outcome(&client, &out, "comment");
        assert_eq!(api.writes().len(), n, "{:?}", api.writes());
    }
}

#[test]
fn a_refusal_after_an_applied_step_says_so_and_a_plain_refusal_does_not() {
    let client = Client::new();
    let api = Api::start(|_, path| match path.ends_with("/labels") {
        true => Answer::Reply(422, r#"{"message":"no such label"}"#),
        false => Answer::Reply(200, "{}"),
    });
    let _daemon = Daemon::start(&client.dir.0, &api, &client.stand_ins.path());
    let out = client.run("gh issue edit 42 -R acme/demo --title t --add-label bug");
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("no such label"));
    assert!(stderr(&out).contains(NOTE), "{}", stderr(&out));

    let out = client.run("gh issue edit 42 -R acme/demo --add-label bug");
    assert_eq!(out.status.code(), Some(1));
    assert!(!stderr(&out).contains(NOTE), "{}", stderr(&out));
    assert_eq!(client.runs(), 0);
}

#[test]
fn a_server_error_on_a_write_says_that_it_may_have_happened() {
    let client = Client::new();
    let api = Api::start(|_, _| Answer::Reply(502, r#"{"message":"bad gateway"}"#));
    let _daemon = Daemon::start(&client.dir.0, &api, &client.stand_ins.path());
    for script in [GH_WRITES[0], GLAB_WRITES[5]] {
        let out = client.run(script);
        assert_unknown_outcome(&client, &out, script);
    }
}

/// `operationName` can select the mutation of such a document, so it is not a read.
#[test]
fn a_document_with_a_mutation_is_not_a_read() {
    let client = Client::new();
    let api = Api::start(lose_writes);
    let _daemon = Daemon::start(&client.dir.0, &api, &client.stand_ins.path());
    for script in [
        "gh api graphql -f query='query A { a } mutation B { b }' -f operationName=B",
        "gh api graphql -f query='{ a } mutation B { b }' -f operationName=B",
    ] {
        let before = client.runs();
        assert!(client.run(script).status.success(), "{script}");
        assert_eq!(client.runs(), before + 1, "{script}");
    }
    assert_eq!(api.writes(), Vec::<String>::new());
}

//! Issue #109: a `gh` write exits 0 only when the reply confirms it. The
//! messages for `errors` are those of `gh pr merge --auto` (2.72.0). A real
//! `rush --daemon`, a loopback mock and a fake `gh`; every command sends
//! its write at most once and never starts the fake `gh`.

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const WARN: &str = "rush: the write may already have happened; check the result before you retry\n";
const AUTO: &str = "gh pr merge 7 -R org/repo --auto --squash";
const MERGE: &str = "gh pr merge 7 -R org/repo --squash";
const OK: &str = r#"{"data":{"enablePullRequestAutoMerge":{"pullRequest":{"number":7}}}}"#;
const PR: &str = r#"{"node_id":"PR_1","head":{"ref":"feat","repo":{"full_name":"org/repo"}}}"#;
const NOPE: &str = r#"{"errors":[{"message":"nope"}]}"#;

#[derive(Clone)]
struct Reply {
    status: u16,
    body: String,
}

struct Rig {
    dir: PathBuf,
    base: String,
    daemon: Child,
    reply: Arc<Mutex<Reply>>,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    server: Option<thread::JoinHandle<()>>,
}

impl Rig {
    fn start() -> Rig {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/rgu-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();

        let fake = dir.join("bin/gh");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}/external-gh.log'\n",
                dir.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let reply = Arc::new(Mutex::new(Reply {
            status: 200,
            body: String::new(),
        }));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let server = {
            let (reply, requests, stop) = (reply.clone(), requests.clone(), stop.clone());
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => serve(stream, &reply, &requests),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
        };

        let daemon_dir = dir.join("d");
        let daemon = common::forge_command(common::RUSH)
            .args(["--daemon", "--dir"])
            .arg(&daemon_dir)
            .env("RUSH_GH_API_BASE", &base)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn rush --daemon");
        let rig = Rig {
            dir,
            base,
            daemon,
            reply,
            requests,
            stop,
            server: Some(server),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while UnixStream::connect(daemon_dir.join("rpc.sock")).is_err() {
            assert!(Instant::now() < deadline, "rush --daemon did not start");
            thread::sleep(Duration::from_millis(10));
        }
        rig
    }

    /// The answer to every write; a `GET` answers the pull request.
    fn reply(&self, status: u16, body: &str) {
        *self.reply.lock().unwrap() = Reply {
            status,
            body: body.to_string(),
        };
    }

    /// Run `script`; give its output and the writes it sent.
    fn run(&self, script: &str) -> (Output, Vec<String>) {
        self.requests.lock().unwrap().clear();
        let out = common::forge_command(common::RUSH)
            .args(["-c", script])
            .current_dir(&self.dir)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.dir.join("bin").display()),
            )
            .env("RUSH_DAEMON_DIR", self.dir.join("d"))
            .env("RUSH_GH_API_BASE", &self.base)
            .env("RUSH_TEST_NATIVE_STUB_DIR", self.dir.join("bin"))
            .env("GH_TOKEN", "fake-token")
            .env_remove("GH_HOST")
            .env_remove("GH_REPO")
            .output()
            .expect("run rush");
        assert!(
            !self.dir.join("external-gh.log").exists(),
            "external gh ran for {script}"
        );
        let writes = self.requests.lock().unwrap();
        let writes = writes.iter().filter(|r| !r.starts_with("GET ")).cloned();
        (out, writes.collect())
    }

    /// Run `script`, which sends one write, and check all of its output.
    #[track_caller]
    fn check(&self, script: &str, status: i32, stdout: &str, stderr: &str) -> String {
        let (out, mut writes) = self.run(script);
        assert_eq!(
            (
                out.status.code(),
                String::from_utf8_lossy(&out.stdout).as_ref(),
                String::from_utf8_lossy(&out.stderr).as_ref(),
            ),
            (Some(status), stdout, stderr),
            "{script} with {}",
            self.reply.lock().unwrap().body
        );
        assert_eq!(writes.len(), 1, "writes of {script}: {writes:?}");
        writes.remove(0)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        self.stop.store(true, Ordering::Relaxed);
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn serve(mut stream: TcpStream, reply: &Mutex<Reply>, requests: &Mutex<Vec<String>>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let Ok(n) = stream.read(&mut buf) else {
            return;
        };
        if n == 0 {
            return;
        }
        raw.extend_from_slice(&buf[..n]);
        let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if raw.len() >= end + 4 + length {
            break;
        }
    }
    requests
        .lock()
        .unwrap()
        .push(String::from_utf8_lossy(&raw).into_owned());
    let Reply { status, body } = if raw.starts_with(b"GET ") {
        Reply {
            status: 200,
            body: PR.to_string(),
        }
    } else {
        reply.lock().unwrap().clone()
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

#[test]
fn a_confirmed_auto_merge_succeeds_for_every_method() {
    let rig = Rig::start();
    rig.reply(200, OK);
    for (flag, method) in [
        ("--squash", "SQUASH"),
        ("--merge", "MERGE"),
        ("--rebase", "REBASE"),
    ] {
        let sent = rig.check(
            &format!("gh pr merge 7 -R org/repo --auto {flag} -d --match-head-commit abc123"),
            0,
            "",
            "",
        );
        assert!(sent.starts_with("POST /graphql "), "{sent}");
        assert!(
            sent.contains(&format!(r#""mergeMethod":"{method}""#))
                && sent.contains(r#""expectedHeadOid":"abc123""#),
            "{sent}"
        );
    }
}

#[test]
fn errors_are_reported_as_gh_reports_them() {
    let rig = Rig::start();
    for (body, message) in [
        (NOPE, "nope"),
        (
            r#"{"errors":[{"message":"first","path":["a",0,"b"]},{"message":"second"},{"type":"X"},null]}"#,
            "first (a.0.b), second, , ",
        ),
        (
            r#"{"data":{"enablePullRequestAutoMerge":null},"errors":[{"message":"no","path":["enablePullRequestAutoMerge"]}]}"#,
            "no (enablePullRequestAutoMerge)",
        ),
        (
            r#"{"data":{"enablePullRequestAutoMerge":{"pullRequest":{"number":7}}},"Errors":[{"message":"late"}]}"#,
            "late",
        ),
    ] {
        rig.reply(200, body);
        rig.check(AUTO, 1, "", &format!("GraphQL: {message}\n{WARN}"));
    }
}

#[test]
fn an_unreadable_auto_merge_reply_fails() {
    let rig = Rig::start();
    for body in [
        "",
        r#"{"data":{"#,
        "<html>",
        &format!("{OK} x"),
        "[1]",
        r#"{"errors":"s"}"#,
        r#"{"errors":["s"]}"#,
        r#"{"errors":[{"message":5}]}"#,
    ] {
        rig.reply(200, body);
        let (out, writes) = rig.run(AUTO);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{body}: {err}");
        assert!(out.stdout.is_empty(), "{body}: {out:?}");
        assert!(
            err.starts_with("rush: cannot read the GraphQL response: ")
                && err.ends_with(&format!("\n{WARN}")),
            "{body}: {err}"
        );
        assert_eq!(writes.len(), 1, "{body}: {writes:?}");
    }
}

#[test]
fn an_auto_merge_reply_without_a_result_fails() {
    let rig = Rig::start();
    let none = format!("rush: auto-merge was not confirmed: no result in the reply\n{WARN}");
    for body in [
        "null",
        "{}",
        r#"{"data":null}"#,
        r#"{"errors":[]}"#,
        r#"{"message":"m"}"#,
        r#"{"data":{"enablePullRequestAutoMerge":null}}"#,
        r#"{"data":{"enablePullRequestAutoMerge":{"pullRequest":null}}}"#,
    ] {
        rig.reply(200, body);
        rig.check(AUTO, 1, "", &none);
    }
    for status in [201, 204] {
        rig.reply(status, if status == 204 { "" } else { OK });
        let err = format!("rush: auto-merge was not confirmed: HTTP {status}\n{WARN}");
        rig.check(AUTO, 1, "", &err);
    }
    // A redirect did not apply the write (#54): no warning.
    rig.reply(302, "");
    rig.check(
        AUTO,
        1,
        "",
        "rush: auto-merge was not confirmed: HTTP 302\n",
    );
}

#[test]
fn pipelines_and_lists_see_the_status() {
    let rig = Rig::start();
    rig.reply(200, "{}");
    let err = format!("rush: auto-merge was not confirmed: no result in the reply\n{WARN}");
    rig.check(&format!("{AUTO} | cat; echo $?"), 0, "0\n", &err);
    rig.check(&format!("set -o pipefail; {AUTO} | cat"), 1, "", &err);
    rig.check(
        &format!("{AUTO} && echo ok || echo failed"),
        0,
        "failed\n",
        &err,
    );
}

#[test]
fn other_writes_need_their_result_too() {
    let rig = Rig::start();
    for (script, status) in [
        ("gh issue comment 7 -R org/repo --body hi", 201),
        ("gh issue create -R org/repo --title t --body b", 201),
        (
            "gh pr create -R org/repo --title t --body b --head feat --base main",
            201,
        ),
    ] {
        rig.reply(
            status,
            r#"{"html_url":"https://github.com/org/repo/pull/7"}"#,
        );
        rig.check(script, 0, "https://github.com/org/repo/pull/7\n", "");
        for body in ["", "<html>", "{}", r#"{"html_url":""}"#] {
            rig.reply(status, body);
            let err = format!(
                "rush: the write was not confirmed: HTTP {status} without `html_url`\n{WARN}"
            );
            rig.check(script, 1, "", &err);
        }
    }
}

#[test]
fn a_direct_merge_needs_its_result_before_the_branch_is_deleted() {
    let rig = Rig::start();
    let err = format!("rush: the write was not confirmed: HTTP 200 without `merged`\n{WARN}");
    for script in [MERGE.to_string(), format!("{MERGE} --delete-branch")] {
        for body in ["", "<html>", "{}", r#"{"merged":false}"#] {
            rig.reply(200, body);
            // One write: the branch stays.
            let sent = rig.check(&script, 1, "", &err);
            assert!(
                sent.starts_with("PUT /repos/org/repo/pulls/7/merge "),
                "{sent}"
            );
        }
    }
    rig.reply(200, r#"{"merged":true}"#);
    rig.check(MERGE, 0, "", "");
    let (out, writes) = rig.run(&format!("{MERGE} -d"));
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(
        writes[1].starts_with("DELETE /repos/org/repo/git/refs/heads/feat "),
        "{writes:?}"
    );
}

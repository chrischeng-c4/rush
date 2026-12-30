//! Issue #56: `gh api graphql` with `errors` in a successful response gives the
//! stdout, stderr and status of `gh` (2.72.0, `pkg/cmd/api/api.go`). A real
//! `rush --daemon`, a loopback mock and a fake `gh`; every command sends
//! exactly one request and never starts the fake `gh`.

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
const QUERY: &str = "gh api graphql -f 'query=query { viewer { login } }'";
const MUTATION: &str = "gh api graphql -f 'query=mutation { noop { id } }'";

const ONE: &str = r#"{"errors":[{"message":"Field 'nope' doesn't exist on type 'User'"}]}"#;
const ONE_ERR: &str = "gh: Field 'nope' doesn't exist on type 'User'\n";
const PARTIAL: &str =
    r#"{"data":{"a":{"name":"cli"},"b":null},"errors":[{"path":["b"],"message":"no b"}]}"#;

#[derive(Clone)]
struct Reply {
    content_type: &'static str,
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
        let dir = PathBuf::from(format!("/tmp/rge-{}-{n}", std::process::id()));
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
            content_type: "application/json; charset=utf-8",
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

    fn reply(&self, body: &str) {
        self.reply_as("application/json; charset=utf-8", body);
    }

    fn reply_as(&self, content_type: &'static str, body: &str) {
        *self.reply.lock().unwrap() = Reply {
            content_type,
            body: body.to_string(),
        };
    }

    /// Run `script` and check that it sent one request and no external `gh`.
    fn run(&self, script: &str) -> Output {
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
        assert_eq!(
            self.requests.lock().unwrap().len(),
            1,
            "requests of {script}: {out:?}"
        );
        assert!(
            !self.dir.join("external-gh.log").exists(),
            "external gh ran for {script}"
        );
        out
    }

    #[track_caller]
    fn check(&self, script: &str, status: i32, stdout: &str, stderr: &str) {
        let out = self.run(script);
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
    let Reply { content_type, body } = reply.lock().unwrap().clone();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// The query and the mutation of one response: the same stdout, status and
/// message; only the mutation says that the write may have happened.
#[track_caller]
fn check_failed(rig: &Rig, body: &str, stderr: &str) {
    rig.reply(body);
    rig.check(QUERY, 1, body, stderr);
    rig.check(MUTATION, 1, body, &format!("{stderr}{WARN}"));
}

#[track_caller]
fn check_passed(rig: &Rig, body: &str) {
    rig.reply(body);
    rig.check(QUERY, 0, body, "");
    rig.check(MUTATION, 0, body, "");
}

#[test]
fn errors_of_a_query_and_a_mutation_fail() {
    let rig = Rig::start();
    check_failed(&rig, ONE, ONE_ERR);
    check_failed(
        &rig,
        r#"{"errors":[{"message":"first"},{"message":"second 中文 \"q\""},"third"]}"#,
        "gh: first\nsecond 中文 \"q\"\nthird\n",
    );
    check_failed(&rig, PARTIAL, "gh: no b\n");
    check_failed(&rig, r#"{"errors":"plain"}"#, "gh: plain\n");
    check_failed(
        &rig,
        r#"{"errors":"plain","message":"why"}"#,
        "gh: plain (why)\n",
    );
    check_failed(
        &rig,
        r#"{"message":"top","errors":[{"message":"inner"}]}"#,
        "gh: top (HTTP 200)\n",
    );
    // An object without a message repeats the one before it; other element
    // types are skipped.
    check_failed(
        &rig,
        r#"{"errors":[1,{"message":"a"},null,{"type":"X"}]}"#,
        "gh: a\na\n",
    );
    check_failed(
        &rig,
        r#"{"errors":[{"type":"X"},{"type":"Y"}]}"#,
        "gh: \n\n",
    );
    // Keys match without case, as in Go; the last of two keys wins.
    check_failed(&rig, r#"{"Errors":[{"MESSAGE":"case"}]}"#, "gh: case\n");
    check_failed(&rig, r#"{"errors":[],"errors":"last"}"#, "gh: last\n");
}

#[test]
fn responses_without_errors_stay_successful() {
    let rig = Rig::start();
    for body in [
        r#"{"data":{"viewer":{"login":"a"}}}"#,
        r#"{"data":{},"errors":[]}"#,
        r#"{"data":{},"errors":null}"#,
        r#"{"data":{},"errors":{"message":"an object"}}"#,
        r#"{"data":{},"errors":""}"#,
        r#"{"data":{},"errors":[1,null]}"#,
        r#"{"data":{},"errors":[{"type":"X"}]}"#,
        r#"{"data":{},"message":""}"#,
        r#"{"data":{},"message":null}"#,
        r#"{"data":{"errors":[{"message":"nested"}],"message":"nested"}}"#,
        r#"{"data":{"body":"\"errors\":[{\"message\":\"text\"}] } ]"}}"#,
        "null",
    ] {
        check_passed(&rig, body);
    }
}

#[test]
fn deep_responses_are_read() {
    let rig = Rig::start();
    let deep = format!("{}1{}", "[".repeat(300), "]".repeat(300));
    check_passed(&rig, &format!(r#"{{"data":{deep}}}"#));
    check_failed(
        &rig,
        &format!(r#"{{"data":{deep},"errors":[{{"message":"deep"}}]}}"#),
        "gh: deep\n",
    );
}

#[test]
fn a_body_that_cannot_be_read_fails_without_output() {
    let rig = Rig::start();
    for body in [
        "",
        r#"{"data":{"a":1}"#,
        "[1]",
        r#"{"data":1} x"#,
        r#"{"message":5}"#,
        r#"{"errors":[{"message":5}]}"#,
    ] {
        rig.reply(body);
        for (script, warn) in [(QUERY, ""), (MUTATION, WARN)] {
            let out = rig.run(script);
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(1), "{body}: {err}");
            assert!(out.stdout.is_empty(), "{body}: {out:?}");
            assert!(
                err.starts_with("rush: cannot read the GraphQL response: ")
                    && err.ends_with(&format!("\n{warn}")),
                "{body}: {err}"
            );
        }
    }
}

#[test]
fn options_and_argument_forms() {
    let rig = Rig::start();
    std::fs::write(
        rig.dir.join("q.json"),
        r#"{"query":"query { viewer { login } }"}"#,
    )
    .unwrap();
    std::fs::write(
        rig.dir.join("m.json"),
        r#"{"query":"mutation { noop { id } }"}"#,
    )
    .unwrap();
    let warned = format!("gh: no b\n{WARN}");

    rig.reply(PARTIAL);
    // `--jq` is not applied to a failed response.
    rig.check(&format!("{QUERY} --jq .data"), 1, PARTIAL, "gh: no b\n");
    rig.check(&format!("{QUERY} -q.data.a.name"), 1, PARTIAL, "gh: no b\n");
    rig.check(&format!("{QUERY} --silent"), 1, "", "gh: no b\n");
    rig.check(&format!("{MUTATION} --silent"), 1, "", &warned);
    rig.check(
        &format!("{QUERY} -F n=1 -f operationName=x"),
        1,
        PARTIAL,
        "gh: no b\n",
    );
    rig.check("gh api graphql --input q.json", 1, PARTIAL, "gh: no b\n");
    rig.check("gh api graphql --input m.json", 1, PARTIAL, &warned);
    for script in [format!("{QUERY} -i"), format!("{MUTATION} --include")] {
        let out = rig.run(&script);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(1), "{script}: {out:?}");
        assert!(stdout.starts_with("HTTP/1.1 200\n"), "{stdout}");
        assert!(stdout.ends_with(&format!("\n\n{PARTIAL}")), "{stdout}");
    }

    rig.reply(r#"{"data":{"a":{"name":"cli"}}}"#);
    rig.check(&format!("{QUERY} --jq .data.a.name"), 0, "cli\n", "");
}

/// `gh` reads errors only for the endpoint `graphql` and a JSON content type.
#[test]
fn other_endpoints_and_content_types_are_not_read() {
    let rig = Rig::start();
    rig.reply(ONE);
    rig.check(
        "gh api /graphql -f 'query=query { viewer { login } }'",
        0,
        ONE,
        "",
    );
    rig.check(
        "gh api /graphql -f 'query=mutation { noop { id } }'",
        0,
        ONE,
        "",
    );
    rig.check("gh api repos/acme/demo", 0, ONE, "");
    rig.check("gh api -X POST repos/acme/demo/x", 0, ONE, "");

    rig.reply_as("text/plain", ONE);
    rig.check(QUERY, 0, ONE, "");
    rig.reply_as("application/jsonp", ONE);
    rig.check(QUERY, 0, ONE, "");
    rig.reply_as("application/vnd.github+json", ONE);
    rig.check(QUERY, 1, ONE, ONE_ERR);
}

#[test]
fn pipelines_and_lists_see_the_status() {
    let rig = Rig::start();
    rig.reply(ONE);
    let with = |tail: &str| format!("{ONE}{tail}");
    rig.check(&format!("{QUERY} | cat; echo $?"), 0, &with("0\n"), ONE_ERR);
    rig.check(
        &format!("set -o pipefail; {QUERY} | cat; echo $?"),
        0,
        &with("1\n"),
        ONE_ERR,
    );
    rig.check(
        &format!("set -o pipefail; {MUTATION} | cat"),
        1,
        ONE,
        &format!("{ONE_ERR}{WARN}"),
    );
    rig.check(
        &format!("{QUERY} && echo ok || echo failed"),
        0,
        &with("failed\n"),
        ONE_ERR,
    );
    rig.check(
        &format!("{{ {QUERY}; }} 2>&1; echo $?"),
        0,
        &with(&format!("{ONE_ERR}1\n")),
        "",
    );
}

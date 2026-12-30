//! Issue #55: a native `gh` / `glab` read must not return an incomplete result
//! with status 0. It reads everything, hands the command to the original
//! program, or fails. Every test checks the output, the status, the requests
//! that a loopback mock API receives and the runs of a stand-in `gh` / `glab`.
//! No request leaves the machine and every token is fake.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = PathBuf::from(format!("/tmp/fc-{}-{n}", std::process::id()));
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

enum Answer {
    Reply {
        status: u16,
        headers: String,
        body: String,
    },
    /// Keep the request unanswered until the test ends.
    Hang,
}

fn ok(body: impl Into<String>) -> Answer {
    Answer::Reply {
        status: 200,
        headers: String::new(),
        body: body.into(),
    }
}

fn status(code: u16) -> Answer {
    Answer::Reply {
        status: code,
        headers: String::new(),
        body: r#"{"message":"mock failure"}"#.into(),
    }
}

/// A page that links to `next`, a path on the same origin.
fn linked(body: impl Into<String>, base: &str, next: &str) -> Answer {
    Answer::Reply {
        status: 200,
        headers: format!("Link: <{base}{next}>; rel=\"next\"\r\n"),
        body: body.into(),
    }
}

/// `path` is the request target; `base` is the origin of the mock.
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
        let (seen_bg, done_bg, base_bg) = (seen.clone(), done.clone(), base.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                if done_bg.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { break };
                let (seen, done, route) = (seen_bg.clone(), done_bg.clone(), route.clone());
                let base = base_bg.clone();
                thread::spawn(move || serve(stream, &base, &seen, &done, &*route));
            }
        });
        Api { base, seen, done }
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.base.trim_start_matches("http://"));
    }
}

fn serve(
    stream: TcpStream,
    base: &str,
    seen: &Mutex<Vec<String>>,
    done: &AtomicBool,
    route: &Route,
) {
    let mut reader = BufReader::new(stream);
    loop {
        let mut first = String::new();
        if reader.read_line(&mut first).unwrap_or(0) == 0 {
            return;
        }
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            if line == "\r\n" {
                break;
            }
        }
        let path = first.split_whitespace().nth(1).unwrap().to_string();
        seen.lock().unwrap().push(path.clone());
        match route(&path, base) {
            Answer::Reply {
                status,
                headers,
                body,
            } => {
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\n\r\n",
                    body.len()
                );
                let out = reader.get_mut();
                if out.write_all(head.as_bytes()).is_err()
                    || out.write_all(body.as_bytes()).is_err()
                {
                    return;
                }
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

// ---------------------------------------------------------------------------
// Daemon and client
// ---------------------------------------------------------------------------

struct Rig {
    daemon: Child,
    api: Api,
    stand_ins: common::StandIns,
    dir: Dir,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

impl Rig {
    fn new(route: impl Fn(&str, &str) -> Answer + Send + Sync + 'static) -> Rig {
        let dir = Dir::new();
        let stand_ins = common::StandIns::install(&dir.0.join("bin"), &["gh", "glab"]);
        let api = Api::start(route);
        let daemon = common::forge_command(common::RUSH)
            .args(["--daemon", "--dir"])
            .arg(&dir.0)
            .env("PATH", stand_ins.path())
            .env("HOME", &dir.0)
            .env("RUSH_GH_API_BASE", &api.base)
            .env("RUSH_GLAB_API_BASE", &api.base)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let rig = Rig {
            daemon,
            api,
            stand_ins,
            dir,
        };
        wait_for("the daemon", || {
            UnixStream::connect(rig.dir.0.join("rpc.sock")).is_ok()
                && rig.dir.0.join("rpc.fifo").exists()
        });
        rig
    }

    fn run_with(&self, script: &str, env: &[(&str, &str)]) -> Output {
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
            .env("RUSH_GH_API_BASE", &self.api.base)
            .env("RUSH_GLAB_API_BASE", &self.api.base)
            .env("GH_TOKEN", "fake-token")
            .env("GITLAB_TOKEN", "fake-token")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }

    fn run(&self, script: &str) -> Output {
        self.run_with(script, &[])
    }

    fn runs(&self) -> usize {
        self.stand_ins.log().lines().count()
    }

    fn requests(&self) -> usize {
        self.api.requests().len()
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn describe(rig: &Rig, out: &Output) -> String {
    let text = stdout(out);
    format!(
        "status {:?}, stderr {:?}, stdout {:?}, runs {}, requests {:?}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr),
        &text[..text.len().min(400)],
        rig.runs(),
        rig.api.requests()
    )
}

/// The native answer: status 0 without the original program.
#[track_caller]
fn assert_native(rig: &Rig, out: &Output, requests: usize) {
    let what = describe(rig, out);
    assert_eq!(out.status.code(), Some(0), "{what}");
    assert_eq!(rig.runs(), 0, "{what}");
    assert_eq!(rig.requests(), requests, "{what}");
}

/// The original program ran once and rush printed nothing of its own.
#[track_caller]
fn assert_handed_over(rig: &Rig, out: &Output, requests: usize) {
    let what = describe(rig, out);
    assert_eq!(rig.runs(), 1, "{what}");
    assert_eq!(stdout(out), "", "{what}");
    assert_eq!(rig.requests(), requests, "{what}");
}

#[track_caller]
fn assert_failed(rig: &Rig, out: &Output, requests: usize) {
    let what = describe(rig, out);
    assert_ne!(out.status.code(), Some(0), "{what}");
    assert_eq!(stdout(out), "", "{what}");
    assert_eq!(rig.runs(), 0, "{what}");
    assert_eq!(rig.requests(), requests, "{what}");
}

fn page_of(path: &str) -> usize {
    path.split(['?', '&'])
        .find_map(|p| p.strip_prefix("page="))
        .map_or(1, |p| p.parse().unwrap())
}

// ---------------------------------------------------------------------------
// gh api / glab api --paginate
// ---------------------------------------------------------------------------

/// `last` pages of one number each.
fn numbers(last: usize) -> impl Fn(&str, &str) -> Answer + Send + Sync {
    move |path, base| {
        let page = page_of(path);
        let body = format!("[{page}]");
        if page < last {
            linked(body, base, &format!("/items?page={}", page + 1))
        } else {
            ok(body)
        }
    }
}

#[test]
fn api_paginate_reads_every_page() {
    for program in ["gh", "glab"] {
        for (pages, want) in [(1, "[1]"), (3, "[1][2][3]"), (50, "[50]")] {
            let rig = Rig::new(numbers(pages));
            let out = rig.run(&format!("{program} api --paginate items"));
            assert_native(&rig, &out, pages);
            assert!(stdout(&out).ends_with(want), "{}", describe(&rig, &out));
        }
    }
}

#[test]
fn api_paginate_fails_when_a_later_page_fails() {
    for program in ["gh", "glab"] {
        let rig = Rig::new(|path, base| match page_of(path) {
            1 => linked("[1]", base, "/items?page=2"),
            _ => status(500),
        });
        let out = rig.run(&format!("{program} api --paginate items"));
        assert_failed(&rig, &out, 2);
    }
}

#[test]
fn api_paginate_past_the_page_limit_uses_the_original_program() {
    for program in ["gh", "glab"] {
        let rig = Rig::new(numbers(usize::MAX));
        let out = rig.run(&format!("{program} api --paginate items"));
        assert_handed_over(&rig, &out, 50);
    }
    let rig = Rig::new(|path, _| Answer::Reply {
        status: 200,
        headers: format!("x-next-page: {}\r\n", page_of(path) + 1),
        body: "[1]".into(),
    });
    let out = rig.run("glab api --paginate items");
    assert_handed_over(&rig, &out, 50);
}

/// Pages of 1 MiB: rush stops before it holds more than one reply can carry.
#[test]
fn api_paginate_stops_at_the_reply_size_limit() {
    for program in ["gh", "glab"] {
        let rig = Rig::new(|path, base| {
            let body = format!("\"{}\"", "x".repeat(1 << 20));
            linked(body, base, &format!("/items?page={}", page_of(path) + 1))
        });
        let out = rig.run(&format!("{program} api --paginate items"));
        assert_handed_over(&rig, &out, 16);
    }
}

#[test]
fn a_reply_that_takes_too_long_does_not_repeat_the_read() {
    for program in ["gh", "glab"] {
        let rig = Rig::new(|path, base| match page_of(path) {
            1 => linked("[1]", base, "/items?page=2"),
            _ => Answer::Hang,
        });
        let out = rig.run_with(
            &format!("{program} api --paginate items"),
            &[("RUSH_TEST_RPC_TIMEOUT_MS", "1500")],
        );
        assert_failed(&rig, &out, 2);
        let what = describe(&rig, &out);
        assert_eq!(out.status.code(), Some(1), "{what}");
        assert_eq!(rig.api.requests(), ["/items", "/items?page=2"], "{what}");
    }
}

// ---------------------------------------------------------------------------
// gh issue list / gh pr list
// ---------------------------------------------------------------------------

fn issue(n: usize) -> String {
    format!(r#"{{"number":{n},"state":"open"}}"#)
}

fn pull_entry(n: usize) -> String {
    format!(r#"{{"number":{n},"state":"open","pull_request":{{}}}}"#)
}

fn array(items: impl Iterator<Item = String>) -> String {
    format!("[{}]", items.collect::<Vec<_>>().join(","))
}

/// The pages of a list; each element is the body of one page.
fn pages(bodies: Vec<String>) -> impl Fn(&str, &str) -> Answer + Send + Sync {
    move |path, base| {
        let page = page_of(path);
        let body = bodies[page - 1].clone();
        if page < bodies.len() {
            linked(body, base, &format!("/list?page={}", page + 1))
        } else {
            ok(body)
        }
    }
}

fn count(out: &Output) -> usize {
    stdout(out).matches("\"number\":").count()
}

const ISSUES: &str = "gh issue list -R acme/demo --json number";

#[test]
fn issue_list_of_one_page_takes_one_request() {
    for (limit, items) in [(None, 30), (Some(100), 100), (Some(101), 100), (None, 0)] {
        let rig = Rig::new(pages(vec![array((0..items).map(issue))]));
        let flag = limit.map_or(String::new(), |l| format!(" --limit {l}"));
        let out = rig.run(&format!("{ISSUES}{flag}"));
        assert_native(&rig, &out, 1);
        assert_eq!(count(&out), items);
    }
}

#[test]
fn issue_list_reads_until_the_limit() {
    let full = |from: usize| array((from..from + 100).map(issue));
    for (limit, bodies, requests, items) in [
        (100, vec![full(0), full(100)], 1, 100),
        (101, vec![full(0), array((100..101).map(issue))], 2, 101),
        (250, vec![full(0), full(100), full(200)], 3, 250),
        (500, vec![full(0), full(100)], 2, 200),
    ] {
        let rig = Rig::new(pages(bodies));
        let out = rig.run(&format!("{ISSUES} --limit {limit}"));
        assert_native(&rig, &out, requests);
        assert_eq!(count(&out), items, "limit {limit}");
    }
}

#[test]
fn issue_list_looks_past_pull_requests() {
    let rig = Rig::new(pages(vec![
        array((0..100).map(pull_entry)),
        array((0..100).map(pull_entry)),
        array([issue(7), issue(8)].into_iter()),
    ]));
    let out = rig.run(ISSUES);
    assert_native(&rig, &out, 3);
    assert_eq!(stdout(&out), "[{\"number\":7},{\"number\":8}]\n");
}

#[test]
fn list_fails_when_the_second_page_fails() {
    for script in [
        ISSUES,
        "gh pr list -R acme/demo --state merged --json number",
    ] {
        let rig = Rig::new(|path, base| match page_of(path) {
            1 => linked(array((0..3).map(pull_entry)), base, "/list?page=2"),
            _ => status(502),
        });
        let out = rig.run(script);
        assert_failed(&rig, &out, 2);
    }
}

#[test]
fn list_past_the_page_limit_uses_the_original_program() {
    for script in [
        ISSUES,
        "gh pr list -R acme/demo --state merged --json number",
    ] {
        let rig = Rig::new(|path, base| {
            let next = format!("/list?page={}", page_of(path) + 1);
            linked(array((0..2).map(pull_entry)), base, &next)
        });
        let out = rig.run(script);
        assert_handed_over(&rig, &out, 20);
    }
}

#[test]
fn list_with_a_next_page_elsewhere_uses_the_original_program() {
    let rig = Rig::new(|_, _| linked("[]", "http://127.0.0.1:1", "/list?page=2"));
    let out = rig.run(ISSUES);
    assert_handed_over(&rig, &out, 1);
}

#[test]
fn a_limit_below_one_is_left_to_gh() {
    for script in [
        "gh issue list -R acme/demo --limit 0 --json number",
        "gh pr list -R acme/demo --limit=-1 --json number",
    ] {
        let rig = Rig::new(|_, _| ok(array((0..1).map(issue))));
        let out = rig.run(script);
        assert_handed_over(&rig, &out, 0);
    }
}

#[test]
fn pr_list_reads_more_than_100() {
    let full = |from: usize| array((from..from + 100).map(issue));
    for state in ["open", "all"] {
        let rig = Rig::new(pages(vec![full(0), full(100)]));
        let out = rig.run(&format!(
            "gh pr list -R acme/demo --state {state} --limit 150 --json number"
        ));
        assert_native(&rig, &out, 2);
        assert_eq!(count(&out), 150);
    }
}

#[test]
fn pr_list_merged_looks_past_closed_pull_requests() {
    let closed = array((0..100).map(|n| format!(r#"{{"number":{n},"merged_at":null}}"#)));
    let merged = r#"[{"number":500,"merged_at":"2026-01-01T00:00:00Z"}]"#.to_string();
    let rig = Rig::new(pages(vec![closed, merged]));
    let out = rig.run("gh pr list -R acme/demo --state merged --json number");
    assert_native(&rig, &out, 2);
    assert_eq!(stdout(&out), "[{\"number\":500}]\n");
}

/// The list API has no such fields; a made-up 0 is not an answer.
#[test]
fn pr_list_fields_that_the_list_api_lacks_are_left_to_gh() {
    for field in ["additions", "deletions", "changedFiles"] {
        let rig = Rig::new(|_, _| ok(array((0..1).map(issue))));
        let out = rig.run(&format!("gh pr list -R acme/demo --json number,{field}"));
        assert_handed_over(&rig, &out, 0);
    }
}

// ---------------------------------------------------------------------------
// gh pr checks
// ---------------------------------------------------------------------------

const CHECKS: &str = "gh pr checks 7 -R acme/demo --json name,state,bucket";

fn check(name: &str, conclusion: &str) -> String {
    format!(r#"{{"name":"{name}","status":"completed","conclusion":"{conclusion}"}}"#)
}

fn commit_status(context: &str, state: &str) -> String {
    format!(r#"{{"context":"{context}","state":"{state}","target_url":"https://ci/{context}"}}"#)
}

/// Pages of `check-runs` and of the combined commit status.
fn checks(
    runs: Vec<Vec<String>>,
    statuses: Vec<Vec<String>>,
) -> impl Fn(&str, &str) -> Answer + Send + Sync {
    move |path, base| {
        let page = page_of(path);
        let (list, key, at) = if path.contains("/check-runs") {
            (
                &runs,
                "check_runs",
                "/repos/acme/demo/commits/abc/check-runs",
            )
        } else if path.contains("/status") {
            (&statuses, "statuses", "/repos/acme/demo/commits/abc/status")
        } else {
            return ok(r#"{"number":7,"head":{"sha":"abc"}}"#);
        };
        let total: usize = list.iter().map(Vec::len).sum();
        let items = list.get(page - 1).map(|p| p.join(",")).unwrap_or_default();
        let body = format!(r#"{{"total_count":{total},"{key}":[{items}]}}"#);
        if page < list.len() {
            linked(body, base, &format!("{at}?page={}", page + 1))
        } else {
            ok(body)
        }
    }
}

fn passing(from: usize, n: usize) -> Vec<String> {
    (from..from + n)
        .map(|i| check(&format!("job{i}"), "success"))
        .collect()
}

#[test]
fn checks_show_a_failed_commit_status() {
    for runs in [vec![vec![check("build", "success")]], vec![vec![]]] {
        let rig = Rig::new(checks(
            runs,
            vec![vec![commit_status("ci/legacy", "failure")]],
        ));
        let out = rig.run(CHECKS);
        // gh exits 0 with --json, whatever the checks say.
        assert_native(&rig, &out, 3);
        let text = stdout(&out);
        assert!(
            text.contains(r#"{"name":"ci/legacy","state":"FAILURE","bucket":"fail"}"#),
            "{text}"
        );
    }
}

#[test]
fn checks_have_the_buckets_of_gh() {
    let rig = Rig::new(checks(
        vec![vec![
            check("a", "cancelled"),
            r#"{"name":"b","status":"in_progress","conclusion":null}"#.into(),
        ]],
        vec![vec![
            commit_status("c", "error"),
            commit_status("d", "pending"),
        ]],
    ));
    let out = rig.run(CHECKS);
    assert_native(&rig, &out, 3);
    let text = stdout(&out);
    for want in [
        r#"{"name":"a","state":"CANCELLED","bucket":"cancel"}"#,
        r#"{"name":"b","state":"IN_PROGRESS","bucket":"pending"}"#,
        r#"{"name":"c","state":"ERROR","bucket":"fail"}"#,
        r#"{"name":"d","state":"PENDING","bucket":"pending"}"#,
    ] {
        assert!(text.contains(want), "{want} not in {text}");
    }
}

#[test]
fn checks_read_every_page() {
    let rig = Rig::new(checks(
        vec![passing(0, 100), vec![check("last-run", "failure")]],
        vec![
            (0..100)
                .map(|i| commit_status(&format!("s{i}"), "success"))
                .collect(),
            vec![commit_status("last-status", "failure")],
        ],
    ));
    let out = rig.run(CHECKS);
    assert_native(&rig, &out, 5);
    let text = stdout(&out);
    assert_eq!(text.matches("\"name\":").count(), 202);
    assert!(text.contains("last-run") && text.contains("last-status"));
}

#[test]
fn checks_of_exactly_one_page_take_three_requests() {
    let rig = Rig::new(checks(vec![passing(0, 100)], vec![vec![]]));
    let out = rig.run(CHECKS);
    assert_native(&rig, &out, 3);
    assert_eq!(stdout(&out).matches("\"name\":").count(), 100);
}

#[test]
fn checks_fail_when_a_later_page_fails() {
    for failing in ["/check-runs?page=2", "/status?"] {
        let route = checks(vec![passing(0, 1), passing(1, 1)], vec![vec![]]);
        let rig = Rig::new(move |path, base| {
            if path.contains(failing) {
                status(500)
            } else {
                route(path, base)
            }
        });
        let out = rig.run(CHECKS);
        let requests = if failing == "/status?" { 4 } else { 3 };
        assert_failed(&rig, &out, requests);
    }
}

#[test]
fn checks_that_rush_cannot_read_in_full_are_left_to_gh() {
    // A token without access to commit statuses.
    let route = checks(vec![passing(0, 1)], vec![vec![]]);
    let rig = Rig::new(move |path, base| {
        if path.contains("/status") {
            status(403)
        } else {
            route(path, base)
        }
    });
    let out = rig.run(CHECKS);
    assert_handed_over(&rig, &out, 3);

    // gh reports "no checks reported" and fails.
    let rig = Rig::new(checks(vec![vec![]], vec![vec![]]));
    let out = rig.run(CHECKS);
    assert_handed_over(&rig, &out, 3);

    // Fewer check runs than the API counts.
    let rig = Rig::new(|path, _| {
        if path.contains("/check-runs") {
            ok(format!(
                r#"{{"total_count":5,"check_runs":[{}]}}"#,
                check("a", "success")
            ))
        } else if path.contains("/status") {
            ok(r#"{"total_count":0,"statuses":[]}"#)
        } else {
            ok(r#"{"head":{"sha":"abc"}}"#)
        }
    });
    let out = rig.run(CHECKS);
    assert_handed_over(&rig, &out, 2);

    // gh keeps one run per name, workflow and event; the REST API names
    // neither, so rush cannot tell which of these two counts.
    let rig = Rig::new(checks(
        vec![vec![check("test", "failure"), check("test", "success")]],
        vec![vec![]],
    ));
    let out = rig.run(CHECKS);
    assert_handed_over(&rig, &out, 2);
}

#[test]
fn checks_past_the_page_limit_are_left_to_gh() {
    let rig = Rig::new(|path, base| {
        if path.contains("/check-runs") {
            let page = page_of(path);
            let body = format!(r#"{{"check_runs":[{}]}}"#, passing(page, 1)[0]);
            linked(body, base, &format!("/check-runs?page={}", page + 1))
        } else {
            ok(r#"{"head":{"sha":"abc"}}"#)
        }
    });
    let out = rig.run(CHECKS);
    assert_handed_over(&rig, &out, 21);
}

#[test]
fn checks_fields_that_rush_lacks_are_left_to_gh_at_once() {
    for field in ["event", "workflow"] {
        let rig = Rig::new(checks(vec![passing(0, 1)], vec![vec![]]));
        let out = rig.run(&format!("gh pr checks 7 -R acme/demo --json name,{field}"));
        assert_handed_over(&rig, &out, 0);
    }
}

// ---------------------------------------------------------------------------
// Reads that already match the original program
// ---------------------------------------------------------------------------

/// GitLab caps a page at 100 for glab too; `glab mr list` and `glab issue list`
/// do not read further pages.
#[test]
fn glab_lists_read_one_page_as_glab_does() {
    for kind in ["mr", "issue"] {
        let rig = Rig::new(|_, base| linked("[]", base, "/list?page=2"));
        let out = rig.run(&format!("glab {kind} list -R acme/demo -P 200 -F json"));
        assert_native(&rig, &out, 1);
        assert!(rig.api.requests()[0].contains("per_page=100"));
    }
}

/// Fields that hold further lists are not projected; gh reads them.
#[test]
fn nested_lists_are_left_to_gh() {
    for script in [
        "gh issue view 1 -R acme/demo --json comments",
        "gh pr view 1 -R acme/demo --json files",
        "gh pr view 1 -R acme/demo --json reviews",
    ] {
        let rig = Rig::new(|_, _| ok(r#"{"number":1}"#));
        let out = rig.run(script);
        assert_handed_over(&rig, &out, 1);
    }
}

#[test]
fn a_reply_over_the_daemon_limit_uses_the_original_program() {
    for script in [
        "gh pr diff 7 -R acme/demo",
        "gh api big",
        "glab api big",
        "gh issue view 1 -R acme/demo --json body",
    ] {
        let rig = Rig::new(|_, _| ok(format!(r#"{{"body":"{}"}}"#, "x".repeat(17 << 20))));
        let out = rig.run(script);
        assert_handed_over(&rig, &out, 1);
    }
}

#[test]
fn list_reads_a_next_uri_with_a_comma_but_stops_at_the_requested_limit() {
    for (limit, expected) in [
        (1, "[{\"number\":1}]\n"),
        (2, "[{\"number\":1},{\"number\":2}]\n"),
    ] {
        let rig = Rig::new(|path, base| {
            if page_of(path) == 1 {
                linked(
                    array([issue(1)].into_iter()),
                    base,
                    "/list?page=2&labels=a,b",
                )
            } else {
                assert!(path.ends_with("?page=2&labels=a,b"));
                ok(array([issue(2)].into_iter()))
            }
        });
        let out = rig.run(&format!(
            "gh issue list -R acme/demo --limit {limit} --json number"
        ));
        assert_native(&rig, &out, limit);
        assert_eq!(stdout(&out), expected);
    }
}

#[test]
fn issue_list_still_hands_relative_link_to_the_original() {
    let rig = Rig::new(|_, _| Answer::Reply {
        status: 200,
        headers: "Link: <sibling?page=2>; rel=\"next\"\r\n".into(),
        body: array([issue(1)].into_iter()),
    });
    let out = rig.run("gh issue list -R acme/demo --limit 2 --json number");
    assert_handed_over(&rig, &out, 1);
}

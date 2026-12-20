//! Integration & parity tests for Issue 018 (`glab` CLI via `rush --daemon`):
//! - Localhost mock HTTP/1.1 server capturing exact method, path, headers, and JSON body
//!   (sandbox-graceful if loopback TCP bind/connect is restricted)
//! - Full coverage of:
//!   - `glab api` (GET, `--paginate` via `x-next-page` and `Link`, `-X POST|PATCH|PUT|DELETE`,
//!     `-f`/`-F` typed fields, `--input <file>`, `:fullpath`/`:id`, `PRIVATE-TOKEN` header)
//!   - `glab mr view`, `glab mr list`, `glab mr create`, `glab mr merge`
//!   - `glab issue view`, `glab issue list`, `glab issue create`, `glab issue close`, `glab issue note`
//!   - Nested GitLab subgroup URL-encoding (`group%2Fsub%2Frepo`) and `.git/config` + `.git/HEAD` detection
//!   - Token discovery: `GITLAB_TOKEN`, `GLAB_TOKEN`, `config.yml`, and RAM-cached `glab auth status`
//!   - Large (>64KiB) pipeline safety (`finish_buffered_launch`)
//! - Always-run unit/integration tests (no TCP required):
//!   - Transparent fallback boundaries (missing `--title`/`--description`/`-m`, `--web`,
//!     unrecognized flags, `export RUSH_EXTERNAL=1`, inline `RUSH_EXTERNAL=1`)
//!   - Guard blocking `glab api -X DELETE` / `--method DELETE` / `-XDELETE`
//!   - Zero `glpat-TEST_SECRET` leakage in `stats.json`, `debug-<sid>.log`, RPC status, and stderr

mod common;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

fn rush_bin() -> &'static str {
    env!("CARGO_BIN_EXE_rush")
}

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = PathBuf::from(format!("/tmp/rglab-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[derive(Debug, Clone)]
struct RecordedReq {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

impl RecordedReq {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(|s| s.as_str())
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<RecordedReq> {
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if raw.len() > 1024 * 1024 {
            return None;
        }
    }

    let head_str = String::from_utf8_lossy(&raw[..header_end - 4]);
    let mut lines = head_str.split("\r\n");
    let first_line = lines.next()?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let mut headers = HashMap::new();
    let mut content_length: usize = 0;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if key == "content-length" {
                content_length = val.parse::<usize>().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }

    let mut body_bytes = raw[header_end..].to_vec();
    while body_bytes.len() < content_length {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        body_bytes.extend_from_slice(&buf[..n]);
    }
    body_bytes.truncate(content_length);

    Some(RecordedReq {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body_bytes).into_owned(),
    })
}

struct MockServer {
    base_url: String,
    recorded: Arc<Mutex<Vec<RecordedReq>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockServer {
    fn start() -> Option<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").ok()?;
        let addr = listener.local_addr().ok()?;
        if TcpStream::connect(addr).is_err() {
            return None;
        }
        let _ = listener.set_nonblocking(true);
        while let Ok((s, _)) = listener.accept() {
            drop(s);
        }

        let base_url = format!("http://{addr}/api/v4");
        let base_url_bg = base_url.clone();
        let recorded = Arc::new(Mutex::new(Vec::<RecordedReq>::new()));
        let recorded_bg = Arc::clone(&recorded);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let Some(req) = read_http_request(&mut stream) else {
                            continue;
                        };
                        let (status, extra_hdrs, resp_body) =
                            route_mock_response(&req, &base_url_bg);
                        recorded_bg.lock().unwrap().push(req);
                        let mut hdr_block = String::new();
                        for (k, v) in extra_hdrs {
                            hdr_block.push_str(&format!("{k}: {v}\r\n"));
                        }
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{hdr_block}Content-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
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

        Some(MockServer {
            base_url,
            recorded,
            stop,
            handle: Some(handle),
        })
    }

    fn take_recorded(&self) -> Vec<RecordedReq> {
        let mut g = self.recorded.lock().unwrap();
        std::mem::take(&mut *g)
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn route_mock_response(
    req: &RecordedReq,
    base_url: &str,
) -> (&'static str, Vec<(String, String)>, String) {
    match (req.method.as_str(), req.path.as_str()) {
        // Project metadata (for default_branch detection on mr create)
        ("GET", "/api/v4/projects/acme%2Fdevops%2Fdemo") => (
            "200 OK",
            vec![],
            r#"{"id":101,"path_with_namespace":"acme/devops/demo","default_branch":"main"}"#.into(),
        ),
        // MR view
        ("GET", "/api/v4/projects/acme%2Fdevops%2Fdemo/merge_requests/12") => (
            "200 OK",
            vec![],
            r#"{"iid":12,"title":"Add glab fast path","state":"opened","author":{"username":"alice"},"labels":["perf","cli"],"assignees":[{"username":"bob"}],"source_branch":"feat/glab","target_branch":"main","web_url":"https://gitlab.example.com/acme/devops/demo/-/merge_requests/12","description":"Implements issue 018."}"#.into(),
        ),
        // MR list
        ("GET", "/api/v4/projects/acme%2Fdevops%2Fdemo/merge_requests?state=merged&per_page=5") => (
            "200 OK",
            vec![],
            r#"[{"iid":10,"title":"Initial setup","state":"merged","source_branch":"init","target_branch":"main"},{"iid":11,"title":"Fix pool","state":"merged","source_branch":"fix/pool","target_branch":"main"}]"#.into(),
        ),
        // MR create
        ("POST", "/api/v4/projects/acme%2Fdevops%2Fdemo/merge_requests") => (
            "201 Created",
            vec![],
            r#"{"iid":13,"web_url":"https://gitlab.example.com/acme/devops/demo/-/merge_requests/13"}"#.into(),
        ),
        // MR merge
        ("PUT", "/api/v4/projects/acme%2Fdevops%2Fdemo/merge_requests/12/merge") => (
            "200 OK",
            vec![],
            r#"{"iid":12,"state":"merged","web_url":"https://gitlab.example.com/acme/devops/demo/-/merge_requests/12"}"#.into(),
        ),
        // Issue view
        ("GET", "/api/v4/projects/acme%2Fdevops%2Fdemo/issues/42") => (
            "200 OK",
            vec![],
            r#"{"iid":42,"title":"Speed up glab","state":"opened","author":{"username":"chris"},"labels":["p3"],"assignees":[{"username":"alice"}],"web_url":"https://gitlab.example.com/acme/devops/demo/-/issues/42","description":"Track glab parity."}"#.into(),
        ),
        // Issue list
        ("GET", "/api/v4/projects/acme%2Fdevops%2Fdemo/issues?state=closed&per_page=10") => (
            "200 OK",
            vec![],
            r#"[{"iid":40,"title":"Done item","state":"closed","labels":["done"]}]"#.into(),
        ),
        // Issue create
        ("POST", "/api/v4/projects/acme%2Fdevops%2Fdemo/issues") => (
            "201 Created",
            vec![],
            r#"{"iid":43,"web_url":"https://gitlab.example.com/acme/devops/demo/-/issues/43"}"#.into(),
        ),
        // Issue close
        ("PUT", "/api/v4/projects/acme%2Fdevops%2Fdemo/issues/42") => (
            "200 OK",
            vec![],
            r#"{"iid":42,"state":"closed","web_url":"https://gitlab.example.com/acme/devops/demo/-/issues/42"}"#.into(),
        ),
        // Issue note
        ("POST", "/api/v4/projects/acme%2Fdevops%2Fdemo/issues/42/notes") => (
            "201 Created",
            vec![],
            r#"{"id":777,"body":"LGTM from rush"}"#.into(),
        ),
        // Generic `glab api` GET + pagination via x-next-page
        ("GET", "/api/v4/projects/acme%2Fdevops%2Fdemo/labels") => (
            "200 OK",
            vec![("x-next-page".into(), "2".into())],
            r#"[{"name":"bug"}]"#.into(),
        ),
        ("GET", "/api/v4/projects/acme%2Fdevops%2Fdemo/labels?page=2") => (
            "200 OK",
            vec![("x-next-page".into(), "".into())],
            r#"[{"name":"feature"}]"#.into(),
        ),
        // Generic `glab api` pagination via Link header
        ("GET", "/api/v4/projects/1/tags") => (
            "200 OK",
            vec![("link".into(), format!("<{base_url}/projects/1/tags?page=2>; rel=\"next\""))],
            r#"[{"name":"v1.0"}]"#.into(),
        ),
        ("GET", "/api/v4/projects/1/tags?page=2") => (
            "200 OK",
            vec![],
            r#"[{"name":"v2.0"}]"#.into(),
        ),
        // Generic `glab api` writes
        ("POST", "/api/v4/projects/1/variables") => {
            ("201 Created", vec![], r#"{"key":"ENV_A","value":"1"}"#.into())
        }
        ("PATCH", "/api/v4/projects/1/snippets/9") => {
            ("200 OK", vec![], r#"{"id":9,"updated":true}"#.into())
        }
        ("PUT", "/api/v4/projects/1/approvals") => {
            ("200 OK", vec![], r#"{"approvals_before_merge":2}"#.into())
        }
        ("DELETE", "/api/v4/projects/1/branches/old") => ("204 No Content", vec![], String::new()),
        // Large (>64KiB) payload for pipeline deadlock test
        ("GET", "/api/v4/projects/1/big") => {
            let mut body = String::with_capacity(90_000);
            body.push_str("{\"data\":\"");
            for _ in 0..80_000 {
                body.push('x');
            }
            body.push_str("\"}");
            ("200 OK", vec![], body)
        }
        // Error endpoint echoing a secret to verify redaction
        ("GET", "/api/v4/projects/1/secret-error") => (
            "401 Unauthorized",
            vec![],
            r#"{"message":"invalid token glpat-TEST_SECRET and Bearer tok_abc"}"#.into(),
        ),
        _ => ("404 Not Found", vec![], r#"{"message":"404 Not Found"}"#.into()),
    }
}

struct DaemonGuard {
    child: Child,
    dir: PathBuf,
}

impl DaemonGuard {
    fn start(dir: &Path, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = common::command(rush_bin());
        cmd.args(["--daemon", "--dir"])
            .arg(dir)
            .args(["--gate-limit", "4"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn rush --daemon");
        let sock = dir.join("rpc.sock");
        let fifo = dir.join("rpc.fifo");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if (sock.exists() && UnixStream::connect(&sock).is_ok()) || fifo.exists() {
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
        panic!("rush --daemon did not start in time");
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
            let _ = reader.read_line(&mut line);
            return line;
        }
        // FIFO fallback when UDS is blocked
        let pid = std::process::id();
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let reply_name = format!("test-reply-{pid}-{seq}.fifo");
        let reply_path = self.dir.join(&reply_name);
        let c = std::ffi::CString::new(reply_path.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&reply_path);
        unsafe {
            assert_eq!(libc::mkfifo(c.as_ptr(), 0o600), 0);
        }
        let rfd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        assert!(rfd >= 0);

        let trimmed = req_line.trim();
        let injected = format!(
            "{},\"reply\":\"{reply_name}\"}}\n",
            trimmed.trim_end_matches('}')
        );
        let rpc_fifo = self.dir.join("rpc.fifo");
        let rc = std::ffi::CString::new(rpc_fifo.to_str().unwrap()).unwrap();
        let wfd = unsafe { libc::open(rc.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
        assert!(wfd >= 0);
        unsafe {
            libc::write(
                wfd,
                injected.as_ptr() as *const libc::c_void,
                injected.len(),
            );
            libc::close(wfd);
        }

        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let n = unsafe { libc::read(rfd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n > 0 {
                out.extend_from_slice(&buf[..n as usize]);
                if out.contains(&b'\n') {
                    break;
                }
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
        unsafe {
            libc::close(rfd);
        }
        let _ = std::fs::remove_file(&reply_path);
        String::from_utf8_lossy(&out).into_owned()
    }

    fn stop(mut self) {
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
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
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let _ = self.child.wait();
    }
}

fn create_fake_git_repo(dir: &Path, remote_url: &str, branch: &str) {
    let git_dir = dir.join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    std::fs::write(
        git_dir.join("config"),
        format!(
            "[core]\n\trepositoryformatversion = 0\n[remote \"origin\"]\n\turl = {remote_url}\n"
        ),
    )
    .unwrap();
    std::fs::write(git_dir.join("HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();
}

fn run_rush(cwd: &Path, script: &str, env: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = common::command(rush_bin());
    cmd.args(["-c", script])
        .current_dir(cwd)
        .env_remove("RUSH_EXTERNAL")
        .env_remove("GITLAB_TOKEN")
        .env_remove("GLAB_TOKEN")
        .env_remove("GITLAB_HOST")
        .env_remove("GITLAB_REPO")
        .env_remove("GLAB_REPO")
        .env_remove("GLAB_CONFIG_DIR")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
        // the stand-ins at the front of this `PATH` take the place of the originals
        if *k == "PATH" {
            cmd.env("RUSH_TEST_NATIVE_STUB_DIR", v.split(':').next().unwrap());
        }
    }
    let out = cmd.output().expect("run rush");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn assert_no_secret_leak(dir: &Path, status_json: &str, secret: &str) {
    assert!(
        !status_json.contains(secret),
        "secret {secret} leaked into status JSON: {status_json}"
    );
    assert!(
        !status_json.contains("glpat-"),
        "glpat- prefix leaked into status JSON: {status_json}"
    );
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let content = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(
                !content.contains(secret),
                "secret {secret} leaked into {}",
                path.display()
            );
            assert!(
                !content.contains("glpat-"),
                "glpat- prefix leaked into {}",
                path.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 1. End-to-end Mock HTTP Server Parity Tests (graceful if loopback blocked)
// ---------------------------------------------------------------------------

#[test]
fn glab_daemon_mock_server_read_write_parity_and_redaction() {
    let Some(server) = MockServer::start() else {
        eprintln!("SKIPPED (sandbox blocked loopback TCP): glab_daemon_mock_server_read_write_parity_and_redaction");
        return;
    };

    let dir = unique_dir("mock");
    let repo_dir = dir.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    create_fake_git_repo(
        &repo_dir,
        "git@gitlab.example.com:acme/devops/demo.git",
        "feat/glab",
    );

    let fake_bin = dir.join("fakebin");
    std::fs::create_dir_all(&fake_bin).unwrap();
    let auth_count = dir.join("auth-calls.log");
    let fake_glab = fake_bin.join("glab");
    std::fs::write(
        &fake_glab,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"auth\" ] && [ \"$2\" = \"status\" ]; then\n\
               echo \"auth_status:$*\" >> \"{}\"\n\
               echo \"  ✓ Logged in to gitlab.example.com as alice\"\n\
               echo \"  ✓ Token: glpat-AUTH_STATUS_CACHED\"\n\
               exit 0\n\
             fi\n\
             echo \"FALLBACK_GLAB:$*\"\n",
            auth_count.display()
        ),
    )
    .unwrap();
    make_executable(&fake_glab);

    let path_env = format!("{}:/usr/bin:/bin", fake_bin.display());
    let daemon = DaemonGuard::start(
        &dir,
        &[
            ("RUSH_GLAB_API_BASE", &server.base_url),
            ("PATH", &path_env),
            ("NO_PROXY", "127.0.0.1,localhost"),
            ("no_proxy", "127.0.0.1,localhost"),
        ],
    );
    let _ = daemon.rpc("{\"op\":\"set_debug\",\"session_id\":\"glab-dbg\",\"enabled\":true}");

    let home_empty = dir.join("home-empty");
    std::fs::create_dir_all(&home_empty).unwrap();

    let base_env = [
        // glab sends a token only to a known host (gitlab.com, GITLAB_HOST, config.yml).
        ("GITLAB_HOST", "gitlab.example.com"),
        ("RUSH_DAEMON_DIR", dir.to_str().unwrap()),
        ("HANGAR_SESSION_ID", "glab-dbg"),
        ("PATH", path_env.as_str()),
        ("HOME", home_empty.to_str().unwrap()),
        ("GITLAB_TOKEN", "glpat-TEST_SECRET"),
    ];

    // 1. `glab mr view 12 -F json` (repo & host auto-detected from .git/config, subgroup URL-encoded)
    let (rc, out, err) = run_rush(&repo_dir, "glab mr view 12 -F json", &base_env);
    assert_eq!(rc, 0, "stderr={err}");
    assert!(
        out.contains("\"title\":\"Add glab fast path\""),
        "out={out}"
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(
        reqs[0].path,
        "/api/v4/projects/acme%2Fdevops%2Fdemo/merge_requests/12"
    );
    assert_eq!(reqs[0].header("private-token"), Some("glpat-TEST_SECRET"));

    // 2. `glab mr view 12` (non-TTY text output)
    let (rc, out, err) = run_rush(&repo_dir, "glab mr view 12", &base_env);
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("title:\tAdd glab fast path\n"), "out={out}");
    assert!(out.contains("source_branch:\tfeat/glab\n"), "out={out}");
    server.take_recorded();

    // 3. `glab mr list -F json --state merged --per-page 5 -R acme/devops/demo`
    let (rc, out, err) = run_rush(
        &dir,
        "glab mr list -F json --state merged --per-page 5 -R acme/devops/demo",
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(
        out.contains("\"Initial setup\"") && out.contains("\"Fix pool\""),
        "out={out}"
    );
    let reqs = server.take_recorded();
    assert_eq!(
        reqs[0].path,
        "/api/v4/projects/acme%2Fdevops%2Fdemo/merge_requests?state=merged&per_page=5"
    );

    // 4. `glab mr create --title ... --description ...` (auto-detects source branch from HEAD & target from project default_branch)
    let (rc, out, err) = run_rush(
        &repo_dir,
        "glab mr create --title 'New MR' --description 'Body text'",
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert_eq!(
        out,
        "https://gitlab.example.com/acme/devops/demo/-/merge_requests/13\n"
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, "/api/v4/projects/acme%2Fdevops%2Fdemo");
    assert_eq!(reqs[1].method, "POST");
    assert_eq!(
        reqs[1].path,
        "/api/v4/projects/acme%2Fdevops%2Fdemo/merge_requests"
    );
    assert!(reqs[1].body.contains("\"source_branch\":\"feat/glab\""));
    assert!(reqs[1].body.contains("\"target_branch\":\"main\""));
    assert!(reqs[1].body.contains("\"title\":\"New MR\""));
    assert!(reqs[1].body.contains("\"description\":\"Body text\""));

    // 5. `glab mr merge 12 --squash --remove-source-branch`
    let (rc, out, err) = run_rush(
        &repo_dir,
        "glab mr merge 12 --squash --remove-source-branch",
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("merge_requests/12"), "out={out}");
    let reqs = server.take_recorded();
    assert_eq!(reqs[0].method, "PUT");
    assert_eq!(
        reqs[0].path,
        "/api/v4/projects/acme%2Fdevops%2Fdemo/merge_requests/12/merge"
    );
    assert!(reqs[0].body.contains("\"squash\":true"));
    assert!(reqs[0]
        .body
        .contains("\"should_remove_source_branch\":true"));

    // 6. `glab issue view 42 -F json` & text
    let (rc, out, err) = run_rush(&repo_dir, "glab issue view 42 -F json", &base_env);
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("\"Speed up glab\""), "out={out}");
    let (rc, out, err) = run_rush(&repo_dir, "glab issue view 42", &base_env);
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("title:\tSpeed up glab\n"), "out={out}");
    server.take_recorded();

    // 7. `glab issue list -F json --state closed --per-page 10`
    let (rc, out, err) = run_rush(
        &repo_dir,
        "glab issue list -F json --state closed --per-page 10",
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("\"Done item\""), "out={out}");
    let reqs = server.take_recorded();
    assert_eq!(
        reqs[0].path,
        "/api/v4/projects/acme%2Fdevops%2Fdemo/issues?state=closed&per_page=10"
    );

    // 8. `glab issue create --title ... --description ...`
    let (rc, out, err) = run_rush(
        &repo_dir,
        "glab issue create --title 'Bug report' --description 'Steps to repro'",
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert_eq!(
        out,
        "https://gitlab.example.com/acme/devops/demo/-/issues/43\n"
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/api/v4/projects/acme%2Fdevops%2Fdemo/issues");
    assert!(reqs[0].body.contains("\"title\":\"Bug report\""));
    assert!(reqs[0].body.contains("\"description\":\"Steps to repro\""));

    // 9. `glab issue close 42`
    let (rc, out, err) = run_rush(&repo_dir, "glab issue close 42", &base_env);
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("issues/42"), "out={out}");
    let reqs = server.take_recorded();
    assert_eq!(reqs[0].method, "PUT");
    assert_eq!(
        reqs[0].path,
        "/api/v4/projects/acme%2Fdevops%2Fdemo/issues/42"
    );
    assert!(reqs[0].body.contains("\"state_event\":\"close\""));

    // 10. `glab issue note 42 -m 'LGTM from rush'`
    let (rc, out, err) = run_rush(
        &repo_dir,
        "glab issue note 42 -m 'LGTM from rush'",
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert_eq!(
        out,
        "https://gitlab.example.com/acme/devops/demo/-/issues/42#note_777\n"
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(
        reqs[0].path,
        "/api/v4/projects/acme%2Fdevops%2Fdemo/issues/42/notes"
    );
    assert!(reqs[0].body.contains("\"body\":\"LGTM from rush\""));

    // 11. `glab api` GET with `:fullpath` + `--paginate` (x-next-page) and Link header
    let (rc, out, err) = run_rush(
        &repo_dir,
        "glab api projects/:fullpath/labels --paginate",
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(
        out.contains("\"bug\"") && out.contains("\"feature\""),
        "out={out}"
    );
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 2);

    let (rc, out, err) = run_rush(&repo_dir, "glab api projects/1/tags --paginate", &base_env);
    assert_eq!(rc, 0, "stderr={err}");
    assert!(
        out.contains("\"v1.0\"") && out.contains("\"v2.0\""),
        "out={out}"
    );
    server.take_recorded();

    // 12. `glab api` POST/PATCH/PUT/DELETE + `-f`/`-F` typed fields + `--input <file>`
    let input_file = dir.join("payload.json");
    std::fs::write(&input_file, r#"{"key":"FROM_FILE","value":"42"}"#).unwrap();
    let (rc, out, err) = run_rush(
        &repo_dir,
        &format!(
            "glab api -X POST projects/1/variables --input '{}'",
            input_file.display()
        ),
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("\"ENV_A\""), "out={out}");
    let reqs = server.take_recorded();
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].body, r#"{"key":"FROM_FILE","value":"42"}"#);

    let (rc, out, err) = run_rush(
        &repo_dir,
        "glab api -X POST projects/1/variables -f key=ENV_A -F protected=true -F priority=3",
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("\"ENV_A\""), "out={out}");
    let reqs = server.take_recorded();
    assert_eq!(reqs[0].method, "POST");
    assert!(reqs[0].body.contains("\"key\":\"ENV_A\""));
    assert!(reqs[0].body.contains("\"protected\":true"));
    assert!(reqs[0].body.contains("\"priority\":3"));

    let (rc, out, err) = run_rush(
        &repo_dir,
        "glab api --method PATCH projects/1/snippets/9 -f title=updated",
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("\"updated\":true"), "out={out}");

    let (rc, out, err) = run_rush(
        &repo_dir,
        "glab api -X PUT projects/1/approvals -F approvals_before_merge=2",
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    assert!(out.contains("\"approvals_before_merge\":2"), "out={out}");

    let (rc, _out, err) = run_rush(
        &repo_dir,
        "glab api -X DELETE projects/1/branches/old",
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    server.take_recorded();

    // 13. Large (>64KiB) pipeline test (`finish_buffered_launch` must not deadlock!)
    let (rc, out, err) = run_rush(
        &repo_dir,
        "glab api projects/1/big | /usr/bin/wc -c",
        &base_env,
    );
    assert_eq!(rc, 0, "stderr={err}");
    let byte_count: usize = out.trim().parse().unwrap_or(0);
    assert!(
        byte_count > 80_000,
        "expected >80KB piped, got {byte_count}"
    );
    server.take_recorded();

    // 14. Token discovery via `GLAB_TOKEN`, `config.yml`, and RAM-cached `glab auth status`
    let env_glab_tok = [
        // glab sends a token only to a known host (gitlab.com, GITLAB_HOST, config.yml).
        ("GITLAB_HOST", "gitlab.example.com"),
        ("RUSH_DAEMON_DIR", dir.to_str().unwrap()),
        ("PATH", path_env.as_str()),
        ("HOME", home_empty.to_str().unwrap()),
        ("GLAB_TOKEN", "glpat-FROM_GLAB_TOKEN"),
    ];
    let (rc, _, err) = run_rush(&repo_dir, "glab issue view 42 -F json", &env_glab_tok);
    assert_eq!(rc, 0, "stderr={err}");
    let reqs = server.take_recorded();
    assert_eq!(
        reqs[0].header("private-token"),
        Some("glpat-FROM_GLAB_TOKEN")
    );

    // 14b. `config.yml` multi-host token discovery (cached in daemon RAM)
    let cfg_dir = dir.join("glab-cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.yml"),
        "hosts:\n    gitlab.com:\n        token: glpat-OTHER_HOST\n    gitlab.example.com:\n        token: \"glpat-FROM_CONFIG_YML\"\n        api_host: gitlab.example.com\n",
    )
    .unwrap();
    let env_cfg = [
        ("RUSH_DAEMON_DIR", dir.to_str().unwrap()),
        ("PATH", path_env.as_str()),
        ("GLAB_CONFIG_DIR", cfg_dir.to_str().unwrap()),
    ];
    let (rc, _, err) = run_rush(&repo_dir, "glab issue view 42 -F json", &env_cfg);
    assert_eq!(rc, 0, "stderr={err}");
    let reqs = server.take_recorded();
    assert_eq!(
        reqs[0].header("private-token"),
        Some("glpat-FROM_CONFIG_YML")
    );

    // 14c. `glab auth status` fallback cached in RAM (2 calls -> 1 spawn)
    let empty_cfg = dir.join("glab-empty-cfg");
    std::fs::create_dir_all(&empty_cfg).unwrap();
    let env_auth_fallback = [
        // glab sends a token only to a known host (gitlab.com, GITLAB_HOST, config.yml).
        ("GITLAB_HOST", "gitlab.example.com"),
        ("RUSH_DAEMON_DIR", dir.to_str().unwrap()),
        ("PATH", path_env.as_str()),
        ("GLAB_CONFIG_DIR", empty_cfg.to_str().unwrap()),
    ];
    let (rc, _, err) = run_rush(&repo_dir, "glab issue view 42 -F json", &env_auth_fallback);
    assert_eq!(rc, 0, "stderr={err}");
    let (rc, _, err) = run_rush(&repo_dir, "glab issue view 42 -F json", &env_auth_fallback);
    assert_eq!(rc, 0, "stderr={err}");
    let reqs = server.take_recorded();
    assert_eq!(reqs.len(), 2);
    assert_eq!(
        reqs[0].header("private-token"),
        Some("glpat-AUTH_STATUS_CACHED")
    );
    assert_eq!(
        reqs[1].header("private-token"),
        Some("glpat-AUTH_STATUS_CACHED")
    );
    let auth_log = std::fs::read_to_string(&auth_count).unwrap_or_default();
    assert_eq!(
        auth_log.lines().count(),
        1,
        "expected exactly 1 glab auth status spawn (cached in RAM), got:\n{auth_log}"
    );

    // 15. Secret redaction in HTTP error stderr
    let (rc, _out, err) = run_rush(&repo_dir, "glab api projects/1/secret-error", &base_env);
    assert_eq!(rc, 1);
    assert!(
        err.contains("[REDACTED]"),
        "expected redaction in stderr={err}"
    );
    assert!(
        !err.contains("glpat-TEST_SECRET") && !err.contains("tok_abc"),
        "secret leaked into stderr={err}"
    );

    // 16. Verify daemon stats & zero secret leakage on disk or in RPC status
    thread::sleep(Duration::from_millis(120));
    let st = daemon.rpc("{\"op\":\"status\"}");
    assert!(
        !st.contains("\"rush_daemon_calls\":0"),
        "expected rush_daemon_calls > 0, got: {st}"
    );
    daemon.stop();

    assert_no_secret_leak(&dir, &st, "glpat-TEST_SECRET");
    assert_no_secret_leak(&dir, &st, "glpat-FROM_GLAB_TOKEN");
    assert_no_secret_leak(&dir, &st, "glpat-FROM_CONFIG_YML");
    assert_no_secret_leak(&dir, &st, "glpat-AUTH_STATUS_CACHED");

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 2. Always-Run Fallback Boundaries, `RUSH_EXTERNAL=1`, & Daemon RPC Redaction
// ---------------------------------------------------------------------------

#[test]
fn glab_transparent_fallbacks_and_rush_external_without_network() {
    let dir = unique_dir("fallback");
    let repo_dir = dir.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    create_fake_git_repo(&repo_dir, "git@gitlab.com:acme/demo.git", "feat/x");

    let fake_bin = dir.join("fakebin");
    std::fs::create_dir_all(&fake_bin).unwrap();
    let fake_glab = fake_bin.join("glab");
    std::fs::write(&fake_glab, "#!/bin/sh\necho \"FALLBACK_GLAB:$*\"\n").unwrap();
    make_executable(&fake_glab);
    let path_env = format!("{}:/usr/bin:/bin", fake_bin.display());

    // Start daemon with debug tracing enabled (no mock server needed for fallback checks!)
    let daemon = DaemonGuard::start(&dir, &[("PATH", &path_env)]);
    let _ = daemon.rpc("{\"op\":\"set_debug\",\"session_id\":\"fb-dbg\",\"enabled\":true}");

    let env = [
        ("RUSH_DAEMON_DIR", dir.to_str().unwrap()),
        ("HANGAR_SESSION_ID", "fb-dbg"),
        ("PATH", path_env.as_str()),
        ("GITLAB_TOKEN", "glpat-TEST_SECRET"),
    ];

    let fallback_cases = [
        // Missing required --title or --description (interactive editor would open)
        "glab mr create --title only-title",
        "glab mr create --description only-desc",
        "glab mr create",
        "glab issue create --title only-title",
        "glab issue create --description only-desc",
        "glab issue create",
        // Missing required -m/--message on issue note
        "glab issue note 42",
        // Missing numeric ID
        "glab mr view",
        "glab mr view feat/branch-name",
        "glab mr merge",
        "glab issue view",
        "glab issue close",
        // Interactive / web / help / unsupported flags
        "glab mr view 42 --web",
        "glab mr view 42 -w",
        "glab mr list -F yaml",
        "glab mr list --search foo",
        "glab issue list --assignee alice",
        "glab api --input - projects/1/issues",
        "glab api graphql -f query='{ currentUser { username } }'",
        "glab repo clone acme/demo",
        // Explicit bypass via inline and exported RUSH_EXTERNAL=1
        "RUSH_EXTERNAL=1 glab mr view 42 -F json",
        "export RUSH_EXTERNAL=1; glab issue view 42 -F json",
    ];

    for cmd in fallback_cases {
        let (rc, out, err) = run_rush(&repo_dir, cmd, &env);
        assert_eq!(rc, 0, "cmd={cmd} stderr={err}");
        assert!(
            out.starts_with("FALLBACK_GLAB:"),
            "expected transparent fallback for `{cmd}`, got stdout={out:?} stderr={err:?}"
        );
    }

    // Verify daemon RPC directly rejects unknown kinds cleanly with fallback:true
    let r_read =
        daemon.rpc(r#"{"op":"glab_read","kind":"unknown_kind","token":"glpat-TEST_SECRET"}"#);
    assert!(r_read.contains("\"fallback\":true"), "got: {r_read}");
    let r_write =
        daemon.rpc(r#"{"op":"glab_write","kind":"repo_delete","token":"glpat-TEST_SECRET"}"#);
    assert!(r_write.contains("\"fallback\":true"), "got: {r_write}");

    thread::sleep(Duration::from_millis(120));
    let st = daemon.rpc("{\"op\":\"status\"}");
    daemon.stop();

    assert_no_secret_leak(&dir, &st, "glpat-TEST_SECRET");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 3. Agent Guard Blocking `glab api -X DELETE` / `--method DELETE`
// ---------------------------------------------------------------------------

#[test]
fn glab_guard_blocks_api_delete_and_allows_safe_glab_ops() {
    let dir = unique_dir("guard");
    let repo_dir = dir.join("repo");
    std::fs::create_dir_all(repo_dir.join(".git")).unwrap();

    let bin = dir.join("stubs");
    std::fs::create_dir_all(&bin).unwrap();
    let log_file = dir.join("ran.log");
    for name in ["glab", "env", "sh"] {
        let p = bin.join(name);
        std::fs::write(
            &p,
            "#!/bin/sh\necho \"RAN ${0##*/} $*\" >> \"$GUARD_LOG\"\n",
        )
        .unwrap();
        make_executable(&p);
    }

    let snap_dir = dir.join("shell-snapshots");
    std::fs::create_dir_all(&snap_dir).unwrap();
    let snap = snap_dir.join("snapshot-zsh-1-glab.sh");
    std::fs::write(
        &snap,
        format!(
            "unalias -a 2>/dev/null || true\nexport PATH='{}'\n",
            bin.display()
        ),
    )
    .unwrap();

    let run_prefix = |cmd: &str| {
        let _ = std::fs::remove_file(&log_file);
        let cwd_out = dir.join("cwd-out");
        let inv = format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
             NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
             {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
             eval '{}' < /dev/null && pwd -P >| {}",
            snap.display(),
            cmd.replace('\'', "'\"'\"'"),
            cwd_out.display()
        );
        let out = common::command(rush_bin())
            .args(["--agent-prefix", &inv])
            .current_dir(&repo_dir)
            .env("GUARD_LOG", &log_file)
            .env("HOME", &dir)
            .env_remove("RUSH_DAEMON_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run rush --agent-prefix");
        let log = std::fs::read_to_string(&log_file).unwrap_or_default();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            log,
        )
    };

    for denied in [
        "glab api -X DELETE projects/1/issues/2",
        "glab api projects/1/issues/2 -X DELETE",
        "glab api -XDELETE projects/1/issues/2",
        "glab api --method DELETE projects/1/issues/2",
        "glab api --method=DELETE projects/1/issues/2",
        "glab api -X delete projects/1/issues/2",
        "env glab api -X DELETE projects/1/issues/2",
        "M=DELETE; glab api -X \"$M\" projects/1/issues/2",
    ] {
        let (rc, stderr, log) = run_prefix(denied);
        assert_eq!(
            rc, 126,
            "expected guard deny for `{denied}`, stderr={stderr}"
        );
        assert!(
            stderr.contains("guard: not run:"),
            "expected guard message for `{denied}`, got {stderr}"
        );
        assert!(
            log.is_empty(),
            "stub should not have run for `{denied}`, log={log}"
        );
    }

    // Safe glab operations must NOT be blocked by guard
    for allowed in [
        "glab api projects/1/issues",
        "glab api -X POST projects/1/issues -f title=hi",
        "glab mr merge 12 --squash",
        "glab issue close 42",
    ] {
        let (rc, stderr, log) = run_prefix(allowed);
        assert_eq!(rc, 0, "expected allow for `{allowed}`, stderr={stderr}");
        assert!(
            !stderr.contains("guard:"),
            "unexpected guard stderr for `{allowed}`: {stderr}"
        );
        assert!(
            log.contains("RAN glab"),
            "expected glab stub to run for `{allowed}`, log={log}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

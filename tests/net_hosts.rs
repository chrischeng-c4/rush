//! Which host gets which credential on the native `gh` / `glab` paths.
//!
//! Every case runs against loopback mock servers with fake tokens. `api` is
//! the mock that `RUSH_GH_API_BASE` / `RUSH_GLAB_API_BASE` points at; `other`
//! is a second server on a different port (a different origin). The fake
//! `gh` / `glab` on `PATH` only print `FALLBACK_*`, so a fallback never leaves
//! the machine.
#![cfg(target_os = "macos")]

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

const GH_TOK: &str = "ghp_NETHOSTS_ENV_TOKEN_0001";
const GHE_TOK: &str = "ghe_NETHOSTS_ENTERPRISE_0002";
const GL_TOK: &str = "glpat-NETHOSTS_ENV_TOKEN_0003";

fn rush_bin() -> &'static str {
    env!("CARGO_BIN_EXE_rush")
}

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = PathBuf::from(format!("/tmp/rnh-{}-{tag}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

#[derive(Debug, Clone)]
struct Req {
    method: String,
    path: String,
    headers: HashMap<String, String>,
}

impl Req {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|s| s.as_str())
    }
    fn carries(&self, secret: &str) -> bool {
        self.headers.values().any(|v| v.contains(secret)) || self.path.contains(secret)
    }
}

type Route = dyn Fn(&Req) -> (String, Vec<String>, String) + Send + Sync;

struct Mock {
    base: String,
    seen: Arc<Mutex<Vec<Req>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Mock {
    fn start(route: Box<Route>) -> Option<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").ok()?;
        let addr = listener.local_addr().ok()?;
        if TcpStream::connect(addr).is_err() {
            return None;
        }
        listener.set_nonblocking(true).ok()?;
        while let Ok((s, _)) = listener.accept() {
            drop(s);
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen_bg, stop_bg) = (Arc::clone(&seen), Arc::clone(&stop));
        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                        let Some(req) = read_req(&mut s) else {
                            continue;
                        };
                        let (status, hdrs, body) = route(&req);
                        seen_bg.lock().unwrap().push(req);
                        let mut resp = format!("HTTP/1.1 {status}\r\n");
                        for h in hdrs {
                            resp.push_str(&h);
                            resp.push_str("\r\n");
                        }
                        resp.push_str(&format!(
                            "Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        ));
                        let _ = s.write_all(resp.as_bytes());
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Some(Mock {
            base: format!("http://{addr}"),
            seen,
            stop,
            handle: Some(handle),
        })
    }

    fn take(&self) -> Vec<Req> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn read_req(s: &mut TcpStream) -> Option<Req> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let end = loop {
        let n = s.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(p) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let head = String::from_utf8_lossy(&raw[..end - 4]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let mut headers = HashMap::new();
    let mut len = 0usize;
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            if k == "content-length" {
                len = v.trim().parse().unwrap_or(0);
            }
            headers.insert(k, v.trim().to_string());
        }
    }
    let mut body = raw[end..].to_vec();
    while body.len() < len {
        let n = s.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
    }
    Some(Req {
        method,
        path,
        headers,
    })
}

fn ok_json(body: &str) -> (String, Vec<String>, String) {
    ("200 OK".into(), vec![], body.into())
}

struct Daemon {
    child: Child,
}

impl Daemon {
    fn start(dir: &Path, env: &[(&str, &str)]) -> Self {
        let mut cmd = common::command(rush_bin());
        cmd.args(["--daemon", "--dir"])
            .arg(dir)
            .args(["--gate-limit", "4"])
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_ENTERPRISE_TOKEN")
            .env_remove("GITHUB_ENTERPRISE_TOKEN")
            .env_remove("GH_CONFIG_DIR")
            .env_remove("GITLAB_TOKEN")
            // the daemon also checks the program that gives a login
            .env("RUSH_TEST_NATIVE_STUB_DIR", dir.join("fakebin"))
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("no_proxy", "127.0.0.1,localhost")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn rush --daemon");
        let sock = dir.join("rpc.sock");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(mut s) = UnixStream::connect(&sock) {
                s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                s.write_all(b"{\"op\":\"status\"}\n").unwrap();
                let mut line = String::new();
                BufReader::new(s).read_line(&mut line).unwrap();
                if line.contains("\"ok\":true") {
                    return Daemon { child };
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("rush --daemon did not start");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
        let _ = self.child.wait();
    }
}

fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    unsafe { libc::chmod(c.as_ptr(), 0o755) };
}

/// Fake `gh`: `auth token` prints `$GH_TOKEN` when set (as real gh does),
/// otherwise the token stored in `$GH_CONFIG_DIR/token`, otherwise fails.
/// Every call is logged with the config dir it saw.
fn fake_bin(dir: &Path) -> PathBuf {
    let bin = dir.join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = dir.join("gh-calls.log");
    write_exec(
        &bin.join("gh"),
        &format!(
            "#!/bin/sh\n\
             echo \"cfg=${{GH_CONFIG_DIR:-}} args=$*\" >> '{}'\n\
             if [ \"$1\" = auth ] && [ \"$2\" = token ]; then\n\
               if [ -n \"${{GH_TOKEN:-}}\" ]; then echo \"$GH_TOKEN\"; exit 0; fi\n\
               if [ -n \"${{GH_CONFIG_DIR:-}}\" ] && [ -f \"$GH_CONFIG_DIR/token\" ]; then cat \"$GH_CONFIG_DIR/token\"; exit 0; fi\n\
               exit 1\n\
             fi\n\
             echo \"FALLBACK_GH:$*\"\n",
            log.display()
        ),
    );
    write_exec(
        &bin.join("glab"),
        "#!/bin/sh\nif [ \"$1\" = auth ]; then exit 1; fi\necho \"FALLBACK_GLAB:$*\"\n",
    );
    bin
}

struct Env {
    dir: PathBuf,
    home: PathBuf,
    path: String,
}

impl Env {
    fn new(tag: &str) -> Self {
        let dir = unique_dir(tag);
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let bin = fake_bin(&dir);
        Env {
            path: format!("{}:/usr/bin:/bin", bin.display()),
            dir,
            home,
        }
    }

    fn repo(&self, name: &str, origin: &str) -> PathBuf {
        let r = self.dir.join(name);
        std::fs::create_dir_all(r.join(".git")).unwrap();
        std::fs::write(r.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            r.join(".git/config"),
            format!("[core]\n\tbare = false\n[remote \"origin\"]\n\turl = {origin}\n"),
        )
        .unwrap();
        r
    }

    fn run(&self, cwd: &Path, cmd: &str, env: &[(&str, &str)]) -> (i32, String, String) {
        let mut c = common::command(rush_bin());
        c.args(["-c", cmd]).current_dir(cwd);
        for k in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
            "GH_HOST",
            "GH_REPO",
            "GH_CONFIG_DIR",
            "XDG_CONFIG_HOME",
            "GITLAB_TOKEN",
            "GLAB_TOKEN",
            "GITLAB_HOST",
            "GITLAB_REPO",
            "GLAB_REPO",
            "GLAB_CONFIG_DIR",
            "RUSH_EXTERNAL",
            "RUSH_SHIM_BYPASS",
            "RUSH_SHIM_DIR",
            "RUSH_LOGIN_SHELL",
        ] {
            c.env_remove(k);
        }
        c.env("PATH", &self.path)
            .env("RUSH_TEST_NATIVE_STUB_DIR", self.dir.join("fakebin"))
            .env("HOME", &self.home)
            .env("RUSH_DAEMON_DIR", &self.dir);
        for (k, v) in env {
            c.env(k, v);
        }
        let o = c.output().expect("run rush");
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    }
}

fn assert_clean(other: &Mock, secrets: &[&str], what: &str) {
    for r in other.take() {
        for s in secrets {
            assert!(
                !r.carries(s),
                "{what}: credential reached another origin: {} {} {:?}",
                r.method,
                r.path,
                r.headers
            );
        }
    }
}

macro_rules! mocks {
    ($api:ident, $other:ident, $api_route:expr) => {
        let Some($other) = Mock::start(Box::new(|_r: &Req| ok_json("{\"other\":true}"))) else {
            eprintln!("SKIPPED (loopback TCP blocked)");
            return;
        };
        let Some($api) = Mock::start($api_route) else {
            eprintln!("SKIPPED (loopback TCP blocked)");
            return;
        };
    };
}

// ---------------------------------------------------------------------------
// gh
// ---------------------------------------------------------------------------

#[test]
fn gh_absolute_url_on_another_origin_gets_no_token() {
    let other_base = Arc::new(Mutex::new(String::new()));
    let ob = Arc::clone(&other_base);
    mocks!(
        api,
        other,
        Box::new(move |r: &Req| match r.path.as_str() {
            "/items" => (
                "200 OK".into(),
                vec![format!(
                    "Link: <{}/items?page=2>; rel=\"next\"",
                    ob.lock().unwrap()
                )],
                "[1]".into(),
            ),
            "/moved" => (
                "302 Found".into(),
                vec![format!("Location: {}/landed", ob.lock().unwrap())],
                String::new(),
            ),
            _ => ok_json("{\"api\":true}"),
        })
    );
    *other_base.lock().unwrap() = other.base.clone();
    let env = Env::new("gh-abs");
    let _d = Daemon::start(
        &env.dir,
        &[("RUSH_GH_API_BASE", &api.base), ("PATH", &env.path)],
    );
    let tok = [("GH_TOKEN", GH_TOK)];

    // Same origin as the API base: still served natively, with the token.
    let (rc, out, err) = env.run(&env.dir, &format!("gh api {}/user", api.base), &tok);
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains("\"api\":true"), "out={out}");
    let reqs = api.take();
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        reqs[0].header("authorization"),
        Some(format!("Bearer {GH_TOK}").as_str())
    );

    // Another origin: the token must not go there.
    let _ = env.run(&env.dir, &format!("gh api {}/abs", other.base), &tok);
    assert_clean(&other, &[GH_TOK], "gh api <absolute url>");

    let _ = env.run(
        &env.dir,
        &format!("gh api -X POST {}/write -f a=b", other.base),
        &tok,
    );
    assert_clean(&other, &[GH_TOK], "gh api -X POST <absolute url>");

    let _ = env.run(&env.dir, "gh api --paginate items", &tok);
    assert_clean(&other, &[GH_TOK], "gh api --paginate (next link)");

    let _ = env.run(&env.dir, "gh api moved", &tok);
    assert_clean(&other, &[GH_TOK], "gh api (redirect)");
}

#[test]
fn gh_repo_on_another_host_is_not_sent_to_the_default_host() {
    mocks!(
        api,
        _other,
        Box::new(|_r: &Req| (
            "201 Created".into(),
            vec![],
            r#"{"number":1,"html_url":"https://github.com/team/secret/issues/1"}"#.into()
        ))
    );
    let env = Env::new("gh-repohost");
    let _d = Daemon::start(
        &env.dir,
        &[("RUSH_GH_API_BASE", &api.base), ("PATH", &env.path)],
    );
    let tok = [("GH_TOKEN", GH_TOK)];

    let cases: Vec<(PathBuf, String)> = vec![
        (
            env.dir.clone(),
            "gh issue create -R ghe.corp.example/team/secret --title t --body b".into(),
        ),
        (
            env.dir.clone(),
            "gh issue list -R https://ghe.corp.example/team/secret --json number".into(),
        ),
        (
            env.repo("ghe", "https://ghe.corp.example/team/secret.git"),
            "gh issue create --title t --body b".into(),
        ),
        (
            env.repo("ghessh", "git@ghe.corp.example:team/secret.git"),
            "gh issue list --json number".into(),
        ),
        (
            env.repo("gitlab", "git@gitlab.com:team/secret.git"),
            "gh issue create --title t --body b".into(),
        ),
        (
            env.dir.clone(),
            "gh issue list -R a/b/c/d --json number".into(),
        ),
    ];
    for (cwd, cmd) in cases {
        let (_rc, out, _err) = env.run(&cwd, &cmd, &tok);
        let reqs = api.take();
        assert!(
            reqs.is_empty(),
            "{cmd}: sent to the default host: {:?}",
            reqs.iter()
                .map(|r| (&r.method, &r.path))
                .collect::<Vec<_>>()
        );
        assert!(out.starts_with("FALLBACK_GH:"), "{cmd}: out={out}");
    }

    // GH_REPO with a host is the same as -R.
    let (_rc, out, _) = env.run(
        &env.dir,
        "gh issue list --json number",
        &[
            ("GH_TOKEN", GH_TOK),
            ("GH_REPO", "ghe.corp.example/team/secret"),
        ],
    );
    assert!(api.take().is_empty(), "GH_REPO host ignored");
    assert!(out.starts_with("FALLBACK_GH:"), "out={out}");

    // github.com in the spec and an origin on github.com still run natively.
    let (rc, _, err) = env.run(
        &env.dir,
        "gh issue create -R github.com/team/open --title t --body b",
        &tok,
    );
    assert_eq!(rc, 0, "err={err}");
    let reqs = api.take();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].path, "/repos/team/open/issues");
    let gh_repo = env.repo("gh", "https://github.com/team/open.git");
    let (rc, _, err) = env.run(&gh_repo, "gh issue create --title t --body b", &tok);
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(api.take().len(), 1);

    // The repo host must match GH_HOST when it is set.
    let (_rc, out, _) = env.run(
        &gh_repo,
        "gh issue list --json number",
        &[("GH_TOKEN", GH_TOK), ("GH_HOST", "ghe.corp.example")],
    );
    assert!(api.take().is_empty());
    assert!(out.starts_with("FALLBACK_GH:"), "out={out}");
}

#[test]
fn gh_enterprise_host_never_gets_the_github_com_token() {
    mocks!(
        api,
        _other,
        Box::new(|_r: &Req| ok_json("{\"login\":\"x\"}"))
    );
    let env = Env::new("gh-ent");
    let _d = Daemon::start(
        &env.dir,
        &[("RUSH_GH_API_BASE", &api.base), ("PATH", &env.path)],
    );

    for (cmd, extra) in [
        ("gh api user", vec![("GH_HOST", "ghe.corp.example")]),
        ("gh api --hostname ghe.corp.example user", vec![]),
        ("gh api --hostname=ghe.corp.example user", vec![]),
    ] {
        for tok_var in ["GH_TOKEN", "GITHUB_TOKEN"] {
            let mut e = extra.clone();
            e.push((tok_var, GH_TOK));
            let _ = env.run(&env.dir, cmd, &e);
            for r in api.take() {
                assert!(!r.carries(GH_TOK), "{cmd} with {tok_var}: {:?}", r.headers);
            }
        }
    }

    // GH_ENTERPRISE_TOKEN is the token for an enterprise host.
    let (rc, _, err) = env.run(
        &env.dir,
        "gh api user",
        &[
            ("GH_HOST", "ghe.corp.example"),
            ("GH_TOKEN", GH_TOK),
            ("GH_ENTERPRISE_TOKEN", GHE_TOK),
        ],
    );
    assert_eq!(rc, 0, "err={err}");
    let reqs = api.take();
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        reqs[0].header("authorization"),
        Some(format!("Bearer {GHE_TOK}").as_str())
    );

    // GHE.com tenancy hosts use a different API layout: leave them to gh.
    let (_rc, out, _) = env.run(
        &env.dir,
        "gh api user",
        &[("GH_HOST", "acme.ghe.com"), ("GH_TOKEN", GH_TOK)],
    );
    assert!(api.take().is_empty());
    assert!(out.starts_with("FALLBACK_GH:"), "out={out}");
}

#[test]
fn gh_stored_token_comes_from_the_callers_config() {
    mocks!(
        api,
        _other,
        Box::new(|_r: &Req| ok_json("{\"login\":\"x\"}"))
    );
    let env = Env::new("gh-cfg");
    // The daemon was started by a process with its own token and config.
    let daemon_cfg = env.dir.join("cfg-daemon");
    std::fs::create_dir_all(&daemon_cfg).unwrap();
    std::fs::write(daemon_cfg.join("token"), "gho_DAEMON_ACCOUNT").unwrap();
    let _d = Daemon::start(
        &env.dir,
        &[
            ("RUSH_GH_API_BASE", &api.base),
            ("PATH", &env.path),
            ("GH_TOKEN", "gho_DAEMON_ENV_ACCOUNT"),
            ("GH_CONFIG_DIR", daemon_cfg.to_str().unwrap()),
        ],
    );

    let mk = |name: &str, tok: &str| {
        let d = env.dir.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("token"), tok).unwrap();
        std::fs::write(d.join("hosts.yml"), "github.com:\n    user: x\n").unwrap();
        d
    };
    let cfg_a = mk("cfg-a", "gho_ACCOUNT_A");
    let cfg_b = mk("cfg-b", "gho_ACCOUNT_B");

    let bearer = |cfg: &Path| {
        let (rc, _, err) = env.run(
            &env.dir,
            "gh api user",
            &[("GH_CONFIG_DIR", cfg.to_str().unwrap())],
        );
        assert_eq!(rc, 0, "err={err}");
        let reqs = api.take();
        assert_eq!(reqs.len(), 1, "expected one native request");
        reqs[0].header("authorization").unwrap_or("").to_string()
    };

    assert_eq!(bearer(&cfg_a), "Bearer gho_ACCOUNT_A");
    assert_eq!(bearer(&cfg_b), "Bearer gho_ACCOUNT_B");
    assert_eq!(bearer(&cfg_a), "Bearer gho_ACCOUNT_A");

    // XDG_CONFIG_HOME/gh is gh's config dir when GH_CONFIG_DIR is unset.
    let xdg = env.dir.join("xdg");
    std::fs::create_dir_all(xdg.join("gh")).unwrap();
    std::fs::write(xdg.join("gh/token"), "gho_ACCOUNT_XDG").unwrap();
    let (rc, _, err) = env.run(
        &env.dir,
        "gh api user",
        &[("XDG_CONFIG_HOME", xdg.to_str().unwrap())],
    );
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(
        api.take()[0].header("authorization"),
        Some("Bearer gho_ACCOUNT_XDG")
    );

    // `gh auth login` / `gh auth switch` rewrite hosts.yml: the next call
    // must not keep using the old account.
    std::fs::write(cfg_a.join("token"), "gho_ACCOUNT_A2").unwrap();
    thread::sleep(Duration::from_millis(1100));
    std::fs::write(cfg_a.join("hosts.yml"), "github.com:\n    user: y\n").unwrap();
    assert_eq!(bearer(&cfg_a), "Bearer gho_ACCOUNT_A2");
}

// ---------------------------------------------------------------------------
// glab
// ---------------------------------------------------------------------------

#[test]
fn glab_token_stays_on_the_api_origin() {
    let other_base = Arc::new(Mutex::new(String::new()));
    let ob = Arc::clone(&other_base);
    mocks!(
        api,
        other,
        Box::new(move |r: &Req| {
            let p = r.path.trim_start_matches("/api/v4");
            if p.starts_with("/items") {
                (
                    "200 OK".into(),
                    vec![format!(
                        "Link: <{}/api/v4/items?page=2>; rel=\"next\"",
                        ob.lock().unwrap()
                    )],
                    "[1]".into(),
                )
            } else if p.starts_with("/moved") {
                (
                    "302 Found".into(),
                    vec![format!("Location: {}/landed", ob.lock().unwrap())],
                    String::new(),
                )
            } else {
                ok_json("{\"api\":true}")
            }
        })
    );
    *other_base.lock().unwrap() = other.base.clone();
    let env = Env::new("glab-abs");
    let api_v4 = format!("{}/api/v4", api.base);
    let _d = Daemon::start(
        &env.dir,
        &[("RUSH_GLAB_API_BASE", &api_v4), ("PATH", &env.path)],
    );
    let tok = [("GITLAB_TOKEN", GL_TOK)];

    let (rc, out, err) = env.run(&env.dir, "glab api user", &tok);
    assert_eq!(rc, 0, "err={err}");
    assert!(out.contains("\"api\":true"), "out={out}");
    assert_eq!(api.take()[0].header("private-token"), Some(GL_TOK));

    let _ = env.run(&env.dir, &format!("glab api {}/abs", other.base), &tok);
    assert_clean(&other, &[GL_TOK], "glab api <absolute url>");

    let _ = env.run(
        &env.dir,
        &format!("glab api -X POST {}/write -f a=b", other.base),
        &tok,
    );
    assert_clean(&other, &[GL_TOK], "glab api -X POST <absolute url>");

    let _ = env.run(&env.dir, "glab api --paginate items", &tok);
    assert_clean(&other, &[GL_TOK], "glab api --paginate (next link)");

    let _ = env.run(&env.dir, "glab api moved", &tok);
    assert_clean(&other, &[GL_TOK], "glab api (redirect)");
}

#[test]
fn glab_sends_the_env_token_only_to_a_known_host() {
    mocks!(
        api,
        _other,
        Box::new(|_r: &Req| ok_json(
            r#"[{"iid":1,"title":"t","state":"opened","web_url":"x","author":{"username":"a"},"labels":[]}]"#
        ))
    );
    let env = Env::new("glab-known");
    let api_v4 = format!("{}/api/v4", api.base);
    let _d = Daemon::start(
        &env.dir,
        &[("RUSH_GLAB_API_BASE", &api_v4), ("PATH", &env.path)],
    );
    let tok = ("GITLAB_TOKEN", GL_TOK);

    // Unknown host from the origin: real glab refuses ("none of the git
    // remotes ... point to a known GitLab host"), so rush must not send.
    let unknown = env.repo("unknown", "https://code.unknown.example/grp/proj.git");
    let (_rc, out, _) = env.run(&unknown, "glab mr list -F json", &[tok]);
    assert!(
        api.take().is_empty(),
        "token sent to an unknown origin host"
    );
    assert!(out.starts_with("FALLBACK_GLAB:"), "out={out}");

    let (_rc, out, _) = env.run(
        &env.dir,
        "glab mr list -F json -R code.unknown.example/grp/proj",
        &[tok],
    );
    assert!(api.take().is_empty(), "token sent to an unknown -R host");
    assert!(out.starts_with("FALLBACK_GLAB:"), "out={out}");

    // Known: GITLAB_HOST names it.
    let (rc, _, err) = env.run(
        &unknown,
        "glab mr list -F json",
        &[tok, ("GITLAB_HOST", "https://code.unknown.example")],
    );
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(api.take()[0].header("private-token"), Some(GL_TOK));

    // Known: config.yml lists it.
    let cfg = env.dir.join("glab-cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("config.yml"),
        "hosts:\n    code.unknown.example:\n        api_protocol: https\n",
    )
    .unwrap();
    let (rc, _, err) = env.run(
        &unknown,
        "glab mr list -F json",
        &[tok, ("GLAB_CONFIG_DIR", cfg.to_str().unwrap())],
    );
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(api.take()[0].header("private-token"), Some(GL_TOK));

    // gitlab.com is always known.
    let gl = env.repo("gl", "git@gitlab.com:grp/proj.git");
    let (rc, _, err) = env.run(&gl, "glab mr list -F json", &[tok]);
    assert_eq!(rc, 0, "err={err}");
    assert_eq!(api.take().len(), 1);
}

// ---------------------------------------------------------------------------
// Follow-up: config directories, URL forms, redirected writes, GITLAB_HOST
// ---------------------------------------------------------------------------

/// Two callers in different directories with the same relative gh config dir
/// each get the token of their own directory, and a token read without a
/// `hosts.yml` is not kept.
#[test]
fn gh_relative_config_dir_is_the_callers() {
    mocks!(
        api,
        _other,
        Box::new(|_r: &Req| ok_json("{\"login\":\"x\"}"))
    );
    let env = Env::new("gh-relcfg");
    let _d = Daemon::start(
        &env.dir,
        &[("RUSH_GH_API_BASE", &api.base), ("PATH", &env.path)],
    );
    let mk = |name: &str, tok: &str| {
        let d = env.dir.join(name);
        std::fs::create_dir_all(d.join(".gh")).unwrap();
        std::fs::write(d.join(".gh/token"), tok).unwrap();
        d
    };
    let a = mk("a", "gho_REL_A");
    let b = mk("b", "gho_REL_B");
    let bearer = |cwd: &Path| {
        let (rc, _, err) = env.run(cwd, "gh api user", &[("GH_CONFIG_DIR", ".gh")]);
        assert_eq!(rc, 0, "err={err}");
        let reqs = api.take();
        assert_eq!(reqs.len(), 1);
        reqs[0].header("authorization").unwrap_or("").to_string()
    };
    assert_eq!(bearer(&a), "Bearer gho_REL_A");
    assert_eq!(bearer(&b), "Bearer gho_REL_B");
    // No hosts.yml: nothing to tell a new login from the old one, so no cache.
    std::fs::write(a.join(".gh/token"), "gho_REL_A2").unwrap();
    assert_eq!(bearer(&a), "Bearer gho_REL_A2");
}

#[test]
fn glab_config_dir_tokens_are_the_callers_and_expire_on_change() {
    mocks!(api, _other, Box::new(|_r: &Req| ok_json("{\"api\":true}")));
    let env = Env::new("glab-relcfg");
    let api_v4 = format!("{}/api/v4", api.base);
    let _d = Daemon::start(
        &env.dir,
        &[("RUSH_GLAB_API_BASE", &api_v4), ("PATH", &env.path)],
    );
    let write_cfg = |d: &Path, tok: &str| {
        std::fs::create_dir_all(d.join(".glab")).unwrap();
        std::fs::write(
            d.join(".glab/config.yml"),
            format!("hosts:\n    gitlab.com:\n        token: {tok}\n"),
        )
        .unwrap();
    };
    let a = env.dir.join("a");
    let b = env.dir.join("b");
    write_cfg(&a, "glpat-REL_A");
    write_cfg(&b, "glpat-REL_B");
    let token = |cwd: &Path| {
        let (rc, _, err) = env.run(cwd, "glab api user", &[("GLAB_CONFIG_DIR", ".glab")]);
        assert_eq!(rc, 0, "err={err}");
        let reqs = api.take();
        assert_eq!(reqs.len(), 1);
        reqs[0].header("private-token").unwrap_or("").to_string()
    };
    assert_eq!(token(&a), "glpat-REL_A");
    assert_eq!(token(&b), "glpat-REL_B");
    // `glab auth login` rewrites config.yml: the next call uses the new token.
    thread::sleep(Duration::from_millis(1100));
    write_cfg(&a, "glpat-REL_A2");
    assert_eq!(token(&a), "glpat-REL_A2");
}

/// URLs with user info, or a host spelled differently from the API base,
/// are not the API origin.
#[test]
fn url_forms_that_are_not_the_api_origin() {
    mocks!(api, _other, Box::new(|_r: &Req| ok_json("{\"api\":true}")));
    let env = Env::new("urlforms");
    let api_v4 = format!("{}/api/v4", api.base);
    let _d = Daemon::start(
        &env.dir,
        &[
            ("RUSH_GH_API_BASE", &api.base),
            ("RUSH_GLAB_API_BASE", &api_v4),
            ("PATH", &env.path),
        ],
    );
    let port = api.base.rsplit(':').next().unwrap().to_string();
    for (cmd, tok) in [
        (
            format!("gh api http://u:p@127.0.0.1:{port}/x"),
            ("GH_TOKEN", GH_TOK),
        ),
        (
            format!("gh api http://localhost.:{port}/x"),
            ("GH_TOKEN", GH_TOK),
        ),
        (
            format!("glab api http://u@127.0.0.1:{port}/api/v4/x"),
            ("GITLAB_TOKEN", GL_TOK),
        ),
        (
            format!("glab api http://localhost.:{port}/api/v4/x"),
            ("GITLAB_TOKEN", GL_TOK),
        ),
    ] {
        let (_rc, out, _) = env.run(&env.dir, &cmd, &[tok]);
        assert!(api.take().is_empty(), "{cmd}: sent natively");
        assert!(out.starts_with("FALLBACK_"), "{cmd}: out={out}");
    }
}

/// A write answered with a redirect to another origin has not run: the real
/// tool gets it, and the other origin gets nothing.
#[test]
fn redirected_write_to_another_origin_goes_to_the_real_tool() {
    let other_base = Arc::new(Mutex::new(String::new()));
    let ob = Arc::clone(&other_base);
    mocks!(
        api,
        other,
        Box::new(move |r: &Req| if r.path.contains("away") {
            (
                "307 Temporary Redirect".into(),
                vec![format!("Location: {}/landed", ob.lock().unwrap())],
                String::new(),
            )
        } else {
            ok_json("{\"api\":true}")
        })
    );
    *other_base.lock().unwrap() = other.base.clone();
    let env = Env::new("redir-write");
    let api_v4 = format!("{}/api/v4", api.base);
    let _d = Daemon::start(
        &env.dir,
        &[
            ("RUSH_GH_API_BASE", &api.base),
            ("RUSH_GLAB_API_BASE", &api_v4),
            ("PATH", &env.path),
        ],
    );
    let (rc, out, err) = env.run(
        &env.dir,
        "gh api -X POST repos/o/r/away -f a=b",
        &[("GH_TOKEN", GH_TOK)],
    );
    assert_eq!(api.take().len(), 1, "one native attempt, not repeated");
    assert!(other.take().is_empty(), "write reached another origin");
    assert_eq!(rc, 0, "err={err}");
    assert!(out.starts_with("FALLBACK_GH:api -X POST"), "out={out}");

    let (rc, out, err) = env.run(
        &env.dir,
        "glab api -X POST projects/1/away -f a=b",
        &[("GITLAB_TOKEN", GL_TOK)],
    );
    assert_eq!(api.take().len(), 1);
    assert!(other.take().is_empty(), "write reached another origin");
    assert_eq!(rc, 0, "err={err}");
    assert!(out.starts_with("FALLBACK_GLAB:api -X POST"), "out={out}");
}

/// With `GITLAB_HOST` set, real glab 1.106 uses only a remote on that host:
/// "None of the git remotes configured for this repository correspond to the
/// GITLAB_HOST environment variable" — even when config.yml lists the origin.
#[test]
fn glab_with_gitlab_host_uses_only_that_host() {
    mocks!(api, _other, Box::new(|_r: &Req| ok_json("[]")));
    let env = Env::new("glab-envhost");
    let api_v4 = format!("{}/api/v4", api.base);
    let _d = Daemon::start(
        &env.dir,
        &[("RUSH_GLAB_API_BASE", &api_v4), ("PATH", &env.path)],
    );
    let cfg = env.dir.join("glab-cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("config.yml"),
        "hosts:\n    listed.example:\n        api_protocol: https\n",
    )
    .unwrap();
    let cfg_s = cfg.to_str().unwrap();
    for origin in [
        "https://listed.example/grp/proj.git",
        "git@gitlab.com:grp/proj.git",
    ] {
        let repo = env.repo(&format!("r{}", origin.len()), origin);
        let (_rc, out, _) = env.run(
            &repo,
            "glab mr list -F json",
            &[
                ("GITLAB_TOKEN", GL_TOK),
                ("GITLAB_HOST", "other.example"),
                ("GLAB_CONFIG_DIR", cfg_s),
            ],
        );
        assert!(api.take().is_empty(), "{origin}: token sent natively");
        assert!(out.starts_with("FALLBACK_GLAB:"), "{origin}: out={out}");
    }
    // A host name with user info, a query or a fragment is not a host.
    for h in ["u@other.example", "other.example?x", "other.example#x"] {
        let (_rc, out, _) = env.run(
            &env.dir,
            "glab api user",
            &[("GITLAB_TOKEN", GL_TOK), ("GITLAB_HOST", h)],
        );
        assert!(api.take().is_empty(), "GITLAB_HOST={h}: sent natively");
        assert!(
            out.starts_with("FALLBACK_GLAB:"),
            "GITLAB_HOST={h}: out={out}"
        );
    }
}

//! Issue 341: the daemon takes the login from the `gh` / `glab` that the caller found, not
//! from its own `PATH`, which an app can give without the directory of Homebrew. Fake
//! programs, fake tokens and a loopback server only; every daemon here is our own.
//!
//! The daemon reaches the APIs on macOS only, and the test directories work in a debug
//! build only.
#![cfg(all(target_os = "macos", debug_assertions))]

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The `PATH` of a daemon that an app starts.
const SYSTEM: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
const MARK: &str = "from-the-server";

const CALLS: &[(&str, &str)] = &[
    ("gh", "api repos/acme/demo"),
    ("gh", "issue comment 1 -R acme/demo -b hello"),
    ("glab", "api projects/1"),
    ("glab", "issue note 1 -R acme/demo -m hello"),
];

fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A program that gives the token `tok-<tag>-<name of the config dir>`, or none when it
/// is called `fail`. It records every start.
fn program(dir: &Path, root: &Path, tag: &str) {
    std::fs::create_dir_all(dir).unwrap();
    for (name, var, line) in [
        ("gh", "GH_CONFIG_DIR", ""),
        ("glab", "GLAB_CONFIG_DIR", "Token: "),
    ] {
        let fail = if tag == "fail" { "exit 1" } else { "" };
        write_exec(
            &dir.join(name),
            &format!(
                "#!/bin/sh\necho \"{tag} {name} $1 $2\" >> '{}/ran.log'\n\
                 if [ \"$1\" = auth ]; then\n  {fail}\n  echo \"{line}tok-{tag}-$(basename \"${var}\")\"\n  exit 0\nfi\n\
                 echo {tag}-{name}-original\n",
                root.display()
            ),
        );
    }
}

struct Server {
    base: String,
    /// The head of every request.
    heads: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let heads = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (heads, stop) = (heads.clone(), stop.clone());
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut s, _)) => {
                            let _ = s.set_nonblocking(false);
                            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut buf = [0u8; 8192];
                            let n = s.read(&mut buf).unwrap_or(0);
                            if n == 0 {
                                continue;
                            }
                            heads
                                .lock()
                                .unwrap()
                                .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                            let body = format!(
                                r#"{{"id":1,"iid":1,"html_url":"https://example.invalid/{MARK}","web_url":"https://example.invalid/{MARK}","body":"{MARK}"}}"#
                            );
                            let _ = write!(
                                s,
                                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        Server {
            base,
            heads,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Directories:
/// - `stub`: a script that the debug build takes for the original program
/// - `std`: counts as a standard directory; its programs are not scripts (`/bin/echo`),
///   so the token is the arguments that the program got
/// - `wrap`: a script in the directory that `std` is, for a daemon started with `wrapped`
/// - `other`: not a standard directory
/// - `own`: on the `PATH` of the daemon only
struct Rig {
    dir: PathBuf,
    daemon: Child,
    server: Option<Server>,
    env: Vec<(&'static str, String)>,
}

struct Setup {
    /// The daemon talks to the loopback server. Without it a request with no login is
    /// left to the original program before anything is sent.
    mock: bool,
    /// The daemon has `own` in front of its `PATH`.
    own_path: bool,
    /// The directory that counts as standard.
    standard: &'static str,
    stub: &'static str,
}

const PLAIN: Setup = Setup {
    mock: true,
    own_path: false,
    standard: "std",
    stub: "stub",
};

impl Rig {
    fn start(setup: Setup) -> Rig {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/rfl-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["home/gh", "home/gh2", "home/glab", "home/glab2", "std"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        // with these files the token is cached
        for d in ["home/gh", "home/gh2"] {
            std::fs::write(dir.join(d).join("hosts.yml"), "").unwrap();
        }
        for name in ["gh", "glab"] {
            symlink("/bin/echo", dir.join("std").join(name)).unwrap();
        }
        symlink("/bin/echo", dir.join("std/other-name")).unwrap();
        for tag in ["stub", "wrap", "other", "own", "fail"] {
            program(&dir.join(tag), &dir, tag);
        }

        let env = vec![
            (
                "RUSH_TEST_STANDARD_DIR",
                dir.join(setup.standard).display().to_string(),
            ),
            (
                "RUSH_TEST_NATIVE_STUB_DIR",
                dir.join(setup.stub).display().to_string(),
            ),
        ];
        let server = setup.mock.then(Server::start);
        let daemon_dir = dir.join("d");
        let mut cmd = if setup.mock {
            common::forge_command(common::RUSH)
        } else {
            common::command(common::RUSH)
        };
        isolate(&mut cmd, &dir);
        let path = if setup.own_path {
            format!("{}:{SYSTEM}", dir.join("own").display())
        } else {
            SYSTEM.to_string()
        };
        cmd.args(["--daemon", "--dir"])
            .arg(&daemon_dir)
            .env("PATH", path)
            .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(s) = &server {
            cmd.env("RUSH_GH_API_BASE", &s.base)
                .env("RUSH_GLAB_API_BASE", format!("{}/api/v4", s.base));
        }
        let daemon = cmd.spawn().expect("spawn rush --daemon");
        let rig = Rig {
            dir,
            daemon,
            server,
            env,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while UnixStream::connect(daemon_dir.join("rpc.sock")).is_err() {
            assert!(Instant::now() < deadline, "rush --daemon did not start");
            thread::sleep(Duration::from_millis(10));
        }
        rig
    }

    fn sub(&self, name: &str) -> String {
        self.dir.join(name).display().to_string()
    }

    /// `PATH` of a caller that has the program of `sub`.
    fn path(&self, sub: &str) -> String {
        format!("{}:{SYSTEM}", self.sub(sub))
    }

    fn command(&self, args: &[&str], path: &str, env: &[(&str, String)]) -> Output {
        let mut cmd = if self.server.is_some() {
            common::forge_command(common::RUSH)
        } else {
            common::command(common::RUSH)
        };
        isolate(&mut cmd, &self.dir);
        cmd.args(args)
            .current_dir(&self.dir)
            .env("PATH", path)
            .envs(self.env.iter().map(|(k, v)| (*k, v.as_str())))
            .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
            .env("RUSH_DAEMON_DIR", self.dir.join("d"))
            .stdin(Stdio::null());
        if let Some(server) = &self.server {
            cmd.env("RUSH_GH_API_BASE", &server.base)
                .env("RUSH_GLAB_API_BASE", format!("{}/api/v4", server.base));
        }
        cmd.output().expect("run rush")
    }

    /// Output of the script, the starts of the fake programs and the requests.
    fn run(
        &self,
        path: &str,
        script: &str,
        env: &[(&str, String)],
    ) -> (Output, Vec<String>, Vec<String>) {
        self.clear();
        let out = self.command(&["-c", script], path, env);
        (out, self.ran(), self.heads())
    }

    fn clear(&self) {
        let _ = std::fs::remove_file(self.dir.join("ran.log"));
        if let Some(s) = &self.server {
            s.heads.lock().unwrap().clear();
        }
    }

    fn ran(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.dir.join("ran.log")).unwrap_or_default();
        log.lines().map(str::to_string).collect()
    }

    fn heads(&self) -> Vec<String> {
        self.server
            .as_ref()
            .map_or_else(Vec::new, |s| s.heads.lock().unwrap().clone())
    }

    /// The command was answered by rush, and every request carries `token`.
    #[track_caller]
    fn native_with(&self, path: &str, script: &str, env: &[(&str, String)], token: &str) {
        let (out, ran, heads) = self.run(path, script, env);
        assert!(out.status.success(), "{script}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains(MARK),
            "{script}: {out:?}"
        );
        assert!(!heads.is_empty(), "{script}: nothing sent: {out:?}");
        for head in &heads {
            assert!(head.contains(token), "{script}: ran={ran:?} head={head}");
        }
        assert!(
            ran.iter().all(|l| l.contains(" auth ")),
            "{script}: {ran:?}"
        );
    }

    /// One request on the socket, as a client sends it.
    fn rpc(&self, request: &str) -> String {
        let mut s = UnixStream::connect(self.dir.join("d/rpc.sock")).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s.write_all(format!("{request}\n").as_bytes()).unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        line
    }

    /// Wait until `rush stats --json` has `want`; telemetry has no reply.
    #[track_caller]
    fn stats_with(&self, want: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let out = self.command(&["stats", "--json"], SYSTEM, &[]);
            let json = String::from_utf8_lossy(&out.stdout).into_owned();
            if json.contains(want) {
                return json;
            }
            assert!(Instant::now() < deadline, "no {want} in {json}");
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// No login in the environment: only the config directory of the fake home.
fn isolate(cmd: &mut std::process::Command, dir: &Path) {
    for name in [
        "GH_TOKEN",
        "GH_HOST",
        "GH_REPO",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
        "GITHUB_TOKEN",
        "GITLAB_TOKEN",
        "GITLAB_HOST",
        "GITLAB_REPO",
        "GLAB_REPO",
        "GLAB_TOKEN",
        "GITLAB_ACCESS_TOKEN",
        "OAUTH_TOKEN",
        "XDG_CONFIG_HOME",
    ] {
        cmd.env_remove(name);
    }
    cmd.env("HOME", dir.join("home"))
        .env("GH_CONFIG_DIR", dir.join("home/gh"))
        .env("GLAB_CONFIG_DIR", dir.join("home/glab"));
}

fn token_of(prog: &str, tag: &str) -> String {
    format!("tok-{tag}-{prog}")
}

#[test]
fn the_login_comes_from_the_program_of_the_caller() {
    for (prog, args) in CALLS {
        // a new daemon each time, so that no token is in its cache
        let rig = Rig::start(PLAIN);
        let token = token_of(prog, "stub");
        rig.native_with(&rig.path("stub"), &format!("{prog} {args}"), &[], &token);
        assert_eq!(rig.ran(), vec![format!("stub {prog} auth {}", sub(prog))]);
    }
}

fn sub(prog: &str) -> &'static str {
    if prog == "gh" {
        "token"
    } else {
        "status"
    }
}

#[test]
fn every_way_to_name_the_program_gives_its_login() {
    for (prog, args) in CALLS {
        let rig = Rig::start(PLAIN);
        let token = token_of(prog, "stub");
        let stub = rig.sub("stub");
        for script in [
            format!("{stub}/{prog} {args}"),
            format!("PATH={stub}:{SYSTEM} {prog} {args}"),
            format!("export PATH={stub}:$PATH; {prog} {args}"),
            format!("PATH={stub}:{SYSTEM} {prog} {args} | cat"),
        ] {
            rig.native_with(SYSTEM, &script, &[], &token);
        }
    }
}

/// The check of the daemon is the real one: a program that is not a script, in a standard
/// directory. It is `/bin/echo`, so the "token" is what the daemon asked it.
#[test]
fn a_program_that_is_not_a_script_gives_the_login() {
    let rig = Rig::start(PLAIN);
    for (prog, args) in CALLS.iter().filter(|(prog, _)| *prog == "gh") {
        rig.native_with(
            &rig.path("std"),
            &format!("{prog} {args}"),
            &[],
            "auth token --hostname github.com",
        );
    }
}

#[test]
fn logins_of_two_config_directories_or_programs_do_not_mix() {
    let rig = Rig::start(PLAIN);
    let call = "gh api repos/acme/demo";
    let second = [("GH_CONFIG_DIR", rig.sub("home/gh2"))];
    let stub = rig.path("stub");
    rig.native_with(&stub, call, &[], "tok-stub-gh");
    rig.native_with(&stub, call, &second, "tok-stub-gh2");
    // the same directory and host, another program
    rig.native_with(&rig.path("std"), call, &[], "auth token --hostname");
    rig.native_with(&stub, call, &[], "tok-stub-gh");
    assert!(
        rig.ran().is_empty(),
        "the token was cached: {:?}",
        rig.ran()
    );
}

/// A cached login belongs to the program that gave it: a request that runs another one
/// (here the `gh` / `glab` of the daemon's own `PATH`) does not get it.
#[test]
fn a_cached_login_is_not_given_for_another_program() {
    let rig = Rig::start(Setup {
        own_path: true,
        ..PLAIN
    });
    for (op, name, host) in [
        ("gh_read", "gh", "github.com"),
        ("glab_read", "glab", "gitlab.com"),
    ] {
        let api = if name == "gh" {
            "api repos/acme/demo"
        } else {
            "api projects/1"
        };
        let script = format!("{name} {api}");
        let stub = token_of(name, "stub");
        rig.native_with(&rig.path("stub"), &script, &[], &stub);

        let dir = rig.sub(&format!("home/{name}"));
        let full = request(op, "\"x\"", &dir)
            .replace(r#","program":"x""#, "")
            .replace("rush-test.invalid", host);
        rig.clear();
        let reply = rig.rpc(&full);
        assert!(reply.contains(MARK), "{reply}");
        let own = token_of(name, "own");
        let heads = rig.heads();
        assert!(heads.iter().all(|h| h.contains(&own)), "{heads:?}");
        assert_eq!(rig.ran(), vec![format!("own {name} auth {}", sub(name))]);
    }
}

fn request(op: &str, program: &str, config_dir: &str) -> String {
    let endpoint = if op == "gh_read" {
        "repos/acme/demo"
    } else {
        "projects/1"
    };
    format!(
        r#"{{"op":"{op}","kind":"api","endpoint":"{endpoint}","method":"GET","host":"rush-test.invalid","config_dir":"{config_dir}","program":{program}}}"#
    )
}

/// The daemon checks the path again. One that does not pass gives no login, and the
/// `gh` of the daemon's own `PATH` does not stand in for it.
#[test]
fn a_program_that_the_daemon_does_not_accept_gives_no_login() {
    for standard in ["std", "wrap"] {
        let rig = Rig::start(Setup {
            mock: false,
            own_path: true,
            standard,
            stub: "nothing",
        });
        for (op, name) in [("gh_read", "gh"), ("glab_read", "glab")] {
            let quoted = |p: String| format!("\"{p}\"");
            let mut programs = vec![
                // a script, in a standard directory or not
                quoted(format!("{}/{name}", rig.sub("wrap"))),
                quoted(format!("{}/{name}", rig.sub("other"))),
                quoted(format!("{}/{name}", rig.sub("own"))),
                // relative, missing, another name, a directory, not a string
                quoted(format!("std/{name}")),
                quoted(name.to_string()),
                quoted(format!("{}/missing/{name}", rig.sub("std"))),
                quoted(format!("{}/other-name", rig.sub("std"))),
                quoted(format!("{}/../other/{name}", rig.sub("std"))),
                quoted(rig.sub("std")),
                quoted(String::new()),
                "1".to_string(),
                "null".to_string(),
            ];
            if standard == "wrap" {
                // not a script, but no longer in a standard directory
                programs.push(quoted(format!("{}/{name}", rig.sub("std"))));
            }
            for program in programs {
                let dir = rig.sub(&format!("home/{name}"));
                let reply = rig.rpc(&request(op, &program, &dir));
                assert!(
                    reply.contains(r#""fallback":true"#) && reply.contains(r#""reason":"login""#),
                    "{op} {program}: {reply}"
                );
                assert_eq!(rig.ran(), Vec::<String>::new(), "{op} {program}");
            }
        }
    }
}

/// A client from before this change sends no `program`.
#[test]
fn a_request_without_a_program_uses_the_path_of_the_daemon() {
    let rig = Rig::start(Setup {
        own_path: true,
        ..PLAIN
    });
    for (op, name) in [("gh_read", "gh"), ("glab_read", "glab")] {
        let dir = rig.sub(&format!("home/{name}"));
        let full = request(op, "\"x\"", &dir);
        rig.clear();
        let reply = rig.rpc(&full.replace(r#","program":"x""#, ""));
        assert!(reply.contains(MARK), "{reply}");
        assert_eq!(rig.ran(), vec![format!("own {name} auth {}", sub(name))]);
    }
}

/// Without an installed program the caller has none to name: as before.
#[test]
fn a_caller_without_the_program_uses_the_path_of_the_daemon() {
    for (prog, args) in CALLS {
        let rig = Rig::start(Setup {
            own_path: true,
            ..PLAIN
        });
        let token = token_of(prog, "own");
        rig.native_with(SYSTEM, &format!("{prog} {args}"), &[], &token);
    }
}

#[test]
fn a_missing_login_is_counted_without_private_values() {
    let rig = Rig::start(Setup {
        mock: false,
        stub: "fail",
        ..PLAIN
    });
    let env = [
        ("GH_HOST", "rush-test.invalid".to_string()),
        ("GITLAB_HOST", "rush-test.invalid".to_string()),
    ];
    let gh = "gh api repos/zqprivate/demo";
    let glab = "glab api projects/zqprivate";
    for script in [gh, gh, glab] {
        let (out, ran, _) = rig.run(&rig.path("fail"), script, &env);
        // the original ran, once
        assert!(out.status.success(), "{script}: {out:?}");
        let originals = ran.iter().filter(|l| l.contains(" api ")).count();
        assert_eq!(originals, 1, "{script}: {ran:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("-original"),
            "{out:?}"
        );
        assert!(out.stderr.is_empty(), "{out:?}");
    }
    let gh_row = r#"{"command":"gh","reason":"login","count":2}"#;
    let glab_row = r#"{"command":"glab","reason":"login","count":1}"#;
    rig.stats_with(gh_row);
    let json = rig.stats_with(glab_row);
    let list = json.split(r#""forge_fallbacks":["#).nth(1).unwrap();
    let list = list.split(']').next().unwrap();
    for private in ["zqprivate", "rush-test.invalid", "/tmp/", "tok-"] {
        assert!(!list.contains(private), "{private} in {list}");
    }
    let text = rig.command(&["stats"], SYSTEM, &[]);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("gh / glab left to the original:"), "{text}");
    assert!(text.contains("2  gh             login"), "{text}");

    let reset = rig.command(&["stats", "--reset"], SYSTEM, &[]);
    assert!(reset.status.success(), "{reset:?}");
    rig.stats_with(r#""forge_fallbacks":[]"#);
}

/// The counts stay over a restart of the daemon.
#[test]
fn the_counts_are_saved() {
    let mut rig = Rig::start(Setup {
        mock: false,
        stub: "fail",
        ..PLAIN
    });
    let env = [("GH_HOST", "rush-test.invalid".to_string())];
    rig.run(&rig.path("fail"), "gh api repos/a/b", &env);
    let row = r#"{"command":"gh","reason":"login","count":1}"#;
    rig.stats_with(row);
    unsafe {
        libc::kill(rig.daemon.id() as libc::pid_t, libc::SIGTERM);
    }
    let _ = rig.daemon.wait();
    let mut cmd = common::command(common::RUSH);
    isolate(&mut cmd, &rig.dir);
    rig.daemon = cmd
        .args(["--daemon", "--dir"])
        .arg(rig.dir.join("d"))
        .env("PATH", SYSTEM)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn rush --daemon");
    let deadline = Instant::now() + Duration::from_secs(10);
    while UnixStream::connect(rig.dir.join("d/rpc.sock")).is_err() {
        assert!(Instant::now() < deadline, "rush --daemon did not start");
        thread::sleep(Duration::from_millis(10));
    }
    rig.stats_with(row);
}

/// A token that the program gave stays in the memory of the daemon.
#[test]
fn a_token_is_in_no_file_of_the_daemon() {
    let rig = Rig::start(PLAIN);
    let debug = r#"{"op":"set_debug","session_id":"0","enabled":true}"#;
    assert!(rig.rpc(debug).contains(r#""ok":true"#));
    for (prog, args) in CALLS {
        let token = token_of(prog, "stub");
        rig.native_with(&rig.path("stub"), &format!("{prog} {args}"), &[], &token);
    }
    rig.stats_with(r#""rush_daemon_calls":4"#);
    // the trace is on, so the check below reads a log that has the commands
    assert!(rig.dir.join("d/debug-0.log").is_file());
    for entry in std::fs::read_dir(rig.dir.join("d")).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
            assert!(!text.contains("tok-"), "{}", path.display());
        }
    }
}

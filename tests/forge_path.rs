//! Which program answers `gh` / `glab`: `rush` natively, or the one that the caller's
//! `PATH` gives. Fake programs, fake tokens and a loopback server only.

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const SYSTEM: &str = "/usr/bin:/bin";
const MARK: &str = "from-the-server";

/// (command, is a write)
const CALLS: &[(&str, &str, bool)] = &[
    ("gh", "api repos/acme/demo", false),
    ("gh", "issue comment 1 -R acme/demo -b hello", true),
    ("glab", "api projects/1", false),
    ("glab", "issue note 1 -R acme/demo -m hello", true),
];

struct Rig {
    dir: PathBuf,
    base: String,
    daemon: Child,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    server: Option<thread::JoinHandle<()>>,
}

fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn isolate(cmd: &mut std::process::Command, dir: &Path) {
    for name in [
        "GH_HOST",
        "GH_REPO",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
        "GITHUB_TOKEN",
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
        .env("GLAB_CONFIG_DIR", dir.join("home/glab"))
        .env("GH_TOKEN", "fake-token")
        .env("GITLAB_TOKEN", "fake-token");
}

impl Rig {
    fn start() -> Rig {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/rfp-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["home", "fake", "std", "wrap"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for name in ["gh", "glab"] {
            for sub in ["fake", "wrap"] {
                write_exec(
                    &dir.join(sub).join(name),
                    &format!(
                        "#!/bin/sh\necho \"{sub} {name} $*\" >> '{}/ran.log'\necho {sub}-{name}\n",
                        dir.display()
                    ),
                );
            }
            // a program that is not a script
            std::os::unix::fs::symlink("/bin/echo", dir.join("std").join(name)).unwrap();
        }

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let server = {
            let (requests, stop) = (requests.clone(), stop.clone());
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
                            let head = String::from_utf8_lossy(&buf[..n]);
                            let line = head.lines().next().unwrap_or("").to_string();
                            requests.lock().unwrap().push(line);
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

        let daemon_dir = dir.join("d");
        let mut cmd = common::forge_command(common::RUSH);
        isolate(&mut cmd, &dir);
        let daemon = cmd
            .args(["--daemon", "--dir"])
            .arg(&daemon_dir)
            .env("PATH", SYSTEM)
            .env("RUSH_GH_API_BASE", &base)
            .env("RUSH_GLAB_API_BASE", format!("{base}/api/v4"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn rush --daemon");
        let rig = Rig {
            dir,
            base,
            daemon,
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

    fn sub(&self, name: &str) -> String {
        self.dir.join(name).display().to_string()
    }

    /// Run `script` with `path`; give its output, the runs of the fake programs and
    /// the requests that reached the server.
    fn run(
        &self,
        path: &str,
        script: &str,
        env: &[(&str, String)],
    ) -> (Output, Vec<String>, usize) {
        let log = self.dir.join("ran.log");
        let _ = std::fs::remove_file(&log);
        self.requests.lock().unwrap().clear();
        let mut cmd = common::forge_command(common::RUSH);
        isolate(&mut cmd, &self.dir);
        cmd.args(["-c", script])
            .current_dir(&self.dir)
            .env("PATH", path)
            .env("RUSH_DAEMON_DIR", self.dir.join("d"))
            .env("RUSH_GH_API_BASE", &self.base)
            .env("RUSH_GLAB_API_BASE", format!("{}/api/v4", self.base))
            .stdin(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("run rush");
        let ran = std::fs::read_to_string(&log).unwrap_or_default();
        let ran = ran.lines().map(str::to_string).collect();
        let requests = self.requests.lock().unwrap().len();
        (out, ran, requests)
    }

    /// The fake program of `sub` ran once, with these arguments, and nothing was sent.
    #[track_caller]
    fn handed_off(&self, path: &str, script: &str, env: &[(&str, String)], line: &str) {
        let (out, ran, requests) = self.run(path, script, env);
        assert_eq!(
            (ran, requests),
            (vec![line.to_string()], 0),
            "{script}: {out:?}"
        );
        assert!(out.status.success(), "{script}: {out:?}");
    }

    #[track_caller]
    fn native(&self, path: &str, script: &str, env: &[(&str, String)]) {
        let (out, ran, requests) = self.run(path, script, env);
        assert_eq!(ran, Vec::<String>::new(), "{script}: {out:?}");
        assert!(requests >= 1, "{script}: nothing sent: {out:?}");
        assert!(out.status.success(), "{script}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains(MARK),
            "{script}: {out:?}"
        );
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.server.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_bare_name_that_path_does_not_have_stays_native() {
    let rig = Rig::start();
    for (prog, args, _) in CALLS {
        rig.native(SYSTEM, &format!("{prog} {args}"), &[]);
    }
}

#[test]
fn a_program_in_another_directory_runs_instead() {
    let rig = Rig::start();
    let fake = rig.sub("fake");
    let first = format!("{fake}:{SYSTEM}");
    for (prog, args, _) in CALLS {
        let line = format!("fake {prog} {args}");
        for (path, script) in [
            (first.as_str(), format!("{prog} {args}")),
            (SYSTEM, format!("{fake}/{prog} {args}")),
            (SYSTEM, format!("PATH={fake}:{SYSTEM} {prog} {args}")),
            (SYSTEM, format!("export PATH={fake}:$PATH; {prog} {args}")),
            (SYSTEM, format!("PATH={fake}:$PATH; {prog} {args}")),
        ] {
            rig.handed_off(path, &script, &[], &line);
        }
    }
}

#[test]
fn a_program_that_is_not_a_script_runs_instead() {
    let rig = Rig::start();
    let path = format!("{}:{SYSTEM}", rig.sub("std"));
    for (prog, args, _) in CALLS {
        let (out, _, requests) = rig.run(&path, &format!("{prog} {args}"), &[]);
        assert_eq!(requests, 0, "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{args}\n"));
    }
}

#[test]
fn every_way_to_start_a_command_finds_the_same_program() {
    let rig = Rig::start();
    let path = format!("{}:{SYSTEM}", rig.sub("fake"));
    let timeout = ["/usr/bin/timeout", "/bin/timeout"]
        .iter()
        .any(|p| Path::new(p).exists());
    for (prog, args, _) in CALLS.iter().filter(|(_, _, write)| *write) {
        let line = format!("fake {prog} {args}");
        let (first, rest) = args.split_once(' ').unwrap();
        let mut scripts = vec![
            format!("{prog} {args} | cat"),
            format!("true | {prog} {args}"),
            format!("x=$({prog} {args}); echo $x"),
            format!("{prog} {args} & wait"),
            format!("( {prog} {args} )"),
            format!("command {prog} {args}"),
            format!("env {prog} {args}"),
            format!("exec {prog} {args}"),
            format!("echo {rest} | xargs {prog} {first}"),
        ];
        if timeout {
            scripts.push(format!("timeout 5 {prog} {args}"));
        } else {
            common::skipped("no system timeout");
        }
        for script in scripts {
            rig.handed_off(&path, &script, &[], &line);
        }
    }
}

#[test]
fn a_path_change_drops_the_earlier_lookup() {
    let rig = Rig::start();
    let fake = rig.sub("fake");
    for (prog, args, _) in CALLS {
        let script = format!("f() {{ local PATH={fake}:$PATH; {prog} {args}; }}; f; {prog} {args}");
        let (out, ran, requests) = rig.run(SYSTEM, &script, &[]);
        assert_eq!(ran, vec![format!("fake {prog} {args}")], "{out:?}");
        assert!(requests >= 1, "{out:?}");
    }
}

#[test]
fn a_path_to_no_file_is_not_answered() {
    let rig = Rig::start();
    for (prog, args, _) in CALLS {
        let (out, _, requests) = rig.run(SYSTEM, &format!("/no/such/{prog} {args}"), &[]);
        assert_eq!((out.status.code(), requests), (Some(127), 0), "{out:?}");
    }
}

#[test]
fn a_function_comes_first() {
    let rig = Rig::start();
    let (out, ran, requests) = rig.run(SYSTEM, "gh() { echo fn; }; gh api repos/acme/demo", &[]);
    assert_eq!((ran.len(), requests), (0, 0), "{out:?}");
    assert_eq!(out.stdout, b"fn\n");
}

/// A lookup that is already in the cache of the shell does not outlive its `PATH`.
#[cfg(debug_assertions)]
#[test]
fn a_cached_original_gives_way_to_a_new_path() {
    let rig = Rig::start();
    let (std_dir, fake) = (rig.sub("std"), rig.sub("fake"));
    let env = [("RUSH_TEST_STANDARD_DIR", std_dir.clone())];
    let std_first = format!("{std_dir}:{SYSTEM}");
    let fake_first = format!("{fake}:{SYSTEM}");
    for (prog, args, _) in CALLS {
        let call = format!("{prog} {args}");
        let line = format!("fake {call}");
        // (first `PATH`, script, requests)
        for (path, script, sent) in [
            (&std_first, format!("{call}; PATH={fake}:$PATH; {call}"), 1),
            (
                &std_first,
                format!("{call}; export PATH={fake}:$PATH; {call}"),
                1,
            ),
            // into a function with a local `PATH`, and out of it again
            (
                &std_first,
                format!("f() {{ local PATH={fake}:$PATH; {call}; }}; {call}; f; {call}"),
                2,
            ),
            // the lookup inside the function does not stay after it
            (
                &fake_first,
                format!("f() {{ local PATH={std_dir}:$PATH; {call}; }}; f; {call}"),
                1,
            ),
            // without `PATH` the name is not found
            (&fake_first, format!("{call}; unset PATH; {call}"), 1),
        ] {
            let (out, ran, requests) = rig.run(path, &script, &env);
            assert_eq!(
                (ran, requests),
                (vec![line.clone()], sent),
                "{script}: {out:?}"
            );
        }
    }
}

/// `RUSH_TEST_STANDARD_DIR` counts as a standard directory, in debug builds only.
#[cfg(debug_assertions)]
#[test]
fn the_original_in_a_standard_directory_stays_native() {
    let rig = Rig::start();
    let std_dir = rig.sub("std");
    let env = [("RUSH_TEST_STANDARD_DIR", std_dir.clone())];
    let path = format!("{std_dir}:{SYSTEM}");
    for (prog, args, _) in CALLS {
        rig.native(&path, &format!("{prog} {args}"), &env);
        rig.native(SYSTEM, &format!("{std_dir}/{prog} {args}"), &env);
        rig.native(SYSTEM, &format!("PATH={path} {prog} {args}"), &env);
    }
}

#[cfg(debug_assertions)]
#[test]
fn a_script_in_a_standard_directory_is_a_wrapper() {
    let rig = Rig::start();
    let wrap = rig.sub("wrap");
    let env = [("RUSH_TEST_STANDARD_DIR", wrap.clone())];
    let path = format!("{wrap}:{SYSTEM}");
    for (prog, args, _) in CALLS {
        let line = format!("wrap {prog} {args}");
        rig.handed_off(&path, &format!("{prog} {args}"), &env, &line);
        rig.handed_off(SYSTEM, &format!("{wrap}/{prog} {args}"), &env, &line);
    }
}

/// Of two `PATH=` before one command the last one counts, as in zsh.
#[test]
fn the_last_path_assignment_wins() {
    if !common::zsh::have_zsh() {
        return;
    }
    let env = common::zsh::Env::new("lastpath", "");
    env.as_zsh(
        &[
            "PATH=/usr/bin:/bin PATH=/no/such cat a.txt",
            "PATH=/no/such PATH=/usr/bin:/bin cat a.txt",
            "mkdir d && touch d/nx && PATH=$PWD/d PATH=/no/such nx",
            "mkdir d && touch d/nx && PATH=/no/such PATH=$PWD/d nx",
            "PATH=/no/such PATH=/usr/bin:/bin printenv PATH",
            "PATH=/no/such PATH=/usr/bin:/bin /usr/bin/env | /usr/bin/grep '^PATH='",
        ],
        &[],
    );
}

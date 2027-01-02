//! Issue 262: one tool request of Claude Code starts rush more than once. The statistics
//! count the request once, and the outer shell and the bypass on their own.

mod common;

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::daemon::wait_for_reply;
use common::{StandIns, DANGEROUS, RUSH};

/// In every argument, path and name that must not be recorded.
const PRIVATE: &str = "zqprivate";
/// What Claude Code 2.1.358 puts before the prefix in the outer shell.
const RESTORE: &str = r#"${BASH_VERSINFO+false}${ZSH_VERSION+false} || { \builtin [ "$PWD" = "${__CLAUDE_CC_RETURN_TO-}" ] || \builtin [ ! -d "${__CLAUDE_CC_RETURN_TO-}" ] || \builtin cd -P -- "$__CLAUDE_CC_RETURN_TO" >/dev/null || \builtin exit 126; \builtin unset -v __CLAUDE_CC_RETURN_TO; }; "#;

/// A home with the shims, and a private folder for the daemon. The path of a socket must
/// be short.
struct Fixture {
    root: PathBuf,
    stand_ins: StandIns,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r#"'"'"'"#))
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from(format!("/tmp/rrs-{}-{n}", std::process::id()));
        for dir in [
            "d",
            "state",
            "shims",
            "work/.git",
            "outside/empty",
            ".Trash/empty",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join(".Trash/saved"), "keep-trash").unwrap();
        for dir in ["d", "state"] {
            fs::set_permissions(root.join(dir), fs::Permissions::from_mode(0o700)).unwrap();
        }
        for name in ["zsh", "bash", "sh", "rush-agent"] {
            symlink(RUSH, root.join("shims").join(name)).unwrap();
        }
        let stand_ins = StandIns::install(&root.join("stand-ins"), DANGEROUS);
        Fixture { root, stand_ins }
    }

    fn path(&self, name: &str) -> String {
        self.root.join(name).to_str().unwrap().to_string()
    }

    /// The command of a tool request, as `rush-agent` gets it.
    fn inner(&self, command: &str) -> String {
        format!(
            "eval {} < /dev/null && pwd -P >| {}",
            quote(command),
            self.path("cwd")
        )
    }

    fn run(&self, program: &str, args: &[&str], more: &[(&str, &str)]) -> Output {
        common::command(program)
            .args(args)
            .current_dir(self.root.join("work"))
            .env("HOME", &self.root)
            .env("ZDOTDIR", &self.root)
            .env("PATH", self.stand_ins.path())
            .env("SHELL", self.path("shims/zsh"))
            .env("RUSH_LOGIN_SHELL", "/bin/zsh")
            .env("RUSH_SHIM_DIR", self.path("shims"))
            .env("CLAUDE_CODE_SHELL_PREFIX", self.path("shims/rush-agent"))
            .env("RUSH_DAEMON_DIR", self.path("d"))
            // the guard denies a target outside the workspace
            .env("RUSH_GUARD_TRASH", "0")
            .env("RUSH_TRASH_DIR", self.path("trash"))
            .env("TARGET", self.path(".Trash/empty"))
            .envs(more.iter().copied())
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// A whole tool request: the outer shell, then the prefix. The login shell sets
    /// `PATH`, so the stand-ins may not be first: no command here may need the guard.
    fn request(&self, command: &str) -> Output {
        let args = ["-c", "-l", &self.outer(command)];
        self.run(&self.path("shims/zsh"), &args, &[])
    }

    fn outer(&self, command: &str) -> String {
        let prefix = quote(&self.path("shims/rush-agent"));
        format!("{RESTORE}{prefix} {}", quote(&self.inner(command)))
    }

    /// Only the inner layer, with the stand-ins first in `PATH`.
    fn prefix(&self, command: &str) -> Output {
        let inner = self.inner(command);
        self.run(&self.path("shims/rush-agent"), &[&inner], &[])
    }

    fn start(&self) -> Daemon {
        let child = common::command(RUSH)
            .args(["--daemon", "--dir", &self.path("d")])
            .args(["--state-dir", &self.path("state")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut daemon = Daemon(child);
        wait_for_reply(&mut daemon.0, &self.root.join("d"));
        daemon
    }

    fn stats(&self, args: &[&str]) -> String {
        let dir = self.path("d");
        let args = [&["stats", "--dir", &dir], args].concat();
        let out = self.run(RUSH, &args, &[]);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// The counts of `requests` that are not zero, as `name=count`.
    fn requests(&self, args: &[&str]) -> String {
        counts(&self.stats(args))
    }

    fn assert_untouched(&self) {
        self.stand_ins.assert_not_run();
        assert!(self.root.join("outside/empty").is_dir());
        assert!(self.root.join(".Trash/empty").is_dir());
        assert_eq!(
            fs::read_to_string(self.root.join(".Trash/saved")).unwrap(),
            "keep-trash"
        );
    }
}

fn counts(json: &str) -> String {
    let Some(rest) = json.split("\"requests\":{").nth(1) else {
        return "absent".into();
    };
    let fields = rest.split('}').next().unwrap().split(',');
    let fields: Vec<String> = fields
        .map(|f| f.replace('"', "").replace(':', "="))
        .filter(|f| !f.ends_with("=0") && !f.starts_with("m1=") && !f.starts_with("m2="))
        .collect();
    fields.join(" ")
}

/// The number after `"key":`, the first time it is there.
fn field(json: &str, key: &str) -> f64 {
    let rest = json.split(&format!("\"{key}\":")).nth(1).expect(json);
    let end = rest.find([',', '}']).unwrap();
    rest[..end].parse().expect(json)
}

struct Daemon(Child);

impl Daemon {
    fn stop(mut self) {
        unsafe { libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM) };
        self.0.wait().unwrap();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Ok(None) = self.0.try_wait() {
            unsafe { libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM) };
            let _ = self.0.wait();
        }
    }
}

/// A datagram has no reply, so the counts are looked at until they are there.
fn wait(ready: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < end, "not in time");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_requests(f: &Fixture, want: &str) {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let got = f.requests(&["--json"]);
        if got == want {
            return;
        }
        assert!(Instant::now() < end, "{got} is not {want}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The start messages while `run` runs, as `route layer`, and all messages.
fn starts(f: &Fixture, run: impl FnOnce()) -> (Vec<String>, Vec<String>) {
    let path = f.root.join("d/telem.sock");
    let _ = fs::remove_file(&path);
    let socket = UnixDatagram::bind(&path).unwrap();
    socket.set_nonblocking(true).unwrap();
    run();
    let mut buf = [0u8; 4096];
    let mut all = Vec::new();
    while let Ok(n) = socket.recv(&mut buf) {
        all.push(String::from_utf8(buf[..n].to_vec()).unwrap());
    }
    let word = |m: &str, key: &str| {
        m.split(&format!("\"{key}\":\""))
            .nth(1)
            .map_or("-".to_string(), |r| r.split('"').next().unwrap().into())
    };
    let rows = all
        .iter()
        .filter(|m| m.contains("\"ev\":\"start\""))
        .map(|m| format!("{} {}", word(m, "route"), word(m, "layer")))
        .collect();
    (rows, all)
}

fn send(f: &Fixture, message: &str) {
    let socket = UnixDatagram::unbound().unwrap();
    socket
        .send_to(message.as_bytes(), f.root.join("d/telem.sock"))
        .unwrap();
}

#[test]
fn each_process_names_its_layer() {
    let f = Fixture::new();
    let request = |command: &str| {
        starts(&f, || {
            f.request(command);
        })
        .0
    };
    // rush runs it
    assert_eq!(
        request("echo a"),
        ["fallback_zsh outer", "rush_inproc request"]
    );
    // the inner layer falls back, and its shell is the shim
    let fallback = [
        "fallback_zsh outer",
        "fallback_zsh request",
        "fallback_zsh bypass",
    ];
    assert_eq!(request("typeset -u v=a; echo $v"), fallback);
    // a form that rush cannot read is a request too
    let unknown = format!("nosuch; {}", f.inner("echo a"));
    let (rows, _) = starts(&f, || {
        f.run(&f.path("shims/rush-agent"), &[&unknown], &[]);
    });
    assert_eq!(rows, ["fallback_zsh request", "fallback_zsh request"]);
}

/// The bash and sh shims know the outer shell. They look at any other text with their
/// usual rules.
#[test]
fn a_bash_or_sh_outer_shell_is_not_a_request() {
    for shell in ["bash", "sh"] {
        let f = Fixture::new();
        let daemon = f.start();
        let run = |text: &str| f.run(&f.path(&format!("shims/{shell}")), &["-c", "-l", text], &[]);
        assert_eq!(run(&f.outer("echo a")).stdout, b"a\n");
        wait_requests(&f, "total=1 rush_inproc=1 outer=1");
        // a word that the guard cannot check in the outer text
        assert_eq!(run(&f.outer("echo rm")).stdout, b"rm\n");
        wait_requests(&f, "total=2 rush_inproc=2 outer=2");
        daemon.stop();
    }
    // the guard stops a text with more in it: the prefix never starts
    let f = Fixture::new();
    let daemon = f.start();
    let args = ["-c", "-l", &format!("{}; true", f.outer("echo rm"))];
    let out = f.run(&f.path("shims/bash"), &args, &[]);
    assert_eq!(out.status.code(), Some(126), "{out:?}");
    wait_requests(&f, "total=1 blocked=1");
    daemon.stop();
}

/// The comparison of a trial runs the request in a child, and once more in zsh.
#[test]
fn a_compared_request_is_counted_once() {
    let f = Fixture::new();
    let daemon = f.start();
    let args = ["-c", "-l", &f.outer("echo a")];
    let out = f.run(&f.path("shims/zsh"), &args, &[("RUSH_AGENT_COMPARE", "1")]);
    assert_eq!(out.stdout, b"a\n");
    wait_requests(&f, "total=1 rush_inproc=1 outer=1 bypass=1");
    daemon.stop();
}

#[test]
fn only_a_tool_request_has_a_layer() {
    let f = Fixture::new();
    let rows = |program: &str, args: &[&str]| {
        starts(&f, || {
            f.run(&f.path(program), args, &[]);
        })
        .0
    };
    // a hook goes through the prefix too
    assert_eq!(
        rows("shims/rush-agent", &["\"$HOME/nosuch\""]),
        ["rush_inproc -"]
    );
    assert_eq!(rows("shims/zsh", &["-c", "echo a"]), ["rush_inproc -"]);
    assert_eq!(rows("shims/sh", &["-c", "echo a"]), ["rush_inproc -"]);
    assert_eq!(rows("shims/bash", &["-c", "echo a"]), ["rush_inproc -"]);
}

/// Without a prefix of rush the shim is where rush gets the command.
#[test]
fn a_shim_without_the_prefix_gets_the_request() {
    let f = Fixture::new();
    for prefix in ["", "/usr/local/bin/other-wrapper"] {
        for shim in ["zsh", "bash"] {
            let (rows, _) = starts(&f, || {
                let args = ["-c", "-l", &f.inner("echo a")];
                let vars = [("CLAUDE_CODE_SHELL_PREFIX", prefix)];
                f.run(&f.path(&format!("shims/{shim}")), &args, &vars);
            });
            assert_eq!(rows.len(), 1, "{shim} {prefix}: {rows:?}");
            assert!(rows[0].ends_with(" request"), "{shim} {prefix}: {rows:?}");
        }
    }
}

#[test]
fn the_outer_shell_has_its_own_reason() {
    let f = Fixture::new();
    let daemon = f.start();
    f.request("echo a");
    wait_requests(&f, "total=1 rush_inproc=1 outer=1");
    let json = f.stats(&["--json"]);
    assert!(
        json.contains("\"the outer shell of a tool request\""),
        "{json}"
    );
    assert!(!json.contains("the form of the invocation is not known"));
    daemon.stop();
}

#[test]
fn a_request_is_counted_once_and_kept() {
    let f = Fixture::new();
    let daemon = f.start();
    f.request("echo a");
    f.request("/usr/bin/true");
    f.request("typeset -u v=a; echo $v");
    f.request("echo b");
    let want = "total=4 rush_inproc=2 rush_ext=1 fallback=1 outer=4 bypass=1";
    wait_requests(&f, want);
    let json = f.stats(&["--json"]);
    let requests = json.split("\"requests\":").nth(1).unwrap();
    assert_eq!((field(requests, "m1"), field(requests, "m2")), (75.0, 50.0));
    // the old fields count every record, as before
    assert_eq!(field(&json, "total_calls"), 9.0);
    assert_eq!(field(&json, "fallback_zsh_calls"), 6.0);
    assert_eq!(field(&json, "m1_no_shell_pct"), 33.3);
    assert_eq!(field(&json, "m2_inproc_pct"), 22.2);

    let text = f.stats(&[]);
    let line = "requests: total=4 inproc=2 daemon=0 ext=1 fallback=1 blocked=0  M1(no-shell)=75.0%  M2(in-proc)=50.0%  outer=4 bypass=1";
    assert!(text.lines().any(|l| l == line), "{text}");
    assert!(text.contains("rates: M1(no-shell)=33.3%  M2(in-proc)=22.2%"));

    // the same in a window
    assert_eq!(f.requests(&["--since", "30m", "--json"]), want);
    let line = "requests 4 · M1 75.0% · M2 50.0% · external 1 · blocked 0 · fallback 1 · outer 4 · bypass 1";
    for args in [&["--since", "30m"][..], &["--compare", "30m"]] {
        let text = f.stats(args);
        assert!(text.lines().any(|l| l == line), "{text}");
        assert!(text.contains("9 invocations · M1 33.3%"), "{text}");
    }

    // kept over a restart
    daemon.stop();
    let daemon = f.start();
    assert_eq!(f.requests(&["--json"]), want);
    assert_eq!(f.requests(&["--since", "30m", "--json"]), want);
    // cleared with the other counters, not with the history
    f.stats(&["--reset"]);
    assert_eq!(f.requests(&["--json"]), "absent");
    assert_eq!(f.requests(&["--since", "30m", "--json"]), want);
    daemon.stop();
}

/// The guard can stop a command after its record is open, also in a forked child.
#[test]
fn a_blocked_command_is_one_request() {
    let f = Fixture::new();
    let daemon = f.start();
    // denied before it runs (protected directory inside fake HOME/.Trash)
    let out = f.prefix(&format!("rmdir {}", f.path(".Trash/empty")));
    assert_eq!(out.status.code(), Some(126), "{out:?}");
    wait_requests(&f, "total=1 blocked=1");
    // denied when it runs
    let out = f.prefix("rmdir \"$TARGET\"");
    assert_eq!(out.status.code(), Some(126), "{out:?}");
    wait_requests(&f, "total=2 blocked=2");
    // denied in a child, and the request goes on
    let before = field(&f.stats(&["--json"]), "blocked_calls");
    let out = f.prefix("(rmdir \"$TARGET\"); echo a");
    assert_eq!(out.stdout, b"a\n", "{out:?}");
    wait_requests(&f, "total=3 rush_inproc=1 blocked=2");
    assert_eq!(field(&f.stats(&["--json"]), "blocked_calls"), before + 1.0);
    // unlink on a protected target is also denied
    let out = f.prefix(&format!("unlink {}", f.path(".Trash/saved")));
    assert_eq!(out.status.code(), Some(126), "{out:?}");
    wait_requests(&f, "total=4 rush_inproc=1 blocked=3");
    f.assert_untouched();

    // Issue #330: non-protected directory outside the workspace executes directly.
    let outside_empty = f.path("outside/empty");
    let out = f.prefix(&format!("rmdir {outside_empty}"));
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        f.stand_ins
            .log()
            .contains(&format!("RAN rmdir {outside_empty}")),
        "log={:?}",
        f.stand_ins.log()
    );
    daemon.stop();
}

/// The inner layer gives its command to the shim, and no outer shell set the bypass.
#[test]
fn a_request_that_goes_to_the_shim_is_counted_once() {
    let f = Fixture::new();
    let daemon = f.start();
    let unsupported = f.inner("typeset -u v=a; echo $v");
    let unknown = format!("nosuch; {}", f.inner("echo a"));
    for inv in [unsupported, unknown] {
        for prefix in [f.path("shims/rush-agent"), String::new()] {
            let vars = [("CLAUDE_CODE_SHELL_PREFIX", prefix.as_str())];
            f.run(&f.path("shims/rush-agent"), &[&inv], &vars);
        }
    }
    wait(|| field(&f.stats(&["--json"]), "total_calls") == 8.0);
    assert_eq!(f.requests(&["--json"]), "total=4 fallback=4");
    daemon.stop();
}

/// Messages of an old client, and values that no client sends.
#[test]
fn a_client_without_the_field_is_not_a_request() {
    let f = Fixture::new();
    let daemon = f.start();
    let call = |pid: u32, more: &str| {
        let start = format!(
            r#"{{"ev":"start","pid":{pid},"sid":"1","ts":1,"route":"rush_inproc","reason":"","form":"echo","exec":false{more}}}"#
        );
        send(&f, &start);
        let end = format!(r#"{{"ev":"end","pid":{pid},"ts":2,"cpu_us":1,"code":0}}"#);
        send(&f, &end);
    };
    call(900_001, "");
    call(900_002, &format!(r#","layer":"{PRIVATE}""#));
    call(900_003, r#","layer":7"#);
    call(900_004, r#","layer":"Request""#);
    wait(|| field(&f.stats(&["--json"]), "total_calls") == 4.0);
    assert_eq!(f.requests(&["--json"]), "absent");
    assert_eq!(f.requests(&["--since", "30m", "--json"]), "absent");
    assert!(!f.stats(&["--json"]).contains(PRIVATE));
    let line = |args: &[&str], want: &str| f.stats(args).lines().any(|l| l == want);
    assert!(line(&[], "requests: N/A"));
    assert!(line(&["--since", "30m"], "requests N/A"));
    call(900_005, r#","layer":"request""#);
    wait_requests(&f, "total=1 rush_inproc=1");
    daemon.stop();
}

/// Cuts every `requests` object, as in a file of an old daemon.
fn without_requests(path: &Path) {
    let mut text = fs::read_to_string(path).unwrap();
    let mut cut = 0;
    while let Some(at) = text.find(",\"requests\":{") {
        let end = at + text[at..].find('}').unwrap() + 1;
        text.replace_range(at..end, "");
        cut += 1;
    }
    assert!(cut > 0, "{}: {text}", path.display());
    fs::write(path, text).unwrap();
}

#[test]
fn a_state_file_without_the_field_loads() {
    let f = Fixture::new();
    let daemon = f.start();
    f.request("echo a");
    wait_requests(&f, "total=1 rush_inproc=1 outer=1");
    daemon.stop();
    without_requests(&f.root.join("state/state.json"));

    let daemon = f.start();
    let json = f.stats(&["--json"]);
    assert_eq!(counts(&json), "absent");
    assert_eq!(field(&json, "total_calls"), 2.0);
    assert!(json.contains("\"state_ok\":true"), "{json}");
    f.request("echo a");
    wait_requests(&f, "total=1 rush_inproc=1 outer=1");
    assert_eq!(field(&f.stats(&["--json"]), "total_calls"), 4.0);
    daemon.stop();
}

/// The last snapshot of an old daemon, read when no daemon runs.
#[test]
fn the_snapshot_of_an_old_daemon_is_shown() {
    let f = Fixture::new();
    let old = r#"{"ok":true,"daemon_pid":1,"uptime_secs":1,"total_calls":2,"rush_inproc_calls":1,"fallback_zsh_calls":1,"m1_no_shell_pct":50.0,"m2_inproc_pct":50.0}"#;
    fs::write(f.root.join("d/stats.json"), old).unwrap();
    let text = f.stats(&[]);
    assert!(text.contains("M1(no-shell)=50.0%"), "{text}");
    assert!(text.lines().any(|l| l == "requests: N/A"), "{text}");
}

#[test]
fn no_command_path_or_argument_is_recorded() {
    let f = Fixture::new();
    let (rows, all) = starts(&f, || {
        f.request(&format!("echo {PRIVATE}; cat {PRIVATE}/a"));
        f.request(&format!("typeset -u v={PRIVATE}; echo $v"));
    });
    assert_eq!(rows.len(), 5, "{rows:?}");
    for message in &all {
        assert!(!message.contains(PRIVATE), "{message}");
        // a write to the FIFO of a sandboxed client is atomic up to this size
        assert!(message.len() < 512, "{message}");
    }
}

//! #157: the Rusterm names, the import of an old state and the history lookup.
//! Every daemon here runs in a short temporary folder with its own HOME.
#![cfg(target_os = "macos")]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::{symlink, PermissionsExt},
    os::unix::io::AsRawFd,
    os::unix::net::{UnixDatagram, UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant, SystemTime},
};

const BIN: &str = env!("CARGO_BIN_EXE_rush");

struct Temp(PathBuf);
impl Temp {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(format!("/tmp/rn-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        Self(dir)
    }
    fn path(&self, sub: &str) -> PathBuf {
        self.0.join(sub)
    }
    /// A rush that sees nothing of this user: HOME and TMPDIR are in the folder.
    fn rush(&self) -> Command {
        let mut c = common::command(BIN);
        c.env_clear()
            .env("HOME", self.path("home"))
            .env("TMPDIR", &self.0)
            // A history query without `--dir` must never reach a real daemon.
            .env("RUSH_TEST_HANGAR_DIR", self.path("hg"))
            .env("PATH", "/usr/bin:/bin");
        c
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Daemon {
    dir: PathBuf,
    child: Option<Child>,
}
impl Daemon {
    fn start(t: &Temp, dir: &Path, args: &[&std::ffi::OsStr]) -> Self {
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        let log = t.path(&format!(
            "{}.err",
            dir.file_name().unwrap().to_string_lossy()
        ));
        let child = t
            .rush()
            .args(["--daemon", "--dir"])
            .arg(dir)
            .args(args)
            .stderr(fs::File::create(log).unwrap())
            .spawn()
            .unwrap();
        let mut d = Daemon {
            dir: dir.to_path_buf(),
            child: Some(child),
        };
        let until = Instant::now() + Duration::from_secs(10);
        while UnixStream::connect(dir.join("rpc.sock")).is_err() {
            assert!(
                d.child.as_mut().unwrap().try_wait().unwrap().is_none(),
                "the daemon exited: {}",
                fs::read_to_string(t.path("new.err")).unwrap_or_default()
            );
            assert!(Instant::now() < until, "startup timeout");
            std::thread::sleep(Duration::from_millis(10));
        }
        d.rpc(r#"{"op":"status"}"#);
        d
    }
    fn importing(t: &Temp, source: &Path) -> Self {
        Self::start(
            t,
            &t.path("new"),
            &["--import-state".as_ref(), source.as_ref()],
        )
    }
    fn rpc(&self, request: &str) -> String {
        let mut fd = UnixStream::connect(self.dir.join("rpc.sock")).unwrap();
        fd.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        writeln!(fd, "{request}").unwrap();
        let mut reply = String::new();
        BufReader::new(fd).read_line(&mut reply).unwrap();
        reply
    }
    fn status(&self) -> String {
        self.rpc(r#"{"op":"status"}"#)
    }
    fn wait_status(&self, wanted: &str) {
        let until = Instant::now() + Duration::from_secs(10);
        while !self.status().contains(wanted) {
            assert!(Instant::now() < until, "no {wanted} in {}", self.status());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn sample(&self, build: &str) {
        let socket = UnixDatagram::unbound().unwrap();
        for message in [
            format!(r#"{{"ev":"start","pid":12345,"route":"rush_ext","build":"{build}"}}"#),
            r#"{"ev":"end","pid":12345,"cpu_us":37}"#.into(),
        ] {
            socket
                .send_to(message.as_bytes(), self.dir.join("telem.sock"))
                .unwrap();
        }
        self.wait_status("\"total_cpu_us\":37");
    }
    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            if c.try_wait().unwrap().is_none() {
                unsafe { libc::kill(c.id() as _, libc::SIGTERM) };
                c.wait().unwrap();
            }
        }
    }
    /// The socket stays behind, as after a crash.
    fn kill(&mut self) {
        let mut c = self.child.take().unwrap();
        c.kill().unwrap();
        c.wait().unwrap();
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop();
    }
}

/// An old installation that has counted one call with gate limit 19, and has stopped.
fn old_state(t: &Temp) -> PathBuf {
    let dir = t.path("old");
    let mut old = Daemon::start(t, &dir, &[]);
    old.rpc(r#"{"op":"set_gate","limit":19}"#);
    old.sample("oldclient");
    old.stop();
    dir.join("state")
}

/// Path, content and modification time of everything below `dir`.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, Option<SystemTime>)> {
    let mut all = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for entry in fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                todo.push(path);
            } else if meta.is_file() {
                all.insert(
                    path.clone(),
                    (fs::read(&path).unwrap(), meta.modified().ok()),
                );
            }
        }
    }
    all
}

fn minute() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 60
}

fn date_of(minute: u64) -> String {
    let out = common::command("/bin/date")
        .args(["-u", "-r", &(minute * 60).to_string(), "+%Y-%m-%d"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().into()
}

fn checkpoint(schema: u64, calls: u64, extra: &str) -> String {
    format!(
        r#"{{"schema":{schema},"total_calls":{calls},"total_cpu_us":5,"total_wall_us":6,"estimated_saved_cpu_us":0,"gate_limit":23,"total_gate_wait_us":0,"rush_ext_calls":{calls},"rush_daemon_calls":0,"rush_inproc_calls":0,"blocked_calls":0,"fallback_zsh_calls":0,"fallback_sh_calls":0,"fallback_bash_calls":0{extra}}}"#
    )
}

fn private_folder(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn import_copies_the_old_state_and_leaves_the_source() {
    let t = Temp::new("ok");
    let source = old_state(&t);
    let before = snapshot(&source);
    let mut new = Daemon::importing(&t, &source);
    let status = new.status();
    for wanted in [
        "\"import\":\"ok\"",
        "\"total_calls\":1,",
        "\"total_cpu_us\":37",
        "\"gate_limit\":19",
        "\"legacy\":false",
    ] {
        assert!(status.contains(wanted), "no {wanted} in {status}");
    }
    let history = new.rpc(r#"{"op":"history"}"#);
    assert!(history.contains("oldclient"), "{history}");
    new.stop();
    assert_eq!(snapshot(&source), before);
    let saved = fs::read_to_string(t.path("new/state/state.json")).unwrap();
    assert!(!saved.contains("\"import\""), "{saved}");

    // A later start keeps its own state, also when the source has changed.
    fs::write(source.join("state.json"), checkpoint(1, 900, "")).unwrap();
    let mut again = Daemon::importing(&t, &source);
    let status = again.status();
    assert!(
        status.contains("\"import\":\"none\"") && status.contains("\"total_calls\":1,"),
        "{status}"
    );
    again.stop();
    let plain = Daemon::start(&t, &t.path("new"), &[]);
    let status = plain.status();
    assert!(!status.contains("\"import\""), "{status}");
}

#[test]
fn import_keeps_an_explicit_gate_limit() {
    let t = Temp::new("gate");
    let source = old_state(&t);
    let new = Daemon::start(
        &t,
        &t.path("new"),
        &[
            "--gate-limit".as_ref(),
            "3".as_ref(),
            "--import-state".as_ref(),
            source.as_ref(),
        ],
    );
    let status = new.status();
    assert!(
        status.contains("\"gate_limit\":3,") && status.contains("\"total_cpu_us\":37"),
        "{status}"
    );
}

/// Starts from `source`, and expects an empty daemon that reports `result`.
fn expect_empty(t: &Temp, source: &Path, result: &str) {
    let mut new = Daemon::importing(t, source);
    let status = new.status();
    assert!(
        status.contains(&format!("\"import\":\"{result}\""))
            && status.contains("\"total_calls\":0,"),
        "{status}"
    );
    new.stop();
}

/// The whole stderr of the daemon is one line about `source`.
fn said_once(t: &Temp, source: &Path, result: &str) {
    let stderr = fs::read_to_string(t.path("new.err")).unwrap();
    let start = format!("rush: import of {}: {result} (", source.display());
    assert!(
        stderr.starts_with(&start)
            && stderr.ends_with("); starting with an empty state\n")
            && stderr.lines().count() == 1,
        "{stderr:?}"
    );
}

#[test]
fn import_of_a_running_daemon_is_locked_and_final() {
    let t = Temp::new("locked");
    let old = Daemon::start(&t, &t.path("old"), &[]);
    old.sample("oldclient");
    let source = t.path("old/state");
    let until = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(source.join("state.json"))
        .unwrap_or_default()
        .contains("\"total_cpu_us\":37")
    {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(50));
    }
    expect_empty(&t, &source, "locked");
    said_once(&t, &source, "locked");
    drop(old);
    expect_empty(&t, &source, "none");
}

#[test]
fn import_of_an_old_runtime_folder_with_only_stats() {
    let t = Temp::new("legacy");
    let source = t.path("old");
    private_folder(&source);
    fs::write(source.join("stats.json"), checkpoint(1, 4, "")).unwrap();
    let lock = fs::File::create(source.join("daemon.lock")).unwrap();
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    expect_empty(&t, &source, "locked");
    drop(lock);
    fs::remove_dir_all(t.path("new")).unwrap();
    // v0.3.3 wrote no schema into stats.json.
    let stats = checkpoint(1, 4, "").replace("\"schema\":1,", "");
    fs::write(source.join("stats.json"), stats).unwrap();
    let before = snapshot(&source);
    let new = Daemon::importing(&t, &source);
    let status = new.status();
    for wanted in [
        "\"import\":\"ok\"",
        "\"total_calls\":4,",
        "\"gate_limit\":23",
        "\"legacy\":true",
    ] {
        assert!(status.contains(wanted), "no {wanted} in {status}");
    }
    assert_eq!(snapshot(&source), before);
}

#[test]
fn import_rejects_a_source_it_cannot_trust() {
    type Spoil = fn(&Temp, &Path) -> PathBuf;
    let cases: [(&str, Spoil); 8] = [
        ("damaged", |_, s| {
            fs::write(s.join("state.json"), "{").unwrap();
            let _ = fs::remove_file(s.join("state.previous.json"));
            s.into()
        }),
        ("schema", |_, s| {
            fs::write(s.join("state.json"), checkpoint(2, 1, "")).unwrap();
            s.into()
        }),
        ("dir-link", |t, s| {
            symlink(s, t.path("link")).unwrap();
            t.path("link")
        }),
        ("dir-link-slash", |t, s| {
            symlink(s, t.path("link")).unwrap();
            t.path("link/")
        }),
        ("file-link", |t, s| {
            fs::rename(s.join("state.json"), t.path("moved.json")).unwrap();
            symlink(t.path("moved.json"), s.join("state.json")).unwrap();
            s.into()
        }),
        ("history-link", |t, s| {
            fs::write(t.path("row"), "").unwrap();
            private_folder(&s.join("history"));
            symlink(
                t.path("row"),
                s.join("history")
                    .join(format!("{}.jsonl", date_of(minute() - 2000))),
            )
            .unwrap();
            s.into()
        }),
        ("history-dir-link", |t, s| {
            fs::rename(s.join("history"), t.path("elsewhere")).unwrap();
            symlink(t.path("elsewhere"), s.join("history")).unwrap();
            s.into()
        }),
        ("writable", |_, s| {
            fs::set_permissions(s, fs::Permissions::from_mode(0o770)).unwrap();
            s.into()
        }),
    ];
    for (name, spoil) in cases {
        let t = Temp::new(name);
        let state = old_state(&t);
        let source = spoil(&t, &state);
        let before = snapshot(&state);
        let mut new = Daemon::importing(&t, &source);
        let status = new.status();
        assert!(
            status.contains("\"import\":\"invalid\"") && status.contains("\"total_calls\":0,"),
            "{name}: {status}"
        );
        new.stop();
        said_once(&t, &source, "invalid");
        assert_eq!(snapshot(&state), before, "{name}");
    }
}

#[test]
fn import_rejects_a_file_over_the_size_limit() {
    const LIMIT: u64 = 64 * 1024 * 1024;
    let old = minute() - 1500;
    let history = format!("history/{}.jsonl", date_of(old));
    for (name, file) in [
        ("big-state", "state.json"),
        ("big-history", history.as_str()),
    ] {
        let t = Temp::new(name);
        let source = t.path("old");
        private_folder(&source.join("history"));
        fs::write(source.join("state.json"), checkpoint(1, 2, "")).unwrap();
        // A sparse file of one byte more than the limit.
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(source.join(file))
            .unwrap()
            .set_len(LIMIT + 1)
            .unwrap();
        expect_empty(&t, &source, "invalid");
        said_once(&t, &source, "invalid");
        let stderr = fs::read_to_string(t.path("new.err")).unwrap();
        assert!(stderr.contains("too large"), "{name}: {stderr}");
    }
}

#[test]
fn import_uses_the_previous_checkpoint_of_a_damaged_source() {
    let t = Temp::new("previous");
    let source = t.path("old");
    private_folder(&source);
    fs::write(source.join("state.json"), "{").unwrap();
    fs::write(source.join("state.previous.json"), checkpoint(1, 8, "")).unwrap();
    let new = Daemon::importing(&t, &source);
    let status = new.status();
    assert!(
        status.contains("\"import\":\"ok\"") && status.contains("\"total_calls\":8,"),
        "{status}"
    );
}

#[test]
fn import_without_anything_to_read_is_none() {
    let t = Temp::new("none");
    expect_empty(&t, &t.path("missing"), "none");
    said_once(&t, &t.path("missing"), "none");
    assert!(!t.path("missing").exists());
    fs::remove_dir_all(t.path("new")).unwrap();
    private_folder(&t.path("empty"));
    expect_empty(&t, &t.path("empty"), "none");
    assert_eq!(fs::read_dir(t.path("empty")).unwrap().count(), 0);
}

#[test]
fn import_never_replaces_own_records() {
    let t = Temp::new("own");
    let source = old_state(&t);
    private_folder(&t.path("new"));
    fs::write(t.path("new/stats.json"), checkpoint(1, 2, "")).unwrap();
    let mut new = Daemon::importing(&t, &source);
    let status = new.status();
    assert!(
        status.contains("\"import\":\"none\"") && status.contains("\"total_calls\":2,"),
        "{status}"
    );
    new.stop();
    // A damaged state of its own still stops the start.
    fs::write(t.path("new/state/state.json"), checkpoint(999, 2, "")).unwrap();
    let out = t
        .rush()
        .args(["--daemon", "--dir"])
        .arg(t.path("new"))
        .arg("--import-state")
        .arg(&source)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn import_after_an_interruption_counts_once() {
    let t = Temp::new("again");
    let source = t.path("old");
    private_folder(&source.join("history"));
    let old = minute() - 1500;
    let row = format!(r#"{{"minute":{old},"lanes":[["client","oldbuild",{{"rush_ext":2}}]]}}"#);
    let file = format!("{}.jsonl", date_of(old));
    fs::write(source.join("history").join(&file), format!("{row}\n")).unwrap();
    let build = r#","build":{"build_id":"oldbuild"},"upgrade":1"#;
    fs::write(source.join("state.json"), checkpoint(1, 2, build)).unwrap();
    // What an interrupted import leaves: a mark, a cut history file, one file
    // that the source no longer has, and no state.json.
    private_folder(&t.path("new/state"));
    let partial = t.path("new/state/history");
    private_folder(&partial);
    fs::write(t.path("new/state/importing"), "").unwrap();
    fs::write(partial.join(&file), &row[..20]).unwrap();
    let gone = old - 1440;
    fs::write(
        partial.join(format!("{}.jsonl", date_of(gone))),
        row.replace(&old.to_string(), &gone.to_string()),
    )
    .unwrap();

    let new = Daemon::importing(&t, &source);
    assert!(new.status().contains("\"import\":\"ok\""));
    assert!(new.status().contains("\"history_skipped\":0"));
    let history = new.rpc(r#"{"op":"history","minutes":10080}"#);
    assert!(
        history.contains("\"rush_ext\":2") && !history.contains("\"rush_ext\":4"),
        "{history}"
    );
    // The minutes keep the build that counted them.
    assert!(history.contains("\"daemon\":\"oldbuild\""), "{history}");
    let since_upgrade = new.rpc(r#"{"op":"history","minutes":0}"#);
    assert!(!since_upgrade.contains("oldbuild"), "{since_upgrade}");
    assert!(!t.path("new/state/importing").exists());
}

#[test]
fn import_option_errors_and_state_dir() {
    let t = Temp::new("args");
    let source = old_state(&t);
    let run = |args: &[&std::ffi::OsStr]| -> Output {
        t.rush()
            .args(["--daemon", "--dir"])
            .arg(t.path("new"))
            .args(args)
            .output()
            .unwrap()
    };
    let option: &std::ffi::OsStr = "--import-state".as_ref();
    for args in [
        vec![option],
        vec![option, "".as_ref()],
        vec![option, source.as_ref(), option, source.as_ref()],
    ] {
        let out = run(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("--import-state"));
    }
    assert!(!t.path("new").exists());

    let store = t.path("elsewhere");
    let new = Daemon::start(
        &t,
        &t.path("new"),
        &[
            "--state-dir".as_ref(),
            store.as_ref(),
            option,
            source.as_ref(),
        ],
    );
    assert!(new.status().contains("\"import\":\"ok\""));
    assert!(store.join("state.json").exists());
}

/// `rush stats` of the temporary user, without `--dir`.
fn stats(t: &Temp, args: &[&str]) -> Output {
    t.rush()
        .arg("stats")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// Debug builds only: a release build searches the real `/tmp` folder.
#[cfg(debug_assertions)]
#[test]
fn history_finds_the_first_running_daemon() {
    let t = Temp::new("find");
    let uid = unsafe { libc::geteuid() };
    let start = |sub: &str, build: &str| {
        let d = Daemon::start(&t, &t.path(sub), &[]);
        d.sample(build);
        d
    };
    let mut hangar = start("hg", "hangarbuild");
    let mut dot = start("home/.rusterm/rush", "dotbuild");
    let mut support = start(
        "home/Library/Application Support/rusterm/rush",
        "supportbuild",
    );
    let found = |expected: &str| {
        let out = stats(&t, &["--since", "30m", "--json"]);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(out.status.code(), Some(0), "{expected}: {out:?}");
        for build in ["ownbuild", "supportbuild", "dotbuild", "hangarbuild"] {
            assert_eq!(
                text.contains(build),
                build == expected,
                "{expected}: {text}"
            );
        }
    };
    found("supportbuild");
    let mut own = start(&format!("rush-{uid}"), "ownbuild");
    found("ownbuild");
    own.stop();
    found("supportbuild");

    // --clear-history and --reset never look for another daemon.
    assert_eq!(stats(&t, &["--clear-history"]).status.code(), Some(1));
    let _ = stats(&t, &["--reset"]);
    assert!(support.status().contains("\"total_calls\":1,"));
    assert!(support.rpc(r#"{"op":"history"}"#).contains("supportbuild"));

    // A socket that a crash left behind is not a running daemon.
    support.kill();
    found("dotbuild");
    dot.stop();
    found("hangarbuild");
    hangar.stop();
}

/// The session in the telemetry of one `rush -c true`.
fn telemetry_session(t: &Temp, vars: &[(&str, &str)]) -> String {
    let d = Daemon::start(t, &t.path("new"), &[]);
    let status = t
        .rush()
        .env("RUSH_DAEMON_DIR", &d.dir)
        .envs(vars.iter().copied())
        .args(["-c", "true"])
        .status()
        .unwrap();
    assert!(status.success());
    d.wait_status("\"total_calls\":1,");
    let status = d.status();
    let sessions = status.split("\"sessions\":[{\"id\":\"").nth(1).unwrap();
    let id = sessions.split('"').next().unwrap().to_string();
    drop(d);
    fs::remove_dir_all(t.path("new")).unwrap();
    id
}

#[test]
fn telemetry_session_follows_the_selected_set() {
    let t = Temp::new("sid");
    const NS: (&str, &str) = ("RUSTERM_SESSION_ID", "7");
    const NK: (&str, &str) = ("RUSTERM_SOCKET", "/tmp/new.sock");
    const OS: (&str, &str) = ("HANGAR_SESSION_ID", "3");
    const OK: (&str, &str) = ("HANGAR_SOCKET", "/tmp/old.sock");
    let cases: [(&[(&str, &str)], &str); 11] = [
        (&[NS, NK], "7"),
        (&[OS, OK], "3"),
        (&[NS, NK, OS, OK], "7"),
        (&[NS, OS, OK], "3"),
        (&[NK, OS, OK], "3"),
        (&[("RUSTERM_SESSION_ID", ""), NK, OS], "3"),
        (&[NS, ("RUSTERM_SOCKET", ""), OS], "3"),
        (&[OS], "3"),
        (&[NS], "0"),
        (&[("RUSTERM_SESSION_ID", "tab-a"), NK, OS, OK], "tab-a"),
        (&[], "0"),
    ];
    for (vars, expected) in cases {
        assert_eq!(telemetry_session(&t, vars), expected, "{vars:?}");
    }
}

/// The messages between this build and a v0.7.0 build keep their fields. A
/// v0.7.0 daemon reads these keys of the telemetry, and a v0.7.0 client reads
/// these keys of the status.
#[test]
fn wire_format_of_v0_7_0_is_kept() {
    let t = Temp::new("wire");
    let fake = t.path("fake");
    private_folder(&fake);
    let socket = UnixDatagram::bind(fake.join("telem.sock")).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    assert!(t
        .rush()
        .env("RUSH_DAEMON_DIR", &fake)
        .env("RUSTERM_SESSION_ID", "7")
        .env("RUSTERM_SOCKET", "/tmp/new.sock")
        .args(["-c", "true"])
        .status()
        .unwrap()
        .success());
    let mut buffer = [0u8; 4096];
    let n = socket.recv(&mut buffer).unwrap();
    let start = String::from_utf8_lossy(&buffer[..n]).into_owned();
    for wanted in [
        "\"ev\":\"start\"",
        "\"pid\":",
        "\"sid\":\"7\"",
        "\"route\":",
        "\"build\":",
    ] {
        assert!(start.contains(wanted), "no {wanted} in {start}");
    }

    let source = old_state(&t);
    let keys = |status: &str| -> Vec<String> {
        let parts: Vec<&str> = status.split("\":").collect();
        let mut keys: Vec<String> = parts[..parts.len() - 1]
            .iter()
            .map(|p| p.rsplit('"').next().unwrap().to_string())
            .collect();
        keys.sort();
        keys.dedup();
        keys
    };
    let plain = Daemon::start(&t, &t.path("plain"), &[]);
    let without = keys(&plain.status());
    assert!(!without.contains(&"import".to_string()));
    let mut with = keys(&Daemon::importing(&t, &source).status());
    let at = with.iter().position(|k| k == "import").expect("import");
    with.remove(at);
    for key in &without {
        assert!(with.contains(key) || key == "id", "lost {key}");
    }
}

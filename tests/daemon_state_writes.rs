//! Issue 351: how often `rush --daemon` writes its state, what survives a failed write or
//! a kill, and the limit of command forms. Every daemon here has its own temporary folders.
#![cfg(target_os = "macos")]

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_rush");

/// What the daemon does with a file over `RLIMIT_FSIZE`.
#[derive(Clone, Copy)]
enum Limit {
    /// The write fails, as on a full disk.
    Fails(u64),
    /// `SIGXFSZ` ends the daemon in the middle of the write.
    Kills(u64),
}

struct Daemon {
    dir: PathBuf,
    child: Option<Child>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Daemon {
    fn new(name: &str) -> Self {
        // The path of a socket must be short.
        let dir = PathBuf::from(format!("/tmp/rsw-{}-{name}", std::process::id()));
        let mut private = fs::DirBuilder::new();
        private.mode(0o700);
        private.create(&dir).unwrap();
        private.create(dir.join("store")).unwrap();
        Daemon { dir, child: None }
    }

    fn command(&self, args: &[&str]) -> std::process::Command {
        let mut cmd = common::command(BIN);
        cmd.args(["--daemon", "--dir"])
            .arg(&self.dir)
            .arg("--state-dir")
            .arg(self.dir.join("store"))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }

    fn start(&mut self) {
        self.child = Some(self.command(&[]).spawn().unwrap());
        self.wait_ready();
    }

    fn start_limited(&mut self, limit: Limit) {
        let (bytes, fails) = match limit {
            Limit::Fails(n) => (n, true),
            Limit::Kills(n) => (n, false),
        };
        let mut cmd = self.command(&[]);
        unsafe {
            cmd.pre_exec(move || {
                let limit = libc::rlimit {
                    rlim_cur: bytes,
                    rlim_max: bytes,
                };
                libc::setrlimit(libc::RLIMIT_FSIZE, &limit);
                let action = if fails { libc::SIG_IGN } else { libc::SIG_DFL };
                libc::signal(libc::SIGXFSZ, action);
                Ok(())
            });
        }
        self.child = Some(cmd.spawn().unwrap());
    }

    fn wait_ready(&mut self) {
        let pid = format!("\"daemon_pid\":{},", self.child.as_ref().unwrap().id());
        until("a reply of the daemon", || {
            self.try_rpc(r#"{"op":"status"}"#)
                .is_some_and(|r| r.contains(&pid))
        });
    }

    fn try_rpc(&self, request: &str) -> Option<String> {
        let mut stream = UnixStream::connect(self.dir.join("rpc.sock")).ok()?;
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        writeln!(stream, "{request}").ok()?;
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).ok()?;
        Some(reply)
    }

    fn rpc(&self, request: &str) -> String {
        self.try_rpc(request).expect("a reply of the daemon")
    }

    fn send(&self, event: &str) {
        UnixDatagram::unbound()
            .unwrap()
            .send_to(event.as_bytes(), self.dir.join("telem.sock"))
            .unwrap();
    }

    /// One finished command, and the wait until the daemon counted it as number `calls`.
    fn call(&self, form: &str, calls: u64) {
        self.send(&format!(
            r#"{{"ev":"start","pid":12345,"route":"rush_ext","form":"{form}"}}"#
        ));
        self.send(r#"{"ev":"end","pid":12345,"cpu_us":10}"#);
        let wanted = total(calls);
        until(&wanted, || self.rpc(r#"{"op":"status"}"#).contains(&wanted));
    }

    fn file(&self, name: &str) -> String {
        fs::read_to_string(self.dir.join(name)).unwrap_or_default()
    }

    fn saved(&self, calls: u64) -> bool {
        self.file("store/state.json").contains(&total(calls))
    }

    fn signal(&mut self, signal: libc::c_int) -> ExitStatus {
        let mut child = self.child.take().unwrap();
        assert_eq!(unsafe { libc::kill(child.id() as _, signal) }, 0);
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status;
            }
            if Instant::now() > end {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the daemon did not stop");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn stop(&mut self) {
        assert!(self.signal(libc::SIGTERM).success());
    }

    fn switches(&self) -> i64 {
        let pid = self.child.as_ref().unwrap().id() as libc::c_int;
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTASKINFO,
                0,
                (&mut info as *mut libc::proc_taskinfo).cast(),
                size,
            )
        };
        assert_eq!(read, size);
        info.pti_csw as i64
    }
}

fn total(calls: u64) -> String {
    format!("\"total_calls\":{calls},")
}

fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < end, "no {what} in time");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Longer than the delay of a scheduled write.
fn pause() {
    std::thread::sleep(Duration::from_secs(4));
}

fn inode(path: PathBuf) -> u64 {
    fs::metadata(path).unwrap().ino()
}

/// A schema 1 checkpoint with `forms` forms. Form `i` has `i + 1` calls.
fn checkpoint(forms: u64) -> String {
    let rows: Vec<String> = (0..forms)
        .map(|i| {
            format!(
                r#"{{"form":"f{i}","count":{n},"route":"{route}","total_cpu_us":{i},"total_wall_us":{i},"max_wall_us":{i}}}"#,
                n = i + 1,
                route = if i % 2 == 0 { "rush_ext" } else { "rush_inproc" },
            )
        })
        .collect();
    let calls: u64 = (1..=forms).sum();
    format!(
        r#"{{"schema":1,"total_calls":{calls},"total_cpu_us":0,"total_wall_us":0,"estimated_saved_cpu_us":0,"gate_limit":4,"total_gate_wait_us":0,"rush_ext_calls":{calls},"rush_daemon_calls":0,"rush_inproc_calls":0,"blocked_calls":0,"fallback_zsh_calls":0,"fallback_sh_calls":0,"fallback_bash_calls":0,"top_forms":[{rows}]}}"#,
        rows = rows.join(",")
    )
}

/// The value of each `key` in the rows of `top_forms`.
fn column(state: &str, key: &str) -> Vec<u64> {
    let rows = state.split("\"top_forms\":[").nth(1).unwrap();
    let rows = rows.split(']').next().unwrap();
    rows.split(&format!("\"{key}\":"))
        .skip(1)
        .map(|r| {
            r.split(|c: char| !c.is_ascii_digit())
                .next()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect()
}

#[test]
fn a_second_change_waits_but_a_stop_writes_it() {
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let mut d = Daemon::new(&format!("interval{signal}"));
        d.start();
        d.call("a", 1);
        until("the first change in state.json", || d.saved(1));
        d.call("b", 2);
        until("the change in stats.json", || {
            d.file("stats.json").contains(&total(2))
        });
        pause();
        assert!(d.saved(1), "the full state was written again at once");
        assert!(d.signal(signal).success());
        assert!(d.saved(2));
        d.start();
        assert!(d.rpc(r#"{"op":"status"}"#).contains(&total(2)));
    }
}

#[test]
fn a_kill_keeps_the_last_checkpoint() {
    let mut d = Daemon::new("kill");
    d.start();
    d.call("a", 1);
    until("state.json", || d.saved(1));
    d.call("b", 2);
    d.signal(libc::SIGKILL);
    d.start();
    let status = d.rpc(r#"{"op":"status"}"#);
    assert!(
        status.contains(&total(1)) || status.contains(&total(2)),
        "{status}"
    );
}

#[test]
fn a_handoff_writes_the_full_state() {
    let mut d = Daemon::new("handoff");
    d.start();
    d.call("a", 1);
    until("state.json", || d.saved(1));
    d.call("b", 2);
    std::thread::sleep(Duration::from_millis(10_200));
    assert!(d.saved(1), "the full state was written again at once");
    assert!(d.rpc(r#"{"op":"prepare_upgrade"}"#).contains("\"ok\":true"));
    assert!(d.saved(2));
    // Nothing wakes the daemon here: the end of the preparation is its own deadline.
    std::thread::sleep(Duration::from_millis(11_000));
    assert!(!d.dir.join("upgrading").exists());
    assert!(d.rpc(r#"{"op":"prepare_upgrade"}"#).contains("\"ok\":true"));
    let pid = d.child.as_ref().unwrap().id();
    assert!(d
        .rpc(&format!(r#"{{"op":"shutdown_for_upgrade","pid":{pid}}}"#))
        .contains("\"ok\":true"));
    until("the end of the daemon", || {
        d.child.as_mut().unwrap().try_wait().unwrap().is_some()
    });
    d.start();
    assert!(d.rpc(r#"{"op":"status"}"#).contains(&total(2)));
}

#[test]
fn a_released_gate_no_longer_stops_a_handover() {
    let mut d = Daemon::new("gate");
    d.start();
    let mut held = UnixStream::connect(d.dir.join("rpc.sock")).unwrap();
    writeln!(held, r#"{{"op":"gate_acquire"}}"#).unwrap();
    let mut reply = String::new();
    BufReader::new(&held).read_line(&mut reply).unwrap();
    assert!(reply.contains("\"ok\":true"), "{reply}");
    assert!(d.rpc(r#"{"op":"prepare_upgrade"}"#).contains("busy"));
    drop(held);
    until("the release", || {
        d.rpc(r#"{"op":"status"}"#).contains("\"gate_active\":0")
    });
    assert!(d.rpc(r#"{"op":"prepare_upgrade"}"#).contains("\"ok\":true"));
}

#[test]
fn a_dead_process_and_a_candidate_end_without_a_message() {
    let mut d = Daemon::new("deadline");
    d.start();
    d.send(r#"{"ev":"start","pid":999999,"route":"rush_ext"}"#);
    until("the reaped command", || {
        d.rpc(r#"{"op":"status"}"#).contains(&total(1))
    });
    d.stop();
    d.child = Some(d.command(&["--candidate"]).spawn().unwrap());
    let started = Instant::now();
    loop {
        if d.child.as_mut().unwrap().try_wait().unwrap().is_some() {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(started.elapsed() >= Duration::from_secs(9));
}

#[test]
fn an_idle_daemon_sleeps_and_writes_nothing() {
    let mut d = Daemon::new("idle");
    d.start();
    d.call("a", 1);
    until("state.json", || d.saved(1));
    pause();
    // The daemon wakes once at the start of each minute. That is not what is counted here,
    // so the four seconds must not reach the next minute.
    let second = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        % 60;
    if second >= 50 {
        std::thread::sleep(Duration::from_secs(62 - second));
    }
    let files = ["store/state.json", "stats.json"];
    let before = files.map(|f| inode(d.dir.join(f)));
    let switches = d.switches();
    pause();
    let woken = d.switches() - switches;
    assert_eq!(files.map(|f| inode(d.dir.join(f))), before);
    // Four waits a second are 16.
    assert!(woken <= 6, "{woken} context switches in four seconds");
}

#[test]
fn the_backup_is_the_file_before_not_a_new_copy() {
    let mut d = Daemon::new("backup");
    d.start();
    d.call("a", 1);
    until("state.json", || d.saved(1));
    let first = inode(d.dir.join("store/state.json"));
    d.call("b", 2);
    d.stop();
    assert_eq!(inode(d.dir.join("store/state.previous.json")), first);
    assert!(d.file("store/state.previous.json").contains(&total(1)));
    assert!(d.saved(2));
}

#[test]
fn a_damaged_file_leaves_the_other_one() {
    let mut d = Daemon::new("damage");
    d.start();
    d.call("a", 1);
    d.stop();
    // The first write of this start leaves the same state in both files.
    d.start();
    d.stop();
    let state = d.dir.join("store/state.json");
    let backup = d.dir.join("store/state.previous.json");
    // A new file each time: the two names can be one file.
    let damage = |path: &PathBuf| {
        fs::remove_file(path).unwrap();
        fs::write(path, "{\"schema\":1,").unwrap();
    };
    for bad in [&state, &backup] {
        damage(bad);
        // A write that was cut off stays under its temporary name.
        fs::write(d.dir.join("store/state.tmp.1"), "{\"sch").unwrap();
        d.start();
        assert!(d.rpc(r#"{"op":"status"}"#).contains(&total(1)));
        d.stop();
    }
    damage(&state);
    damage(&backup);
    let end = d.command(&[]).status().unwrap();
    assert!(!end.success());
}

#[test]
fn a_failed_write_and_a_cut_write_keep_the_state() {
    let mut d = Daemon::new("full");
    let old = checkpoint(900);
    let calls: u64 = (1..=900).sum();
    fs::write(d.dir.join("store/state.json"), &old).unwrap();
    let older = checkpoint(899);
    let backup = d.dir.join("store/state.previous.json");
    fs::write(&backup, &older).unwrap();

    // The state is about 100 kB: no full write can end.
    d.start_limited(Limit::Fails(30_000));
    d.wait_ready();
    assert!(d.rpc(r#"{"op":"status"}"#).contains("\"state_ok\":false"));
    assert_eq!(d.file("store/state.json"), old);
    assert_eq!(d.file("store/state.previous.json"), older);
    d.signal(libc::SIGKILL);

    d.start_limited(Limit::Kills(30_000));
    until("the end by SIGXFSZ", || {
        d.child.as_mut().unwrap().try_wait().unwrap().is_some()
    });
    let status = d.child.take().unwrap().wait().unwrap();
    assert_eq!(status.signal(), Some(libc::SIGXFSZ));
    assert_eq!(d.file("store/state.json"), old);

    d.start();
    assert!(d.rpc(r#"{"op":"status"}"#).contains(&total(calls)));
    d.stop();
    assert!(d.saved(calls));
}

/// A new file each time costs the file system many times the size of `stats.json`, so
/// two files take turns. A reader that holds the file over one write still gets one whole
/// copy.
#[test]
fn stats_json_takes_turns_between_two_files() {
    let mut d = Daemon::new("turns");
    d.start();
    let stats = d.dir.join("stats.json");
    let written = |calls: u64| {
        d.call("a", calls);
        until("the change in stats.json", || {
            d.file("stats.json").contains(&total(calls))
        });
        inode(stats.clone())
    };
    let first = written(1);
    let mut reader = fs::File::open(&stats).unwrap();
    let second = written(2);
    let mut old = String::new();
    std::io::Read::read_to_string(&mut reader, &mut old).unwrap();
    assert!(old.contains(&total(1)) && old.ends_with("}\n"), "{old}");
    assert_ne!(first, second);
    assert_eq!(written(3), first);
    assert_eq!(written(4), second);
}

/// While it runs, the daemon writes the rows that `rush stats` prints. The copy that is
/// left after a stop has what `status` returns.
#[test]
fn the_copy_of_a_running_daemon_is_short() {
    let mut d = Daemon::new("short");
    fs::write(d.dir.join("store/state.json"), checkpoint(30)).unwrap();
    d.start();
    let rows = |d: &Daemon| column(&d.file("stats.json"), "count").len();
    let calls: u64 = (1..=30).sum();
    d.call("a", calls + 1);
    until("state.json", || d.saved(calls + 1));
    d.call("b", calls + 2);
    until("the change in stats.json", || {
        d.file("stats.json").contains(&total(calls + 2))
    });
    assert_eq!(rows(&d), 10);
    d.stop();
    assert_eq!(rows(&d), 32);
}

#[test]
fn a_backup_that_cannot_change_leaves_no_temporary_file() {
    let mut d = Daemon::new("leftover");
    d.start();
    d.call("a", 1);
    until("state.json", || d.saved(1));
    let backup = d.dir.join("store/state.previous.json");
    let _ = fs::remove_file(&backup);
    fs::create_dir_all(backup.join("full")).unwrap();
    d.call("b", 2);
    d.stop();
    let left: Vec<String> = fs::read_dir(d.dir.join("store"))
        .unwrap()
        .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("tmp") || name.contains("link"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// `stats.json` is not synced, so a power loss can damage it. Without a checkpoint it
/// must not stop every start. The copy of an older rush, which has no `stats.next`, does.
#[test]
fn a_damaged_copy_does_not_stop_the_start() {
    let mut d = Daemon::new("copy");
    d.start();
    d.call("a", 1);
    until("stats.next", || d.dir.join("stats.next").exists());
    d.stop();
    fs::remove_dir_all(d.dir.join("store")).unwrap();
    fs::write(d.dir.join("stats.json"), "{\"ok\":").unwrap();
    d.start();
    d.stop();
    fs::remove_dir_all(d.dir.join("store")).unwrap();
    fs::remove_file(d.dir.join("stats.next")).unwrap();
    fs::write(d.dir.join("stats.json"), "{\"ok\":").unwrap();
    assert!(!d.command(&[]).status().unwrap().success());
}

#[test]
fn a_failed_stats_write_is_tried_again() {
    let mut d = Daemon::new("stats");
    d.start();
    d.call("a", 1);
    until("state.json", || d.saved(1));
    // Nothing can be renamed onto a folder.
    let stats = d.dir.join("stats.json");
    // The daemon writes stats.json after state.json, so it can bring the file back.
    until("a folder", || {
        let _ = fs::remove_file(&stats);
        fs::create_dir(&stats).is_ok()
    });
    d.call("b", 2);
    pause();
    let checkpoint = inode(d.dir.join("store/state.json"));
    fs::remove_dir(&stats).unwrap();
    pause();
    assert!(d.file("stats.json").contains(&total(2)));
    assert_eq!(inode(d.dir.join("store/state.json")), checkpoint);
}

#[test]
fn an_activated_candidate_says_so_in_stats_json() {
    let mut d = Daemon::new("activate");
    d.child = Some(d.command(&["--candidate"]).spawn().unwrap());
    d.wait_ready();
    let pid = d.child.as_ref().unwrap().id();
    assert!(d
        .rpc(&format!(r#"{{"op":"activate","pid":{pid}}}"#))
        .contains("\"ok\":true"));
    pause();
    assert!(d.file("stats.json").contains("\"candidate\":false"));
}

#[test]
fn too_many_forms_are_merged_and_no_count_is_lost() {
    let mut d = Daemon::new("forms");
    let forms = 5_000;
    fs::write(d.dir.join("store/state.json"), checkpoint(forms)).unwrap();
    let calls: u64 = (1..=forms).sum();
    let sum: u64 = (0..forms).sum();
    let check = |d: &mut Daemon, more: u64| {
        let state = d.file("store/state.json");
        assert!(state.contains("\"schema\":1"));
        let counts = column(&state, "count");
        assert!(counts.len() <= 2_002, "{} rows", counts.len());
        assert_eq!(counts.iter().sum::<u64>(), calls + more);
        assert_eq!(
            column(&state, "total_cpu_us").iter().sum::<u64>(),
            sum + more * 10
        );
        assert_eq!(column(&state, "max_wall_us").len(), counts.len());
        assert!(state.contains("\"form\":\"(other)\""));
        // The most frequent form stays as it was.
        assert!(state.contains(&format!("\"form\":\"f{}\",\"count\":{forms},", forms - 1)));
    };
    d.start();
    d.stop();
    check(&mut d, 0);

    // New forms from telemetry stay under the limit too.
    d.start();
    for i in 0..400 {
        d.call(&format!("new{i}"), calls + i + 1);
    }
    d.stop();
    check(&mut d, 400);
}

fn minute() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 60
}

#[test]
fn a_saved_minute_counts_over_an_older_current_minute() {
    restored_minute("older", 5, 1, 5);
}

/// The clock went back: the checkpoint has more of the minute than the file.
#[test]
fn a_current_minute_with_more_calls_counts_over_the_file() {
    restored_minute("fuller", 2, 7, 7);
}

/// The history after a start with `file` calls of one minute in its file and `open` calls
/// of it in the checkpoint.
fn restored_minute(name: &str, file: u64, open: u64, wanted: u64) {
    let mut d = Daemon::new(name);
    let m = minute() - 3;
    let lanes = |n: u64| format!(r#"{{"minute":{m},"lanes":[["c","d",{{"rush_ext":{n}}}]]}}"#);
    let day = {
        let secs = (m * 60) as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::gmtime_r(&secs, &mut tm) };
        format!(
            "{:04}-{:02}-{:02}.jsonl",
            1900 + tm.tm_year,
            tm.tm_mon + 1,
            tm.tm_mday
        )
    };
    fs::DirBuilder::new()
        .mode(0o700)
        .create(d.dir.join("store/history"))
        .unwrap();
    fs::write(d.dir.join("store/history").join(day), lanes(file) + "\n").unwrap();
    let state = checkpoint(1).replace(
        "\"schema\":1,",
        &format!("\"schema\":1,\"current\":{},", lanes(open)),
    );
    fs::write(d.dir.join("store/state.json"), state).unwrap();
    d.start();
    let history = d.rpc(r#"{"op":"history","minutes":30}"#);
    let current = history.split("\"previous\":").next().unwrap();
    assert!(
        current.contains(&format!("\"rush_ext\":{wanted},")),
        "{current}"
    );
}

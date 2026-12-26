//! A signal while native git holds a lock (issue 197). rush stops after it has taken the lock
//! (`RUSH_TEST_LOCK_PAUSE`), the test sends the signal, and then lets rush go on.

mod common;

use std::fs;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::fork::no_other_descriptors;
use common::stuck::{self, Watch, MOST};
use common::RUSH;

const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A repository `repo` with one commit and one file `new` that is not added, and the folder
/// `pause` of the test hook.
struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Repo {
    fn new() -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("rush-git-lock-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        for dir in ["home", "pause", "repo"] {
            fs::create_dir_all(path.join(dir)).unwrap();
        }
        let repo = Repo(fs::canonicalize(&path).unwrap());
        repo.git(&["init", "-q", "-b", "main"]);
        fs::write(repo.work().join("old"), "old\n").unwrap();
        repo.git(&["add", "old"]);
        repo.git(&["commit", "-q", "-m", "one"]);
        fs::write(repo.work().join("new"), "new\n").unwrap();
        repo
    }

    fn work(&self) -> PathBuf {
        self.0.join("repo")
    }

    fn pause(&self) -> PathBuf {
        self.0.join("pause")
    }

    fn command(&self, program: &str) -> std::process::Command {
        let mut cmd = common::command(program);
        cmd.current_dir(self.work())
            .env_remove("RUSH_EXTERNAL")
            .env("LC_ALL", "C")
            .env("HOME", self.0.join("home"))
            .env("XDG_CONFIG_HOME", "")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Rush Test")
            .env("GIT_AUTHOR_EMAIL", "test@rush.local")
            .env("GIT_COMMITTER_NAME", "Rush Test")
            .env("GIT_COMMITTER_EMAIL", "test@rush.local");
        // the tests run in threads, and a child that stays would hold `spawn` of another one
        no_other_descriptors(&mut cmd);
        cmd
    }

    /// Runs real git, which must succeed.
    fn git(&self, args: &[&str]) -> Output {
        let out = self.command("git").args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    /// Starts `rush -c script` and waits until it has the lock. The result has the path of
    /// the lock.
    fn start(&self, script: &str) -> (Child, PathBuf) {
        self.start_as(&["-c", script])
    }

    /// The same, with other arguments of rush.
    fn start_as(&self, args: &[&str]) -> (Child, PathBuf) {
        self.start_with(args, "/bin/zsh")
    }

    fn start_with(&self, args: &[&str], shell: &str) -> (Child, PathBuf) {
        let script = args[args.len() - 1];
        let mut cmd = self.command(RUSH);
        cmd.args(args)
            .env("SHELL", shell)
            .env("RUSH_TEST_LOCK_PAUSE", self.pause())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // what runs the tests may ignore a signal, and rush would inherit that
        unsafe {
            cmd.pre_exec(|| {
                for signal in SIGNALS {
                    libc::signal(signal, libc::SIG_DFL);
                }
                Ok(())
            });
        }
        let child = cmd.spawn().unwrap();
        self.wait_for_lock(child, script, Duration::from_secs(30))
            .unwrap_or_else(|report| panic!("{report}"))
    }

    /// Waits until rush has the lock. The error says why it did not get there.
    fn wait_for_lock(
        &self,
        mut child: Child,
        script: &str,
        limit: Duration,
    ) -> Result<(Child, PathBuf), String> {
        let ready = self.pause().join("ready");
        let end = Instant::now() + limit;
        loop {
            // the file is complete when the lock that it names is there
            if let Ok(lock) = fs::read_to_string(&ready) {
                if Path::new(&lock).exists() {
                    return Ok((child, PathBuf::from(lock)));
                }
            }
            if let Some(status) = child.try_wait().unwrap() {
                return Err(format!("{script}: rush ended without a lock: {status}"));
            }
            if Instant::now() >= end {
                return Err(format!("{script}: no lock\n{}", self.stuck(child)));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Where a rush that did not reach its lock is. Ends it and what it started.
    fn stuck(&self, child: Child) -> String {
        let pid = child.id().to_string();
        let started: Vec<libc::pid_t> = stuck::said("/usr/bin/pgrep", &["-P", &pid])
            .lines()
            .filter_map(|line| line.parse().ok())
            .collect();
        let mut pids = pid.clone();
        for other in &started {
            pids.push_str(&format!(",{other}"));
        }
        let read = |name| fs::read_to_string(self.pause().join(name)).unwrap_or_default();
        let mut report = format!(
            "at: {}\nready: {}\nlocks: {:?}\n",
            read("at"),
            read("ready"),
            self.locks()
        );
        let shown: Vec<String> = pids.split(',').map(String::from).collect();
        stuck::report(
            "pid,ppid,stat,time,wchan,command",
            &shown,
            std::slice::from_ref(&pid),
            stuck::sampler(),
            stuck::LIMIT,
            &mut |text| report.push_str(text),
        );
        // those first: they hold the pipes of rush
        for other in started {
            unsafe { libc::kill(other, libc::SIGKILL) };
        }
        let mut child = child;
        let _ = child.kill();
        match child.wait_with_output() {
            Ok(out) => report.push_str(&format!(
                "stdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )),
            Err(e) => report.push_str(&format!("wait: {e}")),
        }
        report
    }

    /// Sends the signal and lets rush go on.
    fn signal(&self, child: &Child, signal: libc::c_int) {
        assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, signal) }, 0);
        fs::write(self.pause().join("go"), "").unwrap();
    }

    fn locks(&self) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.to_string_lossy().ends_with(".lock") {
                    out.push(path);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.work().join(".git"), &mut out);
        out
    }

    /// The same, after `git add new` went through.
    fn assert_usable_after_add(&self) {
        assert_eq!(self.locks(), Vec::<PathBuf>::new());
        self.git(&["fsck"]);
        self.git(&["commit", "-q", "-m", "two"]);
    }

    /// No lock is left, and real git can use the repository.
    fn assert_usable(&self) {
        assert_eq!(self.locks(), Vec::<PathBuf>::new());
        self.git(&["fsck"]);
        self.git(&["add", "new"]);
        self.git(&["commit", "-q", "-m", "two"]);
    }
}

/// Ends the tests and names the command when it does not end.
fn watch(script: &str, signal: libc::c_int) -> Watch {
    Watch::new(format!("{script}, signal {signal}"), MOST)
}

fn assert_killed(status: ExitStatus, signal: libc::c_int) {
    assert_eq!(status.signal(), Some(signal), "{status}");
}

#[test]
fn a_signal_during_add_leaves_no_lock() {
    for signal in SIGNALS {
        let _watch = watch("git add new", signal);
        let repo = Repo::new();
        let (mut child, lock) = repo.start("git add new");
        assert_eq!(lock, repo.work().join(".git/index.lock"));
        repo.signal(&child, signal);
        assert_killed(child.wait().unwrap(), signal);
        // rush ended during the command
        let staged = repo.git(&["diff", "--cached", "--name-only"]);
        assert_eq!(staged.stdout, b"");
        repo.assert_usable();
    }
}

/// Issue 215: the agent mode has its own handler for SIGHUP, which ends rush as zsh ends.
/// With the rules of bash (issue 288) the signal ends rush, as it ends bash.
#[test]
fn a_signal_in_the_agent_mode_leaves_no_lock() {
    for (shell, signal) in ["/bin/zsh", "/bin/bash"]
        .into_iter()
        .flat_map(|shell| SIGNALS.into_iter().map(move |signal| (shell, signal)))
    {
        let _watch = watch("git add new in the agent mode", signal);
        let repo = Repo::new();
        let cwd = repo.0.join("cwd");
        let invocation = format!(
            "eval 'git add new' < /dev/null && pwd -P >| {}",
            cwd.display()
        );
        let (mut child, _) = repo.start_with(&["--agent-prefix", &invocation], shell);
        repo.signal(&child, signal);
        let status = child.wait().unwrap();
        if signal == libc::SIGHUP && shell == "/bin/zsh" {
            assert_eq!(status.code(), Some(1), "{status}");
        } else {
            assert_killed(status, signal);
        }
        assert!(!cwd.exists());
        repo.assert_usable();
    }
}

/// `worktree add` takes the index lock of the new worktree, then the lock of its `HEAD` and of
/// the new branch.
#[test]
fn a_signal_during_worktree_add_leaves_no_lock() {
    for (name, path) in [
        ("index.lock", "worktrees/side/index.lock"),
        ("HEAD.lock", "worktrees/side/HEAD.lock"),
        ("side.lock", "refs/heads/side.lock"),
    ] {
        for signal in SIGNALS {
            let _watch = watch(&format!("git worktree add, stops at {name}"), signal);
            let repo = Repo::new();
            fs::write(repo.pause().join("at"), name).unwrap();
            let (mut child, lock) = repo.start("git worktree add -q -b side ../side");
            assert_eq!(lock, repo.work().join(".git").join(path));
            repo.signal(&child, signal);
            assert_killed(child.wait().unwrap(), signal);
            repo.assert_usable();
        }
    }
}

/// `status` holds the signals back while it writes the index (issue 204).
#[test]
fn a_signal_during_the_index_refresh_of_status_leaves_no_lock() {
    for signal in SIGNALS {
        let _watch = watch("git status --porcelain", signal);
        let repo = Repo::new();
        let old = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let file = fs::File::options()
            .write(true)
            .open(repo.work().join("old"))
            .unwrap();
        file.set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();
        // the change time must be in a past second, or the index is not written
        std::thread::sleep(Duration::from_millis(1100));
        let (mut child, _) = repo.start("git status --porcelain");
        repo.signal(&child, signal);
        assert_killed(child.wait().unwrap(), signal);
        repo.assert_usable();
    }
}

#[test]
fn a_lock_of_another_process_is_not_removed() {
    for signal in SIGNALS {
        let _watch = watch("git add new with a lock of another process", signal);
        let repo = Repo::new();
        let (mut child, lock) = repo.start("git add new");
        // somebody removed the lock of rush, and another process took one
        fs::remove_file(&lock).unwrap();
        fs::write(&lock, "theirs").unwrap();
        repo.signal(&child, signal);
        assert_killed(child.wait().unwrap(), signal);
        assert_eq!(fs::read_to_string(&lock).unwrap(), "theirs");
    }
}

/// The signal does not end rush here, so the command goes on and keeps its lock.
#[test]
fn an_ignored_or_trapped_signal_stays_that_way() {
    for (signal, name) in SIGNALS.into_iter().zip(["TERM", "INT", "HUP"]) {
        for (action, printed) in [("", ""), ("echo got", "got\n")] {
            let repo = Repo::new();
            let script = format!("trap '{action}' {name}; git add new; echo $?");
            let _watch = watch(&script, signal);
            let (child, lock) = repo.start(&script);
            assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, signal) }, 0);
            std::thread::sleep(Duration::from_millis(20));
            assert!(lock.exists(), "{script}");
            fs::write(repo.pause().join("go"), "").unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "{script}: {}", out.status);
            let stdout = String::from_utf8_lossy(&out.stdout);
            // the trap runs after the command
            assert_eq!(stdout, format!("{printed}0\n"), "{script}");
            assert_eq!(out.stderr, b"", "{script}");
            let staged = repo.git(&["diff", "--cached", "--name-only"]);
            assert_eq!(staged.stdout, b"new\n", "{script}");
            assert_eq!(repo.locks(), Vec::<PathBuf>::new(), "{script}");
        }
    }
}

/// Issue 315: a pause that the test cannot see looked like a command that hangs.
#[test]
fn a_pause_that_cannot_be_announced_is_reported() {
    let _watch = Watch::new("a pause that cannot be announced".into(), MOST);
    let repo = Repo::new();
    fs::create_dir(repo.pause().join("ready")).unwrap();
    let mut child = repo
        .command(RUSH)
        .args(["-c", "git add new"])
        .env("RUSH_TEST_LOCK_PAUSE", repo.pause())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    // a rush that still pauses goes on now, so that none is left
    fs::write(repo.pause().join("go"), "").unwrap();
    let paused = child.try_wait().unwrap().is_none();
    let out = child.wait_with_output().unwrap();
    assert!(!paused, "rush paused");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("RUSH_TEST_LOCK_PAUSE"), "{stderr}");
    assert!(out.status.success(), "{}: {stderr}", out.status);
    repo.assert_usable_after_add();
}

/// Issue 315: a failed wait for the lock says where rush was.
#[test]
fn a_wait_without_a_lock_says_where_rush_was() {
    let _watch = Watch::new("a wait without a lock".into(), MOST);
    let repo = Repo::new();
    fs::write(repo.pause().join("at"), "index.lock").unwrap();
    let child = repo
        .command(RUSH)
        .args(["-c", "echo started >&2; sleep 300; git add new"])
        .env("RUSH_TEST_LOCK_PAUSE", repo.pause())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let start = Instant::now();
    let report = repo
        .wait_for_lock(child, "the script", Duration::from_secs(1))
        .unwrap_err();
    assert!(report.starts_with("the script: no lock"), "{report}");
    for part in ["at: index.lock", "stderr: started", "STAT", "sleep 300"] {
        assert!(report.contains(part), "no `{part}` in {report}");
    }
    // the stack, or why there is none
    let stacks = ["Call graph", "沒有取樣", "sample 沒有結束"];
    assert!(stacks.iter().any(|s| report.contains(s)), "{report}");
    assert!(start.elapsed() < Duration::from_secs(120), "{report}");
    // rush is gone and reaped
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, -1);
}

//! Issue 222: `$(git …)` with one command runs native git where the same command alone
//! would. A script stands in for git in `PATH` and writes each start to a log, so a test
//! sees whether the official git ran, and how often.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{run_in, Out, RUSH};

const GIT: &str = "/usr/bin/git";

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn script(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        // short: the path of the socket of a daemon
        let root = PathBuf::from(format!("/tmp/rgs-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let f = Fixture { root };
        fs::create_dir_all(f.repo().join("sub")).unwrap();
        fs::create_dir(f.root.join("d")).unwrap();
        fs::set_permissions(f.root.join("d"), fs::Permissions::from_mode(0o700)).unwrap();
        // the stand-in: a program in `RUSH_TEST_STANDARD_DIR`, so rush takes it for git
        script(
            &f.root.join("bin/git"),
            &format!("echo \"$*\" >> \"${{0%/*}}/../ran.log\"\nexec {GIT} \"$@\""),
        );
        script(&f.root.join("wrap/git"), "echo \"wrapper $*\"");
        fs::write(f.repo().join("a.txt"), "a\n").unwrap();
        fs::write(f.repo().join("sub/b.txt"), "b\n").unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "."],
            &["commit", "-q", "-m", "one"],
        ] {
            f.git(args);
        }
        fs::write(f.repo().join("a.txt"), "changed\n").unwrap();
        f
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn vars(&self) -> Vec<(&'static str, String)> {
        let root = self.root.display();
        vec![
            ("PATH", format!("{root}/bin:/usr/bin:/bin")),
            ("RUSH_TEST_STANDARD_DIR", format!("{root}/bin")),
            ("RUSH_DAEMON_DIR", format!("{root}/d")),
            ("GIT_CONFIG_GLOBAL", "/dev/null".into()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_AUTHOR_NAME", "t".into()),
            ("GIT_AUTHOR_EMAIL", "t@t.invalid".into()),
            ("GIT_COMMITTER_NAME", "t".into()),
            ("GIT_COMMITTER_EMAIL", "t@t.invalid".into()),
        ]
    }

    fn run(&self, program: &str, args: &[&str], more: &[(&str, &str)]) -> Out {
        let vars = self.vars();
        let mut all: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
        all.extend_from_slice(more);
        run_in(&self.repo(), program, args, None, &all)
    }

    fn git(&self, args: &[&str]) {
        let out = self.run(GIT, args, &[]);
        assert_eq!(out.code, 0, "{args:?}: {}", out.stderr);
    }

    fn rush(&self, command: &str, more: &[(&str, &str)]) -> Out {
        let _ = fs::remove_file(self.root.join("ran.log"));
        self.run(RUSH, &["-c", command], more)
    }

    /// The starts of the official git since the last `rush`.
    fn ran(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("ran.log"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    /// Native git runs `command`, with the same result as with the official git.
    fn native(&self, command: &str) -> Out {
        let want = self.rush(command, &[("RUSH_EXTERNAL", "1")]);
        assert!(!self.ran().is_empty(), "no comparison: {command}");
        let got = self.rush(command, &[]);
        assert_eq!(self.ran(), [""; 0], "the official git ran: {command}");
        same(&got, &want, command);
        got
    }

    /// The `command reason` of each command that rush reports as left to git.
    fn reasons(&self, command: &str) -> Vec<String> {
        let path = self.root.join("d/telem.sock");
        let _ = fs::remove_file(&path);
        let socket = UnixDatagram::bind(&path).unwrap();
        socket.set_nonblocking(true).unwrap();
        self.rush(command, &[]);
        let mut list = Vec::new();
        let mut buf = [0; 4096];
        while let Ok(n) = socket.recv(&mut buf) {
            let packet = String::from_utf8_lossy(&buf[..n]).into_owned();
            if packet.contains("\"ev\":\"git\"") {
                let value = |key: &str| {
                    let rest = packet.split(&format!("\"{key}\":\"")).nth(1).unwrap();
                    rest.split('"').next().unwrap().to_string()
                };
                list.push(format!("{} {}", value("command"), value("reason")));
            }
        }
        list
    }
}

fn same(got: &Out, want: &Out, command: &str) {
    assert_eq!(
        (&got.stdout, &got.stderr, got.code),
        (&want.stdout, &want.stderr, want.code),
        "{command}"
    );
}

#[test]
fn the_common_forms_run_native_git() {
    let f = Fixture::new();
    for command in [
        "x=$(git rev-parse HEAD); echo \"$? [$x]\"",
        "x=\"$(git branch --show-current)\"; echo \"$? [$x]\"",
        "x=`git rev-parse --short HEAD`; echo \"$? [$x]\"",
        "x=$(command git rev-parse HEAD); echo \"$? [$x]\"",
        "echo \"$(git rev-parse HEAD)\" \"$(git branch --show-current)\"",
        "x=$(git -C sub rev-parse --show-toplevel); echo \"$? [$x]\"; pwd",
        "d=sub; x=$(git -C \"$d\" ls-files); echo \"[$x]\"",
        "x=$(git --no-pager log -1 --oneline); echo \"$? [$x]\"",
        "x=$(git diff --name-only); echo \"$? [$x]\"",
        "x=$(GIT_OPTIONAL_LOCKS=0 git status --porcelain); echo \"$? [$x]\"",
        "x=$(git status --porcelain 2>&1); echo \"$? [$x]\"",
        "x=$(git status --porcelain 2>/dev/null); echo \"$? [$x]\"",
        "x=$(git ls-files > ../out); echo \"$? [$x]\"; cat ../out",
        "x=$(git rev-parse --verify -q nope); echo \"$? [$x]\"; true",
        "x=$(git rev-parse HEAD); set -e; y=$(git rev-parse HEAD); echo \"$x $y\"",
        "exec 3>../fd3; x=$(git rev-parse HEAD); echo ok >&3; cat ../fd3",
    ] {
        let out = f.native(command);
        assert_eq!(out.code, 0, "{command}: {}", out.stderr);
    }
    // the path of the program that rush takes over
    let git = f.root.join("bin/git");
    f.native(&format!(
        "x=$({} rev-parse HEAD); echo \"$x\"",
        git.display()
    ));
}

/// More than a pipe holds, on one stream or on both.
#[test]
fn large_output_does_not_block() {
    let f = Fixture::new();
    for i in 0..1500 {
        let name = format!("sub/{i:04}-{}", "n".repeat(80));
        fs::write(f.repo().join(name), "").unwrap();
    }
    f.git(&["add", "sub"]);
    let out = f.native("x=$(git ls-files); echo \"$? ${#x}\"");
    let size: usize = out
        .stdout
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    assert!(size > 100_000, "{size}");
    f.native("x=$(git ls-files 2>&1); echo \"$? ${#x}\"");
    f.native("x=$(git ls-files -z); echo \"$? ${#x}\"; printf %s \"$x\" | od -c | tail -n 3");
    // the trap runs once, in the shell and not in a process that writes the output
    let out = f.native("trap 'echo bye' EXIT; x=$(git ls-files); echo \"${#x}\"");
    assert_eq!(out.stdout.matches("bye").count(), 1, "{}", out.stdout);
}

/// The official git runs once, and the daemon hears of it.
#[test]
fn what_is_left_to_git_runs_once_and_is_counted() {
    let f = Fixture::new();
    for (command, reason) in [
        ("x=$(git stash list); echo \"$? [$x]\"", "stash command"),
        (
            "x=$(git -c a.b=c status --short); echo \"$? [$x]\"",
            "status global-option",
        ),
        ("x=$(git log --graph); echo \"$? [$x]\"", "log arguments"),
        ("x=$(command git stash list); echo $?", "stash command"),
    ] {
        let got = f.rush(command, &[]);
        assert_eq!(f.ran().len(), 1, "{command}: {:?}", f.ran());
        same(&got, &f.rush(command, &[("RUSH_EXTERNAL", "1")]), command);
        assert_eq!(f.reasons(command), [reason], "{command}");
    }
    let out = f.rush("set -e; x=$(git rev-parse --verify -q nope); echo no", &[]);
    assert_eq!((out.stdout.as_str(), out.code), ("", 1), "{}", out.stderr);
}

/// A command that writes runs as before: the official git, once.
#[test]
fn writes_go_to_git() {
    let f = Fixture::new();
    for (command, reason) in [
        ("x=$(git add a.txt); echo $?", "add substitution"),
        (
            "x=$(git push -q . HEAD:refs/heads/pushed 2>&1); echo $?",
            "push substitution",
        ),
        (
            "x=$(git worktree add -q ../wt 2>&1); echo $?",
            "worktree substitution",
        ),
        (
            "x=$(git commit -q --allow-empty -m m); echo $?",
            "commit paused",
        ),
    ] {
        assert_eq!(f.reasons(command), [reason], "{command}");
        assert_eq!(f.ran().len(), 1, "{command}: {:?}", f.ran());
    }
}

#[test]
fn strict_mode_starts_no_git() {
    let f = Fixture::new();
    let strict = [("RUSH_TOOL_STRICT", "1")];
    let out = f.rush("x=$(git rev-parse HEAD); echo \"$? ${#x}\"", &strict);
    assert_eq!(out.stdout, "0 40\n", "{}", out.stderr);
    assert_eq!(f.ran(), [""; 0]);
}

/// Under strict mode, a command in `$( )` does what the same command alone does: a write
/// that native git has runs, and one that it does not have gives 125.
#[test]
fn strict_mode_is_the_same_as_without_the_substitution() {
    let strict = [("RUSH_TOOL_STRICT", "1")];
    for (alone, inside, status) in [
        ("git add a.txt", "x=$(git add a.txt)", "0"),
        ("git add a.txt", "x=$(command git add a.txt)", "0"),
        (
            "git worktree add -q ../wt",
            "x=$(git worktree add -q ../wt)",
            "0",
        ),
        ("git stash list", "x=$(git stash list)", "125"),
    ] {
        // each side changes a repository of its own
        let run = |command: &str| {
            let f = Fixture::new();
            let script = format!("{command}; echo $?; git status --porcelain; echo ../wt/*");
            let out = f.rush(&script, &strict);
            assert_eq!(f.ran(), [""; 0], "{command}");
            out
        };
        let want = run(alone);
        assert!(
            want.stdout.starts_with(&format!("{status}\n")),
            "{alone}: {}{}",
            want.stdout,
            want.stderr
        );
        same(&run(inside), &want, inside);
    }
}

#[test]
fn a_git_of_the_user_still_runs() {
    let f = Fixture::new();
    let wrap = f.root.join("wrap").display().to_string();
    for (command, want) in [
        (
            "git() { echo mine; }; x=$(git rev-parse HEAD); echo \"$x\"".into(),
            "mine\n",
        ),
        (
            format!("x=$(PATH={wrap}:$PATH git rev-parse HEAD); echo \"$x\""),
            "wrapper rev-parse HEAD\n",
        ),
        (
            format!("export PATH={wrap}:$PATH; x=$(git rev-parse HEAD); echo \"$x\""),
            "wrapper rev-parse HEAD\n",
        ),
        (
            format!("export PATH={wrap}:$PATH; x=$(command git status); echo \"$x\""),
            "wrapper status\n",
        ),
    ] as [(String, &str); 4]
    {
        let out = f.rush(&command, &[]);
        assert_eq!(out.stdout, want, "{command}: {}", out.stderr);
        assert_eq!(f.ran(), [""; 0], "{command}");
    }
    // the same without a substitution
    let out = f.rush(&format!("PATH={wrap}:$PATH git rev-parse HEAD"), &[]);
    assert_eq!(out.stdout, "wrapper rev-parse HEAD\n", "{}", out.stderr);
    // `command` skips the function
    let out = f.native("git() { echo mine; }; x=$(command git rev-parse HEAD); echo \"$x\"");
    assert_ne!(out.stdout, "mine\n");
}

#[test]
fn the_guard_denies_the_same_as_without_the_substitution() {
    if !common::zsh::have_zsh() {
        return;
    }
    let f = Fixture::new();
    let snapshot = f.root.join("shell-snapshots/snapshot-zsh-1-r.sh");
    fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
    let path = format!("{}/bin:/usr/bin:/bin", f.root.display());
    fs::write(&snapshot, format!("export PATH='{path}'\n")).unwrap();
    let agent = |script: &str| {
        let _ = fs::remove_file(f.root.join("ran.log"));
        let line = common::zsh::invocation(&snapshot, script, &f.root.join("cwd"));
        f.run(RUSH, &["--agent-prefix", &line], &[])
    };
    let direct = agent("git reset --hard");
    assert_eq!(f.ran(), [""; 0], "{}", direct.stderr);
    assert_ne!(direct.code, 0);
    let got = agent("x=$(git reset --hard)");
    assert_eq!(f.ran(), [""; 0], "{}", got.stderr);
    same(&got, &direct, "x=$(git reset --hard)");
    // the way of the agent runs native git too
    let got = agent("x=$(git rev-parse HEAD); echo \"$? ${#x}\"");
    assert_eq!(got.stdout, "0 40\n", "{}", got.stderr);
    assert_eq!(f.ran(), [""; 0]);
}

/// Ctrl-C and the like end the shell the same way with either git.
#[test]
fn a_signal_ends_the_shell_as_with_the_official_git() {
    let f = Fixture::new();
    for more in [&[][..], &[("RUSH_EXTERNAL", "1")]] {
        let mut command = common::command(RUSH);
        command
            // bounded, so a signal that is lost cannot leave a loop behind
            .args([
                "-c",
                "i=0; while [ $i -lt 3000 ]; do i=$((i+1)); x=$(git rev-parse HEAD); done",
            ])
            .current_dir(f.repo())
            .envs(f.vars())
            .envs(more.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let mut child = command.spawn().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGTERM) };
        let status = child.wait().unwrap();
        assert_eq!(status.signal(), Some(libc::SIGTERM), "{more:?}: {status:?}");
    }
}

/// Runs `command` as `name`, sends SIGHUP after `hangup`, and gives the file `mark`.
fn marked(
    f: &Fixture,
    command: &str,
    more: &[(&str, &str)],
    stderr: Stdio,
    hangup: Option<Duration>,
) -> String {
    let mark = f.root.join("mark");
    let _ = fs::remove_file(&mark);
    let mut c = common::command(RUSH);
    c.arg0("zsh")
        .args(["-c", command])
        .current_dir(f.repo())
        .envs(f.vars())
        .envs(more.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .process_group(0);
    let mut child = c.spawn().unwrap();
    if let Some(after) = hangup {
        std::thread::sleep(after);
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGHUP) };
    }
    let end = std::time::Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > end {
            unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            panic!("not finished: {command}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    fs::read_to_string(mark).unwrap_or_default()
}

/// The write of native git can meet a pipe that nothing reads. The shell goes on, as when a
/// process of the substitution meets it.
#[test]
fn a_closed_pipe_does_not_end_the_shell() {
    let f = Fixture::new();
    for command in [
        "x=$(git rev-parse HEAD 1>&2); echo \"after $?\" > ../mark",
        "x=$(git status --porcelain >&2); echo \"after $?\" > ../mark",
    ] {
        let closed = || {
            let mut ends = [0; 2];
            assert_eq!(unsafe { libc::pipe(ends.as_mut_ptr()) }, 0);
            unsafe { libc::close(ends[0]) };
            Stdio::from(unsafe {
                <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(ends[1])
            })
        };
        let want = marked(&f, command, &[("RUSH_EXTERNAL", "1")], closed(), None);
        assert!(want.starts_with("after "), "{command}: {want:?}");
        assert_eq!(marked(&f, command, &[], closed(), None), want, "{command}");
    }
}

/// A hangup while the one command runs: the `EXIT` trap is a normal part of the script.
#[test]
fn the_exit_trap_after_a_hangup_can_call_a_function() {
    let f = Fixture::new();
    let fifo = std::ffi::CString::new(f.root.join("fifo").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let command = "f() { echo fn > ../mark; }; trap f EXIT; x=$(git rev-parse HEAD > ../fifo)";
    let wait = Some(Duration::from_secs(2));
    let got = marked(&f, command, &[], Stdio::null(), wait);
    assert_eq!(got, "fn\n");
}

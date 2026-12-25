//! Issue 196: when native git leaves a command to the official git, the subcommand and a
//! reason from a fixed list are counted on this machine, and nothing else about the command.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::daemon::wait_for_reply;
use common::{run_in, Out, RUSH};

const GIT: &str = "/usr/bin/git";
/// In every argument, path and name that must not be recorded.
const PRIVATE: &str = "zqprivate";

/// A folder with a repository and a private folder for the daemon. The path of a socket must
/// be short.
struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    daemon: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from(format!("/tmp/rgf-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let repo = root.join(format!("{PRIVATE}-repo"));
        let daemon = root.join("d");
        fs::create_dir_all(&repo).unwrap();
        for dir in [&daemon, &root.join("state")] {
            fs::create_dir(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let f = Fixture { root, repo, daemon };
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["commit", "-q", "--allow-empty", "-m", PRIVATE],
            &["branch", &format!("{PRIVATE}-branch")],
        ] {
            assert_eq!(f.run(GIT, args, &[]).code, 0, "{args:?}");
        }
        f
    }

    fn run(&self, program: &str, args: &[&str], more: &[(&str, &str)]) -> Out {
        let vars = [
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_AUTHOR_NAME", "t"),
            ("GIT_AUTHOR_EMAIL", "t@t.invalid"),
            ("GIT_COMMITTER_NAME", "t"),
            ("GIT_COMMITTER_EMAIL", "t@t.invalid"),
            ("RUSH_DAEMON_DIR", self.daemon.to_str().unwrap()),
        ];
        run_in(&self.repo, program, args, None, &[&vars[..], more].concat())
    }

    fn rush(&self, command: &str) -> Out {
        self.run(RUSH, &["-c", command], &[])
    }

    fn config(&self, key: &str, value: &str) {
        assert_eq!(self.run(GIT, &["config", key, value], &[]).code, 0);
    }

    fn start(&self) -> Daemon {
        let child = common::command(RUSH)
            .args(["--daemon", "--dir"])
            .arg(&self.daemon)
            .arg("--state-dir")
            .arg(self.root.join("state"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut daemon = Daemon(child);
        wait_for_reply(&mut daemon.0, &self.daemon);
        daemon
    }

    fn stats(&self, args: &[&str]) -> String {
        let args = [&["stats", "--dir", self.daemon.to_str().unwrap()], args].concat();
        let out = self.run(RUSH, &args, &[]);
        assert_eq!(out.code, 0, "{args:?}: {}", out.stderr);
        out.stdout
    }

    /// The counts as `command reason count`, sorted.
    fn counts(&self) -> Vec<String> {
        let json = self.stats(&["--json"]);
        let Some(rest) = json.split("\"git_fallbacks\":[").nth(1) else {
            return Vec::new();
        };
        let list = rest.split(']').next().unwrap();
        let mut rows: Vec<String> = list
            .split('}')
            .filter(|row| row.contains("command"))
            .map(|row| {
                let value = |key: &str| {
                    let rest = row.split(&format!("\"{key}\":")).nth(1).unwrap();
                    rest.split(',')
                        .next()
                        .unwrap()
                        .trim_matches('"')
                        .to_string()
                };
                format!(
                    "{} {} {}",
                    value("command"),
                    value("reason"),
                    value("count")
                )
            })
            .collect();
        rows.sort();
        rows
    }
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

#[test]
fn stats_show_the_counts_by_subcommand_and_reason() {
    let f = Fixture::new();
    let daemon = f.start();
    f.rush("git status --short; git rev-parse HEAD");
    f.rush("git stash list; git stash list");
    f.rush("git log --graph | cat");
    f.config("include.path", "%(prefix)/none");
    f.rush("git status --short");
    let want = [
        "log arguments 1",
        "stash command 2",
        "status config-include 1",
    ];
    wait(|| f.counts().len() == 3);
    assert_eq!(f.counts(), want);
    let text = f.stats(&[]);
    let row = text.lines().find(|l| l.contains("config-include"));
    let words: Vec<&str> = row.expect(&text).split_whitespace().collect();
    assert_eq!(words, ["1", "status", "config-include"]);

    // kept over a restart, and cleared with the other counters
    daemon.stop();
    let daemon = f.start();
    assert_eq!(f.counts(), want);
    f.stats(&["--reset"]);
    assert_eq!(f.counts(), [""; 0]);
    daemon.stop();
}

/// The packets that `run` sends about git.
fn packets(f: &Fixture, run: impl Fn()) -> Vec<String> {
    let path = f.daemon.join("telem.sock");
    let _ = fs::remove_file(&path);
    let socket = UnixDatagram::bind(&path).unwrap();
    socket.set_nonblocking(true).unwrap();
    run();
    let mut list = Vec::new();
    let mut buf = [0; 4096];
    while let Ok(n) = socket.recv(&mut buf) {
        let packet = String::from_utf8(buf[..n].to_vec()).unwrap();
        if packet.contains("\"ev\":\"git\"") {
            list.push(packet);
        }
    }
    list
}

fn reason_of(f: &Fixture, command: &str) -> Vec<String> {
    let list = packets(f, || {
        f.rush(command);
    });
    let value = |packet: &str, key: &str| {
        let rest = packet.split(&format!("\"{key}\":\"")).nth(1).unwrap();
        rest.split('"').next().unwrap().to_string()
    };
    list.iter()
        .map(|p| format!("{} {}", value(p, "command"), value(p, "reason")))
        .collect()
}

#[test]
fn each_reason_is_named() {
    let f = Fixture::new();
    let cases = [
        ("git rev-parse HEAD", ""),
        ("git status --short", ""),
        ("git switch -q main", "switch paused"),
        ("git worktree remove none", "worktree paused"),
        ("git stash list", "stash command"),
        ("git -c a.b=c status --short", "status global-option"),
        ("git --git-dir .git status --short", "status global-option"),
        ("git --version", "none global-option"),
        ("git status --long", "status arguments"),
        ("GIT_TRACE=0 git status --short", "status git-env"),
        ("RUSH_EXTERNAL=1 git status --short", "status external-env"),
        ("cd / && git status --short", "status no-repository"),
        ("cd .git && git log -1", "log repository"),
    ];
    for (command, want) in cases {
        let want: Vec<&str> = [want].into_iter().filter(|w| !w.is_empty()).collect();
        assert_eq!(reason_of(&f, command), want, "{command}");
    }
    let cases = [
        ("core.fsmonitor", "true", "status", "config-fsmonitor"),
        ("diff.renames", "false", "diff", "config-diff"),
        ("status.branch", "true", "status", "config-status"),
        ("log.date", "iso", "log", "config-log"),
        ("mailmap.file", "none", "log --oneline", "config-mailmap"),
        ("mailmap.blob", "none", "show HEAD:f", "config-mailmap"),
        ("core.autocrlf", "input", "status", "config-crlf"),
        (
            "core.excludesFile",
            "/none",
            "status --short",
            "config-excludes",
        ),
        ("core.checkStat", "minimal", "status", "config-stat"),
        ("branch.sort", "refname", "branch", "config-branch-sort"),
        ("column.ui", "always", "branch", "config-column"),
        ("column.branch", "row", "branch", "config-column"),
        ("column.ui", "nosuchmode", "status --short", "config-column"),
        ("grep.lineNumber", "true", "grep x", "config-grep"),
        (
            "core.abbrev",
            "9",
            "rev-parse --short HEAD",
            "config-abbrev",
        ),
        ("filter.x.clean", "cat", "add .", "config-filter"),
        ("core.worktree", "../..", "add .", "config-core-worktree"),
        ("core.worktree", "none", "log", "config-core-worktree"),
        ("core.bare", "true", "log", "bare"),
    ];
    for (key, value, command, reason) in cases {
        let f = Fixture::new();
        f.config(key, value);
        let name = command.split(' ').next().unwrap();
        let want = [format!("{name} {reason}")];
        assert_eq!(reason_of(&f, &format!("git {command}")), want, "{key}");
    }
    // the folder of the `.git`, as in a submodule
    let f = Fixture::new();
    f.config("core.worktree", "..");
    assert!(reason_of(&f, "git status --short").is_empty());
    // the output is no terminal, so `auto` changes nothing and rush keeps the command
    let f = Fixture::new();
    f.config("column.ui", "auto");
    assert!(reason_of(&f, "git branch").is_empty());
    // also when the global and the repository's settings both say so
    let global = f.root.join("global");
    fs::write(&global, "[column]\nui = auto\n").unwrap();
    let with_global = |command: &str| {
        let command = format!("GIT_CONFIG_GLOBAL='{}' {command}", global.display());
        reason_of(&f, &command)
    };
    assert!(with_global("git branch").is_empty());
    f.config("column.ui", "always");
    for command in ["git status --short", "git branch --show-current"] {
        assert!(with_global(command).is_empty(), "{command}");
    }
    fs::write(&global, "[column]\nui = nosuchmode\n").unwrap();
    f.config("column.ui", "never");
    for (command, name) in [("git status --short", "status"), ("git branch", "branch")] {
        assert_eq!(with_global(command), [format!("{name} config-column")]);
    }
    // a setting that has no effect on this command is not the reason
    let f = Fixture::new();
    f.config("core.abbrev", "9");
    assert_eq!(
        reason_of(&f, "git log --format=%s nonesuch"),
        ["log arguments"]
    );
    assert_eq!(reason_of(&f, "git log --format=%h"), ["log config-abbrev"]);
    let f = Fixture::new();
    assert_eq!(reason_of(&f, "git log nonesuch..HEAD"), ["log arguments"]);
    fs::write(f.repo.join(".mailmap"), "").unwrap();
    assert_eq!(reason_of(&f, "git log"), ["log mailmap"]);
    assert_eq!(reason_of(&f, "git show -s"), ["show mailmap"]);
    assert!(reason_of(&f, "git log --oneline").is_empty());
    // a path that rush does not read is an argument in every command
    for command in ["diff --", "ls-files", "grep x --"] {
        let name = command.split(' ').next().unwrap();
        let want = [format!("{name} arguments")];
        assert_eq!(reason_of(&f, &format!("git {command} ':!a'")), want);
    }
    fs::write(f.repo.join(".git/config"), "[core\n").unwrap();
    assert_eq!(reason_of(&f, "git status"), ["status config-file"]);
    fs::write(f.repo.join(".git/config"), b"# \xe9\n").unwrap();
    assert_eq!(reason_of(&f, "git status"), ["status config-file"]);
}

/// Native git does not run with a byte that is not UTF-8 (issue 237). The reason of the
/// command before must not count again.
#[test]
fn a_byte_that_is_not_utf8_is_named() {
    let f = Fixture::new();
    let bad = r"$'\xe9'";
    assert_eq!(
        reason_of(
            &f,
            &format!("git stash list; X={bad} git status; git log --long")
        ),
        ["stash command", "status bytes", "log arguments"]
    );
    assert_eq!(
        reason_of(&f, &format!("export X={bad}; git status --short")),
        ["status bytes"]
    );
    // the variable is not exported, so native git runs
    assert!(reason_of(&f, &format!("X={bad}; git status --short")).is_empty());
    // in an argument: the command goes to git before native git is asked
    assert!(reason_of(&f, &format!("git log {bad}")).is_empty());
}

/// What is in the repository, not in the settings.
#[test]
fn the_state_of_the_repository_is_named() {
    let file = |f: &Fixture, name: &str, text: &str| fs::write(f.repo.join(name), text).unwrap();
    let ok = |f: &Fixture, args: &[&str]| assert_eq!(f.run(GIT, args, &[]).code, 0, "{args:?}");
    let f = Fixture::new();
    file(&f, "a", "1\n");
    file(&f, "b", "1\n");
    ok(&f, &["add", "a"]);
    ok(&f, &["add", "-N", "b"]);
    assert_eq!(reason_of(&f, "git status --short"), ["status state"]);
    assert_eq!(
        reason_of(&f, "git -c a.b=c status; git"),
        ["status global-option", "none command"]
    );
    file(&f, ".gitattributes", "* text\n");
    ok(&f, &["add", "b", ".gitattributes"]);
    assert_eq!(reason_of(&f, "git status --short"), ["status attributes"]);

    // git writes the index, for a hook or a setting of the repository
    let written = |f: &Fixture| {
        file(f, "a", "1\n");
        ok(f, &["add", "a"]);
        let old = std::time::UNIX_EPOCH + Duration::from_secs(1000);
        let times = fs::FileTimes::new().set_modified(old);
        let a = fs::File::open(f.repo.join("a")).unwrap();
        a.set_times(times).unwrap();
        reason_of(f, "git status --short")
    };
    let f = Fixture::new();
    let hooks = f.repo.join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    fs::write(hooks.join("post-index-change"), "#!/bin/sh\n").unwrap();
    let mode = fs::Permissions::from_mode(0o755);
    fs::set_permissions(hooks.join("post-index-change"), mode).unwrap();
    assert_eq!(written(&f), ["status hook"]);
    let f = Fixture::new();
    f.config("core.sharedRepository", "group");
    assert_eq!(written(&f), ["status config-shared"]);

    // settings that send `push` to git (issue 303)
    let f = Fixture::new();
    ok(&f, &["config", "remote./x.url", "y"]);
    assert_eq!(reason_of(&f, "git push origin main"), ["push config-push"]);
    let f = Fixture::new();
    ok(
        &f,
        &["config", "--add", "branch.main.merge", "refs/heads/a"],
    );
    ok(
        &f,
        &["config", "--add", "branch.main.merge", "refs/heads/main"],
    );
    ok(&f, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    assert_eq!(reason_of(&f, "git push"), ["push config-push"]);
    let f = Fixture::new();
    assert_eq!(
        reason_of(&f, "GIT_CONFIG_GLOBAL=none git status --short"),
        ["status git-env"]
    );

    let f = Fixture::new();
    ok(&f, &["config", "core.bare", "true"]);
    assert_eq!(reason_of(&f, "git status --short"), ["status bare"]);

    // a submodule that was looked at before does not leave its own reason
    let f = Fixture::new();
    let inner = f.repo.join("m");
    fs::create_dir(&inner).unwrap();
    let vars = [
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
    ];
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
    ] {
        assert_eq!(run_in(&inner, GIT, args, None, &vars).code, 0);
    }
    ok(&f, &["add", "m"]);
    file(&f, "z", "1\n");
    ok(&f, &["add", "z"]);
    fs::remove_file(f.repo.join("z")).unwrap();
    std::os::unix::fs::symlink("m", f.repo.join("z")).unwrap();
    assert_eq!(reason_of(&f, "git status --short"), ["status state"]);
}

/// Strict mode runs no git, so there is nothing to count.
#[test]
fn strict_mode_is_not_counted() {
    let f = Fixture::new();
    let list = packets(&f, || {
        let vars = [("RUSH_TOOL_STRICT", "1")];
        assert_eq!(f.run(RUSH, &["-c", "git stash list"], &vars).code, 125);
    });
    assert_eq!(list, [""; 0]);
}

#[test]
fn no_argument_path_or_name_is_recorded() {
    let f = Fixture::new();
    fs::create_dir(f.repo.join(format!("{PRIVATE}-dir"))).unwrap();
    f.config(&format!("alias.{PRIVATE}alias"), "status");
    let commands = [
        format!("git log --graph --grep={PRIVATE}"),
        format!("git show {PRIVATE}-branch:{PRIVATE}-file"),
        format!("git switch {PRIVATE}-branch"),
        format!("git -C {PRIVATE}-dir stash list"),
        format!("git -c user.name={PRIVATE} status"),
        format!("git --git-dir={PRIVATE} status"),
        format!("git {PRIVATE}alias"),
        format!("git {PRIVATE}"),
        format!("git stash push -m {PRIVATE}"),
    ];
    // each alone, so that the buffer of the socket is never full
    let list: Vec<String> = commands
        .iter()
        .flat_map(|command| {
            packets(&f, || {
                f.rush(command);
            })
        })
        .collect();
    assert_eq!(list.len(), commands.len(), "{list:?}");
    for packet in &list {
        assert!(!packet.contains(PRIVATE), "{packet}");
        // nothing but these three values
        let keys: Vec<&str> = packet
            .split("\":")
            .filter_map(|p| p.rsplit('"').next())
            .take(packet.matches("\":").count())
            .collect();
        assert_eq!(keys, ["ev", "command", "reason"], "{packet}");
    }
    let other = list.iter().filter(|p| p.contains("\"other\"")).count();
    assert_eq!(other, 2, "{list:?}");

    // and the files of the daemon
    let _ = fs::remove_file(f.daemon.join("telem.sock"));
    let daemon = f.start();
    for command in &commands {
        f.rush(command);
    }
    wait(|| f.counts().iter().any(|row| row == "stash command 2"));
    assert!(!f.stats(&["--json"]).contains(PRIVATE));
    daemon.stop();
    let mut files = 0;
    for dir in [f.daemon.clone(), f.root.join("state")] {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                files += 1;
                let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
                assert!(!text.contains(PRIVATE), "{}", path.display());
            }
        }
    }
    assert!(files > 0);
}

/// A sender on the machine cannot put other text in the counts.
#[test]
fn the_daemon_takes_only_names() {
    let f = Fixture::new();
    let daemon = f.start();
    let socket = UnixDatagram::unbound().unwrap();
    let send = |command: &str, reason: &str| {
        let packet =
            format!("{{\"ev\":\"git\",\"command\":\"{command}\",\"reason\":\"{reason}\"}}");
        let sent = socket.send_to(packet.as_bytes(), f.daemon.join("telem.sock"));
        sent.unwrap();
    };
    send("/tmp/a b", "state");
    send("status", "a/b");
    send(&"a".repeat(200), "state");
    send("", "state");
    send("status", "");
    for name in refused_names() {
        send(&name, "state");
        send("status", &name);
    }
    send("status", "state");
    wait(|| !f.counts().is_empty());
    assert_eq!(f.counts(), ["status state 1"]);
    daemon.stop();
}

/// Upper case, a digit, `_`, and one more character than a name can have.
fn refused_names() -> [String; 4] {
    ["Status", "state2", "no_repository", &"a".repeat(33)].map(String::from)
}

/// The file of the daemon is filtered as the messages are.
#[test]
fn a_name_in_the_file_is_filtered_too() {
    let f = Fixture::new();
    let daemon = f.start();
    f.rush("git stash list");
    wait(|| !f.counts().is_empty());
    daemon.stop();

    let path = f.root.join("state/state.json");
    let text = fs::read_to_string(&path).unwrap();
    let list = "\"git_fallbacks\":[";
    assert!(text.contains(list), "{text}");
    let row = |command: &str, reason: &str| {
        format!("{{\"command\":\"{command}\",\"reason\":\"{reason}\",\"count\":7}},")
    };
    let mut rows: String = refused_names()
        .iter()
        .flat_map(|name| [row(name, "state"), row("status", name)])
        .collect();
    rows += &row("", "state");
    rows += &row("status", "");
    rows += &row("/tmp/a b", "state");
    fs::write(&path, text.replacen(list, &format!("{list}{rows}"), 1)).unwrap();

    let daemon = f.start();
    assert_eq!(f.counts(), ["stash command 1"]);
    daemon.stop();
}

#[test]
fn the_result_does_not_depend_on_the_record() {
    let f = Fixture::new();
    let same = |name: &str| {
        for args in [
            "stash list",
            "log --graph --format=%s",
            "status --none",
            "nonesuch",
        ] {
            let want = f.run(GIT, &args.split(' ').collect::<Vec<_>>(), &[]);
            let got = f.rush(&format!("git {args}"));
            assert_eq!(
                (got.code, &got.stdout, &got.stderr),
                (want.code, &want.stdout, &want.stderr),
                "{name}: {args}"
            );
        }
    };
    let daemon = |path: &Path| fs::remove_dir_all(path).unwrap();
    same("no daemon");
    fs::write(f.daemon.join("telem.sock"), "").unwrap();
    fs::write(f.daemon.join("telem.fifo"), "").unwrap();
    same("files that are not sockets");
    daemon(&f.daemon);
    same("no folder");
    fs::create_dir(&f.daemon).unwrap();
    // a socket that nobody reads
    let _full = UnixDatagram::bind(f.daemon.join("telem.sock")).unwrap();
    for _ in 0..40 {
        f.rush("git stash list");
    }
    same("a full socket");
}

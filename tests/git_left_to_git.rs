//! Issue 194: `git switch`, `checkout`, `worktree remove`, `commit` and `fetch` are left to
//! real git until their native versions are fixed. Rush does not answer them, real git runs
//! once, and the result is the one of real git. The other native commands stay native.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{run_in, Out, RUSH};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const ENV: &[(&str, &str)] = &[
    ("LC_ALL", "C"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_AUTHOR_NAME", "Rush Test"),
    ("GIT_AUTHOR_EMAIL", "test@rush.local"),
    ("GIT_COMMITTER_NAME", "Rush Test"),
    ("GIT_COMMITTER_EMAIL", "test@rush.local"),
    ("GIT_AUTHOR_DATE", "1734150000 +0800"),
    ("GIT_COMMITTER_DATE", "1734150000 +0800"),
];

/// `w` is on `main` with a staged file, a branch `side`, a clean worktree `wt`, and a remote
/// `up.git` that has one commit more than `w` knows.
const SETUP: &str = "\
git init -q -b main w
cd w
echo one > a.txt
git add a.txt
git commit -qm one
git branch side
git init -q --bare -b main ../up.git
git remote add origin ../up.git
git push -q origin main
git clone -q ../up.git ../peer
cd ../peer
echo peer > peer.txt
git add peer.txt
git commit -qm peer
git push -q origin main
cd ../w
echo two > b.txt
git add b.txt
";

fn new_dir() -> Root {
    let path = std::env::temp_dir().join(format!(
        "rush-git-left-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    Root(fs::canonicalize(&path).unwrap())
}

fn sh(dir: &Path, script: &str) {
    let out = run_in(dir, "/bin/sh", &["-ec", script], None, ENV);
    assert_eq!(out.code, 0, "setup failed: {}", out.stderr);
}

fn template() -> Root {
    let root = new_dir();
    sh(&root.0, SETUP);
    root
}

/// A copy of the template. The worktree is added here: it records absolute paths.
fn copy(template: &Root) -> Root {
    let root = new_dir();
    let script = format!(
        "cp -R '{}/.' .\ngit -C w worktree add -q --detach ../wt",
        template.0.display()
    );
    sh(&root.0, &script);
    root
}

fn rush(root: &Path, cmd: &str, extra: &[(&str, &str)]) -> Out {
    let env = [ENV, extra].concat();
    run_in(&root.join("w"), RUSH, &["-c", cmd], None, &env)
}

/// The files, refs, index and reflogs.
fn state(root: &Path) -> String {
    let script = "\
cd w
git status --porcelain --branch
git ls-files --stage
git for-each-ref
git worktree list --porcelain
cat .git/logs/HEAD
cat .git/logs/refs/remotes/origin/main
cat .git/FETCH_HEAD 2>/dev/null || echo no FETCH_HEAD
ls . ..
";
    let out = run_in(root, "/bin/sh", &["-c", script], None, ENV);
    out.stdout.replace(&*root.to_string_lossy(), "ROOT")
}

const LEFT: &[&str] = &[
    "git switch side",
    "git switch -c new",
    "git -C . switch side",
    "git checkout side",
    "git checkout -b new",
    "git --no-pager checkout -q side",
    "git commit -m two",
    "git commit --allow-empty -m empty",
    "git fetch origin",
    "git worktree remove ../wt",
];

#[test]
fn rush_does_not_answer_the_command() {
    let r = copy(&template());
    let before = state(&r.0);
    for cmd in LEFT {
        let out = rush(&r.0, cmd, &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(
            (out.code, out.stdout.as_str(), out.stderr.as_str()),
            (125, "", "rush: git: not an in-process form\n"),
            "`{cmd}`"
        );
    }
    assert_eq!(state(&r.0), before, "a command changed the repository");
}

#[test]
fn real_git_runs_once_with_its_own_result() {
    let t = template();
    let before = state(&copy(&t).0);
    for cmd in LEFT {
        let (a, b) = (copy(&t), copy(&t));
        // git logs a start event for each process; a child has a `/` in its session id
        let config = a.0.with_extension("config");
        let events = config.with_extension("events");
        fs::write(
            &config,
            format!("[trace2]\n\teventTarget = {}\n", events.display()),
        )
        .unwrap();
        let rush_out = rush(
            &a.0,
            cmd,
            &[("GIT_CONFIG_GLOBAL", config.to_str().unwrap())],
        );
        let log = fs::read_to_string(&events).unwrap_or_default();
        let _ = fs::remove_file(&config);
        let _ = fs::remove_file(&events);
        let runs = log
            .lines()
            .filter(|l| l.contains(r#""event":"start""#))
            .filter(|l| {
                let sid = l.split(r#""sid":""#).nth(1).unwrap();
                !sid.split('"').next().unwrap().contains('/')
            })
            .count();
        assert_eq!(runs, 1, "`{cmd}`: runs of git\n{log}");
        let git_out = rush(&b.0, cmd, &[("RUSH_EXTERNAL", "1")]);
        let norm = |r: &Root, s: &str| s.replace(&*r.0.to_string_lossy(), "ROOT");
        assert_eq!(rush_out.code, 0, "`{cmd}`: {}", rush_out.stderr);
        assert_eq!(rush_out.code, git_out.code, "`{cmd}`");
        assert_eq!(
            norm(&a, &rush_out.stdout),
            norm(&b, &git_out.stdout),
            "`{cmd}`"
        );
        assert_eq!(
            norm(&a, &rush_out.stderr),
            norm(&b, &git_out.stderr),
            "`{cmd}`"
        );
        let after = state(&a.0);
        assert_ne!(after, before, "`{cmd}` did nothing");
        assert_eq!(after, state(&b.0), "`{cmd}`");
    }
}

#[test]
fn the_other_commands_stay_native() {
    let r = copy(&template());
    fs::write(r.0.join("w/c.txt"), "three\n").unwrap();
    for cmd in [
        "git status --short",
        "git log --oneline",
        "git add c.txt",
        "git push origin side",
        "git worktree list",
        "git worktree add --detach ../wt2",
    ] {
        let out = rush(&r.0, cmd, &[("RUSH_TOOL_STRICT", "1")]);
        assert_eq!(out.code, 0, "`{cmd}`: {}", out.stderr);
    }
}

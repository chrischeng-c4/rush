//! Issue 297: `.mailmap` changes the names that `git log` and `git show` print. Native git
//! leaves these commands to the official git, and still runs those that print no such name.
//!
//! Each command runs with the official git, with rush, and with rush in strict mode, which
//! runs no git and so shows who answers.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::LazyLock;

/// The program behind `/usr/bin/git`, which on macOS only finds and starts it.
static GIT: LazyLock<String> = LazyLock::new(|| {
    let out = common::command("/usr/bin/git").arg("--exec-path").output();
    let dir = String::from_utf8(out.unwrap().stdout).unwrap();
    format!("{}/git", dir.trim())
});

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(root: &Path, dir: &str, program: &str, args: &[&str], strict: bool) -> Output {
    let mut c = common::command(program);
    c.args(args)
        .current_dir(root.join(dir))
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("LC_ALL", "en_US.UTF-8")
        .env("GIT_CONFIG_GLOBAL", root.join("global"))
        .env("GIT_CONFIG_SYSTEM", root.join("system"))
        .env("GIT_AUTHOR_DATE", "1734150000 +0800")
        .env("GIT_COMMITTER_DATE", "1734150000 +0800")
        .stdin(std::process::Stdio::null());
    if strict {
        c.env("RUSH_TOOL_STRICT", "1");
    }
    c.output().unwrap()
}

fn with_git(script: &str) -> String {
    format!("git() {{ '{}' \"$@\"; }}\n{script}", *GIT)
}

/// `w` is a repository with one commit, and `map` is a mailmap for its two people.
const FIXTURE: &str = "\
printf '[user]\\nname = C\\nemail = c@c.invalid\\n[core]\\nfsync = none\\n' >global
: >system
printf 'New A <na@a.invalid> <a@a.invalid>\\nNew C <nc@c.invalid> <c@c.invalid>\\n' >map
git init -q --template= -b main w
cd w; mkdir d; echo 1 >f; echo x >d/x; git add .
git commit -q --author 'A <a@a.invalid>' -m c1
";

/// These print a name that the mailmap changes. The first two of each list run in every case,
/// and all of them in the first case of each test.
const NAMES: &[&str] = &[
    "git log",
    "git show --stat",
    "git log -1 --format=short",
    "git log --pretty=medium",
    "git log --format=full",
    "git log --format=fuller",
    "git show -s",
    "git show --name-only HEAD",
    "git show -s --format=short",
    "git show -s --pretty=medium",
    "git show --stat --format=full",
    "git show --name-only --format=fuller",
];

/// These print no name, or the one in the commit.
const PLAIN: &[&str] = &[
    "git log --oneline",
    "git show HEAD:f",
    "git log --pretty=oneline",
    "git log --format=%s",
    "git log --format='%an %ae %cn %ce'",
    "git log --pretty=format:%an",
    "git show -s --oneline",
    "git show -s --format='%an %ae %cn %ce'",
    "git show --stat --format=",
];

/// Rush never runs these itself.
const OTHER: &[&str] = &[
    "git log --format='%aN %aE %cN %cE'",
    "git log --no-mailmap",
    "git log --use-mailmap",
    "git show -s --no-mailmap",
    "git show -s --use-mailmap",
    "git shortlog -se HEAD",
    "git blame -e f",
];

/// Whether rush runs `NAMES`, and whether it runs `PLAIN`.
type Native = (bool, bool);
const ALL: Native = (true, true);
const ONLY_PLAIN: Native = (false, true);
const NOTHING: Native = (false, false);

/// A name, what is done before in `w`, the folder of the commands, whether git prints the
/// other names, and what rush runs.
struct Case(&'static str, &'static str, &'static str, bool, Native);

fn check(tag: &str, cases: &[Case]) {
    let name = format!("rush-mailmap-{}-{tag}", std::process::id());
    let tmp = TempDir(std::env::temp_dir().join(name));
    let _ = fs::remove_dir_all(&tmp.0);
    fs::create_dir_all(&tmp.0).unwrap();
    let top = fs::canonicalize(&tmp.0).unwrap();
    let mut failed = Vec::new();
    for (i, Case(name, setup, dir, mapped, native)) in cases.iter().enumerate() {
        let root = top.join(i.to_string());
        fs::create_dir(&root).unwrap();
        let script = with_git(&format!("{FIXTURE}{setup}"));
        let out = run(&root, ".", "/bin/sh", &["-ec", &script], false);
        assert!(out.status.success(), "{name}: {out:?}");
        let log = run(&root, dir, &GIT, &["log", "--format=full"], false);
        let log = String::from_utf8(log.stdout).unwrap();
        let names = ["New A <na@a.invalid>", "New C <nc@c.invalid>"];
        assert!(
            names.iter().all(|n| log.contains(n) == *mapped),
            "{name}: {log}"
        );

        let mut commands: Vec<(&str, bool)> = Vec::new();
        for (list, native) in [(NAMES, native.0), (PLAIN, native.1), (OTHER, false)] {
            let count = if i == 0 { list.len() } else { 2 };
            commands.extend(list.iter().take(count).map(|c| (*c, native)));
        }
        for (command, native) in commands {
            let want = run(&root, dir, "/bin/sh", &["-c", &with_git(command)], false);
            let got = run(&root, dir, common::RUSH, &["-c", command], false);
            if want != got {
                failed.push(format!(
                    "## {name}: {command}\ngit: {want:?}\nrush: {got:?}"
                ));
            }
            let strict = run(&root, dir, common::RUSH, &["-c", command], true);
            let err = String::from_utf8_lossy(&strict.stderr);
            if err.contains("not an in-process form") == native {
                failed.push(format!("## {name}: {command}\nnative: {}", !native));
            }
        }
    }
    let count = failed.len();
    assert!(failed.is_empty(), "{count} differ:\n{}", failed.join("\n"));
}

#[test]
fn the_mailmap_of_the_work_tree() {
    check(
        "work-tree",
        &[
            Case("top", "cp ../map .mailmap", "w", true, ONLY_PLAIN),
            Case("none", "", "w", false, ALL),
            Case(
                "from a folder",
                "cp ../map .mailmap",
                "w/d",
                true,
                ONLY_PLAIN,
            ),
            Case("in a folder", "cp ../map d/.mailmap", "w/d", false, ALL),
            Case(
                "only in the commit",
                "cp ../map .mailmap; git add .; git commit -qm c2; mv .mailmap moved",
                "w",
                false,
                ALL,
            ),
            Case(
                "linked worktree",
                "git worktree add -q ../lw; cp ../map ../lw/.mailmap",
                "lw",
                true,
                ONLY_PLAIN,
            ),
            Case(
                "only in the main worktree",
                "git worktree add -q ../lw; cp ../map .mailmap",
                "lw",
                false,
                ALL,
            ),
        ],
    );
}

/// Git tells about it before every command, also one that prints no name.
#[test]
fn a_mailmap_that_git_cannot_read() {
    check(
        "unreadable",
        &[
            Case("link", "ln -s ../map .mailmap", "w", false, NOTHING),
            Case("no target", "ln -s none .mailmap", "w", false, NOTHING),
            Case(
                "no permission",
                "cp ../map .mailmap; chmod 0 .mailmap",
                "w",
                false,
                NOTHING,
            ),
            Case(
                "a folder in a bare repository",
                "mkdir .mailmap; cp ../map .mailmap/x; git add .; git commit -qm c2
                git clone -q --template= --bare . ../b",
                "b",
                false,
                NOTHING,
            ),
        ],
    );
}

#[test]
fn the_mailmap_of_a_bare_repository() {
    const COMMIT: &str = "cp ../map .mailmap; git add .; git commit -qm c2";
    let committed: &'static str =
        Box::leak(format!("{COMMIT}; git clone -q --template= --bare . ../b").into_boxed_str());
    let linked: &'static str = Box::leak(
        format!("{committed}; git -C ../b worktree add -q ../lw; mv ../lw/.mailmap ../lw/moved")
            .into_boxed_str(),
    );
    check(
        "bare",
        &[
            Case("in HEAD", committed, "b", true, ONLY_PLAIN),
            Case(
                "none",
                "git clone -q --template= --bare . ../b",
                "b",
                false,
                ALL,
            ),
            Case(
                "in HEAD, from a folder",
                committed,
                "b/refs",
                true,
                ONLY_PLAIN,
            ),
            Case(
                "a file in the repository",
                "git clone -q --template= --bare . ../b; cp ../map ../b/.mailmap",
                "b",
                false,
                ALL,
            ),
            Case("linked worktree without it", linked, "lw", false, ALL),
        ],
    );
}

#[test]
fn the_mailmap_of_the_settings() {
    check(
        "settings",
        &[
            Case("file", "git config mailmap.file ../map", "w", true, NOTHING),
            Case(
                "global file",
                "git config --global mailmap.file '~/map'",
                "w/d",
                true,
                NOTHING,
            ),
            Case(
                "system file",
                "git config --system mailmap.file \"${PWD%/w}/map\"",
                "w",
                true,
                NOTHING,
            ),
            Case(
                "missing file",
                "git config mailmap.file none",
                "w",
                false,
                NOTHING,
            ),
            Case(
                "blob",
                "git config mailmap.blob $(git hash-object -w ../map)",
                "w",
                true,
                NOTHING,
            ),
            Case(
                "blob that is a folder",
                "git config mailmap.blob HEAD:d",
                "w",
                false,
                NOTHING,
            ),
            Case(
                "file without a value",
                "printf '[mailmap]\\n\\tfile\\n' >>.git/config",
                "w",
                false,
                NOTHING,
            ),
            Case(
                "off",
                "cp ../map .mailmap; git config log.mailmap false",
                "w",
                false,
                NOTHING,
            ),
            Case(
                "on",
                "cp ../map .mailmap; git config log.mailmap true",
                "w",
                true,
                NOTHING,
            ),
        ],
    );
}

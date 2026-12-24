//! Issue 277: text that is not ASCII in the settings of git keeps its bytes, in a value and in
//! the name of a section. A file with a byte that is not UTF-8 is left to the official git.
//!
//! Each case runs at the same path with the official git, with rush, and with rush in strict
//! mode. Strict mode runs no git, so it shows whether rush answers the command itself, and that
//! a command which is left to git has no effect before that decision.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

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

/// Runs a program in `w` below `root`. Only the settings of the fixture count.
fn run(root: &Path, program: &str, args: &[&str], strict: bool) -> Output {
    let mut c = common::command(program);
    c.args(args)
        .current_dir(root.join("w"))
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("LC_ALL", "en_US.UTF-8")
        .env("GIT_CONFIG_GLOBAL", root.join("global"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", "1734150000 +0800")
        .env("GIT_COMMITTER_DATE", "1734150000 +0800")
        .stdin(std::process::Stdio::null());
    for who in ["AUTHOR", "COMMITTER"] {
        c.env_remove(format!("GIT_{who}_NAME"))
            .env_remove(format!("GIT_{who}_EMAIL"));
    }
    if strict {
        c.env("RUSH_TOOL_STRICT", "1");
    }
    c.output().unwrap()
}

fn sh(root: &Path, script: &str) {
    let script = format!("git() {{ '{}' \"$@\"; }}\n{script}", *GIT);
    let out = run(root, "/bin/sh", &["-ec", &script], false);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{script}\n{err}");
}

fn copy(from: &Path, to: &Path) {
    let out = common::command("/bin/cp")
        .arg("-Rp")
        .args([from, to])
        .output();
    assert!(out.unwrap().status.success());
}

/// Every file below `dir` with its content, sorted.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut all = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_type().unwrap().is_dir() {
            all.extend(files(&e.path()));
        } else {
            all.push((e.path(), fs::read(e.path()).unwrap()));
        }
    }
    all.sort();
    all
}

/// The refs and the reflogs of both repositories, and the index. The bytes are escaped, so that a difference
/// in the form of a letter can be read.
fn state(root: &Path) -> String {
    let index = run(root, &GIT, &["ls-files", "-s"], false).stdout;
    let mut all = format!("{}\n", index.escape_ascii());
    for dir in ["w/.git/refs", "w/.git/logs", "r.git/refs"] {
        for (path, content) in files(&root.join(dir)) {
            let name = path.strip_prefix(root).unwrap().to_str().unwrap();
            all += &format!("{} {}\n", name.escape_default(), content.escape_ascii());
        }
    }
    all
}

/// What the settings are, the command, and whether rush runs it itself.
struct Case(&'static str, &'static str, bool);

fn check(tag: &str, cases: &[Case]) {
    let name = format!("rush-config-{}-{tag}", std::process::id());
    let tmp = TempDir(std::env::temp_dir().join(name));
    let _ = fs::remove_dir_all(&tmp.0);
    let fixture = tmp.0.join("fixture");
    fs::create_dir_all(fixture.join("w")).unwrap();
    sh(
        &fixture,
        "git config --file ../global core.fsync none
        git init -q --template= --bare -b main ../r.git
        git init -q --template= -b main
        git config user.name T; git config user.email t@t.invalid
        echo 1 >a; git add a; git commit -qm c1",
    );
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(case) = cases.get(i) else {
                    return;
                };
                if let Some(why) = compare(&fixture, &tmp.0.join(i.to_string()), case) {
                    let line = format!("## {} [{}]\n{why}", case.1, case.0);
                    failed.lock().unwrap().push(line);
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(
        failed.is_empty(),
        "{} of {} cases differ:\n{}",
        failed.len(),
        cases.len(),
        failed.join("\n")
    );
}

fn compare(fixture: &Path, dir: &Path, Case(setup, command, native): &Case) -> Option<String> {
    let (root, ready) = (dir.join("t"), dir.join("ready"));
    fs::create_dir_all(dir).unwrap();
    copy(fixture, &root);
    sh(&root, setup);
    fs::rename(&root, &ready).unwrap();

    let go = |program: &str, strict: bool| {
        let _ = fs::remove_dir_all(&root);
        copy(&ready, &root);
        let out = if program == common::RUSH {
            run(&root, program, &["-c", command], strict)
        } else {
            let script = format!("git() {{ '{}' \"$@\"; }}\n{command}", *GIT);
            run(&root, program, &["-c", &script], strict)
        };
        format!(
            "exit {:?}\n--- stdout\n{}--- stderr\n{}",
            out.status.code(),
            out.stdout.escape_ascii(),
            out.stderr.escape_ascii()
        )
    };

    let (want, want_state) = (go("/bin/sh", false), state(&root));
    let (got, got_state) = (go(common::RUSH, false), state(&root));
    if (&want, &want_state) != (&got, &got_state) {
        return Some(format!(
            "git: {want}\n{want_state}\nrush: {got}\n{got_state}"
        ));
    }

    let text = go(common::RUSH, true);
    let ran = !text.contains("not an in-process form");
    if ran != *native {
        return Some(format!("native: {ran}\n{text}"));
    }
    if !ran {
        // everything, with the objects, is as before
        let after = files(&root);
        fs::remove_dir_all(&root).unwrap();
        copy(&ready, &root);
        if after != files(&root) {
            return Some(format!("strict mode had an effect\n{text}"));
        }
    }
    None
}

const ADD: &str = "git worktree add -q -b w1 ../wt";

#[test]
fn a_name_and_an_address_keep_their_bytes_in_the_reflog() {
    check(
        "identity",
        &[
            Case("printf '[user]\\n\\tname = 鄭é\\n' >>.git/config", ADD, true),
            Case(
                "printf '[user]\\n\\tname = \"鄭 é; # x\" # 註解\\n' >>.git/config",
                ADD,
                true,
            ),
            // quotes in the middle, an escape next to a letter, and a line that goes on
            Case(
                "printf '[user]\\n\\tname = 鄭\\\\\"\"é\"\\\\\\\\文\\\\\\n字 \\t \\n' >>.git/config",
                ADD,
                true,
            ),
            Case("git config user.email 鄭@例.invalid", ADD, true),
            Case(
                "git config --unset user.name; git config --file ../global user.name 全域",
                ADD,
                true,
            ),
            Case(
                "git branch w1; git commit -q --allow-empty -m c2; git config user.name 鄭",
                "git worktree add -q -B w1 ../wt",
                true,
            ),
            // decomposed, and a character that `raw` uses for a byte that is not UTF-8
            Case(
                "printf '[user]\\n\\tname = e\\314\\201 \\364\\217\\273\\251\\n' >>.git/config",
                ADD,
                true,
            ),
        ],
    );
}

/// A space that is not ASCII is a character like others for git, so the name is not empty.
#[test]
fn a_name_of_a_wide_space_is_a_name() {
    check(
        "space",
        &[
            Case("git config user.name '\u{3000}'", ADD, true),
            Case("git config user.email '\u{a0}'", ADD, true),
            Case(
                ":",
                "GIT_COMMITTER_NAME='\u{3000}' GIT_COMMITTER_EMAIL='\u{a0}' \
                 git worktree add -q -b w1 ../wt",
                true,
            ),
        ],
    );
}

/// The same for a path: a file with such a name is a file.
#[test]
fn a_path_of_a_wide_space_is_a_path() {
    check(
        "path",
        &[Case(
            "echo '*.log' >'\u{3000}'; echo >x.log; git config core.excludesFile '\u{3000}'",
            "git status --short",
            false,
        )],
    );
}

#[test]
fn the_name_of_a_section_keeps_its_bytes() {
    // the branch `中文` follows the branch of the same name on the remote `遠端`
    const FOLLOW: &str = "git switch -qc 中文; git update-ref refs/remotes/遠端/中文 HEAD
        git config remote.遠端.url ../r.git
        git config remote.遠端.fetch '+refs/heads/*:refs/remotes/遠端/*'
        git config branch.中文.remote 遠端; git config branch.中文.merge refs/heads/中文";
    // an escaped quote, and a backslash that is not needed
    const QUOTE: &str = "git switch -qc '中\"文'
        printf '[branch \"\\\\中\\\\\"文\"]\\n\\tremote = .\\n\\tmerge = refs/heads/main\\n' \
        >>.git/config";
    // a section that only looks like the one of the branch
    const FORM: &str = "git switch -qc \u{e9}
        printf '[branch \"e\\314\\201\"]\\n\\tremote = .\\n\\tmerge = refs/heads/main\\n' \
        >>.git/config";
    const AHEAD: &str = "git switch -qc 中文; git branch 上游
        git commit -q --allow-empty -m c2
        git config branch.中文.remote .; git config branch.中文.merge refs/heads/上游";
    check(
        "section",
        &[
            Case(FOLLOW, "git status -sb", true),
            Case(FOLLOW, "git status --porcelain -b", true),
            Case(QUOTE, "git status -sb", true),
            Case(FORM, "git status -sb", true),
            Case(AHEAD, "git status -sb", false),
        ],
    );
}

/// The upstream of a branch is where `remote.<name>.fetch` puts it, if there is such a setting.
#[test]
fn an_upstream_that_is_not_the_usual_one_is_left_to_git() {
    const UP: &str = "git config branch.main.remote origin
        git config remote.origin.url ../r.git
        for b in x y 中文; do git update-ref refs/remotes/origin/$b HEAD; done\n";
    const FETCH: &str = "git config remote.origin.fetch '+refs/heads/*:refs/remotes/origin/*'\n";
    let with = |parts: &[&str]| -> &'static str { parts.concat().leak() };
    let mut cases = Vec::new();
    for merge in ["x", "中文"] {
        let set = with(&["git config branch.main.merge refs/heads/", merge, "\n"]);
        let one =
            with(&["git config remote.origin.fetch +refs/heads/main:refs/remotes/origin/main"]);
        let single = with(&[
            "git config remote.origin.fetch +refs/heads/",
            merge,
            ":refs/remotes/origin/",
            merge,
        ]);
        let other = with(&[
            "git config remote.origin.fetch '+refs/heads/*:refs/remotes/o2/*'
            git update-ref refs/remotes/o2/",
            merge,
            " HEAD",
        ]);
        cases.extend([
            Case(with(&[UP, FETCH, set]), "git status -sb", true),
            Case(with(&[UP, set]), "git status -sb", false),
            Case(with(&[UP, set, one]), "git status -sb", false),
            // what `git clone --single-branch` and `--depth` write
            Case(with(&[UP, set, single]), "git status -sb", true),
            Case(
                with(&[
                    UP,
                    FETCH,
                    set,
                    "git config --add remote.origin.fetch ^refs/heads/y",
                ]),
                "git status -sb",
                false,
            ),
            Case(
                with(&[
                    UP,
                    FETCH,
                    set,
                    "git config --add branch.main.remote .; git branch ",
                    merge,
                ]),
                "git status -sb",
                false,
            ),
            Case(with(&[UP, set, other]), "git status -sb", false),
            Case(
                with(&[
                    UP,
                    FETCH,
                    set,
                    "git config --add branch.main.merge refs/heads/y",
                ]),
                "git status -sb",
                false,
            ),
        ]);
    }
    cases.push(Case(
        "git tag 標; git config branch.main.remote .; git config branch.main.merge refs/tags/標",
        "git status -sb",
        false,
    ));
    check("upstream", &cases);
}

/// Git can change the form of a letter in an argument, and native push does not yet do all that
/// git does with the tracking ref (issue 259), so official git keeps these pushes.
#[test]
fn a_push_to_a_remote_that_is_not_ascii_is_left_to_git() {
    const REMOTE: &str = "git config remote.遠端.url ../r.git
        git config remote.遠端.fetch '+refs/heads/*:refs/remotes/遠端/*'
        git config branch.main.remote 遠端; git config branch.main.merge refs/heads/main";
    const URL: &str = "git init -q --template= --bare -b main ../遠.git
        git config remote.origin.url ../遠.git
        git config remote.origin.fetch '+refs/heads/*:refs/remotes/origin/*'";
    // the settings have the decomposed form
    const DECOMPOSED: &str = "printf \
        '[remote \"e\\314\\201\"]\\n\\turl = ../r.git\\n' >>.git/config";
    check(
        "push",
        &[
            Case(REMOTE, "git push", false),
            Case(URL, "git push origin main", false),
            Case(REMOTE, "git push 遠端 main", false),
            Case(DECOMPOSED, "git push e\u{301} main", false),
            Case(DECOMPOSED, "git push \u{e9} main", false),
        ],
    );
}

/// A vertical tab after a value is not a part of what rush compares, as before issue 277: git
/// refuses such a value.
#[test]
fn a_setting_with_a_vertical_tab_is_left_to_git() {
    check(
        "tab",
        &[Case(
            "printf '[core]\\n\\tfilemode = false\\013\\n' >>.git/config",
            "git status -s",
            false,
        )],
    );
}

/// The whole file counts: git gives a comment no meaning, but rush does not read further.
#[test]
fn a_file_that_is_not_utf8_is_left_to_git_before_any_change() {
    const NAME: &str = "printf '[user]\\n\\tname = J\\351r\\n' >>.git/config";
    const COMMENT: &str = "printf '# \\351\\n' >>.git/config";
    check(
        "invalid",
        &[
            Case(NAME, ADD, false),
            Case(
                "printf '[user]\\n\\tname = J\\351r\\n' >>../global",
                ADD,
                false,
            ),
            Case(COMMENT, ADD, false),
            Case(COMMENT, "git status -sb", false),
            Case(
                "echo 2 >a; printf '# \\351\\n' >>.git/config",
                "git add a",
                false,
            ),
        ],
    );
}

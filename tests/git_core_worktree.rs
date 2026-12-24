//! Issue 285: `core.worktree` can put the work tree in another folder than the one with the
//! `.git`. Native git then leaves every command to the official git before it has an effect.
//! When it is the same folder, as in every submodule, rush still runs the command itself.
//!
//! Each case runs at the same path with the official git, with rush, and with rush in strict
//! mode, which runs no git and so shows who answers.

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

fn run(root: &Path, dir: &str, program: &str, args: &[&str], strict: bool) -> Output {
    let mut c = common::command(program);
    c.args(args)
        .current_dir(root.join(dir))
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("LC_ALL", "en_US.UTF-8")
        .env("GIT_CONFIG_GLOBAL", root.join("global"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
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

fn sh(root: &Path, dir: &str, script: &str) {
    let out = run(root, dir, "/bin/sh", &["-ec", &with_git(script)], false);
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
        let kind = e.file_type().unwrap();
        if kind.is_dir() {
            all.extend(files(&e.path()));
        } else if kind.is_file() {
            all.push((e.path(), fs::read(e.path()).unwrap()));
        }
    }
    all.sort();
    all
}

/// `w` has a changed `f`, and `wt` has other files with the same names. `p` has the submodule
/// `sub`, `lw` is a linked worktree of `w`, and `r.git` is a bare remote.
const FIXTURE: &str = "\
git config --file global user.name T
git config --file global user.email t@t.invalid
git config --file global core.fsync none
git init -q --template= --bare -b main r.git
git init -q --template= -b main w
cd w; mkdir d; echo in 1 >f; echo x >d/x; git add .; git commit -qm c1; cd ..
git init -q --template= -b main p
git -C p -c protocol.file.allow=always submodule --quiet add ../w sub
git -C p commit -qm p
mkdir wt wt/d; echo in wt >wt/f; echo in g >wt/g; echo wt >wt/d/x
echo in w >w/f; echo in sub >p/sub/f; echo new >w/d/new
";

const READS: &[&str] = &[
    "git rev-parse --show-toplevel",
    "git rev-parse --is-inside-work-tree",
    "git rev-parse --git-dir",
    "git rev-parse HEAD",
    "git status --short",
    "git ls-files",
    "git ls-tree --name-only HEAD",
    "git branch",
    "git log --format=%s",
    "git show --stat --format=%s HEAD",
    "git diff",
    "git grep in",
];
/// Older versions of git put one space more between the columns.
const LIST: &str = "git worktree list | tr -s ' '";
/// The last ones change the repository, so that the commands before see it as it was.
const WRITES: &[&str] = &[
    "git add f",
    "git diff --name-only",
    "git push -q ../r.git main",
    "git worktree add -q -b new ../new",
    LIST,
];

/// A name, what is done before, the folder of the commands, and what is before each command.
struct Case(&'static str, &'static str, &'static str, &'static str);

/// Runs the cases. `native` is whether rush answers the commands itself.
fn check(tag: &str, commands: &[&str], native: bool, cases: &[Case]) {
    let name = format!("rush-core-worktree-{}-{tag}", std::process::id());
    let tmp = TempDir(std::env::temp_dir().join(name));
    let _ = fs::remove_dir_all(&tmp.0);
    fs::create_dir_all(tmp.0.join("fixture")).unwrap();
    let top = fs::canonicalize(&tmp.0).unwrap();
    let fixture = top.join("fixture");
    sh(&fixture, ".", FIXTURE);
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(case) = cases.get(i) else {
                    return;
                };
                let root = top.join(i.to_string());
                for why in compare(&fixture, &root, case, commands, native) {
                    failed.lock().unwrap().push(format!("## {}: {why}", case.0));
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// What each command says, and at the end the index of the repository and of its worktrees.
fn results(
    fixture: &Path,
    root: &Path,
    Case(_, setup, dir, before): &Case,
    commands: &[&str],
    rush: Option<bool>,
) -> Vec<String> {
    let _ = fs::remove_dir_all(root);
    copy(fixture, root);
    sh(root, "w", setup);
    let start = files(root);
    let mut all = Vec::new();
    for command in commands {
        let line = format!("{before}{command}");
        let out = match rush {
            Some(strict) => run(root, dir, common::RUSH, &["-c", &line], strict),
            None => run(root, dir, "/bin/sh", &["-c", &with_git(&line)], false),
        };
        all.push(format!(
            "exit {:?}\n{}{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    if rush == Some(true) {
        // the caller looks at this only when no command was native
        all.push(format!("unchanged: {}", start == files(root)));
        return all;
    }
    // the settings can be broken, so the index is read with others
    let script = "for dir in w/.git p/.git/modules/sub real o/.bare; do
            test -d $dir || continue
            cp -R $dir plain; rm -f plain/config.worktree
            printf '[core]\\n\\tbare = false\\n' >plain/config
            GIT_DIR=$PWD/plain git ls-files -s; rm -rf plain
        done";
    let out = run(root, ".", "/bin/sh", &["-ec", &with_git(script)], false);
    assert!(out.status.success(), "{out:?}");
    let index = String::from_utf8_lossy(&out.stdout).into_owned();
    all.push(index);
    all
}

fn compare(
    fixture: &Path,
    root: &Path,
    case: &Case,
    commands: &[&str],
    native: bool,
) -> Vec<String> {
    let want = results(fixture, root, case, commands, None);
    let got = results(fixture, root, case, commands, Some(false));
    let strict = results(fixture, root, case, commands, Some(true));
    let mut failed = Vec::new();
    for (i, command) in commands.iter().chain(&["the index"]).enumerate() {
        if want[i] != got[i] {
            failed.push(format!("{command}\ngit: {}\nrush: {}", want[i], got[i]));
        }
    }
    for (i, command) in commands.iter().enumerate() {
        let ran = !strict[i].contains("not an in-process form");
        if ran != native {
            failed.push(format!("{command}\nnative: {ran}"));
        }
    }
    if !native && strict[commands.len()] != "unchanged: true" {
        failed.push("strict mode had an effect".into());
    }
    failed
}

#[test]
fn another_work_tree_is_left_to_git() {
    let all = [READS, WRITES].concat();
    check(
        "other",
        &all,
        false,
        &[
            Case("relative", "git config core.worktree ../../wt", "w", ""),
            Case(
                "submodule",
                "git config --file ../p/.git/modules/sub/config core.worktree ../../../../wt",
                "p/sub",
                "",
            ),
        ],
    );
}

const SHORT: &[&str] = &[
    "git rev-parse --show-toplevel",
    "git status --short",
    "git log --format=%s",
    "git add f",
];

#[test]
fn every_way_to_name_another_work_tree_is_left_to_git() {
    check(
        "ways",
        SHORT,
        false,
        &[
            Case(
                "absolute",
                "git config core.worktree \"${PWD%/w}/wt\"",
                "w",
                "",
            ),
            Case(
                "symlink",
                "ln -s wt ../l; git config core.worktree ../../l",
                "w",
                "",
            ),
            Case("parent", "git config core.worktree ../..", "w", ""),
            Case("child", "git config core.worktree ../d", "w", ""),
            Case("in the child", "git config core.worktree ../d", "w/d", ""),
            Case("missing", "git config core.worktree ../../none", "w", ""),
            Case("a file", "git config core.worktree ../f", "w", ""),
            Case("home", "git config core.worktree '~/w'", "w", ""),
            Case("empty", "git config core.worktree ''", "w", ""),
            Case(
                "no value",
                "printf '[core]\\n\\tworktree\\n' >>.git/config",
                "w",
                "",
            ),
            Case(
                "no value, in a linked worktree",
                "git worktree add -q ../lw; echo in lw >../lw/f
                printf '[core]\\n\\tworktree\\n' >>.git/config",
                "lw",
                "",
            ),
            Case(
                "no value, then the same folder",
                "printf '[core]\\n\\tworktree\\n\\tWorkTree = ..\\n' >>.git/config",
                "w",
                "",
            ),
            Case(
                "the last one counts",
                "printf '[core]\\n\\tworktree = ..\\n\\tworktree = ../../wt\\n' >>.git/config",
                "w",
                "",
            ),
            Case(
                "its own settings",
                "git config extensions.worktreeConfig true
                git config --worktree core.worktree ../../wt",
                "w",
                "",
            ),
            Case("bare", "git config core.bare true", "w", ""),
            Case("bare as a number", "git config core.bare 2", "w", ""),
            Case(
                "a file that names a bare .git",
                "git config core.bare true; mkdir ../o; echo 'gitdir: ../w/.git' >../o/.git
                echo in o >../o/f",
                "o",
                "",
            ),
            Case(
                "bare with a work tree",
                "git config core.worktree ..; git config core.bare true",
                "w",
                "",
            ),
            Case("GIT_WORK_TREE", ":", "w", "GIT_WORK_TREE=../wt "),
            Case(
                "GIT_WORK_TREE before the setting",
                "git config core.worktree ../../wt",
                "w",
                "GIT_WORK_TREE=. ",
            ),
            Case("GIT_DIR", ":", "wt", "GIT_DIR=../w/.git "),
        ],
    );
}

/// In the parent, `status` and `diff` look at the files of the submodule.
#[test]
fn a_submodule_with_another_work_tree_is_left_to_git_in_the_parent() {
    check(
        "parent",
        &["git status --short", "git diff --name-only"],
        false,
        &[Case(
            "parent",
            "git config --file ../p/.git/modules/sub/config core.worktree ../../../../wt",
            "p",
            "",
        )],
    );
}

#[test]
fn a_bare_repository_with_a_work_tree_is_left_to_git() {
    let setup = "git push -q ../r.git main; git -C ../r.git config core.worktree ../wt";
    check(
        "bare",
        &["git log --format=%s", "git branch"],
        false,
        &[Case("in it", setup, "r.git", "")],
    );
    check(
        "remote",
        &["git push ../r.git main:b"],
        false,
        &[Case("push to it", setup, "w", "")],
    );
    check(
        "plain",
        &["git log --format=%s", "git branch"],
        true,
        &[Case("without", "git push -q ../r.git main", "r.git", "")],
    );
}

/// Rush does not follow the link, and must not go on to the repository around it.
#[test]
fn a_link_to_the_repository_is_left_to_git() {
    check(
        "link",
        SHORT,
        false,
        &[Case(
            "in another repository",
            "mkdir in; echo in in >in/f; mv ../p/.git ../real; ln -s ../../real in/.git",
            "w/in",
            "",
        )],
    );
}

/// `.bare` with the repository, a `.git` that names it, and the work trees next to them.
#[test]
fn a_folder_around_a_bare_repository_has_no_work_tree() {
    let setup = "git push -q ../r.git main; mkdir ../o ../o/d; echo in o >../o/f
        mv ../r.git ../o/.bare; echo 'gitdir: ./.bare' >../o/.git
        git -C ../o worktree add -q main main; echo in main >../o/main/f";
    for (tag, dir) in [("around-bare", "o"), ("below-bare", "o/d")] {
        check(
            tag,
            &[
                "git rev-parse HEAD",
                "git rev-parse --git-dir",
                "git rev-parse --git-common-dir",
                "git rev-parse --is-inside-work-tree",
                "git rev-parse --is-bare-repository",
                "git branch",
                // also the name of a folder, but there are no files without a work tree
                "git log --format=%s main",
                "git show --stat --format=%s HEAD",
                "git ls-tree HEAD",
                LIST,
            ],
            true,
            &[Case("native", setup, dir, "")],
        );
        check(
            &format!("{tag}-git"),
            &[
                "git rev-parse --show-toplevel",
                "git status --short",
                "git diff",
                "git diff HEAD",
                "git grep in",
                "git add f",
            ],
            false,
            &[Case("left to git", setup, dir, "")],
        );
    }
    check(
        "beside-bare",
        &[
            "git rev-parse --show-toplevel",
            "git diff",
            "git branch",
            LIST,
        ],
        true,
        &[Case("in a work tree", setup, "o/main", "")],
    );
}

#[test]
fn the_same_folder_stays_native() {
    let all = [READS, WRITES].concat();
    check(
        "same",
        &all,
        true,
        &[
            Case("not set", ":", "w", ""),
            Case("relative", "git config core.worktree ..", "w", ""),
            Case("absolute", "git config core.worktree \"$PWD\"", "w", ""),
            Case(
                "symlink",
                "ln -s w ../l; git config core.worktree ../../l/",
                "w",
                "",
            ),
            Case(
                "only in the global settings",
                "git config --file ../global core.worktree \"${PWD%/w}/wt\"",
                "w",
                "",
            ),
            Case(
                "in settings that are not in use",
                "printf '[core]\\n\\tworktree = ../../wt\\n' >.git/config.worktree",
                "w",
                "",
            ),
            Case(
                "linked worktree",
                "git worktree add -q ../lw; echo in lw >../lw/f
                git config core.worktree ../../wt",
                "lw",
                "",
            ),
        ],
    );
    check(
        "below",
        READS,
        true,
        &[Case(
            "in a folder",
            "git config core.worktree ..",
            "w/d",
            "",
        )],
    );
    check(
        "linked",
        &[
            "git rev-parse --show-toplevel",
            "git ls-files",
            "git log --format=%s",
            "git diff --name-only",
        ],
        true,
        // the other commands: issue 292
        &[Case(
            "linked worktree of a bare repository",
            "git worktree add -q ../lw; echo in lw >../lw/f; git config core.bare true",
            "lw",
            "",
        )],
    );
}

#[test]
fn a_submodule_stays_native() {
    // Left out: the text of these two is not the one of git, see issue 292.
    let known = ["git rev-parse --git-dir", LIST];
    // Left out: the submodule has a remote of its own.
    let all = [READS, WRITES].concat().into_iter();
    let commands: Vec<&str> = all
        .filter(|c| !known.contains(c) && !c.starts_with("git push"))
        .collect();
    check(
        "submodule",
        &commands,
        true,
        &[
            Case("submodule", ":", "p/sub", ""),
            Case(
                "linked worktree of a submodule",
                "git -C ../p/sub worktree add -q ../../lw; echo in lw >../lw/f",
                "lw",
                "",
            ),
        ],
    );
    // clean, because rush has another letter than git for a change in it, see issue 292
    check(
        "around",
        &["git status --short", "git log --format=%s"],
        true,
        &[Case("its parent", "git -C ../p/sub checkout -q f", "p", "")],
    );
}

//! Issue 228: `git push` to a local bare repository updates the same refs as real git.
//!
//! Each case runs in three copies of one fixture, one after the other at the same path: real
//! git, rush, and rush in strict mode.
//! Strict mode runs no git, so it shows whether rush answers the form itself, and that a
//! form which is left to git has no effect before that decision.
//!
//! Not compared: the reflog of the local tracking ref, which the native push does not write.

mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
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

fn run(root: &Path, dir: &str, program: &str, args: &[&str], strict: bool) -> (i32, String) {
    let mut c = common::command(program);
    c.args(args)
        .current_dir(root.join(dir))
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_GLOBAL", root.join("global"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(std::process::Stdio::null());
    for who in ["AUTHOR", "COMMITTER"] {
        c.env(format!("GIT_{who}_NAME"), "Rush Test")
            .env(format!("GIT_{who}_EMAIL"), "test@rush.local")
            .env(format!("GIT_{who}_DATE"), "1734150000 +0800");
    }
    if strict {
        c.env("RUSH_TOOL_STRICT", "1");
    }
    let o = c.output().unwrap();
    let text = format!(
        "--- stdout\n{}--- stderr\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    (o.status.code().unwrap_or(-1), text)
}

fn sh(root: &Path, script: &str) {
    let script = format!("git() {{ '{}' \"$@\"; }}\n{script}", *GIT);
    let (code, text) = run(root, ".", "/bin/sh", &["-ec", &script], false);
    assert_eq!(code, 0, "{script}\n{text}");
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        let next = to.join(e.file_name());
        let kind = e.file_type().unwrap();
        if kind.is_dir() {
            copy(&e.path(), &next);
        } else if kind.is_symlink() {
            symlink(fs::read_link(e.path()).unwrap(), next).unwrap();
        } else {
            fs::copy(e.path(), next).unwrap();
        }
    }
}

/// Every file below `dir` with its content, sorted.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut all = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let kind = e.file_type().unwrap();
        if kind.is_dir() {
            all.extend(files(&e.path()));
        } else if kind.is_symlink() {
            let target = fs::read_link(e.path()).unwrap().into_os_string();
            all.push((e.path(), target.into_encoded_bytes()));
        } else {
            all.push((e.path(), fs::read(e.path()).unwrap()));
        }
    }
    all.sort();
    all
}

/// The refs of all repositories, the reflogs of the remote, and what a hook wrote.
fn state(root: &Path) -> String {
    let format = "--format=%(refname) %(objectname) %(symref)";
    let names = fs::read_dir(root).unwrap().flatten();
    let mut remotes: Vec<String> = names
        .map(|e| e.file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".git"))
        .collect();
    remotes.sort();
    let mut all = String::new();
    for remote in remotes {
        // Without `--git-dir`, git would read `.git` in the folder in place of the folder.
        let inner = root.join(&remote).join(".git/HEAD").is_file();
        for dir in [".", ".git"].iter().take(1 + usize::from(inner)) {
            let git_dir = format!("--git-dir={dir}");
            let args = [git_dir.as_str(), "for-each-ref", format];
            let (code, refs) = run(root, &remote, &GIT, &args, false);
            assert_eq!(code, 0, "{refs}");
            all += &format!("--- {remote}/{dir}\n{refs}");
        }
    }
    for dir in ["r.git/logs", "w/.git/refs", "d/r.git/refs", "hook"] {
        for (path, content) in files(&root.join(dir)) {
            let name = path.strip_prefix(root).unwrap().display();
            all += &format!("--- {name}\n{}", String::from_utf8_lossy(&content));
        }
    }
    all
}

struct Case {
    setup: &'static str,
    /// Where the push runs.
    dir: &'static str,
    /// The arguments before `push`.
    before: &'static str,
    /// The arguments. `%/` is the directory of the fixture.
    push: &'static str,
    native: bool,
}

/// Runs the cases on several threads and fails with all differences.
fn check(tag: &str, cases: &[Case]) {
    let tmp = TempDir(std::env::temp_dir().join(format!("rush-push-{}-{tag}", std::process::id())));
    let _ = fs::remove_dir_all(&tmp.0);
    let fixture = tmp.0.join("fixture");
    fs::create_dir_all(fixture.join("w")).unwrap();
    // The remote has the first commit in `main`; the local `main` is one commit ahead.
    sh(
        &fixture,
        "git config --file global core.fsync none
        git init -q --template= --bare -b main r.git
        cd w
        git init -q --template= -b main
        git remote add origin ../r.git
        echo 1 >a; git add a; git commit -qm c1
        git push -qu origin main
        git branch old
        echo 2 >a; git commit -qam c2
        git branch feat/x
        git tag v1; git tag -a a1 -m a1
        git tag both old; git branch both",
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
                    let line = format!("## {} [{}]\n{why}", case.push, case.setup);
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

fn compare(fixture: &Path, dir: &Path, case: &Case) -> Option<String> {
    let (root, ready) = (dir.join("t"), dir.join("ready"));
    copy(fixture, &root);
    if !case.setup.is_empty() {
        sh(&root, case.setup);
    }
    fs::rename(&root, &ready).unwrap();

    let push = |program: &str, strict: bool| {
        let _ = fs::remove_dir_all(&root);
        copy(&ready, &root);
        let words = case.push.replace("%/", &format!("{}/", root.display()));
        let mut args: Vec<&str> = case.before.split_whitespace().collect();
        args.push("push");
        if program == common::RUSH {
            args.splice(0..0, ["-c", "git \"$@\"", "git"]);
        }
        args.extend(words.split(' ').filter(|w| !w.is_empty()));
        run(&root, case.dir, program, &args, strict)
    };

    let (want, want_state) = (push(&GIT, false), state(&root));
    let (got, got_state) = (push(common::RUSH, false), state(&root));
    if (&want, &want_state) != (&got, &got_state) {
        return Some(format!(
            "git: {}\n{}{want_state}\nrush: {}\n{}{got_state}",
            want.0, want.1, got.0, got.1
        ));
    }

    let (code, text) = push(common::RUSH, true);
    let native = !text.contains("not an in-process form");
    if native != case.native {
        return Some(format!("native: {native}, exit {code}\n{text}"));
    }
    if !native {
        // everything, with the objects, is as before
        let after = files(&root);
        fs::remove_dir_all(&root).unwrap();
        copy(&ready, &root);
        if code != 125 || after != files(&root) {
            return Some(format!("strict mode had an effect, exit {code}\n{text}"));
        }
    }
    None
}

fn cases(native: bool, list: &[(&'static str, &'static str)]) -> Vec<Case> {
    let case = |&(setup, push)| Case {
        setup,
        dir: "w",
        before: "",
        push,
        native,
    };
    list.iter().map(case).collect()
}

/// The short names that rush pushes itself, for each way to name the remote.
#[test]
fn plain_branch_names_stay_native() {
    let furl = "git -C w remote add furl \"file://$PWD/r.git\"";
    check(
        "native",
        &cases(
            true,
            &[
                ("", "origin main"),
                ("", "origin main:z"),
                ("", "-q origin main:z"),
                ("", "origin feat/x"),
                ("", "origin feat/x:y/z"),
                ("", "origin old:main"),
                ("", "origin main:heads/z"),
                ("", "origin"),
                ("", ""),
                (furl, "furl main"),
                (furl, "furl main:z"),
                ("", "../r.git main:z"),
                ("", "%/r.git main:z"),
                ("", "file://%/r.git main:z"),
                ("git -C r.git pack-refs --all", "origin main"),
                (
                    "git -C r.git config core.logAllRefUpdates false",
                    "origin main",
                ),
                // the settings of the local repository are not those of the remote
                (
                    "git -C w config core.logAllRefUpdates always",
                    "origin main",
                ),
            ],
        ),
    );
}

#[test]
fn full_ref_names() {
    let furl = "git -C w remote add furl \"file://$PWD/r.git\"";
    check(
        "full",
        &cases(
            false,
            &[
                ("", "origin main:refs/heads/z"),
                ("", "origin main:refs/heads/main"),
                ("", "origin old:refs/heads/main"),
                ("", "origin main:refs/tags/v"),
                ("", "origin main:refs/notes/n"),
                ("", "origin main:refs/x/y"),
                ("", "origin main:refs/z"),
                ("", "origin main:refs/heads"),
                ("", "origin main:refs/heads/main/sub"),
                ("", "-q origin main:refs/heads/z"),
                ("", "origin refs/heads/main"),
                ("", "origin refs/heads/main:z"),
                ("", "origin refs/heads/main:refs/heads/z"),
                ("", "origin refs/tags/v1"),
                (furl, "furl main:refs/heads/z"),
                ("", "../r.git main:refs/heads/z"),
                ("", "%/r.git main:refs/heads/z"),
                ("", "file://%/r.git main:refs/heads/z"),
                // a local branch with `refs/heads/` in its own name
                (
                    "git -C w update-ref refs/heads/refs/heads/main old",
                    "origin refs/heads/main",
                ),
            ],
        ),
    );
}

/// The file system may ignore the case of a name, and stores a decomposed letter as it is.
#[test]
fn names_that_differ_in_case_or_form() {
    let packed = "git -C r.git pack-refs --all";
    check(
        "case",
        &cases(
            false,
            &[
                ("", "origin main:MAIN"),
                ("", "origin main:Main/x"),
                (packed, "origin main:Main/x"),
                ("git -C r.git branch a/b main", "origin main:A"),
                ("git -C r.git branch a/b main", "origin main:A/B"),
                ("", "origin MAIN"),
                ("", "origin MAIN:z"),
                ("", "origin FEAT/x"),
                ("", "origin feat/X:z"),
                ("git -C w pack-refs --all", "origin MAIN"),
                ("", "origin main:e\u{301}"),
                ("git -C r.git branch \u{e9} main", "origin main:e\u{301}"),
            ],
        ),
    );
}

/// Forms that were left to git before, and stay so.
#[test]
fn other_refspecs_and_options() {
    check(
        "other",
        &cases(
            false,
            &[
                ("", "origin HEAD"),
                ("", "origin HEAD:z"),
                ("", "origin HEAD:refs/heads/z"),
                ("", "origin +main"),
                ("", "origin +main:refs/heads/z"),
                ("", "origin +old:main"),
                ("", "origin :main"),
                ("", "origin :refs/heads/main"),
                ("", "--delete origin main"),
                ("", "origin main:z feat/x"),
                ("", "origin main:refs/heads/z feat/x:refs/heads/y"),
                ("", "--force-with-lease origin old:main"),
                ("", "--force-with-lease=main origin old:refs/heads/main"),
                ("", "--tags origin"),
                ("", "origin v1"),
                ("", "origin v1:z"),
                ("", "origin a1"),
                ("", "origin tag v1"),
                ("", "origin main:@"),
                ("", "origin main:z.lock/a"),
            ],
        ),
    );
}

/// Git looks for a short name in more places than `refs/heads`.
#[test]
fn short_names_that_mean_another_ref() {
    check(
        "short",
        &cases(
            false,
            &[
                ("", "origin main:heads/main"),
                ("", "origin both"),
                ("", "origin both:z"),
                ("git -C w pack-refs --all", "origin both"),
                ("git -C r.git tag z main", "origin main:z"),
                ("git -C r.git tag z main", "origin old:z"),
                ("git -C r.git tag main main", "origin main:main"),
                (
                    "git -C r.git tag z main; git -C r.git branch z main",
                    "origin main:z",
                ),
                (
                    "git -C r.git tag z main; git -C r.git pack-refs --all",
                    "origin main:z",
                ),
                ("git -C r.git update-ref refs/z main", "origin main:z"),
                (
                    "git -C r.git update-ref refs/remotes/z main",
                    "origin main:z",
                ),
                (
                    "git -C r.git update-ref refs/remotes/z/HEAD main",
                    "origin main:z",
                ),
                (
                    "git -C w symbolic-ref refs/heads/s refs/heads/main",
                    "origin s",
                ),
                (
                    "git -C r.git symbolic-ref refs/heads/z refs/heads/main",
                    "origin main:z",
                ),
                (
                    "git -C r.git symbolic-ref refs/heads/z refs/heads/none",
                    "origin main:z",
                ),
            ],
        ),
    );
}

/// What the remote refuses, or does more than to move the ref.
#[test]
fn remotes_that_need_git() {
    let packed = "git -C r.git branch a/b main; git -C r.git pack-refs --all";
    check(
        "remote",
        &cases(
            false,
            &[
                ("git -C r.git pack-refs --all", "origin main:main/sub"),
                ("git -C r.git pack-refs --all", "origin main:main/sub/deep"),
                (packed, "origin main:a"),
                ("git -C r.git branch a/b main", "origin main:a"),
                (
                    "git -C r.git worktree add -q -b z ../rw main",
                    "origin main:z",
                ),
                (
                    "git -C r.git config core.logAllRefUpdates true",
                    "origin main",
                ),
                (
                    "git -C r.git config core.logAllRefUpdates true",
                    "origin main:z",
                ),
                (
                    "git -C r.git config core.logAllRefUpdates always",
                    "origin main:refs/tags/v",
                ),
                (
                    "git config --file global core.logAllRefUpdates true",
                    "origin main",
                ),
                (
                    "mkdir -p r.git/logs/refs/heads; touch r.git/logs/refs/heads/main",
                    "origin main",
                ),
                (
                    "git -C r.git config transfer.hideRefs refs/heads",
                    "origin main",
                ),
                (
                    "git -C r.git config receive.hideRefs refs/heads/main",
                    "origin main",
                ),
            ],
        ),
    );
}

/// Hooks, settings and histories that git looks at before or after it moves the ref.
#[test]
fn hooks_settings_and_histories() {
    macro_rules! hook {
        ($repo:literal, $name:literal) => {
            concat!(
                "mkdir -p hook ",
                $repo,
                "/hooks; printf '#!/bin/sh\\necho ran >%s/hook/ran\\n' \"$PWD\" >",
                $repo,
                "/hooks/",
                $name,
                "; chmod +x ",
                $repo,
                "/hooks/",
                $name
            )
        };
    }
    check(
        "settings",
        &cases(
            false,
            &[
                (hook!("r.git", "post-update"), "origin main"),
                (hook!("r.git", "reference-transaction"), "origin main"),
                (hook!("w/.git", "reference-transaction"), "origin main"),
                (
                    "git -C r.git config receive.updateServerInfo true",
                    "origin main",
                ),
                ("git -C r.git config receive.maxInputSize 1", "origin main"),
                (
                    "git -C r.git config receive.procReceiveRefs refs/heads",
                    "origin main",
                ),
                (
                    "git -C r.git config transfer.fsckObjects true",
                    "origin main",
                ),
                (
                    "git -C r.git config core.sharedRepository group",
                    "origin main:z",
                ),
                ("git -C w config protocol.allow never", "origin main"),
                ("git -C w config protocol.file.allow never", "../r.git main"),
                (
                    "mv w full; git clone -q --template= --depth=1 \"file://$PWD/full\" w
                    git -C w remote set-url origin ../r.git",
                    "origin main:z",
                ),
                ("git -C w replace --graft main", "origin main"),
            ],
        ),
    );
}

/// Git resolves a relative path from the top of the worktree.
#[test]
fn relative_remote_in_a_subdirectory() {
    let setup = "mkdir w/sub; git init -q --template= --bare -b main w/r.git";
    let mut list = cases(
        false,
        &[
            (setup, "origin main:z"),
            (setup, "../r.git main:z"),
            (setup, "../../r.git main:z"),
        ],
    );
    list.extend(cases(true, &[(setup, "%/r.git main:z")]));
    for case in &mut list {
        case.dir = "w/sub";
    }
    check("subdir", &list);
}

/// Issue 290: git decodes `%XX` in a `file://` URL. `%72.git` is `r.git`, also when a directory
/// with the name `%72.git` exists.
#[test]
fn file_urls_with_a_percent_sign() {
    let both = "cp -R r.git %72.git; git -C w remote add p \"file://$PWD/%72.git\"";
    let origin = "cp -R r.git %72.git; git -C w remote set-url origin \"file://$PWD/%72.git\"";
    check(
        "percent",
        &cases(
            false,
            &[
                (both, "p main"),
                (both, "p main:z"),
                (both, "-q p main:z"),
                (both, "file://%/%72.git main:z"),
                (origin, ""),
                (origin, "origin"),
                (origin, "origin main"),
                // lower case, and a character that is not a letter
                (
                    "cp -R r.git r%2egit; git -C w remote add p \"file://$PWD/r%2egit\"",
                    "p main:z",
                ),
                // in a directory above the repository
                (
                    "mkdir d %64; cp -R r.git d; cp -R r.git %64
                    git -C w remote add p \"file://$PWD/%64/r.git\"",
                    "p main:z",
                ),
                // only one of the two exists
                ("git -C w remote add p \"file://$PWD/%72.git\"", "p main:z"),
                (
                    "cp -R r.git p%41.git; git -C w remote add p \"file://$PWD/p%41.git\"",
                    "p main:z",
                ),
                // `%25` is a percent sign, and is decoded once
                (
                    "cp -R r.git %72.git; cp -R r.git %2572.git
                    git -C w remote add p \"file://$PWD/%2572.git\"",
                    "p main:z",
                ),
                // git does not decode these
                (
                    "cp -R r.git p%zz.git; git -C w remote add p \"file://$PWD/p%zz.git\"",
                    "p main:z",
                ),
                (
                    "cp -R r.git p%00.git; git -C w remote add p \"file://$PWD/p%00.git\"",
                    "p main:z",
                ),
                // the URL comes from another setting
                (
                    "cp -R r.git %72.git; git init -q --bare o.git
                    git -C w remote add p \"file://$PWD/o.git\"
                    git -C w config remote.p.pushurl \"file://$PWD/%72.git\"",
                    "p main:z",
                ),
                (
                    "cp -R r.git %72.git
                    git -C w config \"url.file://$PWD/%72.git.insteadOf\" there:
                    git -C w remote add p there:",
                    "p main:z",
                ),
            ],
        ),
    );
}

/// Git does not decode a path that is not a URL, and only `%` has a meaning in a URL.
#[test]
fn other_special_characters_stay_native() {
    let both = "cp -R r.git %72.git; git -C w remote add p \"$PWD/%72.git\"";
    check(
        "literal",
        &cases(
            true,
            &[
                (both, "p main:z"),
                (both, "%/%72.git main:z"),
                (both, "../%72.git main:z"),
                (
                    "cp -R r.git 'a?b#c+d@e.git'; cp -R r.git a
                    git -C w remote add p \"file://$PWD/a?b#c+d@e.git\"",
                    "p main:z",
                ),
            ],
        ),
    );
}

/// The other commands that take the same URL read from the decoded path too.
#[test]
fn other_commands_with_a_percent_sign_in_the_url() {
    let name = format!("rush-push-{}-commands", std::process::id());
    let tmp = TempDir(std::env::temp_dir().join(name));
    let _ = fs::remove_dir_all(&tmp.0);
    let ready = tmp.0.join("ready");
    fs::create_dir_all(ready.join("w")).unwrap();
    // `r.git` and `%72.git` have another commit in `main`.
    sh(
        &ready,
        "git init -q --template= --bare -b main r.git
        cp -R r.git %72.git
        cd w
        git init -q --template= -b main
        git commit -q --allow-empty -m c1
        git push -q ../r.git main
        git commit -q --allow-empty -m c2
        git push -q ../%72.git main
        git reset -q --hard HEAD^",
    );
    let root = tmp.0.join("t");
    let run_copy = |program: &str, words: &str| {
        let _ = fs::remove_dir_all(&root);
        copy(&ready, &root);
        let url = format!("file://{}/%72.git", root.display());
        sh(&root, &format!("git -C w remote add origin '{url}'"));
        let mut args: Vec<&str> = words.split(' ').collect();
        if program == common::RUSH {
            args.splice(0..0, ["-c", "git \"$@\"", "git"]);
        }
        let result = run(&root, "w", program, &args, false);
        let refs = ["for-each-ref", "--format=%(refname) %(objectname)"];
        let dir = if root.join("c").exists() { "c" } else { "w" };
        let refs = run(&root, dir, &GIT, &refs, false);
        let head = fs::read_to_string(root.join("w/.git/FETCH_HEAD")).ok();
        (result, refs, head)
    };
    for words in [
        "fetch origin",
        "pull -q --ff-only origin main",
        "ls-remote origin",
        "clone -q %72.git ../c",
    ] {
        let url = format!("file://{}/%72.git", root.display());
        let words = words.replace("%72.git", &url);
        let want = run_copy(&GIT, &words);
        assert_eq!(want.0 .0, 0, "{words}: {want:?}");
        assert_eq!(want, run_copy(common::RUSH, &words), "{words}");
    }
}

/// Issue 302: git takes `<path>/.git` before `<path>`, also when `<path>` is a repository.
#[test]
fn a_dot_git_inside_the_remote() {
    let both = "cp -R r.git n.git; cp -R r.git n.git/.git";
    let named = "cp -R r.git n.git; cp -R r.git n.git/.git
        git -C w remote set-url origin ../n.git";
    let other = "cp -R r.git n.git; cp -R r.git other.git";
    let gitfile = format!("{other}; echo 'gitdir: ../other.git' >n.git/.git");
    let link = format!("{other}; ln -s ../other.git n.git/.git");
    check(
        "dot-git",
        &cases(
            false,
            &[
                (both, "../n.git main:z"),
                (both, "%/n.git main:z"),
                (both, "file://%/n.git main:z"),
                (both, "-q ../n.git main:z"),
                (named, "origin main"),
                (named, "origin"),
                (gitfile.leak(), "../n.git main:z"),
                (link.leak(), "../n.git main:z"),
                // git does not use these, or fails on them
                ("cp -R r.git n.git; mkdir n.git/.git", "../n.git main:z"),
                (
                    "cp -R r.git n.git; ln -s ../none n.git/.git",
                    "../n.git main:z",
                ),
                (
                    "cp -R r.git n.git; echo junk >n.git/.git",
                    "../n.git main:z",
                ),
            ],
        ),
    );
}

/// Git resolves a relative path from the top of the worktree that `-C` names, not from the
/// directory of the rush process. `d/r.git` and `r.git` are two repositories.
#[test]
fn relative_remote_with_dash_c() {
    let setup = "mkdir d; cp -R w d/w; cp -R r.git d/r.git";
    let named = "mkdir d; cp -R w d/w; cp -R r.git d/r.git
        git -C d/w remote add p ../r.git";
    let mut list = cases(
        true,
        &[
            (setup, "../r.git main:z"),
            (setup, "origin main:z"),
            (named, "p main:z"),
        ],
    );
    for case in &mut list {
        case.dir = "d";
        case.before = "-C w";
    }
    check("dash-c", &list);
}

/// Git takes the URL of a remote without `remote.<name>.url` from `remotes/<name>` or
/// `branches/<name>`, also when a directory with that name exists (issue 303).
#[test]
fn remotes_and_branches_files() {
    let repos = "cp -R r.git other.git; cp -R r.git w/p; mkdir w/.git/remotes w/.git/branches";
    let remotes = format!("{repos}; echo \"URL: $PWD/other.git\" >w/.git/remotes/p");
    let branches = format!("{repos}; echo \"$PWD/other.git\" >w/.git/branches/p");
    let fetch_only =
        format!("{remotes}; git -C w config remote.p.fetch '+refs/heads/*:refs/remotes/p/*'");
    check(
        "remotes-file",
        &cases(
            false,
            &[
                (remotes.clone().leak(), "p main:z"),
                (remotes.clone().leak(), "-q p main:z"),
                (branches.clone().leak(), "p main:z"),
                (fetch_only.leak(), "p main:z"),
            ],
        ),
    );
    // A linked worktree reads the files of the common directory.
    let worktree = "git -C w worktree add -q -b side ../wt main; cp -R r.git wt/p";
    let mut list = cases(
        false,
        &[
            (format!("{remotes}; {worktree}").leak(), "p main:z"),
            (format!("{branches}; {worktree}").leak(), "p main:z"),
        ],
    );
    for case in &mut list {
        case.dir = "wt";
    }
    check("remotes-file-wt", &list);
    // The file of another remote changes nothing.
    check(
        "remotes-file-other",
        &cases(true, &[(remotes.leak(), "origin main:z")]),
    );
}

/// Git asks more of a repository than `HEAD` and `objects`, and takes the next candidate of
/// the path or fails (issue 312). Rush leaves all of these to git.
#[test]
fn broken_remote_repositories() {
    let both = "cp -R r.git n.git; cp -R r.git n";
    let cases_of = |damage: &str| -> &'static str { format!("{both}; {damage}").leak() };
    check(
        "broken",
        &cases(
            false,
            &[
                (cases_of("mv n/refs n/gone"), "../n main:z"),
                (cases_of("echo junk >n/HEAD"), "../n main:z"),
                (cases_of(": >n/HEAD"), "../n main:z"),
                (cases_of("echo 'ref: HEAD' >n/HEAD"), "../n main:z"),
                (
                    "mkdir n; cp -R r.git n/.git; echo junk >n/.git/HEAD",
                    "../n main:z",
                ),
                // `commondir` puts the refs in another repository
                (
                    "cp -R r.git n.git; cp -R r.git other.git; echo ../other.git >n.git/commondir",
                    "../n.git main:z",
                ),
            ],
        ),
    );
    // Other forms of `HEAD` that git takes.
    check(
        "whole",
        &cases(
            true,
            &[
                (
                    "git -C r.git update-ref --no-deref HEAD main",
                    "origin main:z",
                ),
                ("ln -sf refs/heads/main r.git/HEAD", "origin main:z"),
                ("git -C r.git pack-refs --all", "origin main:z"),
            ],
        ),
    );
}

/// An empty URL is not the worktree itself.
#[test]
fn empty_url() {
    check(
        "empty-url",
        &cases(false, &[("git -C w config remote.p.url ''", "p main:z")]),
    );
}

/// Forms in which rush read another URL than git, or wrote where git refuses.
#[test]
fn urls_and_settings_that_git_reads_in_another_way() {
    // `p` is a remote with the given line in the local config.
    let section = |repos: &str, line: &str| -> &'static str {
        format!("{repos}; printf '[remote \"p\"]\\n{line}\\n' >>w/.git/config").leak()
    };
    let tilde = "cp -R r.git x.git; mkdir 'w/~'; cp -R r.git 'w/~/x.git'
        git -C w remote add p '~/x.git'";
    check(
        "url",
        &cases(
            false,
            &[
                (tilde, "p main:z"),
                (tilde, "~/x.git main:z"),
                // git ignores the settings of a remote whose name starts with `/`
                (
                    "cp -R r.git a.git; git -C w config \"remote.$PWD/a.git.url\" \"$PWD/r.git\"",
                    "%/a.git main:z",
                ),
                // git skips the blanks before the first character of a value
                (
                    section(
                        "cp -R r.git w/r.git; cp -R r.git 'w/  r.git'",
                        "url = \"\"  r.git",
                    ),
                    "p main:z",
                ),
                // git keeps a CR that does not end a line
                (
                    section(
                        "cp -R r.git ab.git; cp -R r.git \"$(printf 'a\\rb.git')\"",
                        "url = ../a\\rb.git",
                    ),
                    "p main:z",
                ),
                // git fails on a `url` without a value
                (section("cp -R r.git w/true", "url"), "p main:z"),
                // git refuses a branch with two upstreams
                (
                    "git -C w config branch.main.merge refs/heads/other
                    git -C w config --add branch.main.merge refs/heads/main",
                    "",
                ),
            ],
        ),
    );
}

/// A `.git` that git does not take for a repository: git uses the one above it.
#[test]
fn a_broken_repository_below_a_good_one() {
    let broken = "cp -R r.git o.git; mkdir w/sub; cp -R w/.git w/sub/.git
        git config --file w/sub/.git/config remote.origin.url \"$PWD/o.git\"";
    let head = format!("{broken}; echo 'ref: bogus/x' >w/sub/.git/HEAD");
    let refs = format!(
        "{broken}; git --git-dir=w/sub/.git pack-refs --all; mv w/sub/.git/refs w/sub/.git/gone"
    );
    let mut list = cases(
        false,
        &[
            (head.leak(), "origin main:z"),
            (refs.leak(), "origin main:z"),
        ],
    );
    for case in &mut list {
        case.dir = "w/sub";
    }
    check("nested", &list);
}

/// A `HEAD` that is a symlink to a branch without a commit is a repository to git.
#[test]
fn an_unborn_symlink_head_below_another_repository() {
    let setup = "cp -R r.git r2.git; git -C w remote add o \"$PWD/r.git\"
        git init -q --template= -b main w/in
        git -C w/in commit -q --allow-empty -m inner
        git -C w/in remote add o \"$PWD/r2.git\"
        ln -sfn refs/heads/unborn w/in/.git/HEAD";
    let mut list = cases(false, &[(setup, "o main:z")]);
    list[0].dir = "w/in";
    check("unborn", &list);
}

/// Git reads a relative config path from the top of the worktree, not from where it started.
#[test]
fn relative_paths_of_config_files() {
    let name = format!("rush-push-{}-relative", std::process::id());
    let tmp = TempDir(std::env::temp_dir().join(name));
    let ready = tmp.0.join("ready");
    let root = tmp.0.join("t");
    let _ = fs::remove_dir_all(&tmp.0);
    fs::create_dir_all(ready.join("w")).unwrap();
    // The files in `w` send the push to `r2.git`. The files outside of `w` are empty.
    sh(
        &ready,
        ": >global
        git init -q --template= --bare -b main r.git
        cp -R r.git r2.git
        mkdir h x w/h w/x w/x/git
        printf '[url \"../r2.git\"]\\n\\tinsteadOf = ../r.git\\n' >w/gc
        cp w/gc w/h/.gitconfig
        cp w/gc w/x/git/config
        : >gc
        cd w
        git init -q --template= -b main
        git commit -q --allow-empty -m c1",
    );
    for (vars, unset_global) in [
        ("GIT_CONFIG_GLOBAL=gc", false),
        ("GIT_CONFIG_SYSTEM=gc GIT_CONFIG_NOSYSTEM=0", false),
        ("HOME=h", true),
        ("XDG_CONFIG_HOME=x", true),
    ] {
        let script = format!("{vars} git -C w push ../r.git main:z");
        let push = |program: &str, shell: &[&str], strict: bool| {
            let _ = fs::remove_dir_all(&root);
            copy(&ready, &root);
            let mut c = common::command(program);
            c.args(shell)
                .current_dir(&root)
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &root)
                .env("LC_ALL", "C")
                .env("GIT_CONFIG_GLOBAL", root.join("global"))
                .env("GIT_CONFIG_NOSYSTEM", "1");
            if unset_global {
                c.env_remove("GIT_CONFIG_GLOBAL");
            }
            if strict {
                c.env("RUSH_TOOL_STRICT", "1");
            }
            let code = c.output().unwrap().status.code();
            let refs = |dir: &str| {
                let git_dir = format!("--git-dir={dir}");
                let args = [git_dir.as_str(), "for-each-ref", "--format=%(refname)"];
                run(&root, ".", &GIT, &args, false).1
            };
            (code, refs("r.git"), refs("r2.git"))
        };
        let real = script.replace("git -C", &format!("'{}' -C", *GIT));
        let want = push("/bin/sh", &["-c", &real], false);
        assert_eq!(want.0, Some(0), "{vars}: {want:?}");
        assert!(want.2.contains("refs/heads/z"), "{vars}: {want:?}");
        assert_eq!(want, push(common::RUSH, &["-c", &script], false), "{vars}");
        assert_eq!(
            push(common::RUSH, &["-c", &script], true).0,
            Some(125),
            "{vars}"
        );
    }
}

#[test]
fn a_bare_repository_that_git_must_not_use() {
    let setup = "git clone -q --bare --template= w c
        git -C c remote set-url origin \"$PWD/r.git\"
        git config --file global safe.bareRepository explicit";
    let mut list = cases(false, &[(setup, "origin main:z")]);
    list[0].dir = "c";
    check("safe-bare", &list);
}

/// A variable that the shell removed does not name a config file any more.
#[test]
fn unset_variables_that_name_config_files() {
    let name = format!("rush-push-{}-unset", std::process::id());
    let tmp = TempDir(std::env::temp_dir().join(name));
    let _ = fs::remove_dir_all(&tmp.0);
    fs::create_dir_all(tmp.0.join("w")).unwrap();
    // `~/.gitconfig`, which git reads without `GIT_CONFIG_GLOBAL`, sends the push to `o.git`.
    sh(
        &tmp.0,
        ": >global
        git init -q --template= --bare -b main r.git
        cp -R r.git o.git
        git config --file .gitconfig \"url.$PWD/o.git.insteadOf\" \"$PWD/r.git\"
        cd w
        git init -q --template= -b main
        git commit -q --allow-empty -m c1
        git remote add p \"${PWD%/w}/r.git\"",
    );
    let script = "cd w && unset GIT_CONFIG_GLOBAL && git push p main:z";
    let (code, text) = run(&tmp.0, ".", common::RUSH, &["-c", script], true);
    assert_eq!(code, 125, "{text}");
    let (code, text) = run(&tmp.0, ".", common::RUSH, &["-c", script], false);
    assert_eq!(code, 0, "{text}");
    let refs = ["--git-dir=o.git", "for-each-ref", "--format=%(refname)"];
    let (_, text) = run(&tmp.0, ".", &GIT, &refs, false);
    assert!(text.contains("refs/heads/z"), "{text}");
}

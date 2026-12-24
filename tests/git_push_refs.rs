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
        if e.file_type().unwrap().is_dir() {
            copy(&e.path(), &next);
        } else {
            fs::copy(e.path(), next).unwrap();
        }
    }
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

/// The refs of both repositories, the reflogs of the remote, and what a hook wrote.
fn state(root: &Path) -> String {
    let format = "--format=%(refname) %(objectname) %(symref)";
    let (code, mut all) = run(root, "r.git", &GIT, &["for-each-ref", format], false);
    assert_eq!(code, 0, "{all}");
    for dir in ["r.git/logs", "w/.git/refs", "hook"] {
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
        let words = case.push.replace('%', root.to_str().unwrap());
        let mut args = vec!["push"];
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

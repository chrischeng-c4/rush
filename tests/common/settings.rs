//! Runs one command in a copy of a repository with the official git, with rush, and with rush
//! in strict mode. Strict mode runs no git, so it shows whether rush answers the command itself,
//! and that a command which is left to git has no effect before that decision.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

/// The program behind `/usr/bin/git`, which on macOS only finds and starts it.
pub static GIT: LazyLock<String> = LazyLock::new(|| {
    let out = super::command("/usr/bin/git").arg("--exec-path").output();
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
    let mut c = super::command(program);
    // a setting of git in the environment of the test run must not take part
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            c.env_remove(name);
        }
    }
    c.env_remove("XDG_CONFIG_HOME");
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
    let out = super::command("/bin/cp")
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
pub struct Case(pub &'static str, pub &'static str, pub bool);

pub fn check(tag: &str, cases: &[Case]) {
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
        let out = if program == super::RUSH {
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
    let (got, got_state) = (go(super::RUSH, false), state(&root));
    if (&want, &want_state) != (&got, &got_state) {
        return Some(format!(
            "git: {want}\n{want_state}\nrush: {got}\n{got_state}"
        ));
    }

    let text = go(super::RUSH, true);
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

//! Issue 189: native git must see a change that keeps size and modification time, and a
//! racily clean entry (file not older than the index), the same way git does.

mod common;

use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use common::{run_in, Out, RUSH};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A time well before any index that a test writes.
const OLD: u64 = 1_600_000_000;

struct Repo {
    root: PathBuf,
    dir: PathBuf,
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn git(dir: &Path, args: &[&str]) -> (i32, String) {
    let out = common::command("/usr/bin/git")
        .arg("--no-optional-locks")
        .args(args)
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Rush Test")
        .env("GIT_AUTHOR_EMAIL", "test@rush.local")
        .env("GIT_COMMITTER_NAME", "Rush Test")
        .env("GIT_COMMITTER_EMAIL", "test@rush.local")
        .output()
        .expect("spawn git");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let (code, stdout) = git(dir, args);
    assert_eq!(code, 0, "git {args:?} failed: {stdout}");
    stdout
}

fn rush_env(dir: &Path, script: &str, strict: bool) -> Out {
    let mut env = vec![
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_AUTHOR_NAME", "Rush Test"),
        ("GIT_AUTHOR_EMAIL", "test@rush.local"),
        ("GIT_COMMITTER_NAME", "Rush Test"),
        ("GIT_COMMITTER_EMAIL", "test@rush.local"),
    ];
    if strict {
        env.push(("RUSH_TOOL_STRICT", "1"));
    }
    run_in(dir, RUSH, &["-c", script], None, &env)
}

/// The command must be answered by rush itself.
fn native(dir: &Path, script: &str) -> Out {
    rush_env(dir, script, true)
}

fn set_mtime(path: &Path, secs: u64) {
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::new(secs, 123_456_000))
        .unwrap();
}

fn write_old(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    set_mtime(path, OLD);
}

/// `main` has `a.txt` = "one\n"; `other` has a different `a.txt`.
fn repo() -> Repo {
    let root = std::env::temp_dir().join(format!(
        "rush-git-racy-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&root);
    let dir = root.join("repo");
    fs::create_dir_all(&dir).unwrap();
    let dir = fs::canonicalize(&dir).unwrap();
    git_ok(&dir, &["init", "-q", "-b", "main"]);
    write_old(&dir.join("a.txt"), "other branch\n");
    write_old(&dir.join("b.txt"), "bee\n");
    git_ok(&dir, &["add", "."]);
    git_ok(&dir, &["commit", "-q", "-m", "other"]);
    git_ok(&dir, &["branch", "other"]);
    write_old(&dir.join("a.txt"), "one\n");
    git_ok(&dir, &["add", "a.txt"]);
    git_ok(&dir, &["commit", "-q", "-m", "one"]);
    Repo { root, dir }
}

/// New content of the same size, then the old modification time again (`touch -r`).
fn change_keeping_mtime(repo: &Repo, path: &Path, text: &str) {
    let reference = repo.root.join("reference");
    let touch = |from: &Path, to: &Path| {
        let ok = common::command("/usr/bin/touch")
            .arg("-r")
            .arg(from)
            .arg(to)
            .status()
            .unwrap()
            .success();
        assert!(ok);
    };
    fs::write(&reference, "").unwrap();
    touch(path, &reference);
    let before = fs::metadata(path).unwrap();
    assert_eq!(before.len(), text.len() as u64);
    // Git compares the change time in whole seconds: the change must come in a later one.
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(path, text).unwrap();
    touch(&reference, path);
    let after = fs::metadata(path).unwrap();
    assert_eq!(
        (before.mtime(), before.mtime_nsec()),
        (after.mtime(), after.mtime_nsec())
    );
}

fn sha1(data: &[u8]) -> Vec<u8> {
    let mut child = common::command("/usr/bin/shasum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(data).unwrap();
    let out = child.wait_with_output().unwrap().stdout;
    let hex = std::str::from_utf8(&out[..40]).unwrap();
    (0..20)
        .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
        .collect()
}

/// Rewrite the entry of `name` in a version 2 index, then the checksum.
fn patch_index(dir: &Path, name: &str, patch: impl FnOnce(&mut [u8])) {
    patch_index_file(&dir.join(".git/index"), name, patch);
}

fn patch_index_file(path: &Path, name: &str, patch: impl FnOnce(&mut [u8])) {
    let mut data = fs::read(path).unwrap();
    assert_eq!(&data[4..8], 2u32.to_be_bytes());
    let mut pos = 12;
    loop {
        let len = (u16::from_be_bytes([data[pos + 60], data[pos + 61]]) & 0x0fff) as usize;
        if &data[pos + 62..pos + 62 + len] == name.as_bytes() {
            break;
        }
        pos += (62 + len + 8) / 8 * 8;
    }
    patch(&mut data[pos..pos + 62]);
    let end = data.len() - 20;
    let sum = sha1(&data[..end]);
    data[end..].copy_from_slice(&sum);
    fs::write(path, data).unwrap();
}

/// A racily clean entry: the file changed, every recorded stat value still matches, and
/// the index is not newer than the file. Git itself must read the content here.
fn make_racy(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::write(&path, text).unwrap();
    set_mtime(&path, OLD);
    record_stat(&dir.join(".git/index"), &path, name);
    set_mtime(&dir.join(".git/index"), OLD);
}

/// Make the entry of `name` record the stat values that `path` has now.
fn record_stat(index: &Path, path: &Path, name: &str) {
    let m = fs::metadata(path).unwrap();
    patch_index_file(index, name, |e| {
        for (i, v) in [
            m.ctime() as u32,
            m.ctime_nsec() as u32,
            m.mtime() as u32,
            m.mtime_nsec() as u32,
            m.dev() as u32,
            m.ino() as u32,
        ]
        .into_iter()
        .enumerate()
        {
            e[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        e[28..32].copy_from_slice(&m.uid().to_be_bytes());
        e[32..36].copy_from_slice(&m.gid().to_be_bytes());
        e[36..40].copy_from_slice(&(m.len() as u32).to_be_bytes());
    });
}

/// In the same second as `path` and not earlier than either of its times: 1 µs after
/// the newer one, or the last nanosecond of the second if the file was written in its
/// last microsecond. The index never falls into the next second.
fn set_index_just_after(index: &Path, path: &Path) {
    let m = fs::metadata(path).unwrap();
    let newest = (m.mtime(), m.mtime_nsec()).max((m.ctime(), m.ctime_nsec()));
    set_time(index, newest.0, (newest.1 + 1_000).min(999_999_999));
}

/// Every stat value matches and the content differs, in an index that is newer than the
/// file by less than a second. Git compares seconds here, so it reads the content.
fn make_same_second(index: &Path, path: &Path, name: &str, text: &str) {
    fs::write(path, text).unwrap();
    record_stat(index, path, name);
    set_index_just_after(index, path);
}

fn assert_same_as_git(dir: &Path, args: &str) {
    let rush = native(dir, &format!("git {args}"));
    let (code, stdout) = git(dir, &args.split(' ').collect::<Vec<_>>());
    assert_eq!(
        (rush.code, rush.stdout.as_str()),
        (code, stdout.as_str()),
        "git {args}: {}",
        rush.stderr
    );
}

fn assert_reads_match(dir: &Path) {
    let (_, status) = git(dir, &["status", "--porcelain"]);
    assert_eq!(status, " M a.txt\n", "the fixture is not a change for git");
    for args in [
        "status --porcelain",
        "status --short",
        "diff",
        "diff --name-status",
        "diff HEAD",
    ] {
        assert_same_as_git(dir, args);
    }
}

fn assert_switch_keeps_the_change(dir: &Path, verb: &str) {
    let out = rush_env(dir, &format!("git {verb} other"), false);
    assert_ne!(out.code, 0, "{verb} went through: {}", out.stderr);
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "two\n");
    assert_eq!(git_ok(dir, &["branch", "--show-current"]), "main\n");
}

#[test]
fn restored_mtime_shows_in_status_and_diff() {
    let r = repo();
    change_keeping_mtime(&r, &r.dir.join("a.txt"), "two\n");
    assert_reads_match(&r.dir);
}

#[test]
fn restored_mtime_survives_switch_and_checkout() {
    for verb in ["switch", "checkout"] {
        let r = repo();
        change_keeping_mtime(&r, &r.dir.join("a.txt"), "two\n");
        assert_switch_keeps_the_change(&r.dir, verb);
    }
}

#[test]
fn restored_mtime_blocks_worktree_remove() {
    let r = repo();
    let wt = r.root.join("wt");
    git_ok(
        &r.dir,
        &["worktree", "add", "-q", "--detach", wt.to_str().unwrap()],
    );
    set_mtime(&wt.join("a.txt"), OLD);
    git_ok(&wt, &["update-index", "--refresh"]);
    change_keeping_mtime(&r, &wt.join("a.txt"), "two\n");
    let out = rush_env(
        &r.dir,
        &format!("git worktree remove {}", wt.display()),
        false,
    );
    assert_ne!(out.code, 0, "remove went through: {}", out.stderr);
    assert_eq!(fs::read_to_string(wt.join("a.txt")).unwrap(), "two\n");
}

#[test]
fn restored_mtime_is_not_cloned_into_a_new_worktree() {
    let r = repo();
    change_keeping_mtime(&r, &r.dir.join("a.txt"), "two\n");
    let wt = r.root.join("wt");
    let out = rush_env(
        &r.dir,
        &format!("git worktree add --detach {}", wt.display()),
        false,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(fs::read_to_string(wt.join("a.txt")).unwrap(), "one\n");
}

#[test]
fn racy_entry_shows_in_status_and_diff() {
    let r = repo();
    make_racy(&r.dir, "a.txt", "two\n");
    assert_reads_match(&r.dir);
}

#[test]
fn racy_entry_survives_switch_and_checkout() {
    for verb in ["switch", "checkout"] {
        let r = repo();
        make_racy(&r.dir, "a.txt", "two\n");
        assert_switch_keeps_the_change(&r.dir, verb);
    }
}

#[test]
fn racy_entry_is_not_cloned_into_a_new_worktree() {
    let r = repo();
    make_racy(&r.dir, "a.txt", "two\n");
    let wt = r.root.join("wt");
    let out = rush_env(
        &r.dir,
        &format!("git worktree add --detach {}", wt.display()),
        false,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(fs::read_to_string(wt.join("a.txt")).unwrap(), "one\n");
}

/// `git add` of another path writes a newer index, which must not turn the racy entry
/// into a clean one.
#[test]
fn racy_entry_stays_changed_after_rush_rewrites_the_index() {
    let r = repo();
    make_racy(&r.dir, "a.txt", "two\n");
    fs::write(r.dir.join("b.txt"), "more bee\n").unwrap();
    let out = native(&r.dir, "git add b.txt");
    assert_eq!(out.code, 0, "{}", out.stderr);
    let (_, status) = git(&r.dir, &["status", "--porcelain"]);
    assert_eq!(status, " M a.txt\nM  b.txt\n");
    assert_same_as_git(&r.dir, "status --porcelain");
}

/// An unchanged, older file is clean from its stat values alone. The index records a
/// wrong object id here, so reading the content would report a worktree change.
#[test]
fn matching_stat_is_clean_without_reading_the_content() {
    let r = repo();
    patch_index(&r.dir, "a.txt", |e| e[40..60].fill(0x11));
    let out = native(&r.dir, "git status --porcelain");
    assert_eq!((out.code, out.stdout.as_str()), (0, "M  a.txt\n"));
    assert_same_as_git(&r.dir, "status --porcelain");
}

/// With these settings git does not compare the change time: rush leaves it to git.
#[test]
fn weak_stat_settings_give_the_answer_of_git() {
    for (key, value) in [("core.trustctime", "false"), ("core.checkStat", "minimal")] {
        let r = repo();
        git_ok(&r.dir, &["config", key, value]);
        change_keeping_mtime(&r, &r.dir.join("a.txt"), "two\n");
        for args in ["status --porcelain", "diff"] {
            let rush = rush_env(&r.dir, &format!("git {args}"), false);
            let (code, stdout) = git(&r.dir, &args.split(' ').collect::<Vec<_>>());
            assert_eq!((rush.code, rush.stdout), (code, stdout), "{key} {args}");
        }
    }
}

/// Give a file an exact modification time.
fn set_time(path: &Path, secs: i64, nanos: i64) {
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::new(secs as u64, nanos as u32))
        .unwrap();
}

/// `git checkout` writes the files and the index within one second. Git compares the
/// modification time with the index in whole seconds, so it reads the content.
#[test]
fn entry_in_the_same_second_as_the_index_is_racy() {
    let r = repo();
    git_ok(&r.dir, &["checkout", "-q", "other"]);
    patch_index(&r.dir, "a.txt", |e| e[40..60].fill(0x11));
    set_index_just_after(&r.dir.join(".git/index"), &r.dir.join("a.txt"));
    let out = native(&r.dir, "git status --porcelain");
    assert_eq!((out.code, out.stdout.as_str()), (0, "MM a.txt\n"));
    assert_same_as_git(&r.dir, "status --porcelain");
}

fn same_second_change(r: &Repo) {
    let index = r.dir.join(".git/index");
    make_same_second(&index, &r.dir.join("a.txt"), "a.txt", "two\n");
}

#[test]
fn same_second_change_shows_in_status_and_diff() {
    let r = repo();
    same_second_change(&r);
    assert_reads_match(&r.dir);
}

#[test]
fn same_second_change_survives_switch_and_checkout() {
    for verb in ["switch", "checkout"] {
        let r = repo();
        same_second_change(&r);
        assert_switch_keeps_the_change(&r.dir, verb);
    }
}

#[test]
fn same_second_change_blocks_worktree_remove() {
    let r = repo();
    let wt = r.root.join("wt");
    git_ok(
        &r.dir,
        &["worktree", "add", "-q", "--detach", wt.to_str().unwrap()],
    );
    let index = r.dir.join(".git/worktrees/wt/index");
    make_same_second(&index, &wt.join("a.txt"), "a.txt", "two\n");
    let out = rush_env(
        &r.dir,
        &format!("git worktree remove {}", wt.display()),
        false,
    );
    assert_ne!(out.code, 0, "remove went through: {}", out.stderr);
    assert_eq!(fs::read_to_string(wt.join("a.txt")).unwrap(), "two\n");
}

#[test]
fn same_second_change_is_not_cloned_into_a_new_worktree() {
    let r = repo();
    same_second_change(&r);
    let wt = r.root.join("wt");
    let out = rush_env(
        &r.dir,
        &format!("git worktree add --detach {}", wt.display()),
        false,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(fs::read_to_string(wt.join("a.txt")).unwrap(), "one\n");
}

/// `git add` in a later second writes an index that is no longer racy for the entry.
#[test]
fn same_second_change_stays_after_rush_rewrites_the_index() {
    let r = repo();
    same_second_change(&r);
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(r.dir.join("b.txt"), "more bee\n").unwrap();
    let out = native(&r.dir, "git add b.txt");
    assert_eq!(out.code, 0, "{}", out.stderr);
    let (_, status) = git(&r.dir, &["status", "--porcelain"]);
    assert_eq!(status, " M a.txt\nM  b.txt\n");
    assert_same_as_git(&r.dir, "status --porcelain");
}

/// The modification time can be set back; the change time cannot. A file whose change
/// time is not older than the index is racy too.
#[test]
fn change_time_not_older_than_the_index_is_racy() {
    let r = repo();
    patch_index(&r.dir, "a.txt", |e| e[40..60].fill(0x11));
    set_time(&r.dir.join(".git/index"), OLD as i64 + 1, 0);
    let out = native(&r.dir, "git status --porcelain");
    assert_eq!((out.code, out.stdout.as_str()), (0, "MM a.txt\n"));
}

#[test]
fn weak_stat_setting_of_a_submodule_is_left_to_git() {
    let r = repo();
    let lib = repo();
    git_ok(
        &r.dir,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            lib.dir.to_str().unwrap(),
            "lib",
        ],
    );
    git_ok(&r.dir, &["commit", "-q", "-m", "submodule"]);
    let status = native(&r.dir, "git status --porcelain");
    assert_eq!(status.code, 0, "not native: {}", status.stderr);

    git_ok(&r.dir.join("lib"), &["config", "core.trustctime", "false"]);
    let strict = native(&r.dir, "git status --porcelain");
    assert_ne!(strict.code, 0, "rush answered: {}", strict.stdout);
    let out = rush_env(&r.dir, "git status --porcelain", false);
    let (code, stdout) = git(&r.dir, &["status", "--porcelain"]);
    assert_eq!((out.code, out.stdout), (code, stdout));
}

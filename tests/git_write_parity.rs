//! Issue 015: Differential parity & safety test suite for in-process `git` write
//! and local `file://` network commands (`add`, `commit`, `switch`, `checkout`,
//! `worktree`, `fetch`, `push`).
//!
//! Every test runs against disposable temporary repositories, comparing `rush`
//! (in-process under `RUSH_TOOL_STRICT=1`) against real `git` (`RUSH_EXTERNAL=1`)
//! on stdout, stderr, exit status, final `git status --porcelain`,
//! `git ls-files --stage`, `git show-ref`, and `git fsck --full`.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{run_in, RUSH};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("rush-git-write-{}-{tag}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn real_git(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = common::command("/usr/bin/git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Rush Test")
        .env("GIT_AUTHOR_EMAIL", "test@rush.local")
        .env("GIT_COMMITTER_NAME", "Rush Test")
        .env("GIT_COMMITTER_EMAIL", "test@rush.local")
        .env("GIT_AUTHOR_DATE", "1734150000 +0800")
        .env("GIT_COMMITTER_DATE", "1734150000 +0800")
        .output()
        .expect("spawn git");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn real_git_ok(dir: &Path, args: &[&str]) -> String {
    let (code, stdout, stderr) = real_git(dir, args);
    assert_eq!(
        code,
        0,
        "git {:?} failed in {}:\nstdout: {stdout}\nstderr: {stderr}",
        args,
        dir.display()
    );
    stdout
}

fn base_write_env(date: &str, strict: bool, external: bool) -> Vec<(&str, &str)> {
    let mut env = vec![
        ("LC_ALL", "C"),
        ("LANG", "C"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_AUTHOR_NAME", "Rush Test"),
        ("GIT_AUTHOR_EMAIL", "test@rush.local"),
        ("GIT_COMMITTER_NAME", "Rush Test"),
        ("GIT_COMMITTER_EMAIL", "test@rush.local"),
        ("GIT_AUTHOR_DATE", date),
        ("GIT_COMMITTER_DATE", date),
    ];
    if strict {
        env.push(("RUSH_TOOL_STRICT", "1"));
    }
    if external {
        env.push(("RUSH_EXTERNAL", "1"));
    }
    env
}

fn assert_repos_identical(repo_a: &Path, repo_b: &Path, label: &str) {
    for args in [
        &["status", "--porcelain"][..],
        &["ls-files", "--stage"][..],
        &["show-ref"][..],
        &["rev-parse", "HEAD"][..],
    ] {
        let a = real_git(repo_a, args);
        let b = real_git(repo_b, args);
        assert_eq!(
            a, b,
            "[{label}] repo state mismatch on `git {:?}`\n  inproc: {:?}\n  ext:    {:?}",
            args, a, b
        );
    }
    // Verify repository integrity with `git fsck --full`!
    let fsck = real_git(repo_a, &["fsck", "--full"]);
    assert_eq!(
        fsck.0, 0,
        "[{label}] `git fsck --full` failed on in-process repo:\nstdout: {}\nstderr: {}",
        fsck.1, fsck.2
    );
}

#[test]
fn git_add_commit_switch_checkout_parity_and_fsck() {
    let tmp = TempDir::new("add-commit-switch");
    let ra = tmp.path.join("inproc");
    let rb = tmp.path.join("ext");
    fs::create_dir_all(&ra).unwrap();
    fs::create_dir_all(&rb).unwrap();

    real_git_ok(&ra, &["init", "-q", "-b", "main"]);
    real_git_ok(&rb, &["init", "-q", "-b", "main"]);

    // Helper to run the exact same shell command on `ra` (in-process strict) and `rb` (external git)
    let run_pair = |cmd: &str, date: &str| {
        let env_in = base_write_env(date, true, false);
        let env_ext = base_write_env(date, false, true);
        let a = run_in(&ra, RUSH, &["-c", cmd], None, &env_in);
        let b = run_in(&rb, RUSH, &["-c", cmd], None, &env_ext);
        assert!(
            !a.stderr.contains("not an in-process form"),
            "expected `{cmd}` to run in-process, stderr={:?}",
            a.stderr
        );
        assert_eq!(a.code, b.code, "exit code mismatch on `{cmd}`");
        assert_eq!(a.stdout, b.stdout, "stdout mismatch on `{cmd}`");
        assert_eq!(a.stderr, b.stderr, "stderr mismatch on `{cmd}`");
    };

    // 1. `git add` multiple files (root + nested + executable) + root `git commit -m`
    for dir in [&ra, &rb] {
        fs::create_dir_all(dir.join("src/sub")).unwrap();
        fs::write(dir.join("README.md"), "# demo\nline 2\n").unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn f() -> i32 { 1 }\n").unwrap();
        fs::write(dir.join("src/sub/run.sh"), "#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(
            dir.join("src/sub/run.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    run_pair(
        "git add README.md src/lib.rs src/sub/run.sh",
        "1734150000 +0800",
    );
    run_pair("git commit -m 'initial commit'", "1734150000 +0800");
    assert_repos_identical(&ra, &rb, "after root commit");

    // 2. Modify tracked file + add new file + multi-`-m` commit with `--no-verify`
    for dir in [&ra, &rb] {
        fs::write(dir.join("src/lib.rs"), "pub fn f() -> i32 { 42 }\n").unwrap();
        fs::write(dir.join("notes.txt"), "hello world\n").unwrap();
    }
    run_pair("git add src/lib.rs notes.txt", "1734150100 +0800");
    run_pair(
        "git commit --no-verify -m 'update lib and notes' -m 'Second paragraph body.'",
        "1734150100 +0800",
    );
    assert_repos_identical(&ra, &rb, "after second commit");

    // 3. `git commit --allow-empty`
    run_pair(
        "git commit --allow-empty -m 'empty checkpoint'",
        "1734150200 +0800",
    );
    assert_repos_identical(&ra, &rb, "after allow-empty commit");

    // 4. `git switch -c feat1`, add/modify files, commit on `feat1`
    run_pair("git switch -c feat1", "1734150300 +0800");
    for dir in [&ra, &rb] {
        fs::create_dir_all(dir.join("feat_dir")).unwrap();
        fs::write(dir.join("feat_dir/only_on_feat.txt"), "feature data\n").unwrap();
        fs::write(dir.join("README.md"), "# demo on feat1\nline 2\n").unwrap();
    }
    run_pair(
        "git add feat_dir/only_on_feat.txt README.md",
        "1734150300 +0800",
    );
    run_pair("git commit -m 'work on feat1'", "1734150300 +0800");
    assert_repos_identical(&ra, &rb, "after feat1 commit");

    // 5. `git switch main` (must remove `feat_dir/only_on_feat.txt` and restore `README.md`)
    run_pair("git switch main", "1734150400 +0800");
    assert!(!ra.join("feat_dir/only_on_feat.txt").exists());
    assert_eq!(
        fs::read_to_string(ra.join("README.md")).unwrap(),
        "# demo\nline 2\n"
    );
    assert_repos_identical(&ra, &rb, "after switch main");

    // 6. `git switch main` when already on main
    run_pair("git switch main", "1734150450 +0800");

    // 7. `git checkout -b feat2`
    run_pair("git checkout -b feat2", "1734150500 +0800");
    assert_repos_identical(&ra, &rb, "after checkout -b feat2");

    // 8. `git switch feat1` (re-materializes `feat_dir/only_on_feat.txt`)
    run_pair("git switch feat1", "1734150600 +0800");
    assert_eq!(
        fs::read_to_string(ra.join("feat_dir/only_on_feat.txt")).unwrap(),
        "feature data\n"
    );
    assert_repos_identical(&ra, &rb, "after switch back to feat1");
}

#[test]
fn git_worktree_list_add_remove_parity() {
    let tmp = TempDir::new("worktree");
    let ra = tmp.path.join("inproc");
    let rb = tmp.path.join("ext");
    fs::create_dir_all(&ra).unwrap();
    fs::create_dir_all(&rb).unwrap();

    for dir in [&ra, &rb] {
        real_git_ok(dir, &["init", "-q", "-b", "main"]);
        fs::write(dir.join("hello.txt"), "worktree content\n").unwrap();
        real_git_ok(dir, &["add", "hello.txt"]);
        real_git_ok(dir, &["commit", "-q", "-m", "base commit"]);
        real_git_ok(dir, &["branch", "side"]);
    }

    let wta1 = tmp.path.join("wt_inproc_1");
    let wtb1 = tmp.path.join("wt_ext_1");
    let wta2 = tmp.path.join("wt_inproc_2");
    let wtb2 = tmp.path.join("wt_ext_2");

    let env_in = base_write_env("1734150100 +0800", true, false);
    let env_ext = base_write_env("1734150100 +0800", false, true);

    let norm = |s: &str, r: &Path, w1: &Path, w2: &Path| {
        let rc = fs::canonicalize(r).unwrap_or_else(|_| r.to_path_buf());
        let w1c = fs::canonicalize(w1).unwrap_or_else(|_| w1.to_path_buf());
        let w2c = fs::canonicalize(w2).unwrap_or_else(|_| w2.to_path_buf());
        s.replace(&*rc.to_string_lossy(), "<REPO>")
            .replace(&*w1c.to_string_lossy(), "<WT1>")
            .replace(&*w2c.to_string_lossy(), "<WT2>")
            .replace(&*r.to_string_lossy(), "<REPO>")
            .replace(&*w1.to_string_lossy(), "<WT1>")
            .replace(&*w2.to_string_lossy(), "<WT2>")
    };

    // 1. `git worktree add <path> <branch>`
    let a = run_in(
        &ra,
        RUSH,
        &["-c", &format!("git worktree add {} side", wta1.display())],
        None,
        &env_in,
    );
    let b = run_in(
        &rb,
        RUSH,
        &["-c", &format!("git worktree add {} side", wtb1.display())],
        None,
        &env_ext,
    );
    assert!(!a.stderr.contains("not an in-process form"));
    assert_eq!(a.code, b.code);
    assert_eq!(a.stdout, b.stdout);
    assert_eq!(a.stderr, b.stderr);
    assert_eq!(real_git_ok(&wta1, &["status", "--porcelain"]), "");

    // 2. `git worktree add -b <new> <path>`
    let a = run_in(
        &ra,
        RUSH,
        &[
            "-c",
            &format!("git worktree add -b wt_new {}", wta2.display()),
        ],
        None,
        &env_in,
    );
    let b = run_in(
        &rb,
        RUSH,
        &[
            "-c",
            &format!("git worktree add -b wt_new {}", wtb2.display()),
        ],
        None,
        &env_ext,
    );
    assert!(!a.stderr.contains("not an in-process form"));
    assert_eq!(a.code, b.code);
    assert_eq!(a.stdout, b.stdout);
    assert_eq!(a.stderr, b.stderr);

    // 3. `git worktree list`
    let la = run_in(&ra, RUSH, &["-c", "git worktree list"], None, &env_in);
    let lb = run_in(&rb, RUSH, &["-c", "git worktree list"], None, &env_ext);
    assert!(!la.stderr.contains("not an in-process form"));
    assert_eq!(la.code, 0);
    // Normalize path lengths before comparing lines (inproc vs ext dir names differ in length)
    let lines_a: Vec<Vec<String>> = norm(&la.stdout, &ra, &wta1, &wta2)
        .lines()
        .map(|l| l.split_whitespace().map(String::from).collect())
        .collect();
    let lines_b: Vec<Vec<String>> = norm(&lb.stdout, &rb, &wtb1, &wtb2)
        .lines()
        .map(|l| l.split_whitespace().map(String::from).collect())
        .collect();
    assert_eq!(lines_a, lines_b);

    // 4. `git worktree remove <path>` (clean removal)
    let a = run_in(
        &ra,
        RUSH,
        &["-c", &format!("git worktree remove {}", wta1.display())],
        None,
        &env_in,
    );
    let b = run_in(
        &rb,
        RUSH,
        &["-c", &format!("git worktree remove {}", wtb1.display())],
        None,
        &env_ext,
    );
    assert!(!a.stderr.contains("not an in-process form"));
    assert_eq!(a.code, 0);
    assert_eq!(a.code, b.code);
    assert_eq!(a.stdout, b.stdout);
    assert_eq!(a.stderr, b.stderr);
    assert!(!wta1.exists());

    // Final `git fsck --full`
    let fsck = real_git(&ra, &["fsck", "--full"]);
    assert_eq!(fsck.0, 0, "fsck failed: {}", fsck.2);
}

#[test]
fn git_fetch_and_push_local_file_remote_parity() {
    let tmp = TempDir::new("fetch-push");

    let setup = |label: &str| -> (PathBuf, PathBuf, PathBuf) {
        let base = tmp.path.join(label);
        let bare = base.join("remote.git");
        let local = base.join("local");
        let peer = base.join("peer");
        fs::create_dir_all(&bare).unwrap();
        fs::create_dir_all(&local).unwrap();
        real_git_ok(&bare, &["init", "-q", "--bare", "-b", "main"]);
        real_git_ok(&local, &["init", "-q", "-b", "main"]);
        let url = format!("file://{}", bare.display());
        real_git_ok(&local, &["remote", "add", "origin", &url]);
        fs::write(local.join("a.txt"), "v1\n").unwrap();
        real_git_ok(&local, &["add", "a.txt"]);
        real_git_ok(&local, &["commit", "-q", "-m", "c1"]);
        (bare, local, peer)
    };

    let (bare_a, local_a, peer_a) = setup("inproc");
    let (bare_b, local_b, peer_b) = setup("ext");

    let env_in = base_write_env("1734150100 +0800", true, false);
    let env_ext = base_write_env("1734150100 +0800", false, true);

    let norm_url = |s: &str, base_label: &str| s.replace(base_label, "<BASE>");

    let run_pair = |cmd: &str| {
        let a = run_in(&local_a, RUSH, &["-c", cmd], None, &env_in);
        let b = run_in(&local_b, RUSH, &["-c", cmd], None, &env_ext);
        assert!(
            !a.stderr.contains("not an in-process form"),
            "expected `{cmd}` to run in-process, stderr={:?}",
            a.stderr
        );
        assert_eq!(a.code, b.code, "exit code mismatch on `{cmd}`");
        assert_eq!(
            norm_url(&a.stdout, "inproc"),
            norm_url(&b.stdout, "ext"),
            "stdout mismatch on `{cmd}`"
        );
        assert_eq!(
            norm_url(&a.stderr, "inproc"),
            norm_url(&b.stderr, "ext"),
            "stderr mismatch on `{cmd}`"
        );
    };

    // 1. Initial push (new branch)
    run_pair("git push origin main");
    // 2. Push up-to-date
    run_pair("git push origin main");

    // 3. Fast-forward push
    for dir in [&local_a, &local_b] {
        fs::write(dir.join("a.txt"), "v2\n").unwrap();
        real_git_ok(dir, &["add", "a.txt"]);
        let out = common::command("/usr/bin/git")
            .args(["commit", "-q", "-m", "c2"])
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Rush Test")
            .env("GIT_AUTHOR_EMAIL", "test@rush.local")
            .env("GIT_COMMITTER_NAME", "Rush Test")
            .env("GIT_COMMITTER_EMAIL", "test@rush.local")
            .env("GIT_AUTHOR_DATE", "1734150100 +0800")
            .env("GIT_COMMITTER_DATE", "1734150100 +0800")
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    run_pair("git push origin main");
    assert_repos_identical(&local_a, &local_b, "after ff push");
    assert_eq!(real_git(&bare_a, &["fsck", "--full"]).0, 0);

    // 4. Fetch when already up-to-date
    run_pair("git fetch origin");

    // 5. Peer pushes a new commit -> local fetches it
    for (bare, peer) in [(&bare_a, &peer_a), (&bare_b, &peer_b)] {
        let url = format!("file://{}", bare.display());
        real_git_ok(
            bare.parent().unwrap(),
            &["clone", "-q", &url, peer.to_str().unwrap()],
        );
        fs::write(peer.join("peer.txt"), "from peer\n").unwrap();
        real_git_ok(peer, &["add", "peer.txt"]);
        let out = common::command("/usr/bin/git")
            .args(["commit", "-q", "-m", "peer commit"])
            .current_dir(peer)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Rush Test")
            .env("GIT_AUTHOR_EMAIL", "test@rush.local")
            .env("GIT_COMMITTER_NAME", "Rush Test")
            .env("GIT_COMMITTER_EMAIL", "test@rush.local")
            .env("GIT_AUTHOR_DATE", "1734150200 +0800")
            .env("GIT_COMMITTER_DATE", "1734150200 +0800")
            .output()
            .unwrap();
        assert!(out.status.success());
        real_git_ok(peer, &["push", "-q", "origin", "main"]);
    }
    run_pair("git fetch origin");
    assert_repos_identical(&local_a, &local_b, "after fetch new commit");

    // 6. Local makes a diverging commit -> non-fast-forward push MUST be rejected (exit 1)!
    for dir in [&local_a, &local_b] {
        fs::write(dir.join("diverge.txt"), "diverging\n").unwrap();
        real_git_ok(dir, &["add", "diverge.txt"]);
        let out = common::command("/usr/bin/git")
            .args(["commit", "-q", "-m", "diverging commit"])
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Rush Test")
            .env("GIT_AUTHOR_EMAIL", "test@rush.local")
            .env("GIT_COMMITTER_NAME", "Rush Test")
            .env("GIT_COMMITTER_EMAIL", "test@rush.local")
            .env("GIT_AUTHOR_DATE", "1734150300 +0800")
            .env("GIT_COMMITTER_DATE", "1734150300 +0800")
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    run_pair("git push origin main");
    // Remote must still match `bare_b` (not overwritten!) and pass fsck.
    assert_eq!(
        real_git_ok(&bare_a, &["show-ref"]),
        real_git_ok(&bare_b, &["show-ref"])
    );
    assert_eq!(real_git(&bare_a, &["fsck", "--full"]).0, 0);
}

#[test]
fn git_write_hooks_gpgsign_and_index_lock_safety() {
    let tmp = TempDir::new("safety");
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    real_git_ok(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("a.txt"), "init\n").unwrap();
    real_git_ok(&repo, &["add", "a.txt"]);
    real_git_ok(&repo, &["commit", "-q", "-m", "init"]);

    // 1. `.git/index.lock` conflict: exact stderr + exit 128 on `add` and `commit`
    fs::write(repo.join("b.txt"), "staged\n").unwrap();
    let lock = repo.join(".git/index.lock");
    fs::write(&lock, b"locked").unwrap();
    for cmd in [
        "git add b.txt",
        "git commit --allow-empty -m 'locked commit'",
    ] {
        let env_in = base_write_env("1734150100 +0800", true, false);
        let env_ext = base_write_env("1734150100 +0800", false, true);
        let a = run_in(&repo, RUSH, &["-c", cmd], None, &env_in);
        let b = run_in(&repo, RUSH, &["-c", cmd], None, &env_ext);
        assert!(
            !a.stderr.contains("not an in-process form"),
            "expected `{cmd}` to emit exact index.lock error in-process, got {:?}",
            a.stderr
        );
        assert_eq!(a.code, 128, "expected exit 128 on `{cmd}` with index.lock");
        assert_eq!(a.code, b.code);
        assert_eq!(a.stdout, b.stdout);
        assert_eq!(a.stderr, b.stderr);
    }
    fs::remove_file(&lock).unwrap();

    // 2. Executable `.git/hooks/pre-commit` MUST trigger fallback to real `git`!
    fs::write(repo.join("b.txt"), "hook test\n").unwrap();
    real_git_ok(&repo, &["add", "b.txt"]);
    let hook_marker = tmp.path.join("hook_ran.txt");
    let hook_path = repo.join(".git/hooks/pre-commit");
    fs::write(
        &hook_path,
        format!(
            "#!/bin/sh\necho hook_executed > {}\nexit 0\n",
            hook_marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();

    // Under RUSH_TOOL_STRICT=1 -> exit 125 (proves fallback)
    let strict_out = run_in(
        &repo,
        RUSH,
        &["-c", "git commit -m 'with hook'"],
        None,
        &base_write_env("1734150200 +0800", true, false),
    );
    assert_eq!(strict_out.code, 125);
    assert!(strict_out
        .stderr
        .contains("rush: git: not an in-process form"));

    // Under normal mode -> transparently runs real `git`, which executes pre-commit hook!
    let normal_out = run_in(
        &repo,
        RUSH,
        &["-c", "git commit -m 'with hook'"],
        None,
        &base_write_env("1734150200 +0800", false, false),
    );
    assert_eq!(
        normal_out.code, 0,
        "hook commit failed: {}",
        normal_out.stderr
    );
    assert!(hook_marker.exists(), "pre-commit hook did not execute!");
    fs::remove_file(&hook_path).unwrap();

    // 3. `commit.gpgsign=true` MUST trigger fallback to real `git`!
    let gpg_cfg = tmp.path.join("gpg.gitconfig");
    fs::write(&gpg_cfg, "[commit]\n\tgpgsign = true\n").unwrap();
    let mut env_gpg = base_write_env("1734150300 +0800", true, false);
    env_gpg.push(("GIT_CONFIG_GLOBAL", gpg_cfg.to_str().unwrap()));
    let gpg_out = run_in(
        &repo,
        RUSH,
        &["-c", "git commit --allow-empty -m 'signed'"],
        None,
        &env_gpg,
    );
    assert_eq!(gpg_out.code, 125);
    assert!(gpg_out.stderr.contains("rush: git: not an in-process form"));

    // 4. `core.hooksPath` MUST trigger fallback!
    let hooks_cfg = tmp.path.join("hooks.gitconfig");
    fs::write(&hooks_cfg, "[core]\n\thooksPath = /tmp/custom-hooks\n").unwrap();
    let mut env_hp = base_write_env("1734150300 +0800", true, false);
    env_hp.push(("GIT_CONFIG_GLOBAL", hooks_cfg.to_str().unwrap()));
    let hp_out = run_in(
        &repo,
        RUSH,
        &["-c", "git commit --allow-empty -m 'custom hooksPath'"],
        None,
        &env_hp,
    );
    assert_eq!(hp_out.code, 125);
    assert!(hp_out.stderr.contains("rush: git: not an in-process form"));
}

#[test]
fn native_git_rm_updates_the_index_and_respects_cached_without_using_trash() {
    let tmp = TempDir::new("git-rm");
    let d = &tmp.path;
    real_git_ok(d, &["init", "-q"]);
    for file in ["untrack.json", "remove.json"] {
        fs::write(d.join(file), "{}\n").unwrap();
    }
    real_git_ok(d, &["add", "untrack.json", "remove.json"]);
    real_git_ok(d, &["commit", "-qm", "test files"]);
    let trash = d.join("private-trash");
    fs::create_dir(&trash).unwrap();
    let mut env = base_write_env("1734150000 +0800", false, false);
    env.push(("RUSH_TRASH_DIR", trash.to_str().unwrap()));
    env.push(("PATH", "/usr/bin:/bin"));
    // Each operation occurs once, on a separate synthetic tracked file.
    for args in ["--cached -- untrack.json", "-- remove.json"] {
        let inv = format!(
            "eval 'git rm {args}' < /dev/null && pwd -P >| {}/cwd",
            d.display()
        );
        let result = run_in(d, RUSH, &["--agent-prefix", &inv], None, &env);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(!result.stderr.contains("rush: trash:"));
    }
    assert!(real_git_ok(d, &["ls-files"]).is_empty());
    assert_eq!(
        real_git_ok(d, &["diff", "--cached", "--name-status"]),
        "D\tremove.json\nD\tuntrack.json\n"
    );
    assert_eq!(fs::read(d.join("untrack.json")).unwrap(), b"{}\n");
    assert!(!d.join("remove.json").exists());
    assert_eq!(fs::read_dir(&trash).unwrap().count(), 0);
}

#[test]
fn guard_blocks_destructive_git_write_commands_before_dispatch() {
    let tmp = TempDir::new("guard-writes");
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    real_git_ok(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("keep.txt"), "precious\n").unwrap();
    real_git_ok(&repo, &["add", "keep.txt"]);
    real_git_ok(&repo, &["commit", "-q", "-m", "init"]);

    let snap_dir = tmp.path.join("shell-snapshots");
    fs::create_dir_all(&snap_dir).unwrap();
    let snapshot = snap_dir.join("snapshot-zsh-1-guard.sh");
    let stand = common::StandIns::install(&tmp.path.join("stand-ins"), &["git"]);
    fs::write(&snapshot, format!("export PATH='{}'\n", stand.path())).unwrap();
    let cwd_file = tmp.path.join("cwd-out");

    for dangerous in [
        "git push --force origin main",
        "git push --force-with-lease origin main",
        "git push --delete origin main",
        "git push origin :main",
        "git branch -D main",
        "git checkout -- keep.txt",
        "git switch --discard-changes main",
        "git worktree remove --force ../rush-no-such-wt",
    ] {
        // Agent prefix mode enables the safety guard (`self.opts.guard = true`).
        let invocation = format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
             NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
             {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
             eval '{}' < /dev/null && pwd -P >| {}",
            snapshot.display(),
            dangerous,
            cwd_file.display()
        );
        let out = run_in(
            &repo,
            RUSH,
            &["--agent-prefix", &invocation],
            None,
            &[
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
            ],
        );
        assert_eq!(
            out.code, 126,
            "expected guard to block `{dangerous}` with exit 126, got code={} stdout={:?} stderr={:?}",
            out.code, out.stdout, out.stderr
        );
        assert!(
            out.stderr.contains("rush: guard: not run:"),
            "expected guard block message for `{dangerous}`, got {:?}",
            out.stderr
        );
    }
    stand.assert_not_run();
}

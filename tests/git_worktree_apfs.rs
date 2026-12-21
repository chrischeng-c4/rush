//! Comprehensive integration tests for `rush`'s macOS APFS CoW `git worktree add`,
//! expanded CLI forms, symlink handling, PTY/TTY execution, and safe fallback guarantees.

mod common;

#[cfg(target_os = "macos")]
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::io::{FromRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{run_in, RUSH};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rush-worktree-apfs-{}-{tag}-{id}",
            std::process::id()
        ));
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
    real_git_with_date(dir, args, "1734150000 +0800")
}

fn real_git_with_date(dir: &Path, args: &[&str], date: &str) -> (i32, String, String) {
    let out = common::command("/usr/bin/git")
        .args(args)
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Rush Test")
        .env("GIT_AUTHOR_EMAIL", "test@rush.local")
        .env("GIT_COMMITTER_NAME", "Rush Test")
        .env("GIT_COMMITTER_EMAIL", "test@rush.local")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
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

fn real_git_ok_date(dir: &Path, args: &[&str], date: &str) -> String {
    let (code, stdout, stderr) = real_git_with_date(dir, args, date);
    assert_eq!(
        code,
        0,
        "git {:?} failed in {}:\nstdout: {stdout}\nstderr: {stderr}",
        args,
        dir.display()
    );
    stdout
}

fn base_env<'a>(strict: bool, external: bool) -> Vec<(&'a str, &'a str)> {
    let mut env = vec![
        ("LC_ALL", "C"),
        ("LANG", "C"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_AUTHOR_NAME", "Rush Test"),
        ("GIT_AUTHOR_EMAIL", "test@rush.local"),
        ("GIT_COMMITTER_NAME", "Rush Test"),
        ("GIT_COMMITTER_EMAIL", "test@rush.local"),
        ("GIT_AUTHOR_DATE", "1734150500 +0800"),
        ("GIT_COMMITTER_DATE", "1734150500 +0800"),
    ];
    if strict {
        env.push(("RUSH_TOOL_STRICT", "1"));
    }
    if external {
        env.push(("RUSH_EXTERNAL", "1"));
    }
    env
}

/// Set a path's atime & mtime to exact `(sec, usec)` via `libc::utimes`.
/// Calling this on source files *before* `git add` ensures their `entry.mtime_sec`
/// is strictly older than `.git/index`'s mtime while keeping `lstat(src)` identical
/// to the index entry (avoiding racy-git fallback without sleeping).
fn set_file_mtime(path: &Path, sec: i64, usec: i32) {
    let cpath = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let tv = [libc::timeval {
        tv_sec: sec as _,
        tv_usec: usec as _,
    }; 2];
    let rc = unsafe { libc::utimes(cpath.as_ptr(), tv.as_ptr()) };
    assert_eq!(
        rc,
        0,
        "utimes failed on {}: {}",
        path.display(),
        std::io::Error::last_os_error()
    );
}

fn now_sec() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn backdate(path: &Path, seconds_ago: i64) {
    set_file_mtime(path, now_sec() - seconds_ago, 0);
}

fn set_cloexec(fd: RawFd) {
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    assert_eq!(rc, 0, "fcntl(F_SETFD, FD_CLOEXEC) failed");
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct TraceLine {
    cloned: usize,
    decoded: usize,
    symlinks: usize,
    fallback: String,
}

#[cfg(target_os = "macos")]
fn read_last_trace(path: &Path) -> TraceLine {
    let content = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read trace file {}: {e}", path.display()));
    let line = content
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_else(|| panic!("trace file {} was empty", path.display()));
    let mut cloned = None;
    let mut decoded = None;
    let mut symlinks = None;
    let mut fallback = None;
    for tok in line.split_whitespace() {
        if let Some((k, v)) = tok.split_once('=') {
            match k {
                "cloned" => cloned = Some(v.parse::<usize>().expect("parse cloned")),
                "decoded" => decoded = Some(v.parse::<usize>().expect("parse decoded")),
                "symlinks" => symlinks = Some(v.parse::<usize>().expect("parse symlinks")),
                "fallback" | "fallback_reason" => fallback = Some(v.to_string()),
                _ => {}
            }
        }
    }
    TraceLine {
        cloned: cloned.unwrap_or_else(|| panic!("missing cloned in trace: {line:?}")),
        decoded: decoded.unwrap_or_else(|| panic!("missing decoded in trace: {line:?}")),
        symlinks: symlinks.unwrap_or_else(|| panic!("missing symlinks in trace: {line:?}")),
        fallback: fallback.unwrap_or_else(|| panic!("missing fallback in trace: {line:?}")),
    }
}

/// Parse a Git index v2/v3 file and return `path -> (ino, mode, file_size)`.
#[cfg(target_os = "macos")]
fn parse_index_stat_map(index_path: &Path) -> BTreeMap<String, (u32, u32, u32)> {
    let data =
        fs::read(index_path).unwrap_or_else(|e| panic!("read index {}: {e}", index_path.display()));
    assert!(data.len() >= 32, "index too short");
    assert_eq!(&data[0..4], b"DIRC", "bad index magic");
    let version = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    assert!(
        version == 2 || version == 3,
        "unexpected index version {version}"
    );
    let num_entries = u32::from_be_bytes([data[8], data[9], data[10], data[11]]) as usize;
    let end_limit = data.len() - 20;
    let mut pos = 12usize;
    let mut out = BTreeMap::new();

    for _ in 0..num_entries {
        let entry_start = pos;
        let ino = u32::from_be_bytes([
            data[pos + 20],
            data[pos + 21],
            data[pos + 22],
            data[pos + 23],
        ]);
        let mode = u32::from_be_bytes([
            data[pos + 24],
            data[pos + 25],
            data[pos + 26],
            data[pos + 27],
        ]);
        let file_size = u32::from_be_bytes([
            data[pos + 36],
            data[pos + 37],
            data[pos + 38],
            data[pos + 39],
        ]);
        let flags = u16::from_be_bytes([data[pos + 60], data[pos + 61]]);
        pos += 62;
        let extended = (flags & 0x4000) != 0;
        if version >= 3 && extended {
            pos += 2;
        }
        let name_len = (flags & 0x0fff) as usize;
        let path_bytes = if name_len < 0x0fff {
            let s = &data[pos..pos + name_len];
            pos += name_len;
            s.to_vec()
        } else {
            let nul = data[pos..end_limit]
                .iter()
                .position(|&b| b == 0)
                .expect("missing NUL in index path");
            let s = &data[pos..pos + nul];
            pos += nul;
            s.to_vec()
        };
        let used = pos - entry_start;
        let pad = 8 - (used % 8);
        pos += pad;
        let path_str = String::from_utf8(path_bytes).expect("utf8 path");
        out.insert(path_str, (ino, mode, file_size));
    }
    out
}

/// Resolve the gitdir (`.git/worktrees/<name>`) for a linked worktree from its `.git` file.
#[cfg(target_os = "macos")]
fn linked_worktree_gitdir(wt: &Path) -> PathBuf {
    let dotgit = fs::read_to_string(wt.join(".git")).expect("read worktree .git");
    let raw = dotgit
        .trim()
        .strip_prefix("gitdir:")
        .expect("gitdir: prefix")
        .trim();
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        p
    } else {
        wt.join(p)
    }
}

fn list_worktree_admin_entries(repo: &Path) -> Vec<String> {
    let wt_dir = repo.join(".git/worktrees");
    if !wt_dir.exists() {
        return Vec::new();
    }
    let mut names: Vec<String> = fs::read_dir(&wt_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn norm_paths(s: &str, pairs: &[(&Path, &str)]) -> String {
    let mut out = s.to_string();
    for (p, label) in pairs {
        if let Ok(canon) = fs::canonicalize(p) {
            out = out.replace(&*canon.to_string_lossy(), label);
        }
        out = out.replace(&*p.to_string_lossy(), label);
    }
    out
}

/// 1. Exhaustive CLI parity vs real `git` (`RUSH_EXTERNAL=1`) for ALL supported
///    `git worktree add` forms.
#[test]
fn worktree_add_all_cli_forms_parity() {
    let tmp = TempDir::new("cli-parity");
    let ra = tmp.path.join("inproc");
    let rb = tmp.path.join("ext");
    fs::create_dir_all(&ra).unwrap();
    fs::create_dir_all(&rb).unwrap();

    for dir in [&ra, &rb] {
        real_git_ok(dir, &["init", "-q", "-b", "main"]);
        fs::create_dir_all(dir.join("src/nested")).unwrap();
        fs::create_dir_all(dir.join("scripts")).unwrap();
        fs::write(dir.join("README.md"), "# base v1\n").unwrap();
        fs::write(dir.join("src/nested/lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
        fs::write(dir.join("scripts/run.sh"), "#!/bin/sh\necho v1\n").unwrap();
        fs::set_permissions(
            dir.join("scripts/run.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        backdate(&dir.join("README.md"), 20);
        backdate(&dir.join("src/nested/lib.rs"), 20);
        backdate(&dir.join("scripts/run.sh"), 20);
        real_git_ok(dir, &["add", "."]);
        real_git_ok_date(
            dir,
            &["commit", "-q", "-m", "commit one"],
            "1734150000 +0800",
        );

        real_git_ok(dir, &["branch", "old_branch"]);
        real_git_ok(dir, &["branch", "reset_existing"]);

        fs::write(dir.join("README.md"), "# updated v2\n").unwrap();
        fs::write(dir.join("extra.txt"), "second commit file\n").unwrap();
        backdate(&dir.join("README.md"), 10);
        backdate(&dir.join("extra.txt"), 10);
        real_git_ok(dir, &["add", "."]);
        real_git_ok_date(
            dir,
            &["commit", "-q", "-m", "commit two"],
            "1734150100 +0800",
        );

        real_git_ok(dir, &["branch", "side"]);
    }

    let c1_sha = real_git_ok(&ra, &["rev-parse", "HEAD~1"])
        .trim()
        .to_string();
    assert_eq!(c1_sha, real_git_ok(&rb, &["rev-parse", "HEAD~1"]).trim());

    let env_in = base_env(true, false);
    let env_ext = base_env(false, true);

    let wt_cases: Vec<(&str, String, String)> = vec![
        // (label, args template with {WT}, expected wt dir name)
        (
            "existing-branch",
            "git worktree add {WT} side".into(),
            "wt_side".into(),
        ),
        (
            "quiet-existing-branch",
            "git worktree add -q {WT} old_branch".into(),
            "wt_quiet".into(),
        ),
        (
            "new-branch-head",
            "git worktree add -b feat_head {WT}".into(),
            "wt_b_head".into(),
        ),
        (
            "new-branch-sha",
            format!("git worktree add -b feat_sha {{WT}} {c1_sha}"),
            "wt_b_sha".into(),
        ),
        (
            "new-branch-head-tilde",
            "git worktree add -b feat_rel {WT} HEAD~1".into(),
            "wt_b_rel".into(),
        ),
        (
            "new-branch-local-ref",
            "git worktree add -b feat_br {WT} main".into(),
            "wt_b_br".into(),
        ),
        (
            "cap-B-create-new",
            "git worktree add -B reset_new {WT}".into(),
            "wt_cap_b_new".into(),
        ),
        (
            "cap-B-reset-existing",
            "git worktree add -B reset_existing {WT} main".into(),
            "wt_cap_b_reset".into(),
        ),
        (
            "detach-default-head",
            "git worktree add --detach {WT}".into(),
            "wt_detach_head".into(),
        ),
        (
            "detach-short-d-commitish",
            "git worktree add -d {WT} HEAD~1".into(),
            "wt_detach_d".into(),
        ),
        (
            "auto-branch-from-path",
            "git worktree add {WT}".into(),
            "auto_wt_branch".into(),
        ),
    ];

    let mut wts_a: Vec<(PathBuf, String)> = Vec::new();
    let mut wts_b: Vec<(PathBuf, String)> = Vec::new();

    for (label, tmpl, dir_name) in &wt_cases {
        // Put worktrees in separate parent dirs so even auto-branch basename matches identically!
        let parent_a = tmp.path.join("wts_inproc");
        let parent_b = tmp.path.join("wts_ext");
        fs::create_dir_all(&parent_a).unwrap();
        fs::create_dir_all(&parent_b).unwrap();
        let wta = parent_a.join(dir_name);
        let wtb = parent_b.join(dir_name);

        let cmd_a = tmpl.replace("{WT}", &wta.to_string_lossy());
        let cmd_b = tmpl.replace("{WT}", &wtb.to_string_lossy());

        let a = run_in(&ra, RUSH, &["-c", &cmd_a], None, &env_in);
        let b = run_in(&rb, RUSH, &["-c", &cmd_b], None, &env_ext);

        assert!(
            !a.stderr.contains("not an in-process form"),
            "[{label}] expected in-process execution, stderr={:?}",
            a.stderr
        );
        assert_eq!(
            a.code, b.code,
            "[{label}] exit code mismatch\n  inproc stderr: {:?}\n  ext stderr:    {:?}",
            a.stderr, b.stderr
        );
        assert_eq!(
            a.code, 0,
            "[{label}] expected success, stderr={:?}",
            a.stderr
        );

        let na_out = norm_paths(&a.stdout, &[(&ra, "<REPO>"), (&wta, "<WT>")]);
        let nb_out = norm_paths(&b.stdout, &[(&rb, "<REPO>"), (&wtb, "<WT>")]);
        let na_err = norm_paths(&a.stderr, &[(&ra, "<REPO>"), (&wta, "<WT>")]);
        let nb_err = norm_paths(&b.stderr, &[(&rb, "<REPO>"), (&wtb, "<WT>")]);

        assert_eq!(
            na_out, nb_out,
            "[{label}] stdout mismatch\n  inproc: {na_out:?}\n  ext:    {nb_out:?}"
        );
        assert_eq!(
            na_err, nb_err,
            "[{label}] stderr mismatch\n  inproc: {na_err:?}\n  ext:    {nb_err:?}"
        );

        // File modes must match Git both after a clone and after object decoding.
        for rel in ["README.md", "scripts/run.sh"] {
            let executable = |root: &Path| fs::metadata(root.join(rel)).unwrap().mode() & 0o100;
            assert_eq!(
                executable(&wta),
                executable(&wtb),
                "[{label}] owner execute bit for {rel}"
            );
        }

        // Verify git status, ls-files --stage, HEAD, and symbolic-ref parity in each new worktree
        for args in [
            &["status", "--porcelain"][..],
            &["ls-files", "--stage"][..],
            &["rev-parse", "HEAD"][..],
            &["symbolic-ref", "-q", "HEAD"][..],
        ] {
            let ga = real_git(&wta, args);
            let gb = real_git(&wtb, args);
            assert_eq!(
                ga, gb,
                "[{label}] worktree mismatch on `git {:?}`\n  inproc: {ga:?}\n  ext:    {gb:?}",
                args
            );
        }
        assert_eq!(
            real_git_ok(&wta, &["status", "--porcelain"]),
            "",
            "[{label}] new worktree is not clean"
        );

        wts_a.push((wta, format!("<WT_{dir_name}>")));
        wts_b.push((wtb, format!("<WT_{dir_name}>")));
    }

    // Verify `git worktree list` parity across all 11 added worktrees
    let la = run_in(&ra, RUSH, &["-c", "git worktree list"], None, &env_in);
    let lb = run_in(&rb, RUSH, &["-c", "git worktree list"], None, &env_ext);
    assert!(!la.stderr.contains("not an in-process form"));
    assert_eq!(la.code, 0);
    assert_eq!(la.code, lb.code);

    let mut pairs_a: Vec<(&Path, &str)> = vec![(&ra, "<REPO>")];
    for (p, l) in &wts_a {
        pairs_a.push((p.as_path(), l.as_str()));
    }
    let mut pairs_b: Vec<(&Path, &str)> = vec![(&rb, "<REPO>")];
    for (p, l) in &wts_b {
        pairs_b.push((p.as_path(), l.as_str()));
    }
    let lines_a: Vec<Vec<String>> = norm_paths(&la.stdout, &pairs_a)
        .lines()
        .map(|l| l.split_whitespace().map(String::from).collect())
        .collect();
    let lines_b: Vec<Vec<String>> = norm_paths(&lb.stdout, &pairs_b)
        .lines()
        .map(|l| l.split_whitespace().map(String::from).collect())
        .collect();
    assert_eq!(lines_a, lines_b, "git worktree list mismatch");

    // Verify `git show-ref` and `git fsck --full`
    assert_eq!(
        real_git_ok(&ra, &["show-ref"]),
        real_git_ok(&rb, &["show-ref"]),
        "show-ref mismatch"
    );
    let fsck = real_git(&ra, &["fsck", "--full"]);
    assert_eq!(
        fsck.0, 0,
        "git fsck --full failed:\nstdout: {}\nstderr: {}",
        fsck.1, fsck.2
    );
}

/// 2. macOS APFS CoW verification:
///    - `RUSH_WORKTREE_APFS_TRACE` reports `cloned=N decoded=0`
///    - `src_ino != dst_ino` and CoW write isolation
///    - `.git/worktrees/<name>/index` has exact matching `ino` for every cloned file
///    - `git status --porcelain` is clean
#[cfg(target_os = "macos")]
#[test]
fn apfs_cow_clone_isolation_and_index_inodes() {
    let tmp = TempDir::new("apfs-cow");
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    real_git_ok(&repo, &["init", "-q", "-b", "main"]);

    fs::create_dir_all(repo.join("nested/deep")).unwrap();
    let files: Vec<(&str, Vec<u8>, u32)> = vec![
        ("alpha.txt", b"hello apfs cow\n".to_vec(), 0o644),
        ("nested/deep/data.bin", vec![0x5Au8; 128 * 1024], 0o644),
        ("nested/script.sh", b"#!/bin/sh\necho ok\n".to_vec(), 0o755),
        ("empty.txt", Vec::new(), 0o644),
    ];

    for (idx, (rel, content, mode)) in files.iter().enumerate() {
        let p = repo.join(rel);
        fs::write(&p, content).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(*mode)).unwrap();
        // Use a non-zero subsecond usec on one file to verify nsec stat matching.
        let usec = if idx == 1 { 456_789 } else { 0 };
        set_file_mtime(&p, now_sec() - 15, usec);
    }
    real_git_ok(&repo, &["add", "."]);
    real_git_ok(&repo, &["commit", "-q", "-m", "initial clean files"]);

    let wt = tmp.path.join("wt_cow");
    let trace_file = tmp.path.join("trace.log");
    let trace_str = trace_file.to_string_lossy().into_owned();

    let mut env = base_env(true, false);
    env.push(("RUSH_WORKTREE_APFS_TRACE", &trace_str));

    let out = run_in(
        &repo,
        RUSH,
        &[
            "-c",
            &format!("git worktree add -b wt_cow {}", wt.display()),
        ],
        None,
        &env,
    );
    assert!(
        !out.stderr.contains("not an in-process form"),
        "expected in-process execution, stderr={:?}",
        out.stderr
    );
    assert_eq!(out.code, 0, "worktree add failed: {}", out.stderr);

    let trace = read_last_trace(&trace_file);
    assert_eq!(
        trace,
        TraceLine {
            cloned: 4,
            decoded: 0,
            symlinks: 0,
            fallback: "none".to_string(),
        },
        "expected all 4 clean files to be APFS CoW cloned"
    );

    // Check index inodes match disk inodes and src_ino != dst_ino
    let wt_gitdir = linked_worktree_gitdir(&wt);
    let idx_map = parse_index_stat_map(&wt_gitdir.join("index"));
    assert_eq!(idx_map.len(), files.len());

    for (rel, content, expected_mode) in &files {
        let src = repo.join(rel);
        let dst = wt.join(rel);
        let src_meta = fs::symlink_metadata(&src).unwrap();
        let dst_meta = fs::symlink_metadata(&dst).unwrap();

        assert_ne!(
            src_meta.ino(),
            dst_meta.ino(),
            "APFS clonefile must create a distinct inode for {rel}"
        );
        assert_eq!(
            fs::read(&dst).unwrap(),
            *content,
            "content mismatch for {rel}"
        );
        assert_eq!(
            dst_meta.mode() & 0o111 != 0,
            *expected_mode == 0o755,
            "exec bit mismatch for {rel}"
        );

        let &(idx_ino, idx_mode, idx_size) = idx_map
            .get(*rel)
            .unwrap_or_else(|| panic!("missing {rel} in worktree index"));
        assert_eq!(
            idx_ino,
            dst_meta.ino() as u32,
            "index ino mismatch for {rel}"
        );
        assert_eq!(
            idx_mode,
            if *expected_mode == 0o755 {
                0o100755
            } else {
                0o100644
            },
            "index mode mismatch for {rel}"
        );
        assert_eq!(
            idx_size,
            dst_meta.len() as u32,
            "index size mismatch for {rel}"
        );
    }

    // `git status --porcelain` must be completely clean
    assert_eq!(real_git_ok(&wt, &["status", "--porcelain"]), "");

    // CoW isolation: modifying cloned file in new worktree MUST NOT affect source worktree
    fs::write(wt.join("alpha.txt"), b"MUTATED IN NEW WORKTREE\n").unwrap();
    fs::write(wt.join("nested/deep/data.bin"), vec![0xAAu8; 64]).unwrap();
    assert_eq!(
        fs::read(repo.join("alpha.txt")).unwrap(),
        b"hello apfs cow\n"
    );
    assert_eq!(
        fs::read(repo.join("nested/deep/data.bin")).unwrap(),
        vec![0x5Au8; 128 * 1024]
    );
    assert_eq!(real_git_ok(&repo, &["status", "--porcelain"]), "");
}

/// 3. macOS APFS CoW selective fallback:
///    - dirty source files fall back to ObjectStore decode (exact committed content)
///    - racy-git files (`entry.mtime_sec >= index_mtime_sec`) fall back to ObjectStore decode
///    - files differing between source HEAD and target commit fall back to ObjectStore decode
///    - `RUSH_WORKTREE_APFS=0` forces `cloned=0 decoded=N`
#[cfg(target_os = "macos")]
#[test]
fn apfs_cow_fallbacks_dirty_racy_diff_commit_and_env_disable() {
    let tmp = TempDir::new("apfs-fallbacks");
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    real_git_ok(&repo, &["init", "-q", "-b", "main"]);

    // Commit 1: clean.txt, dirty.txt, diff_commit.txt (v1) — all backdated
    fs::write(repo.join("clean.txt"), "clean committed\n").unwrap();
    fs::write(repo.join("dirty.txt"), "dirty committed\n").unwrap();
    fs::write(repo.join("diff_commit.txt"), "version 1\n").unwrap();
    for f in ["clean.txt", "dirty.txt", "diff_commit.txt"] {
        backdate(&repo.join(f), 30);
    }
    real_git_ok(&repo, &["add", "."]);
    real_git_ok_date(&repo, &["commit", "-q", "-m", "c1"], "1734150000 +0800");

    // Commit 2: update diff_commit.txt (v2, backdated) and add racy.txt (current timestamp)
    fs::write(repo.join("diff_commit.txt"), "version 2\n").unwrap();
    backdate(&repo.join("diff_commit.txt"), 15);
    fs::write(repo.join("racy.txt"), "racy committed\n").unwrap();
    let racy_mtime = now_sec() + 60;
    set_file_mtime(&repo.join("racy.txt"), racy_mtime, 0);
    real_git_ok(&repo, &["add", "."]);
    real_git_ok_date(&repo, &["commit", "-q", "-m", "c2"], "1734150100 +0800");

    // Force deterministic racy-git condition: set `.git/index` mtime == `racy.txt` mtime.
    // Meanwhile both times of `clean.txt`, `dirty.txt`, and `diff_commit.txt` are older than
    // the index.
    set_file_mtime(&repo.join(".git/index"), racy_mtime, 0);

    // Dirty `dirty.txt` in working tree without staging/committing
    fs::write(repo.join("dirty.txt"), "UNCOMMITTED DIRTY EDIT!\n").unwrap();

    // Case A: worktree at HEAD (c2)
    // Expected: clean.txt + diff_commit.txt cloned (2); dirty.txt + racy.txt decoded (2)
    let wt_head = tmp.path.join("wt_head");
    let trace_head = tmp.path.join("trace_head.log");
    let trace_head_s = trace_head.to_string_lossy().into_owned();
    let mut env_head = base_env(true, false);
    env_head.push(("RUSH_WORKTREE_APFS_TRACE", &trace_head_s));

    let out = run_in(
        &repo,
        RUSH,
        &[
            "-c",
            &format!("git worktree add -b wt_head {}", wt_head.display()),
        ],
        None,
        &env_head,
    );
    assert!(!out.stderr.contains("not an in-process form"));
    assert_eq!(out.code, 0, "wt_head failed: {}", out.stderr);

    let th = read_last_trace(&trace_head);
    assert_eq!(
        th,
        TraceLine {
            cloned: 2,
            decoded: 2,
            symlinks: 0,
            fallback: "none".to_string(),
        },
        "expected clean+diff_commit cloned and dirty+racy decoded"
    );
    assert_eq!(
        fs::read_to_string(wt_head.join("clean.txt")).unwrap(),
        "clean committed\n"
    );
    assert_eq!(
        fs::read_to_string(wt_head.join("dirty.txt")).unwrap(),
        "dirty committed\n"
    );
    assert_eq!(
        fs::read_to_string(wt_head.join("racy.txt")).unwrap(),
        "racy committed\n"
    );
    assert_eq!(
        fs::read_to_string(wt_head.join("diff_commit.txt")).unwrap(),
        "version 2\n"
    );
    assert_eq!(real_git_ok(&wt_head, &["status", "--porcelain"]), "");

    // Case B: worktree at HEAD~1 (c1)
    // Expected: clean.txt cloned (1); dirty.txt (dirty) + diff_commit.txt (v1 != v2) decoded (2)
    let wt_c1 = tmp.path.join("wt_c1");
    let trace_c1 = tmp.path.join("trace_c1.log");
    let trace_c1_s = trace_c1.to_string_lossy().into_owned();
    let mut env_c1 = base_env(true, false);
    env_c1.push(("RUSH_WORKTREE_APFS_TRACE", &trace_c1_s));

    let out = run_in(
        &repo,
        RUSH,
        &[
            "-c",
            &format!("git worktree add -b wt_c1 {} HEAD~1", wt_c1.display()),
        ],
        None,
        &env_c1,
    );
    assert!(!out.stderr.contains("not an in-process form"));
    assert_eq!(out.code, 0, "wt_c1 failed: {}", out.stderr);

    let tc1 = read_last_trace(&trace_c1);
    assert_eq!(
        tc1,
        TraceLine {
            cloned: 1,
            decoded: 2,
            symlinks: 0,
            fallback: "none".to_string(),
        },
        "expected clean cloned and dirty+diff_commit(v1) decoded"
    );
    assert_eq!(
        fs::read_to_string(wt_c1.join("clean.txt")).unwrap(),
        "clean committed\n"
    );
    assert_eq!(
        fs::read_to_string(wt_c1.join("dirty.txt")).unwrap(),
        "dirty committed\n"
    );
    assert_eq!(
        fs::read_to_string(wt_c1.join("diff_commit.txt")).unwrap(),
        "version 1\n"
    );
    assert!(!wt_c1.join("racy.txt").exists());
    assert_eq!(real_git_ok(&wt_c1, &["status", "--porcelain"]), "");

    // Case C: RUSH_WORKTREE_APFS=0 forces cloned=0 decoded=4
    let wt_dis = tmp.path.join("wt_disabled");
    let trace_dis = tmp.path.join("trace_disabled.log");
    let trace_dis_s = trace_dis.to_string_lossy().into_owned();
    let mut env_dis = base_env(true, false);
    env_dis.push(("RUSH_WORKTREE_APFS", "0"));
    env_dis.push(("RUSH_WORKTREE_APFS_TRACE", &trace_dis_s));

    let out = run_in(
        &repo,
        RUSH,
        &[
            "-c",
            &format!("git worktree add -b wt_disabled {}", wt_dis.display()),
        ],
        None,
        &env_dis,
    );
    assert!(!out.stderr.contains("not an in-process form"));
    assert_eq!(out.code, 0, "wt_disabled failed: {}", out.stderr);

    let td = read_last_trace(&trace_dis);
    assert_eq!(
        td.cloned, 0,
        "RUSH_WORKTREE_APFS=0 must not clone any files"
    );
    assert_eq!(
        td.decoded, 4,
        "RUSH_WORKTREE_APFS=0 must decode all 4 files"
    );
    assert_eq!(td.symlinks, 0);
    assert_eq!(td.fallback, "disabled_by_env");
    assert_eq!(real_git_ok(&wt_dis, &["status", "--porcelain"]), "");
}

/// 4. Creating a worktree from inside a linked worktree falls back to the main
///    worktree in `CowSourcePool` for CoW hits.
#[cfg(target_os = "macos")]
#[test]
fn apfs_cow_linked_worktree_falls_back_to_main_worktree() {
    let tmp = TempDir::new("apfs-linked-src");
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    real_git_ok(&repo, &["init", "-q", "-b", "main"]);

    // Commit 1 (branch `old`): a.txt=v1, b.txt=v1
    fs::write(repo.join("a.txt"), "a-v1\n").unwrap();
    fs::write(repo.join("b.txt"), "b-v1\n").unwrap();
    backdate(&repo.join("a.txt"), 30);
    backdate(&repo.join("b.txt"), 30);
    real_git_ok(&repo, &["add", "."]);
    real_git_ok_date(&repo, &["commit", "-q", "-m", "c1"], "1734150000 +0800");
    real_git_ok(&repo, &["branch", "old"]);

    // Commit 2 (`main`): a.txt=v2, b.txt=v2, main_only.txt=v2 (all backdated)
    fs::write(repo.join("a.txt"), "a-v2\n").unwrap();
    fs::write(repo.join("b.txt"), "b-v2\n").unwrap();
    fs::write(repo.join("main_only.txt"), "only on main\n").unwrap();
    for f in ["a.txt", "b.txt", "main_only.txt"] {
        backdate(&repo.join(f), 15);
    }
    real_git_ok(&repo, &["add", "."]);
    real_git_ok_date(&repo, &["commit", "-q", "-m", "c2"], "1734150100 +0800");

    // Create linked worktree checked out at `old` (none of its files match `main`!)
    let wt_linked = tmp.path.join("wt_linked");
    real_git_ok(
        &repo,
        &["worktree", "add", &wt_linked.to_string_lossy(), "old"],
    );

    // From inside `wt_linked`, create a new worktree targeting `main`
    let wt_from_linked = tmp.path.join("wt_from_linked");
    let trace_file = tmp.path.join("trace_linked.log");
    let trace_s = trace_file.to_string_lossy().into_owned();
    let mut env = base_env(true, false);
    env.push(("RUSH_WORKTREE_APFS_TRACE", &trace_s));

    let out = run_in(
        &wt_linked,
        RUSH,
        &[
            "-c",
            &format!(
                "git worktree add -b wt_from_linked {} main",
                wt_from_linked.display()
            ),
        ],
        None,
        &env,
    );
    assert!(
        !out.stderr.contains("not an in-process form"),
        "expected in-process execution from linked worktree, stderr={:?}",
        out.stderr
    );
    assert_eq!(
        out.code, 0,
        "worktree add from linked failed: {}",
        out.stderr
    );

    // Every file on `main` should have hit CoW from the main worktree!
    let trace = read_last_trace(&trace_file);
    assert_eq!(
        trace,
        TraceLine {
            cloned: 3,
            decoded: 0,
            symlinks: 0,
            fallback: "none".to_string(),
        },
        "expected all 3 files to CoW-clone via fallback to main worktree"
    );

    assert_eq!(
        fs::read_to_string(wt_from_linked.join("a.txt")).unwrap(),
        "a-v2\n"
    );
    assert_eq!(
        fs::read_to_string(wt_from_linked.join("b.txt")).unwrap(),
        "b-v2\n"
    );
    assert_eq!(
        fs::read_to_string(wt_from_linked.join("main_only.txt")).unwrap(),
        "only on main\n"
    );
    assert_eq!(real_git_ok(&wt_from_linked, &["status", "--porcelain"]), "");
    assert_eq!(real_git(&repo, &["fsck", "--full"]).0, 0);
}

/// 5. Symlink (`0o120000`) parity: relative file symlink, directory symlink,
///    broken symlink, nested relative symlink — parity with real `git`, clean
///    `git status`, and clean `git worktree remove`.
#[test]
fn worktree_add_and_remove_symlinks_parity() {
    let tmp = TempDir::new("symlinks");
    let ra = tmp.path.join("inproc");
    let rb = tmp.path.join("ext");
    fs::create_dir_all(&ra).unwrap();
    fs::create_dir_all(&rb).unwrap();

    for dir in [&ra, &rb] {
        real_git_ok(dir, &["init", "-q", "-b", "main"]);
        fs::create_dir_all(dir.join("dir")).unwrap();
        fs::write(dir.join("dir/target.txt"), "symlink target content\n").unwrap();
        backdate(&dir.join("dir/target.txt"), 15);
        std::os::unix::fs::symlink("dir/target.txt", dir.join("link_file")).unwrap();
        std::os::unix::fs::symlink("dir", dir.join("link_dir")).unwrap();
        std::os::unix::fs::symlink("does/not/exist.txt", dir.join("link_broken")).unwrap();
        std::os::unix::fs::symlink("../link_file", dir.join("dir/up_link")).unwrap();
        real_git_ok(dir, &["add", "."]);
        real_git_ok(dir, &["commit", "-q", "-m", "commit with symlinks"]);
    }

    let wta = tmp.path.join("wt_sym_inproc");
    let wtb = tmp.path.join("wt_sym_ext");
    let trace_file = tmp.path.join("trace_sym.log");
    let trace_s = trace_file.to_string_lossy().into_owned();

    let mut env_in = base_env(true, false);
    env_in.push(("RUSH_WORKTREE_APFS_TRACE", &trace_s));
    let env_ext = base_env(false, true);

    let a = run_in(
        &ra,
        RUSH,
        &[
            "-c",
            &format!("git worktree add -b wt_sym {}", wta.display()),
        ],
        None,
        &env_in,
    );
    let b = run_in(
        &rb,
        RUSH,
        &[
            "-c",
            &format!("git worktree add -b wt_sym {}", wtb.display()),
        ],
        None,
        &env_ext,
    );
    assert!(
        !a.stderr.contains("not an in-process form"),
        "expected symlink worktree add to run in-process, stderr={:?}",
        a.stderr
    );
    assert_eq!(a.code, 0, "inproc failed: {}", a.stderr);
    assert_eq!(a.code, b.code);
    assert_eq!(
        norm_paths(&a.stdout, &[(&ra, "<REPO>"), (&wta, "<WT>")]),
        norm_paths(&b.stdout, &[(&rb, "<REPO>"), (&wtb, "<WT>")])
    );
    assert_eq!(
        norm_paths(&a.stderr, &[(&ra, "<REPO>"), (&wta, "<WT>")]),
        norm_paths(&b.stderr, &[(&rb, "<REPO>"), (&wtb, "<WT>")])
    );

    #[cfg(target_os = "macos")]
    {
        let tr = read_last_trace(&trace_file);
        assert_eq!(
            tr,
            TraceLine {
                cloned: 1,
                decoded: 0,
                symlinks: 4,
                fallback: "none".to_string(),
            }
        );
    }

    // Verify every symlink target matches identically
    for (link_rel, expected_target) in [
        ("link_file", "dir/target.txt"),
        ("link_dir", "dir"),
        ("link_broken", "does/not/exist.txt"),
        ("dir/up_link", "../link_file"),
    ] {
        assert_eq!(
            fs::read_link(wta.join(link_rel)).unwrap(),
            PathBuf::from(expected_target),
            "symlink target mismatch for {link_rel}"
        );
        assert_eq!(
            fs::read_link(wta.join(link_rel)).unwrap(),
            fs::read_link(wtb.join(link_rel)).unwrap()
        );
    }

    assert_eq!(real_git_ok(&wta, &["status", "--porcelain"]), "");
    assert_eq!(
        real_git_ok(&wta, &["ls-files", "--stage"]),
        real_git_ok(&wtb, &["ls-files", "--stage"])
    );

    // Clean `git worktree remove` parity (including symlink dirty check!)
    let ra_rm = run_in(
        &ra,
        RUSH,
        &["-c", &format!("git worktree remove {}", wta.display())],
        None,
        &base_env(true, false),
    );
    let rb_rm = run_in(
        &rb,
        RUSH,
        &["-c", &format!("git worktree remove {}", wtb.display())],
        None,
        &env_ext,
    );
    assert!(
        !ra_rm.stderr.contains("not an in-process form"),
        "expected symlink worktree remove to run in-process, stderr={:?}",
        ra_rm.stderr
    );
    assert_eq!(ra_rm.code, 0, "worktree remove failed: {}", ra_rm.stderr);
    assert_eq!(ra_rm.code, rb_rm.code);
    assert_eq!(ra_rm.stdout, rb_rm.stdout);
    assert_eq!(ra_rm.stderr, rb_rm.stderr);
    assert!(!wta.exists());
    assert_eq!(real_git(&ra, &["fsck", "--full"]).0, 0);
}

/// 6. TTY / PTY execution: running `rush -c "git worktree add ..."` with stdout
///    connected to a PTY (`libc::openpty`) MUST still take the in-process APFS path.
#[test]
fn worktree_add_in_pty_takes_inproc_apfs_path() {
    let tmp = TempDir::new("pty");
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    real_git_ok(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("hello.txt"), "pty test\n").unwrap();
    backdate(&repo.join("hello.txt"), 15);
    real_git_ok(&repo, &["add", "hello.txt"]);
    real_git_ok(&repo, &["commit", "-q", "-m", "pty base"]);

    let wt = tmp.path.join("wt_pty");
    let trace_file = tmp.path.join("trace_pty.log");

    let mut master_fd: RawFd = -1;
    let mut slave_fd: RawFd = -1;
    let rc = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
    assert_eq!(
        unsafe { libc::isatty(slave_fd) },
        1,
        "slave fd must be a tty"
    );
    set_cloexec(master_fd);
    set_cloexec(slave_fd);

    let slave_out = unsafe { libc::dup(slave_fd) };
    let slave_err = unsafe { libc::dup(slave_fd) };
    assert!(slave_out >= 0 && slave_err >= 0);
    set_cloexec(slave_out);
    set_cloexec(slave_err);

    let mut cmd = common::command(RUSH);
    cmd.args([
        "-c",
        &format!("git worktree add -b wt_pty {}", wt.display()),
    ])
    .current_dir(&repo)
    .env("HOME", &repo)
    .env("PWD", &repo)
    .env("LC_ALL", "C")
    .env("LANG", "C")
    .env("GIT_CONFIG_GLOBAL", "/dev/null")
    .env("GIT_CONFIG_NOSYSTEM", "1")
    .env("RUSH_TOOL_STRICT", "1")
    .env("RUSH_WORKTREE_APFS_TRACE", &trace_file)
    .env_remove("RUSH_EXTERNAL")
    .stdin(unsafe { Stdio::from_raw_fd(slave_fd) })
    .stdout(unsafe { Stdio::from_raw_fd(slave_out) })
    .stderr(unsafe { Stdio::from_raw_fd(slave_err) });

    let mut child = cmd.spawn().expect("spawn rush on pty");
    // Drop `cmd` so all parent copies of the slave fd are closed; master EOF fires when child exits.
    drop(cmd);

    let mut master = unsafe { fs::File::from_raw_fd(master_fd) };
    let mut pty_bytes = Vec::new();
    let _ = master.read_to_end(&mut pty_bytes);
    let status = child.wait().expect("wait child");
    let pty_output = String::from_utf8_lossy(&pty_bytes);

    assert!(
        status.success(),
        "rush worktree add failed on PTY (status={status:?}):\n{pty_output}"
    );
    assert!(
        !pty_output.contains("not an in-process form"),
        "worktree add fell back on PTY:\n{pty_output}"
    );
    assert!(
        trace_file.exists(),
        "expected RUSH_WORKTREE_APFS_TRACE to be written on PTY"
    );

    #[cfg(target_os = "macos")]
    {
        let tr = read_last_trace(&trace_file);
        assert_eq!(tr.cloned, 1);
        assert_eq!(tr.decoded, 0);
        assert_eq!(tr.fallback, "none");
    }

    assert_eq!(real_git_ok(&wt, &["status", "--porcelain"]), "");
}

/// 7. Safe fallback guarantees & zero leftover partial directories:
///    - `post-checkout` hook
///    - submodule (`0o160000`)
///    - `.gitattributes`
///    - existing target directory
///    - already-checked-out branch
///    - unsupported flags (`--no-checkout`, `--force`, `--lock`)
#[test]
fn worktree_add_safe_fallbacks_and_no_leftover_partials() {
    let tmp = TempDir::new("safe-fallbacks");

    // Helper to create a fresh single-commit repo
    let mk_repo = |name: &str| -> PathBuf {
        let p = tmp.path.join(name);
        fs::create_dir_all(&p).unwrap();
        real_git_ok(&p, &["init", "-q", "-b", "main"]);
        fs::write(p.join("a.txt"), "hello\n").unwrap();
        backdate(&p.join("a.txt"), 15);
        real_git_ok(&p, &["add", "a.txt"]);
        real_git_ok(&p, &["commit", "-q", "-m", "base"]);
        p
    };

    // (a) Executable `post-checkout` hook -> must fall back to real git and execute hook
    {
        let repo = mk_repo("repo-hook");
        let marker = tmp.path.join("post_checkout_ran.txt");
        let hook = repo.join(".git/hooks/post-checkout");
        fs::write(
            &hook,
            format!("#!/bin/sh\necho ran > {}\nexit 0\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();

        let wt = tmp.path.join("wt_hook");
        let strict = run_in(
            &repo,
            RUSH,
            &[
                "-c",
                &format!("git worktree add -b wt_hook {}", wt.display()),
            ],
            None,
            &base_env(true, false),
        );
        assert_eq!(strict.code, 125, "expected fallback on post-checkout hook");
        assert!(strict.stderr.contains("not an in-process form"));
        assert!(!wt.exists(), "strict fallback left partial target dir");
        assert!(
            list_worktree_admin_entries(&repo).is_empty(),
            "strict fallback left partial .git/worktrees entry"
        );

        let normal = run_in(
            &repo,
            RUSH,
            &[
                "-c",
                &format!("git worktree add -b wt_hook {}", wt.display()),
            ],
            None,
            &base_env(false, false),
        );
        assert_eq!(normal.code, 0, "normal fallback failed: {}", normal.stderr);
        assert!(marker.exists(), "post-checkout hook did not run!");
    }

    // (b) Submodule (`0o160000`) -> must fall back cleanly with no leftover partial dir
    {
        let child_repo = mk_repo("sub-child");
        let repo = mk_repo("repo-sub");
        let sub_url = format!("file://{}", child_repo.display());
        real_git_ok(
            &repo,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                &sub_url,
                "submod",
            ],
        );
        real_git_ok(&repo, &["commit", "-q", "-m", "add submodule"]);

        let wt = tmp.path.join("wt_sub");
        let strict = run_in(
            &repo,
            RUSH,
            &[
                "-c",
                &format!("git worktree add -b wt_sub {}", wt.display()),
            ],
            None,
            &base_env(true, false),
        );
        assert_eq!(strict.code, 125, "expected fallback on submodule");
        assert!(strict.stderr.contains("not an in-process form"));
        assert!(!wt.exists(), "submodule fallback left partial target dir");
        assert!(
            list_worktree_admin_entries(&repo).is_empty(),
            "submodule fallback left partial .git/worktrees entry"
        );

        let normal = run_in(
            &repo,
            RUSH,
            &[
                "-c",
                &format!("git worktree add -b wt_sub {}", wt.display()),
            ],
            None,
            &base_env(false, false),
        );
        assert_eq!(
            normal.code, 0,
            "normal submodule fallback failed: {}",
            normal.stderr
        );
    }

    // (c) `.gitattributes` (text/filter attributes) -> must fall back cleanly
    {
        let repo = mk_repo("repo-attr");
        fs::write(
            repo.join(".gitattributes"),
            "* text=auto\n*.bin filter=lfs\n",
        )
        .unwrap();
        real_git_ok(&repo, &["add", ".gitattributes"]);
        real_git_ok(&repo, &["commit", "-q", "-m", "add gitattributes"]);

        let wt = tmp.path.join("wt_attr");
        let strict = run_in(
            &repo,
            RUSH,
            &[
                "-c",
                &format!("git worktree add -b wt_attr {}", wt.display()),
            ],
            None,
            &base_env(true, false),
        );
        assert_eq!(strict.code, 125, "expected fallback on .gitattributes");
        assert!(strict.stderr.contains("not an in-process form"));
        assert!(
            !wt.exists(),
            ".gitattributes fallback left partial target dir"
        );
        assert!(
            list_worktree_admin_entries(&repo).is_empty(),
            ".gitattributes fallback left partial .git/worktrees entry"
        );

        let normal = run_in(
            &repo,
            RUSH,
            &[
                "-c",
                &format!("git worktree add -b wt_attr {}", wt.display()),
            ],
            None,
            &base_env(false, false),
        );
        assert_eq!(
            normal.code, 0,
            "normal .gitattributes fallback failed: {}",
            normal.stderr
        );
    }

    // (d) Existing target directory (empty -> falls back to real git; non-empty -> fails safely without clobbering)
    {
        let repo = mk_repo("repo-existing");
        let wt_empty = tmp.path.join("wt_existing_empty");
        fs::create_dir_all(&wt_empty).unwrap();
        let strict_empty = run_in(
            &repo,
            RUSH,
            &[
                "-c",
                &format!("git worktree add -b wt_ex_empty {}", wt_empty.display()),
            ],
            None,
            &base_env(true, false),
        );
        assert_eq!(
            strict_empty.code, 125,
            "expected fallback on existing empty dir"
        );
        assert!(strict_empty.stderr.contains("not an in-process form"));
        assert!(
            wt_empty.exists(),
            "existing empty dir should not be deleted by rollback"
        );
        assert!(list_worktree_admin_entries(&repo).is_empty());

        let wt = tmp.path.join("wt_existing");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join("precious.txt"), "do not delete\n").unwrap();

        let normal = run_in(
            &repo,
            RUSH,
            &["-c", &format!("git worktree add -b wt_ex {}", wt.display())],
            None,
            &base_env(false, false),
        );
        assert_ne!(normal.code, 0, "existing non-empty target dir must fail");
        assert_eq!(
            fs::read_to_string(wt.join("precious.txt")).unwrap(),
            "do not delete\n",
            "existing target dir contents were clobbered!"
        );
        assert!(
            list_worktree_admin_entries(&repo).is_empty(),
            "existing dir error left partial .git/worktrees entry"
        );
    }

    // (e) Already-checked-out branch -> matches real git failure with no leftover dirs
    {
        let repo = mk_repo("repo-checkedout");
        let wt = tmp.path.join("wt_checkedout");

        let normal = run_in(
            &repo,
            RUSH,
            &["-c", &format!("git worktree add {} main", wt.display())],
            None,
            &base_env(false, false),
        );
        let ext = run_in(
            &repo,
            RUSH,
            &["-c", &format!("git worktree add {} main", wt.display())],
            None,
            &base_env(false, true),
        );
        assert_eq!(normal.code, ext.code);
        assert_ne!(normal.code, 0);
        assert!(
            !wt.exists(),
            "checked-out branch error left partial target dir"
        );
        assert!(
            list_worktree_admin_entries(&repo).is_empty(),
            "checked-out branch error left partial .git/worktrees entry"
        );
    }

    // (f) Unrecognized flags (`--no-checkout`, `--force`, `--lock`) -> clean fallback
    {
        let repo = mk_repo("repo-flags");
        for (idx, flag) in ["--no-checkout", "--force", "--lock"].iter().enumerate() {
            let wt = tmp.path.join(format!("wt_flag_{idx}"));
            let strict = run_in(
                &repo,
                RUSH,
                &[
                    "-c",
                    &format!("git worktree add {flag} -b br_flag_{idx} {}", wt.display()),
                ],
                None,
                &base_env(true, false),
            );
            assert_eq!(strict.code, 125, "expected fallback for flag {flag}");
            assert!(strict.stderr.contains("not an in-process form"));
            assert!(!wt.exists(), "flag {flag} fallback left partial dir");
            assert!(
                list_worktree_admin_entries(&repo).is_empty(),
                "flag {flag} fallback left .git/worktrees entry"
            );
        }
    }
}

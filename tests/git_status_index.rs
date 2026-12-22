//! Issue 204: the native `git status` writes the index back like the official git, so that
//! files in the second of the index are not read on every call.

mod common;

use std::fs::{self, File, FileTimes};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{run_in, Out, RUSH};

const GIT: &str = "/usr/bin/git";
const VARS: [(&str, &str); 6] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@t.invalid"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@t.invalid"),
];

struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str], more: &[(&str, &str)]) -> Out {
    run_in(dir, GIT, args, None, &[&VARS[..], more].concat())
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args, &[]);
    assert_eq!(out.code, 0, "git {args:?}: {}", out.stderr);
    out.stdout
}

/// `git status` by rush itself: strict mode refuses to give it to git.
fn native(dir: &Path, more: &[(&str, &str)]) -> Out {
    let vars = [&VARS[..], &[("RUSH_TOOL_STRICT", "1")], more].concat();
    run_in(dir, RUSH, &["-c", "git status --porcelain"], None, &vars)
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap().as_secs()
}

fn set_mtime(path: &Path, secs: u64, nanos: u32) {
    let time = UNIX_EPOCH + Duration::new(secs, nanos);
    let file = File::open(path).unwrap();
    file.set_times(FileTimes::new().set_modified(time)).unwrap();
}

fn index(r: &Repo) -> PathBuf {
    r.0.join(".git/index")
}

/// Three files, a folder, a link and an old commit. `config` is set before the index is made.
fn repo(config: &[(&str, &str)]) -> Repo {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("rush-status-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("sub")).unwrap();
    let dir = fs::canonicalize(dir).unwrap();
    git_ok(&dir, &["init", "-q", "-b", "main"]);
    for (key, value) in config {
        git_ok(&dir, &["config", key, value]);
    }
    for name in ["a", "b", "c", "sub/d"] {
        fs::write(dir.join(name), format!("{name} one\n")).unwrap();
    }
    std::os::unix::fs::symlink("a", dir.join("link")).unwrap();
    git_ok(&dir, &["add", "."]);
    git_ok(&dir, &["commit", "-qm", "one"]);
    Repo(dir)
}

/// All files and the index get the time of one past second: each entry is racy.
fn make_racy(r: &Repo) {
    let at = now() - 100;
    for name in ["a", "b", "c", "sub/d"] {
        set_mtime(&r.0.join(name), at, 5000);
    }
    git(&r.0, &["update-index", "--refresh"], &[]);
    set_mtime(&index(r), at, 9000);
}

/// Waits until the files that a test just made are of a past second. Rush does not write while
/// a file can still change in the second in which it was read.
fn settle() {
    std::thread::sleep(Duration::from_millis(1100));
}

/// Another content with the same size and time.
fn change_racy(r: &Repo, name: &str) {
    let path = r.0.join(name);
    let meta = fs::metadata(&path).unwrap();
    let text = fs::read_to_string(&path).unwrap().replace("one", "two");
    fs::write(&path, text).unwrap();
    set_mtime(&path, meta.mtime() as u64, meta.mtime_nsec() as u32);
}

struct Saved(Vec<u8>, i64, i64, u64);

fn save(r: &Repo) -> Saved {
    let meta = fs::metadata(index(r)).unwrap();
    let data = fs::read(index(r)).unwrap();
    Saved(data, meta.mtime(), meta.mtime_nsec(), meta.ino())
}

fn wrote(r: &Repo, before: &Saved) -> bool {
    fs::metadata(index(r)).unwrap().ino() != before.3
}

/// Runs the status of git and then the one of rush from the same index. Both must print the
/// same, write or not, and leave the same bytes. Returns whether they wrote.
fn same_as_git(r: &Repo, what: &str) -> bool {
    settle();
    let start = save(r);
    let expected = git(&r.0, &["status", "--porcelain"], &[]);
    let (by_git, git_wrote) = (save(r), wrote(r, &start));
    fs::write(index(r), &start.0).unwrap();
    set_mtime(&index(r), start.1 as u64, start.2 as u32);

    let start = save(r);
    let got = native(&r.0, &[]);
    assert_eq!(got.code, 0, "{what}: {}", got.stderr);
    assert_eq!(got.stdout, expected.stdout, "{what}");
    assert_eq!(wrote(r, &start), git_wrote, "{what}: written or not");
    assert!(save(r).0 == by_git.0, "{what}: other bytes than git");
    assert!(!r.0.join(".git/index.lock").exists(), "{what}");
    git_wrote
}

#[test]
fn the_index_is_written_when_git_writes_it() {
    let r = repo(&[]);
    make_racy(&r);
    assert!(same_as_git(&r, "racy"));
    assert!(!same_as_git(&r, "racy, again"));

    set_mtime(&r.0.join("a"), now() - 5000, 7);
    assert!(same_as_git(&r, "another time, same content"));
    assert!(!same_as_git(&r, "another time, again"));

    fs::write(r.0.join("b"), "longer than before\n").unwrap();
    assert!(!same_as_git(&r, "changed"));
    fs::remove_file(r.0.join("c")).unwrap();
    assert!(!same_as_git(&r, "deleted"));

    let r = repo(&[]);
    make_racy(&r);
    change_racy(&r, "a");
    assert!(same_as_git(&r, "racy and changed"));
    assert!(!same_as_git(&r, "racy and changed, again"));
    assert_eq!(native(&r.0, &[]).stdout, " M a\n");
}

/// The bytes that rush does not know stay: `same_as_git` compares all of them.
#[test]
fn versions_and_extensions_are_kept() {
    let has = |r: &Repo, name: &[u8]| save(r).0.windows(name.len()).any(|w| w == name);
    let r = repo(&[("index.version", "4")]);
    assert_eq!(save(&r).0[7], 4);
    make_racy(&r);
    assert!(same_as_git(&r, "version 4"));
    assert!(has(&r, b"TREE"));

    let r = repo(&[("index.skipHash", "true")]);
    make_racy(&r);
    assert!(save(&r).0.ends_with(&[0; 20]));
    assert!(same_as_git(&r, "no checksum"));

    // a merge conflict that was solved leaves REUC
    let r = repo(&[]);
    for (branch, text) in [("other", "x\n"), ("main", "y\n")] {
        git(&r.0, &["checkout", "-q", "-B", branch, "main"], &[]);
        fs::write(r.0.join("a"), text).unwrap();
        git_ok(&r.0, &["commit", "-qam", branch]);
        if branch == "other" {
            git_ok(&r.0, &["checkout", "-q", "-B", "main", "HEAD~1"]);
        }
    }
    git(&r.0, &["merge", "-q", "other"], &[]);
    fs::write(r.0.join("a"), "z\n").unwrap();
    git_ok(&r.0, &["add", "a"]);
    assert!(has(&r, b"REUC"));
    make_racy(&r);
    assert!(same_as_git(&r, "resolve undo"));

    // many entries and threads give EOIE and IEOT
    let r = repo(&[("index.threads", "2")]);
    fs::create_dir(r.0.join("many")).unwrap();
    for i in 0..12_000 {
        fs::write(r.0.join(format!("many/{i}")), "").unwrap();
    }
    git_ok(&r.0, &["add", "."]);
    git_ok(&r.0, &["commit", "-qm", "many"]);
    assert!(has(&r, b"EOIE") && has(&r, b"IEOT"));
    make_racy(&r);
    settle();
    let before = save(&r);
    assert_eq!(native(&r.0, &[]).stdout, "");
    assert!(wrote(&r, &before) && has(&r, b"EOIE") && has(&r, b"IEOT"));
    assert_eq!(git_ok(&r.0, &["status", "--porcelain"]), "");
    git_ok(&r.0, &["fsck"]);
}

#[test]
fn a_switch_or_a_lock_leaves_the_index() {
    let r = repo(&[]);
    make_racy(&r);
    change_racy(&r, "a");
    settle();
    let before = save(&r);
    for value in ["0", "false", "no", "off", ""] {
        let got = native(&r.0, &[("GIT_OPTIONAL_LOCKS", value)]);
        assert_eq!((got.code, got.stdout.as_str()), (0, " M a\n"), "{value:?}");
        assert!(!wrote(&r, &before), "{value:?}");
    }
    let odd = [("GIT_OPTIONAL_LOCKS", "junk")];
    assert_eq!(native(&r.0, &odd).code, 125);

    let lock = r.0.join(".git/index.lock");
    fs::write(&lock, "of another process").unwrap();
    let got = native(&r.0, &[]);
    assert_eq!((got.code, got.stdout.as_str()), (0, " M a\n"));
    assert_eq!(got.stderr, "");
    assert!(!wrote(&r, &before));
    assert_eq!(fs::read(&lock).unwrap(), b"of another process");
    fs::remove_file(&lock).unwrap();

    let folder = r.0.join(".git");
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
    let got = native(&r.0, &[]);
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!((got.code, got.stdout.as_str()), (0, " M a\n"));
    assert_eq!(got.stderr, "");

    let got = native(&r.0, &[("GIT_OPTIONAL_LOCKS", "1")]);
    assert_eq!((got.code, wrote(&r, &before)), (0, true));
}

/// Git does more than to write here, so it gets the command, but only when there is
/// something to write.
#[test]
fn hooks_and_shared_repositories_are_left_to_git() {
    let hook = |r: &Repo| {
        let path = r.0.join(".git/hooks/post-index-change");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "#!/bin/sh\necho ran >> .git/ran\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    let shared = |r: &Repo| {
        git_ok(&r.0, &["config", "core.sharedRepository", "group"]);
    };
    let hooks_path = |r: &Repo| {
        git_ok(&r.0, &["config", "core.hooksPath", "/nonexistent"]);
    };
    let link = |r: &Repo| {
        fs::rename(index(r), r.0.join(".git/real")).unwrap();
        std::os::unix::fs::symlink("real", index(r)).unwrap();
    };
    type Case<'a> = (&'a str, &'a dyn Fn(&Repo));
    let cases: [Case; 4] = [
        ("hook", &hook),
        ("shared", &shared),
        ("hooks path", &hooks_path),
        ("link", &link),
    ];
    for (name, set) in cases {
        let r = repo(&[]);
        make_racy(&r);
        set(&r);
        settle();
        assert_eq!(native(&r.0, &[]).code, 125, "{name}");
        // without strict mode git does it, once
        let vars = VARS;
        let got = run_in(&r.0, RUSH, &["-c", "git status --porcelain"], None, &vars);
        assert_eq!((got.code, got.stdout.as_str()), (0, ""), "{name}");
        assert_eq!(native(&r.0, &[]).code, 0, "{name}: nothing to write");
        if name == "hook" {
            assert_eq!(fs::read_to_string(r.0.join(".git/ran")).unwrap(), "ran\n");
        }
    }
}

/// Git cannot write there either, so to give it the command would only run the status twice.
#[test]
fn a_git_folder_that_cannot_be_written_is_not_left_to_git() {
    let r = repo(&[("core.hooksPath", "/nonexistent")]);
    make_racy(&r);
    settle();
    let mode = |mode| {
        let path = r.0.join(".git");
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o555);
    let got = native(&r.0, &[]);
    mode(0o755);
    assert_eq!((got.code, got.stdout.as_str()), (0, ""));
    assert_eq!(native(&r.0, &[]).code, 125, "now git can write");
}

#[test]
fn a_damaged_index_is_not_made_valid() {
    let r = repo(&[]);
    make_racy(&r);
    let before = save(&r);
    let mut data = before.0.clone();
    let last = data.len() - 1;
    data[last] ^= 1;
    fs::write(index(&r), &data).unwrap();
    set_mtime(&index(&r), before.1 as u64, before.2 as u32);
    settle();
    native(&r.0, &[]);
    assert!(save(&r).0 == data);
}

/// A write would not help: the file stays newer than the index.
#[test]
fn a_file_from_the_future_does_not_cause_a_write_each_time() {
    let r = repo(&[]);
    make_racy(&r);
    set_mtime(&r.0.join("a"), now() + 5000, 1);
    settle();
    native(&r.0, &[]);
    assert_eq!(native(&r.0, &[]).code, 0);
    let before = save(&r);
    for _ in 0..3 {
        assert_eq!(native(&r.0, &[]).stdout, "");
    }
    assert!(!wrote(&r, &before));
}

/// `git add` and the status of rush at the same time: no entry gets lost, no lock stays, and
/// no change is hidden.
#[test]
fn status_and_add_at_the_same_time_keep_the_index_whole() {
    let r = repo(&[]);
    let done = AtomicBool::new(false);
    let mut added = Vec::new();
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    assert_eq!(native(&r.0, &[]).code, 0);
                }
            });
        }
        for i in 0..60 {
            let name = format!("new{i}");
            fs::write(r.0.join(&name), "new\n").unwrap();
            // something to write for the others
            set_mtime(&r.0.join("a"), now() - 1000 - i, 1);
            let out = git(&r.0, &["add", &name], &[]);
            if out.code == 0 {
                added.push(name);
            } else {
                assert!(out.stderr.contains("index.lock"), "{}", out.stderr);
            }
        }
        done.store(true, Ordering::Relaxed);
    });
    assert!(added.len() > 30, "only {} of 60 added", added.len());
    let listed = git_ok(&r.0, &["ls-files"]);
    for name in &added {
        assert!(listed.lines().any(|l| l == name), "{name} is lost");
    }
    assert!(!r.0.join(".git/index.lock").exists());
    git_ok(&r.0, &["fsck"]);
    change_racy(&r, "b");
    assert!(native(&r.0, &[]).stdout.starts_with(" M b\n"));
}

/// Right after a checkout the files are of this second. An index of a later second would hide a
/// change that git and rush would still see now.
#[test]
fn a_change_right_after_the_status_is_seen() {
    let r = repo(&[]);
    for i in 0..40 {
        let path = r.0.join("a");
        fs::write(&path, format!("a {:03}\n", 2 * i)).unwrap();
        git_ok(&r.0, &["add", "a"]);
        native(&r.0, &[]);
        fs::write(&path, format!("a {:03}\n", 2 * i + 1)).unwrap();
        for out in [
            native(&r.0, &[]),
            git(&r.0, &["status", "--porcelain"], &[]),
        ] {
            assert!(out.stdout.contains("M a\n"), "{i}: {:?}", out.stdout);
        }
        // other parts of a second in each round
        std::thread::sleep(Duration::from_millis(37));
    }
}

/// The untracked cache has times of folders, which git trusts when the index is newer. Only git
/// can check them, so it gets the command when there is something to write.
#[test]
fn an_index_with_an_untracked_cache_is_written_by_git() {
    let r = repo(&[("core.untrackedCache", "true")]);
    git_ok(&r.0, &["update-index", "--force-untracked-cache"]);
    make_racy(&r);
    settle();
    git_ok(&r.0, &["status"]);
    // the folder changes in the second in which git recorded it, and keeps its size
    let start = now();
    while now() == start {}
    fs::write(r.0.join("one"), "").unwrap();
    git_ok(&r.0, &["status"]);
    fs::rename(r.0.join("one"), r.0.join("two")).unwrap();
    settle();
    assert!(save(&r).0.windows(4).any(|w| w == b"UNTR"));

    assert_eq!(native(&r.0, &[]).stdout, "?? two\n");
    set_mtime(&r.0.join("a"), now() - 5000, 7);
    assert_eq!(native(&r.0, &[]).code, 125);
    let vars = VARS;
    for _ in 0..2 {
        let got = run_in(&r.0, RUSH, &["-c", "git status --porcelain"], None, &vars);
        assert_eq!(got.stdout, "?? two\n");
        assert_eq!(git_ok(&r.0, &["status", "--porcelain"]), "?? two\n");
    }
    assert_eq!(native(&r.0, &[]).code, 0, "git wrote it");
}

/// Git compares seconds, and does not write when only the nanoseconds are different. To give it
/// the command then would run the status twice on every call.
#[test]
fn a_difference_that_git_does_not_see_is_not_left_to_git() {
    let r = repo(&[("core.hooksPath", "/nonexistent")]);
    let path = r.0.join("a");
    let recorded = |r: &Repo| {
        for _ in 0..50 {
            set_mtime(&path, now() - 5000, 1);
            git_ok(&r.0, &["add", "a"]);
            let ctime = fs::metadata(&path).unwrap().ctime();
            let mtime = fs::metadata(&path).unwrap().mtime() as u64;
            set_mtime(&path, mtime, 2);
            if fs::metadata(&path).unwrap().ctime() == ctime {
                return true;
            }
        }
        false
    };
    settle();
    git_ok(&r.0, &["status"]);
    assert!(recorded(&r), "never in one second");
    settle();
    git_ok(&r.0, &["status"]);
    let before = save(&r);
    git_ok(&r.0, &["status"]);
    assert!(!wrote(&r, &before), "git has nothing to write");
    for _ in 0..3 {
        assert_eq!(native(&r.0, &[]).code, 0);
    }
}

/// Git makes the size 0 only when its own comparison of the stat values would miss the change.
#[test]
fn changed_entries_get_the_same_bytes_as_from_git() {
    let r = repo(&[]);
    make_racy(&r);
    settle();
    change_racy(&r, "a");
    fs::set_permissions(r.0.join("b"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(r.0.join("c"), "other size\n").unwrap();
    assert!(same_as_git(&r, "changed in another second"));
}

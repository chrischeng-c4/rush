//! Native `git switch` (issue 48). The command line leaves it to the official git, so the tests
//! call it here. They use only repositories that they made in the temporary directory.

use std::cell::Cell;
use std::fs;
use std::io::{Error, Result};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use super::switch::hook;
use crate::git::config::EnvView;
use crate::git::{dispatch, GitExecResult};

const VARS: [(&str, &str); 9] = [
    ("LC_ALL", "C"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_AUTHOR_NAME", "Rush Test"),
    ("GIT_AUTHOR_EMAIL", "test@rush.local"),
    ("GIT_AUTHOR_DATE", "1734150000 +0800"),
    ("GIT_COMMITTER_NAME", "Rush Test"),
    ("GIT_COMMITTER_EMAIL", "test@rush.local"),
    ("GIT_COMMITTER_DATE", "1734150000 +0800"),
];

/// A temporary directory with a repository `w`.
pub(super) struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        if fs::remove_dir_all(&self.0).is_err() {
            // some cases take away the permission to write
            let _ = self.command("/bin/sh", &["-c", "chflags -R nouchg w; chmod -R u+rwx w"]);
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

impl Repo {
    /// `main` has `a`, `m` and `k/k`. The branch `b` has the changes of the script `on_b`. The
    /// script `then` runs on `main`.
    pub(super) fn new(on_b: &str, then: &str) -> Self {
        // the start of a process is slow on a busy machine, so the base is made only once
        static BASE: OnceLock<Vec<u8>> = OnceLock::new();
        let base = BASE.get_or_init(|| {
            let repo = Repo::empty();
            repo.sh(
                "git init -q --template= -b main .\ngit config maintenance.auto false\n\
                 echo a > a\necho m > m\nmkdir k\necho k > k/k\ngit add -A\n\
                 git commit -qm base\ngit switch -qc b\ntar -cf ../base.tar .",
            );
            fs::read(repo.0.join("base.tar")).unwrap()
        });
        let repo = Repo::empty();
        fs::write(repo.0.join("base.tar"), base).unwrap();
        repo.sh(&format!(
            "tar -xf ../base.tar\n{on_b}\ngit add -A\n\
             git commit -q --allow-empty -m b\ngit switch -q main\n{then}\n"
        ));
        repo
    }

    /// The same repository in another place.
    pub(super) fn copy(&self) -> Self {
        let copy = Repo::empty();
        let to = copy.0.to_str().unwrap();
        assert!(self.command("cp", &["-Rp", "w", to]).status.success());
        copy
    }

    /// With an empty folder `w`.
    fn empty() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("rush-switch-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("w")).unwrap();
        Repo(fs::canonicalize(&root).unwrap())
    }

    pub(super) fn work(&self) -> PathBuf {
        self.0.join("w")
    }

    pub(super) fn command(&self, program: &str, args: &[&str]) -> Output {
        Command::new(program)
            .args(args)
            .current_dir(&self.0)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &self.0)
            .envs(VARS)
            .output()
            .unwrap()
    }

    /// Runs a script in `w`. Its `git` is the official one.
    pub(super) fn sh(&self, script: &str) -> String {
        let out = self.command("/bin/sh", &["-ec", &format!("cd w\n{script}")]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{script}\n{err}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// Native git, in the folder `dir` of `w`. `None`: it leaves the command to the official git.
    pub(super) fn native(&self, dir: &str, args: &[&str]) -> Option<GitExecResult> {
        self.native_with(dir, args, &[])
    }

    /// With more variables.
    pub(super) fn native_with(
        &self,
        dir: &str,
        args: &[&str],
        temp: &[(String, String)],
    ) -> Option<GitExecResult> {
        let mut exported = vec![("HOME".to_string(), self.0.display().to_string())];
        exported.extend(VARS.map(|(k, v)| (k.to_string(), v.to_string())));
        let env = EnvView {
            exported: &exported,
            temp,
            git_program: None,
        };
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        dispatch(&args[0], &args[1..], &self.work().join(dir), &env)
    }

    /// Everything that a failed switch must not change, with the identity of each file.
    fn exact(&self) -> Vec<String> {
        let mut out = Vec::new();
        walk(&self.0, &self.work(), true, &mut out);
        for file in ["index", "HEAD", "logs/HEAD"] {
            out.push(format!("{file} {:?}", self.read(&format!(".git/{file}"))));
        }
        out.extend(self.git_dir());
        out
    }

    /// The names in the git directory: no lock and no temporary file may stay.
    pub(super) fn git_dir(&self) -> Vec<String> {
        let entries = fs::read_dir(self.work().join(".git")).unwrap();
        let mut names: Vec<_> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// The state that must be the one of the official git.
    pub(super) fn state(&self) -> Vec<String> {
        let mut out = Vec::new();
        walk(&self.0, &self.work(), false, &mut out);
        out.push(
            self.sh("git --no-optional-locks status --porcelain --branch\ngit ls-files --stage"),
        );
        walk(&self.0, &self.work().join(".git/refs"), false, &mut out);
        for file in ["HEAD", "logs/HEAD"] {
            let data = self.read(&format!(".git/{file}"));
            out.push(String::from_utf8(data).unwrap());
        }
        out
    }

    pub(super) fn read(&self, path: &str) -> Vec<u8> {
        fs::read(self.work().join(path)).unwrap()
    }
}

pub(super) fn walk(root: &Path, dir: &Path, exact: bool, out: &mut Vec<String>) {
    let mut paths: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    paths.sort();
    for path in paths {
        if path.ends_with(".git") {
            continue;
        }
        let meta = fs::symlink_metadata(&path).unwrap();
        let mut line = format!(
            "{} {:o}",
            path.strip_prefix(root).unwrap().display(),
            meta.mode()
        );
        if meta.is_dir() {
            out.push(line);
            walk(root, &path, exact, out);
            continue;
        }
        if meta.is_symlink() {
            line += &format!(" -> {}", fs::read_link(&path).unwrap().display());
        } else {
            line += &format!(" {:?}", String::from_utf8_lossy(&fs::read(&path).unwrap()));
        }
        if exact {
            line += &format!(" {} {}.{}", meta.ino(), meta.mtime(), meta.mtime_nsec());
        }
        out.push(line);
    }
}

fn text(bytes: &[u8], repo: &Repo) -> String {
    String::from_utf8_lossy(bytes).replace(&*repo.0.to_string_lossy(), "ROOT")
}

/// Runs the command natively in one copy and with the official git in another, and compares.
/// If rush leaves it to the official git, then nothing may have changed before.
fn same(case: &str, on_b: &str, then: &str, dir: &str, args: &[&str], is_native: bool) {
    let a = Repo::new(on_b, then);
    let b = a.copy();
    same_in(case, &a, &b, dir, args, is_native);
}

fn same_in(case: &str, a: &Repo, b: &Repo, dir: &str, args: &[&str], is_native: bool) {
    let git = |repo: &Repo| {
        let script = format!("cd 'w/{dir}' && exec git {}", args.join(" "));
        repo.command("/bin/sh", &["-c", &script])
    };
    let before = a.exact();
    let ran = a.native(dir, args);
    assert_eq!(ran.is_some(), is_native, "{case}: native");
    let (status, stdout, stderr) = match ran {
        Some(r) => (r.status, r.stdout, r.stderr),
        None => {
            assert_eq!(a.exact(), before, "{case}: changed before git ran");
            let out = git(a);
            (out.status.code().unwrap(), out.stdout, out.stderr)
        }
    };
    let out = git(b);
    assert_eq!(
        (status, text(&stdout, a), text(&stderr, a)),
        (
            out.status.code().unwrap(),
            text(&out.stdout, b),
            text(&out.stderr, b)
        ),
        "{case}"
    );
    assert_eq!(a.state(), b.state(), "{case}");
}

const SWITCH: &[&str] = &["switch", "b"];

#[test]
fn a_switch_has_the_result_of_git() {
    let all = "git rm -q a\necho mm > m\nmkdir -p n/o\necho new > n/o/p\nchmod +x k/k";
    same("all kinds", all, "", "", SWITCH, true);
    same("quiet", all, "", "", &["switch", "-q", "b"], true);
    same("same tree", "", "", "", SWITCH, true);
    same("already there", all, "", "", &["switch", "main"], true);
    same("read-only file", all, "chmod 444 m a", "", SWITCH, true);
}

#[test]
fn a_switch_leaves_the_folders_that_git_leaves() {
    let deep = "mkdir -p d/e/f\necho x > d/e/f/x\ngit rm -q k/k";
    same(
        "empty folders",
        deep,
        "git switch -q b",
        "",
        &["switch", "main"],
        true,
    );
    same("current folder", "git rm -q k/k", "", "k", SWITCH, true);
    let kept = "echo mine > k/mine";
    same(
        "untracked neighbour",
        "git rm -q k/k",
        kept,
        "",
        SWITCH,
        true,
    );
    // the folder gets the name of the target branch also where `D` and `d` are the same
    let folder = "git switch -qc c\nmkdir d\necho y > d/y\ngit add d\ngit commit -qm c";
    same(
        "folder in another case",
        "mkdir D\necho x > D/x",
        folder,
        "",
        SWITCH,
        true,
    );
}

#[test]
fn files_in_the_way_are_left_to_git_before_any_change() {
    let with_file = "git rm -q a\necho n > n";
    let with_folder = "git rm -q a\nmkdir z\necho f > z/f";
    for (case, on_b, then) in [
        ("issue 48", with_folder, "echo mine > z"),
        ("untracked", with_file, "echo mine > n"),
        ("same content", with_file, "echo n > n"),
        ("folder", with_file, "mkdir n\necho mine > n/mine"),
        (
            "ignored",
            with_file,
            "mkdir -p .git/info\necho n > .git/info/exclude\necho mine > n",
        ),
        ("dangling link", with_file, "ln -s ../out n"),
        ("linked folder", with_folder, "mkdir ../out\nln -s ../out z"),
        ("file to folder", "git rm -q m\nmkdir m\necho x > m/x", ""),
        ("folder to file", "git rm -qr k\necho k > k", ""),
        (
            "folder in use to file",
            "git rm -qr k\necho k > k",
            "echo mine > k/mine",
        ),
    ] {
        same(case, on_b, then, "", SWITCH, false);
    }
}

#[test]
fn changes_and_names_that_collide_are_left_to_git_before_any_change() {
    let with_file = "git rm -q a\necho n > n";
    for (case, on_b, then) in [
        ("link in the target", "git rm -q a\nln -s m l", ""),
        ("changed", with_file, "echo mine > a"),
        ("deleted", with_file, "rm a"),
        ("staged", with_file, "echo mine > s\ngit add s"),
        ("staged, same tree", "", "echo mine > s\ngit add s"),
        ("changed, same tree", "", "echo mine > a"),
        ("name in another case", "git mv m M", ""),
    ] {
        same(case, on_b, then, "", SWITCH, false);
    }
    // two names that are one file on most Macs
    let two = "git rm -q a\nid=$(git rev-parse HEAD:m)\n\
               git update-index --add --cacheinfo 100644,$id,N --cacheinfo 100644,$id,n\n\
               git commit -qm two\ngit reset -q --hard";
    let repo = Repo::new(two, "");
    let before = repo.exact();
    assert!(repo.native("", SWITCH).is_none());
    assert_eq!(repo.exact(), before);
}

#[test]
fn what_cannot_be_written_or_read_is_left_to_git_before_any_change() {
    let add = "git rm -q a\necho x > k/x";
    let lost = "git rm -q a\necho lost > n";
    let hook = |name: &str| {
        let path = format!(".git/hooks/{name}");
        format!("mkdir -p .git/hooks\nprintf '#!/bin/sh\\n' > {path}\nchmod +x {path}")
    };
    for (case, on_b, then) in [
        ("add to a read-only folder", add, "chmod 555 k"),
        ("remove", "echo n > n\ngit rm -q k/k", "chmod 555 k"),
        ("modify", "git rm -q a\necho kk > k/k", "chmod 555 k"),
        (
            "missing object",
            lost,
            "id=$(git rev-parse b:n)\nrm -f .git/objects/$(echo $id | cut -c 1-2)/$(echo $id | cut -c 3-)",
        ),
        ("attributes", "echo '*.t eol=crlf' > .gitattributes\necho t > t.t", ""),
        ("upstream", lost, "git branch -q --set-upstream-to=main b"),
        ("ref hook", lost, &hook("reference-transaction")),
        ("index hook", lost, &hook("post-index-change")),
    ] {
        same(case, on_b, then, "", SWITCH, false);
    }
    if cfg!(target_os = "macos") {
        same("locked file", lost, "chflags uchg a", "", SWITCH, false);
    }
    // a worktree records absolute paths, so there is no copy
    let new = || Repo::new(lost, "git worktree add -q ../other b");
    same_in("other worktree", &new(), &new(), "", SWITCH, false);
    let upstream = "git branch -q --set-upstream-to=main b";
    same("quiet", lost, upstream, "", &["switch", "-q", "b"], true);
}

#[test]
fn a_lock_of_another_process_stops_the_switch_before_any_change() {
    let on_b = "git rm -q a\necho n > n";
    same("index", on_b, "touch .git/index.lock", "", SWITCH, true);
    same(
        "index, same tree",
        "",
        "touch .git/index.lock",
        "",
        SWITCH,
        true,
    );
    // the official git has changed the files and the index when it sees this one
    let a = Repo::new(on_b, "touch .git/HEAD.lock");
    let b = a.copy();
    let before = a.exact();
    let ran = a.native("", SWITCH).expect("native");
    let out = b.command("git", &["-C", "w", "switch", "b"]);
    assert_eq!(ran.status, out.status.code().unwrap());
    assert_eq!(text(&ran.stderr, &a), text(&out.stderr, &b));
    assert_eq!(a.exact(), before);
    // and to create a branch
    let refs = a.sh("git for-each-ref");
    assert!(a.native("", &["switch", "-c", "new"]).is_none());
    assert_eq!(a.exact(), before);
    assert_eq!(a.sh("git for-each-ref"), refs);
}

/// Every kind of step: removes `a`, `k/k` and the folder `k`, changes `m`, adds `n/o/p` and `z`.
const STEPS: &str = "git rm -q a k/k\necho mm > m\nmkdir -p n/o\necho p > n/o/p\necho z > z";

/// The steps of a switch that works.
fn steps() -> Vec<String> {
    let repo = Repo::new(STEPS, "");
    let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = seen.clone();
    let hook = move |name: &str, path: &str| {
        log.borrow_mut().push(format!("{name} {path}"));
        Ok(())
    };
    let ran = hook::with(hook, || repo.native("", SWITCH)).expect("native");
    assert_eq!(ran.status, 0);
    seen.take()
}

fn io_error() -> Error {
    Error::from_raw_os_error(libc::EIO)
}

#[test]
fn a_failure_at_any_step_changes_nothing() {
    let steps = steps();
    for step in [
        "remove a",
        "remove m",
        "remove k/k",
        "place m",
        "place n/o/p",
    ] {
        assert!(steps.iter().any(|s| s == step), "{step}: {steps:?}");
    }
    let repo = Repo::new(STEPS, "chmod 700 k");
    let before = repo.exact();
    for (at, name) in steps.iter().enumerate() {
        let mut left = at;
        let hook = move |_: &str, _: &str| {
            if left == 0 {
                return Err(io_error());
            }
            left -= 1;
            Ok(())
        };
        let ran = hook::with(hook, || repo.native("", SWITCH));
        assert_eq!(repo.exact(), before, "{name}");
        // the official git must not run after rush has changed something
        let ran = ran.unwrap_or_else(|| panic!("{name}: left to git"));
        let stderr = String::from_utf8(ran.stderr).unwrap();
        assert_eq!((ran.status, &*ran.stdout), (128, &b""[..]), "{name}");
        assert!(stderr.starts_with("fatal: "), "{name}: {stderr}");
        assert!(stderr.contains("Input/output error"), "{name}: {stderr}");
        assert!(stderr.contains("The switch was undone"), "{name}: {stderr}");
    }
    assert_eq!(repo.native("", SWITCH).expect("native").status, 0);
    assert_eq!(repo.sh("git status --porcelain"), "");
}

/// Runs the switch and `act` in the folder `w` before the step `name path`.
fn act_at(
    repo: &Repo,
    name: &'static str,
    path: &'static str,
    act: impl Fn(&Path) -> Result<()> + 'static,
) -> GitExecResult {
    let work = repo.work();
    let done = Rc::new(Cell::new(false));
    let seen = done.clone();
    let hook = move |n: &str, p: &str| {
        if (n, p) == (name, path) && !seen.replace(true) {
            return act(&work);
        }
        Ok(())
    };
    let ran = hook::with(hook, || repo.native("", SWITCH));
    assert!(done.get(), "no step `{name} {path}`");
    ran.expect("native")
}

#[test]
fn a_change_of_another_program_during_the_switch_is_kept() {
    // a tracked file is saved just before the switch takes it
    for path in ["a", "m"] {
        let repo = Repo::new(STEPS, "");
        let ran = act_at(&repo, "remove", path, move |w| {
            fs::write(w.join(path), "mine\n")
        });
        assert_eq!(ran.status, 128, "{path}");
        assert_eq!(repo.read(path), b"mine\n");
        let status = repo.sh("git status --porcelain --branch");
        assert_eq!(status, format!("## main\n M {path}\n"));
        assert!(repo.git_dir().iter().all(|n| !n.contains("switch")));
    }
    // a file appears where the switch puts a new one
    let repo = Repo::new(STEPS, "");
    let ran = act_at(&repo, "place", "z", |w| fs::write(w.join("z"), "mine\n"));
    assert_eq!(ran.status, 128);
    assert_eq!(repo.read("z"), b"mine\n");
    let status = repo.sh("git status --porcelain --branch");
    assert_eq!(status, "## main\n?? z\n");
    // a folder becomes a link to a place outside
    let repo = Repo::new("echo x > k/x", "mkdir ../out\necho k > ../out/k");
    let ran = act_at(&repo, "place", "k/x", |w| {
        fs::rename(w.join("k"), w.join("../old"))?;
        std::os::unix::fs::symlink("../out", w.join("k"))
    });
    assert_eq!(ran.status, 128);
    assert!(!repo.0.join("out/x").exists());
}

#[test]
fn a_file_that_cannot_be_put_back_is_kept_and_named() {
    let repo = Repo::new(STEPS, "");
    // `a` is already away when another program writes a new one, and then the switch fails
    let ran = act_at(&repo, "place", "z", |w| {
        fs::write(w.join("a"), "mine\n")?;
        Err(io_error())
    });
    assert_eq!(ran.status, 128);
    assert_eq!(repo.read("a"), b"mine\n");
    let stderr = String::from_utf8(ran.stderr).unwrap();
    assert!(!stderr.contains("The switch was undone"), "{stderr}");
    let kept = stderr.trim_end().rsplit_once("w/a is in ").unwrap().1;
    assert_eq!(fs::read(kept).unwrap(), b"a\n", "{stderr}");
    assert_eq!(repo.sh("git status --porcelain"), " M a\n");
}

/// Also the way back stays in the work tree.
#[test]
fn nothing_is_put_back_through_a_link() {
    let on_b = "git rm -q a\necho kk > k/k\nmkdir k/n\necho x > k/n/x\necho z > z";
    let repo = Repo::new(on_b, "mkdir -p ../out/n");
    let ran = act_at(&repo, "place", "z", |w| {
        fs::rename(w.join("k"), w.join("../old"))?;
        std::os::unix::fs::symlink("../out", w.join("k"))?;
        Err(io_error())
    });
    assert_eq!(ran.status, 128);
    let mut out = Vec::new();
    walk(&repo.0, &repo.0.join("out"), false, &mut out);
    assert_eq!(out, ["out/n 40755"]);
    let stderr = String::from_utf8(ran.stderr).unwrap();
    assert!(!stderr.contains("The switch was undone"), "{stderr}");
    let kept = stderr.lines().find_map(|l| l.split_once("w/k/k is in "));
    assert_eq!(fs::read(kept.expect(&stderr).1).unwrap(), b"k\n");
    assert_eq!(repo.read("a"), b"a\n");
}

#[test]
fn a_new_file_that_was_changed_or_cannot_be_removed_stays() {
    // another program writes into the new files, and then the switch fails
    let repo = Repo::new(STEPS, "");
    let ran = act_at(&repo, "head", "HEAD", |w| {
        fs::write(w.join("z"), "mine\n")?;
        fs::write(w.join("n/o/p"), "mine too\n")?;
        Err(io_error())
    });
    assert_eq!(ran.status, 128);
    assert_eq!(repo.read("z"), b"mine\n");
    assert_eq!(repo.read("n/o/p"), b"mine too\n");
    assert_eq!(
        repo.sh("git status --porcelain --branch"),
        "## main\n?? n/\n?? z\n"
    );
    // the folder of a new file gets read-only
    let repo = Repo::new(STEPS, "");
    let ran = act_at(&repo, "head", "HEAD", |w| {
        fs::set_permissions(w.join("n/o"), fs::Permissions::from_mode(0o555))?;
        Err(io_error())
    });
    let stderr = String::from_utf8(ran.stderr).unwrap();
    assert!(stderr.contains("w/n/o/p was added"), "{stderr}");
    assert!(!stderr.contains("The switch was undone"), "{stderr}");
    assert_eq!(
        repo.sh("git status --porcelain --branch"),
        "## main\n?? n/\n"
    );
}

/// The time of a file counts in seconds for git, and the index is written in a later one here.
#[test]
fn a_change_of_the_same_size_during_the_switch_is_seen_by_git() {
    for (path, text) in [("m", "xx\n"), ("k/k", "x\n")] {
        let repo = Repo::new("git rm -q a\necho mm > m", "touch k/k\ngit status -s");
        let ran = act_at(&repo, "index", "index", move |w| {
            fs::write(w.join(path), text)?;
            std::thread::sleep(std::time::Duration::from_millis(1100));
            Ok(())
        });
        assert_eq!(ran.status, 0);
        assert_eq!(repo.sh("git status --porcelain"), format!(" M {path}\n"));
        assert_eq!(repo.read(path), text.as_bytes());
    }
}

/// Another git must not see or change a switch that is half done.
#[test]
fn the_index_is_locked_until_everything_is_put_back() {
    let repo = Repo::new(STEPS, "");
    let before = repo.exact();
    let undone = Rc::new(Cell::new(0));
    let (seen, lock) = (undone.clone(), repo.work().join(".git/index.lock"));
    let hook = move |name: &str, _: &str| {
        assert!(lock.exists(), "{name}");
        match name {
            "undo" => seen.set(seen.get() + 1),
            "head" => return Err(io_error()),
            _ => {}
        }
        Ok(())
    };
    let ran = hook::with(hook, || repo.native("", SWITCH)).expect("native");
    assert_eq!(ran.status, 128);
    assert!(undone.get() > 5, "{}", undone.get());
    assert_eq!(repo.exact(), before);
}

#[test]
fn a_rename_that_really_fails_and_a_panic_change_nothing() {
    let repo = Repo::new(STEPS, "");
    let before = repo.exact();
    let ran = act_at(&repo, "place", "n/o/p", |w| {
        fs::set_permissions(w.join("n/o"), fs::Permissions::from_mode(0o555))
    });
    assert_eq!(ran.status, 128);
    let stderr = String::from_utf8(ran.stderr).unwrap();
    assert!(stderr.contains("n/o/p: Permission denied"), "{stderr}");
    assert_eq!(repo.exact(), before);
    // and git does not run after it
    let ran = act_at(&repo, "place", "z", |_| panic!("a fault of rush"));
    assert_eq!(ran.status, 128);
    assert_eq!(repo.exact(), before);
}

#[test]
fn the_files_of_a_switch_that_was_killed_are_kept() {
    let repo = Repo::new(STEPS, "");
    let old = format!(".git/rush-switch-{}", std::process::id());
    repo.sh(&format!("mkdir {old}\necho kept > {old}/old-0"));
    assert_eq!(repo.native("", SWITCH).expect("native").status, 0);
    assert_eq!(repo.read(&format!("{old}/old-0")), b"kept\n");
    assert_eq!(repo.sh("git status --porcelain --branch"), "## b\n");
}

#[test]
fn a_switch_in_a_linked_worktree_has_the_result_of_git() {
    let new = || {
        Repo::new(
            STEPS,
            "git switch -q --detach\ngit worktree add -q ../side main",
        )
    };
    let (a, b) = (new(), new());
    same_in("linked worktree", &a, &b, "../side", SWITCH, true);
    let files = |repo: &Repo| {
        let mut out = Vec::new();
        walk(&repo.0, &repo.0.join("side"), false, &mut out);
        out.push(repo.sh(
            "cd ../side\ngit status --porcelain --branch\ngit ls-files --stage\n\
             cat ../w/.git/worktrees/side/HEAD ../w/.git/worktrees/side/logs/HEAD\n\
             ls ../w/.git/worktrees/side",
        ));
        out
    };
    assert_eq!(files(&a), files(&b));
}

/// Settings and files that change what git does in a switch.
#[test]
fn settings_that_rush_does_not_follow_are_left_to_git_before_any_change() {
    let text = "echo t > k/t.t";
    for (case, then) in [
        ("untracked attributes", "echo '*.t eol=crlf' > k/.gitattributes"),
        (
            "hook in the settings",
            "git config hook.x.event post-checkout\ngit config hook.x.command 'echo hook'",
        ),
        (
            "sparse checkout",
            "git config core.sparseCheckout true\nmkdir -p .git/info\necho /m > .git/info/sparse-checkout",
        ),
        (
            "replaced object",
            "git replace $(git rev-parse b:k/t.t) $(git rev-parse main:a)",
        ),
        ("tag with the name", "git tag b"),
        ("file of git with the name", "git rev-parse main > .git/b"),
        ("shared", "git config core.sharedRepository group"),
        ("read-only reflog", "chmod 444 .git/logs/HEAD"),
    ] {
        same(case, text, then, "", SWITCH, false);
    }
    // `copy` leaves out what is not in the repository
    let global = "mkdir -p ../.config/git\necho '*.t eol=crlf' > ../.config/git/attributes";
    let new = || Repo::new(text, global);
    same_in("global attributes", &new(), &new(), "", SWITCH, false);
}

/// Git removes these files in a switch: the next commit would use an old message.
#[test]
fn messages_of_an_old_merge_are_left_to_git() {
    let then = "echo x > .git/SQUASH_MSG";
    same("squash", "", then, "", SWITCH, false);
    same("new branch", "", then, "", &["switch", "-c", "new"], false);
    let repo = Repo::new("", "");
    for name in [
        "SQUASH_MSG",
        "MERGE_MSG",
        "MERGE_MODE",
        "MERGE_RR",
        "AUTO_MERGE",
    ] {
        let path = repo.work().join(".git").join(name);
        fs::write(&path, "x\n").unwrap();
        assert!(repo.native("", SWITCH).is_none(), "{name}");
        assert!(
            repo.native("", &["switch", "-c", "new"]).is_none(),
            "{name}"
        );
        fs::remove_file(&path).unwrap();
    }
    let hook = ".git/hooks/reference-transaction";
    repo.sh(&format!(
        "mkdir -p .git/hooks\nprintf '#!/bin/sh\\n' > {hook}\nchmod +x {hook}"
    ));
    assert!(repo.native("", &["switch", "-c", "new"]).is_none());
}

#[test]
fn a_signal_names_the_files_that_cannot_be_put_back() {
    let repo = Repo::new(STEPS, "");
    let last = steps().len() - 1;
    let out = signal_at(&repo, last, libc::SIGTERM, "blocks-a");
    assert_eq!(out.status.signal(), Some(libc::SIGTERM), "{}", out.status);
    let stderr = String::from_utf8(out.stderr).unwrap();
    let line = stderr
        .lines()
        .find(|l| l.contains("w/a is in "))
        .expect(&stderr);
    let kept = line.rsplit_once("w/a is in ").unwrap().1;
    assert_eq!(fs::read(kept).unwrap(), b"a\n");
    assert_eq!(repo.read("a"), b"mine\n");
}

const CHILD: &str = "git::write::switch_tests::child_that_gets_a_signal";

/// Runs the switch in a process of its own, which gets the signal at the step with this number.
fn signal_at(repo: &Repo, at: usize, signal: libc::c_int, how: &str) -> Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", CHILD, "--ignored", "--nocapture"])
        .env("RUSH_TEST_SWITCH_CHILD", repo.0.as_os_str())
        .env("RUSH_TEST_SWITCH_AT", format!("{at} {signal} {how}"))
        .output()
        .unwrap()
}

#[test]
#[ignore = "started by the tests of signals"]
fn child_that_gets_a_signal() {
    let Some(root) = std::env::var_os("RUSH_TEST_SWITCH_CHILD") else {
        return;
    };
    let at = std::env::var("RUSH_TEST_SWITCH_AT").unwrap();
    let mut at = at.split(' ');
    let mut left: usize = at.next().unwrap().parse().unwrap();
    let signal: libc::c_int = at.next().unwrap().parse().unwrap();
    let how = at.next().unwrap();
    let (ignored, blocks_a) = (how == "ignored", how.ends_with("blocks-a"));
    // the parent removes the folder
    let repo = std::mem::ManuallyDrop::new(Repo(root.into()));
    unsafe {
        libc::signal(
            signal,
            if ignored {
                libc::SIG_IGN
            } else {
                libc::SIG_DFL
            },
        );
        libc::umask(0o027);
    }
    if how.starts_with("zsh") {
        crate::signal::set_exit_trap(how != "zsh");
        crate::signal::reset(signal, true);
    }
    let early = how == "zsh-early";
    if early {
        // rush has one thread. Here another one would get the signal of the timer, so go on in
        // a process that has only this one.
        let pid = unsafe { libc::fork() };
        if pid != 0 {
            let mut status = 0;
            assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
            std::process::exit(libc::WEXITSTATUS(status));
        }
    }
    if early || how == "zsh-in-trap" {
        unsafe { libc::raise(signal) };
    }
    if how == "zsh-in-trap" {
        crate::signal::take_hangup();
    }
    let a = repo.work().join("a");
    let hook = move |_: &str, _: &str| {
        if left == 0 {
            if blocks_a {
                fs::write(&a, "mine\n")?;
            }
            if early {
                // longer than the shell waits for its `EXIT` trap
                std::thread::sleep(std::time::Duration::from_millis(1300));
            } else {
                unsafe { libc::raise(signal) };
            }
        }
        left = left.wrapping_sub(1);
        Ok(())
    };
    let ran = hook::with(hook, || repo.native("", SWITCH)).expect("native");
    eprint!("{}", String::from_utf8_lossy(&ran.stderr));
    std::process::exit(ran.status);
}

/// A shell that stands for zsh has a handler of its own for the hangup (issue 215).
#[test]
fn a_hangup_in_zsh_changes_nothing() {
    let repo = Repo::new(STEPS, "");
    let before = repo.exact();
    let last = steps().len() - 1;
    let out = signal_at(&repo, last, libc::SIGHUP, "zsh");
    assert_eq!(repo.exact(), before);
    assert_eq!(out.status.code(), Some(1), "{}", out.status);
    // The shell ends later, after its `EXIT` trap. `early`: the hangup came before the switch
    // held the signals back.
    for (at, how) in [(last, "zsh-trap"), (0, "zsh-early")] {
        let out = signal_at(&repo, at, libc::SIGHUP, how);
        assert_eq!(repo.exact(), before, "{how}");
        assert_eq!(out.status.code(), Some(128), "{how}: {}", out.status);
        let stderr = String::from_utf8(out.stderr).unwrap();
        for text in ["interrupted", "The switch was undone."] {
            assert_eq!(stderr.matches(text).count(), 1, "{how}: {stderr}");
        }
    }
}

/// The `EXIT` trap can switch too. Another hangup waits until it is done and ends nothing.
#[test]
fn another_hangup_does_not_stop_a_switch_in_the_trap() {
    let repo = Repo::new(STEPS, "");
    let last = steps().len() - 1;
    let out = signal_at(&repo, last, libc::SIGHUP, "zsh-in-trap");
    assert!(out.status.success(), "{}", out.status);
    assert_eq!(repo.sh("git status --porcelain --branch"), "## b\n");
}

#[test]
fn files_that_cannot_be_put_back_are_named_once() {
    let repo = Repo::new(STEPS, "");
    let last = steps().len() - 1;
    let out = signal_at(&repo, last, libc::SIGHUP, "zsh-trap-blocks-a");
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(stderr.matches("w/a is in ").count(), 1, "{stderr}");
}

#[test]
fn a_signal_at_any_step_changes_nothing() {
    let repo = Repo::new(STEPS, "");
    let before = repo.exact();
    let signals = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
    for (at, name) in steps().iter().enumerate() {
        let signal = signals[at % 3];
        let out = signal_at(&repo, at, signal, "ends");
        assert_eq!(repo.exact(), before, "{name}");
        assert_eq!(out.status.signal(), Some(signal), "{name}: {}", out.status);
    }
    // the last step is the one of HEAD
    let last = steps().len() - 1;
    let out = signal_at(&repo, last, libc::SIGTERM, "ignored");
    assert!(out.status.success(), "{}", out.status);
    assert_eq!(
        repo.sh("git status --porcelain --branch"),
        "## b\n",
        "an ignored signal does not stop the switch"
    );
    // the umask of the child applies to the new files
    let mode = |path| {
        let meta = fs::metadata(repo.work().join(path)).unwrap();
        meta.permissions().mode() & 0o777
    };
    assert_eq!((mode("z"), mode("n/o")), (0o640, 0o750));
}

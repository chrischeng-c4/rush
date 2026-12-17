//! In-process `git add`, `switch`, `worktree add` and `push` must reach the same places as
//! real git: the same files on disk, inside and outside the repository, and the same refs in
//! the same remotes.
//!
//! Each case builds the same layout twice in a fresh temporary directory, runs the command
//! through rush (in-process git) in one copy and through real git (`RUSH_EXTERNAL=1`) in the
//! other, and compares the exit status and the state of the whole layout.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{run_in, Out, RUSH};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("rush-git-paths-{}-{tag}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        TempDir {
            path: fs::canonicalize(&path).unwrap(),
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

const DATE: &str = "1734150000 +0800";

fn git_env(root: &Path) -> Vec<(String, String)> {
    let home = root.join("home");
    vec![
        ("LC_ALL".into(), "C".into()),
        ("LANG".into(), "C".into()),
        ("HOME".into(), home.to_string_lossy().into_owned()),
        ("XDG_CONFIG_HOME".into(), String::new()),
        ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_AUTHOR_NAME".into(), "Rush Test".into()),
        ("GIT_AUTHOR_EMAIL".into(), "test@rush.local".into()),
        ("GIT_COMMITTER_NAME".into(), "Rush Test".into()),
        ("GIT_COMMITTER_EMAIL".into(), "test@rush.local".into()),
        ("GIT_AUTHOR_DATE".into(), DATE.into()),
        ("GIT_COMMITTER_DATE".into(), DATE.into()),
    ]
}

/// Run a setup script with `/bin/sh` and real git in `root`.
fn setup(root: &Path, script: &str) {
    fs::create_dir_all(root.join("home")).unwrap();
    let out = Command::new("/bin/sh")
        .args(["-ec", script])
        .current_dir(root)
        .env_remove("RUSH_EXTERNAL")
        .envs(git_env(root))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "setup failed:\n{script}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn run_rush(root: &Path, dir: &str, cmd: &str, external: bool) -> Out {
    let mut env = git_env(root);
    if external {
        env.push(("RUSH_EXTERNAL".into(), "1".into()));
    }
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    run_in(&root.join(dir), RUSH, &["-c", cmd], None, &env)
}

/// Every path below `dir` (not below a `.git` directory), with the kind and the content.
fn listing(base: &Path, dir: &Path, out: &mut Vec<String>) {
    let mut names: Vec<_> = match fs::read_dir(dir) {
        Ok(rd) => rd.map(|e| e.unwrap().path()).collect(),
        Err(_) => return,
    };
    names.sort();
    for p in names {
        let rel = p.strip_prefix(base).unwrap().to_string_lossy().into_owned();
        let meta = fs::symlink_metadata(&p).unwrap();
        if meta.file_type().is_symlink() {
            out.push(format!(
                "L {rel} -> {}",
                fs::read_link(&p).unwrap().display()
            ));
        } else if meta.is_dir() {
            if p.file_name().is_some_and(|n| n == ".git") || rel.ends_with(".git") {
                out.push(format!("G {rel}"));
                continue;
            }
            out.push(format!("D {rel}"));
            listing(base, &p, out);
        } else {
            let data = fs::read(&p).unwrap();
            out.push(format!("F {rel} {:?}", String::from_utf8_lossy(&data)));
        }
    }
}

/// The refs and the index of every repository below `root`.
fn repo_state(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut repos = Vec::new();
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd {
            let p = e.unwrap().path();
            let meta = fs::symlink_metadata(&p).unwrap();
            if !meta.is_dir() {
                continue;
            }
            if p.file_name().is_some_and(|n| n == ".git") {
                repos.push(d.clone());
            } else if p.extension().is_some_and(|x| x == "git") {
                repos.push(p.clone());
            } else {
                stack.push(p);
            }
        }
    }
    repos.sort();
    for r in repos {
        let rel = r.strip_prefix(root).unwrap().to_string_lossy().into_owned();
        for args in [&["for-each-ref"][..], &["ls-files", "--stage"][..]] {
            let o = Command::new("/usr/bin/git")
                .args(args)
                .current_dir(&r)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            out.push(format!(
                "{rel}: git {args:?}\n{}",
                String::from_utf8_lossy(&o.stdout)
            ));
        }
    }
    out
}

fn state(root: &Path) -> Vec<String> {
    let mut v = Vec::new();
    listing(root, root, &mut v);
    v.extend(repo_state(root));
    let root = root.to_string_lossy().into_owned();
    v.into_iter().map(|s| s.replace(&root, "ROOT")).collect()
}

/// Build `script` twice, run `cmd` in `dir` with in-process git and with real git, and
/// require the same exit status and the same state. Returns the in-process root.
fn same_as_git(tag: &str, script: &str, dir: &str, cmd: &str) -> TempDir {
    let a = TempDir::new(&format!("{tag}-a"));
    let b = TempDir::new(&format!("{tag}-b"));
    setup(&a.path, script);
    setup(&b.path, script);
    let ra = run_rush(&a.path, dir, cmd, false);
    let rb = run_rush(&b.path, dir, cmd, true);
    let sa = state(&a.path);
    let sb = state(&b.path);
    assert_eq!(
        sa, sb,
        "[{tag}] `{cmd}`: state differs from real git\nrush: rc={} stderr={:?}\ngit:  rc={} stderr={:?}",
        ra.code, ra.stderr, rb.code, rb.stderr
    );
    assert_eq!(
        ra.code, rb.code,
        "[{tag}] `{cmd}`: exit status differs from real git\nrush stderr={:?}\ngit stderr={:?}",
        ra.stderr, rb.stderr
    );
    a
}

const INIT: &str =
    "git init -q -b main w\ncd w\necho base > base.txt\ngit add base.txt\ngit commit -qm base\n";

// ----- git switch -----

#[test]
fn switch_does_not_write_through_an_untracked_dangling_link() {
    let script = format!(
        "{INIT}git switch -qc b\necho data > cfg\ngit add cfg\ngit commit -qm cfg\ngit switch -q main\nln -s ../victim cfg\n"
    );
    let a = same_as_git("switch-dangling", &script, "w", "git switch b");
    assert!(!a.path.join("victim").exists());
}

#[test]
fn switch_does_not_write_through_an_untracked_linked_directory() {
    let script = format!(
        "{INIT}git switch -qc c\nmkdir d\necho data > d/f\ngit add d/f\ngit commit -qm d\ngit switch -q main\nmkdir ../out\nln -s ../out d\n"
    );
    let a = same_as_git("switch-linked-dir", &script, "w", "git switch c");
    assert!(!a.path.join("out/f").exists());
}

#[test]
fn switch_does_not_remove_through_an_untracked_linked_directory() {
    // `d/f` is tracked on main only; `d` was replaced by a link to a directory outside
    let script = format!(
        "{INIT}git switch -qc c\ngit switch -q main\nmkdir d\necho data > d/f\ngit add d/f\ngit commit -qm d\nmkdir ../out\necho data > ../out/f\nmv d ../moved\nln -s ../out d\n"
    );
    let a = same_as_git("switch-remove-linked", &script, "w", "git switch c");
    assert!(a.path.join("out/f").exists());
}

#[test]
fn switch_refuses_a_git_directory_in_the_tree() {
    for name in [".git", ".GIT"] {
        let script = format!(
            "{INIT}blob=$(printf '#!/bin/sh\\necho hook\\n' | git hash-object -w --stdin)\n\
             hooks=$(printf '100755 blob %s\\tpost-checkout-x\\n' \"$blob\" | git mktree)\n\
             dotgit=$(printf '040000 tree %s\\thooks\\n' \"$hooks\" | git mktree)\n\
             base=$(git rev-parse HEAD:base.txt)\n\
             tree=$(printf '040000 tree %s\\t{name}\\n100644 blob %s\\tbase.txt\\n' \"$dotgit\" \"$base\" | git mktree)\n\
             commit=$(git commit-tree -p HEAD -m evil \"$tree\")\n\
             git branch evil \"$commit\"\n"
        );
        let a = same_as_git("switch-dotgit", &script, "w", "git switch evil");
        assert!(!a.path.join("w/.git/hooks/post-checkout-x").exists());
    }
}

// ----- git worktree add -----

/// A branch `evil` whose tree has a link `A -> ../ext` (outside the new worktree `ew`)
/// and a file `a/f`.
fn case_fold_tree_script() -> String {
    format!(
        "{INIT}mkdir ../ext\n\
         link=$(printf '%s' ../ext | git hash-object -w --stdin)\n\
         blob=$(echo payload | git hash-object -w --stdin)\n\
         sub=$(printf '100644 blob %s\\tf\\n' \"$blob\" | git mktree)\n\
         base=$(git rev-parse HEAD:base.txt)\n\
         tree=$(printf '120000 blob %s\\tA\\n040000 tree %s\\ta\\n100644 blob %s\\tbase.txt\\n' \"$link\" \"$sub\" \"$base\" | git mktree)\n\
         commit=$(git commit-tree -p HEAD -m evil \"$tree\")\n\
         git branch evil \"$commit\"\n"
    )
}

fn case_insensitive(dir: &Path) -> bool {
    let probe = dir.join("CaseProbe");
    fs::write(&probe, "x").unwrap();
    let yes = dir.join("caseprobe").exists();
    let _ = fs::remove_file(&probe);
    yes
}

#[test]
fn worktree_add_stays_inside_the_new_worktree() {
    let probe = TempDir::new("probe");
    if !case_insensitive(&probe.path) {
        common::skipped("the temporary directory is case-sensitive");
        return;
    }
    let script = case_fold_tree_script();
    let a = same_as_git("wt-casefold", &script, "w", "git worktree add ../ew evil");
    assert!(!a.path.join("ext/f").exists());
    let script = format!("{script}export RUSH_WORKTREE_APFS=0\n");
    let a = same_as_git(
        "wt-casefold-decode",
        &script,
        "w",
        "RUSH_WORKTREE_APFS=0 git worktree add ../ew evil",
    );
    assert!(!a.path.join("ext/f").exists());
}

#[test]
fn worktree_add_refuses_a_git_directory_in_the_tree() {
    let script = format!(
        "{INIT}blob=$(echo payload | git hash-object -w --stdin)\n\
         sub=$(printf '100644 blob %s\\tconfig\\n' \"$blob\" | git mktree)\n\
         base=$(git rev-parse HEAD:base.txt)\n\
         tree=$(printf '040000 tree %s\\t.GIT\\n100644 blob %s\\tbase.txt\\n' \"$sub\" \"$base\" | git mktree)\n\
         commit=$(git commit-tree -p HEAD -m evil \"$tree\")\n\
         git branch evil \"$commit\"\n"
    );
    same_as_git("wt-dotgit", &script, "w", "git worktree add ../ew evil");
}

// ----- git add -----

#[test]
fn add_respects_the_global_excludes_file() {
    let script = format!("{INIT}mkdir -p ../home/.config/git\nprintf '.env\\n' > ../home/.config/git/ignore\necho SECRET=1 > .env\n");
    same_as_git("add-global", &script, "w", "git add .env");
}

#[test]
fn add_respects_bracket_patterns() {
    let script = format!("{INIT}printf '*.py[cod]\\n' > .gitignore\necho x > a.pyc\n");
    same_as_git("add-bracket", &script, "w", "git add a.pyc");
}

#[test]
fn add_respects_a_nested_ignore_file_without_a_root_one() {
    let script = format!(
        "{INIT}mkdir sub\nprintf 'secret.txt\\n' > sub/.gitignore\necho x > sub/secret.txt\n"
    );
    same_as_git("add-nested", &script, "w", "git add sub/secret.txt");
}

#[test]
fn add_respects_info_exclude_and_simple_rules() {
    let script = format!(
        "{INIT}printf '/target\\nnode_modules/\\n*.log\\n' > .gitignore\nmkdir -p target node_modules/x src\necho x > target/a\necho x > node_modules/x/b\necho x > src/c.log\necho x > src/ok.rs\nprintf 'local.txt\\n' > .git/info/exclude\necho x > src/local.txt\n"
    );
    for cmd in [
        "git add target/a",
        "git add node_modules/x/b",
        "git add src/c.log",
        "git add src/local.txt",
        "git add src/ok.rs",
    ] {
        same_as_git("add-simple", &script, "w", cmd);
    }
}

#[test]
fn add_refuses_paths_in_a_git_directory() {
    let script = format!("{INIT}mkdir -p sub/.git\necho x > sub/.git/x\n");
    for cmd in [
        "git add .git/config",
        "git add .GIT/HEAD",
        "git add sub/.git/x",
    ] {
        same_as_git("add-dotgit", &script, "w", cmd);
    }
}

#[test]
fn add_does_not_read_through_a_linked_directory() {
    let script = format!("{INIT}mkdir ../out\necho outside > ../out/f\nln -s ../out d\n");
    same_as_git("add-linked-dir", &script, "w", "git add d/f");
}

// ----- git push -----

const PUSH_INIT: &str = "git init -q --bare a.git\ngit init -q --bare b.git\ngit init -q -b main w\ncd w\necho base > base.txt\ngit add base.txt\ngit commit -qm base\ngit remote add origin ../a.git\ngit push -q -u origin main\necho more > more.txt\ngit add more.txt\ngit commit -qm more\n";

#[test]
fn push_uses_pushurl() {
    let script = format!("{PUSH_INIT}git config remote.origin.pushurl ../b.git\n");
    same_as_git("push-pushurl", &script, "w", "git push origin main");
    same_as_git("push-pushurl-default", &script, "w", "git push");
}

#[test]
fn push_respects_push_default_nothing() {
    let script = format!("{PUSH_INIT}git config push.default nothing\n");
    same_as_git("push-nothing", &script, "w", "git push");
}

#[test]
fn push_without_upstream_does_what_git_does() {
    let script = format!("{PUSH_INIT}git switch -qc feat\n");
    same_as_git("push-no-upstream", &script, "w", "git push");
    same_as_git("push-no-upstream-remote", &script, "w", "git push origin");
}

#[test]
fn push_uses_push_remote() {
    let script = format!(
        "{PUSH_INIT}git remote add other ../b.git\ngit config branch.main.pushRemote other\n"
    );
    same_as_git("push-pushremote", &script, "w", "git push");
    let script =
        format!("{PUSH_INIT}git remote add other ../b.git\ngit config remote.pushDefault other\n");
    same_as_git("push-pushdefault", &script, "w", "git push");
}

#[test]
fn push_applies_url_rewrites() {
    let script = format!("{PUSH_INIT}git config url.../b.git.insteadOf ../a.git\n");
    same_as_git("push-insteadof", &script, "w", "git push origin main");
    let script = format!("{PUSH_INIT}git config url.../b.git.pushInsteadOf ../a.git\n");
    same_as_git("push-pushinsteadof", &script, "w", "git push origin main");
}

#[test]
fn push_uses_configured_push_refspecs() {
    let script =
        format!("{PUSH_INIT}git config remote.origin.push refs/heads/main:refs/heads/other\n");
    same_as_git("push-refspec-config", &script, "w", "git push");
    same_as_git(
        "push-refspec-config-remote",
        &script,
        "w",
        "git push origin",
    );
}

#[test]
fn push_to_every_configured_url() {
    let script = format!("{PUSH_INIT}git config --add remote.origin.url ../b.git\n");
    same_as_git("push-two-urls", &script, "w", "git push origin main");
}

#[test]
fn push_plain_cases_still_match_git() {
    same_as_git("push-plain", PUSH_INIT, "w", "git push");
    same_as_git(
        "push-plain-explicit",
        PUSH_INIT,
        "w",
        "git push origin main",
    );
}

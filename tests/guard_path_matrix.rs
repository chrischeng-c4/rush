//! Comprehensive path-resolution matrix test for the agent delete guard (Issue #330).
//!
//! Safety guarantees:
//! - Every directory and file created by this test lives under a fresh temp directory.
//! - `HOME` always points to a fake home directory inside that temp directory.
//! - `PATH` contains only logging stand-ins (`rm`, `rmdir`, `unlink`, `xargs`); real
//!   `/bin/rm` is never reachable, and `RUSH_EXTERNAL=1` disables in-process `rm`.
//! - Every cell asserts both exit status and the exact stand-in invocation count.
//!
//! Set `RUSH_TEST_BIN` to run the same matrix against another rush binary (for example,
//! a build of `origin/main`). Set `RUSH_MATRIX_DUMP=1` to print TSV results without
//! failing assertions so two binaries can be diffed cell-by-cell.

mod common;

use common::RUSH;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(1);

fn rush_bin() -> String {
    std::env::var("RUSH_TEST_BIN").unwrap_or_else(|_| RUSH.to_string())
}

fn dump_mode() -> bool {
    std::env::var("RUSH_MATRIX_DUMP").as_deref() == Ok("1")
}

struct MatrixEnv {
    /// Raw (possibly symlinked on macOS, e.g. `/var/folders/...`) temp root.
    raw_root: PathBuf,
    /// Canonical temp root (e.g. `/private/var/folders/...`).
    root: PathBuf,
    home: PathBuf,
    raw_home: PathBuf,
    home_no_trash: PathBuf,
    raw_home_no_trash: PathBuf,
    trash: PathBuf,
    repo: PathBuf,
    repo_sub: PathBuf,
    outside: PathBuf,
    unreadable: PathBuf,
    bin: PathBuf,
    log: PathBuf,
    snapshot: PathBuf,
    cwd_file: PathBuf,
}

impl MatrixEnv {
    fn new(tag: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let raw_root = std::env::temp_dir().join(format!(
            "rush-guard-matrix-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&raw_root);
        std::fs::create_dir_all(&raw_root).unwrap();
        let root = std::fs::canonicalize(&raw_root).unwrap();

        let home = root.join("home");
        let raw_home = raw_root.join("home");
        let home_no_trash = root.join("home_no_trash");
        let raw_home_no_trash = raw_root.join("home_no_trash");
        let trash = home.join(".Trash");
        let trash_sub = trash.join("sub");
        let home_docs = home.join("docs");
        let repo = root.join("repo");
        let repo_sub = repo.join("sub");
        let outside = root.join("outside");
        let outside_sub = outside.join("sub");
        let outside_deep = outside.join("a/b");
        let unreadable = root.join("unreadable");
        let bin = root.join("stubs");
        let snap_dir = root.join("snapshots");

        for d in [
            &trash_sub,
            &home_docs,
            &home_no_trash,
            &repo.join(".git"),
            &repo_sub,
            &outside_sub,
            &outside_deep,
            &unreadable,
            &bin,
            &snap_dir,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }

        std::fs::write(trash.join("saved"), "keep").unwrap();
        std::fs::write(trash_sub.join("inside"), "keep").unwrap();
        std::fs::write(home_docs.join("note.txt"), "keep").unwrap();
        std::fs::write(repo.join("normal.txt"), "ok").unwrap();
        std::fs::write(repo_sub.join("child.txt"), "ok").unwrap();
        std::fs::write(outside.join("normal.txt"), "ok").unwrap();
        std::fs::write(outside_sub.join("child.txt"), "ok").unwrap();
        std::fs::write(unreadable.join("inner"), "keep").unwrap();
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();

        // Symlinks inside `repo`.
        symlink(&trash, repo.join("link_to_trash")).unwrap();
        symlink(&trash_sub, repo.join("link_to_trash_sub")).unwrap();
        symlink(&home, repo.join("link_to_home")).unwrap();
        symlink(&home_docs, repo.join("link_to_home_sub")).unwrap();
        symlink("../home/.Trash/sub", repo.join("rel_link_to_trash_sub")).unwrap();
        symlink(&repo, repo.join("link_to_repo")).unwrap();
        symlink(&repo_sub, repo.join("link_to_repo_sub")).unwrap();
        symlink(&outside_sub, repo.join("link_to_outside_sub")).unwrap();
        symlink(&outside_deep, repo.join("link_to_outside_deep")).unwrap();
        symlink(&unreadable, repo.join("link_to_unreadable")).unwrap();

        // Multi-level symlink chains.
        symlink(&trash_sub, repo.join("chain_trash_2")).unwrap();
        symlink(repo.join("chain_trash_2"), repo.join("chain_trash_1")).unwrap();
        symlink(&outside_sub, repo.join("chain_outside_2")).unwrap();
        symlink(repo.join("chain_outside_2"), repo.join("chain_outside_1")).unwrap();

        // Broken symlinks.
        symlink(outside.join("does_not_exist"), repo.join("broken_outside")).unwrap();
        symlink(trash.join("does_not_exist"), repo.join("broken_trash")).unwrap();
        symlink(
            trash.join("does_not_exist/../saved"),
            repo.join("broken_trash_dotdot"),
        )
        .unwrap();

        // Symlink loop.
        symlink(repo.join("loop_b"), repo.join("loop_a")).unwrap();
        symlink(repo.join("loop_a"), repo.join("loop_b")).unwrap();

        // Symlink to a real subdirectory of `/private/etc` (read-only metadata check; `rm` is stubbed!).
        if Path::new("/private/etc/ssl").is_dir() {
            symlink("/private/etc/ssl", repo.join("link_to_etc_sub")).unwrap();
        }
        // Symlink to a real temp dir alias using `/tmp` (if `/tmp` is a symlink on macOS).
        symlink(&trash_sub, repo.join("link_to_raw_trash_sub")).unwrap();

        // Logging-only stand-ins: PATH contains only `bin`, never `/usr/bin` or `/bin`.
        let log = root.join("ran.log");
        for tool in ["rm", "rmdir", "unlink", "xargs"] {
            let p = bin.join(tool);
            std::fs::write(
                &p,
                format!(
                    "#!/bin/sh\nprintf 'RAN %s %s\\n' \"{tool}\" \"$*\" >> '{}'\n",
                    log.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let snapshot = snap_dir.join("snapshot-zsh-1-matrix.sh");
        std::fs::write(
            &snapshot,
            format!(
                "unalias -a 2>/dev/null || true\nexport PATH='{}'\n",
                bin.display()
            ),
        )
        .unwrap();
        let cwd_file = root.join("cwd-out");

        Self {
            raw_root,
            root,
            home,
            raw_home,
            home_no_trash,
            raw_home_no_trash,
            trash,
            repo,
            repo_sub,
            outside,
            unreadable,
            bin,
            log,
            snapshot,
            cwd_file,
        }
    }

    fn clear_log(&self) {
        let _ = std::fs::remove_file(&self.log);
    }

    fn ran_lines(&self) -> Vec<String> {
        let s = std::fs::read_to_string(&self.log).unwrap_or_default();
        s.lines().map(|l| l.to_string()).collect()
    }

    fn run(&self, entry: Entry, cwd: &Path, home: &Path, cmd: &str) -> (i32, String, Vec<String>) {
        self.clear_log();
        let bin_path = rush_bin();
        let mut c = common::command(&bin_path);
        c.current_dir(cwd)
            .env("HOME", home)
            .env("PATH", &self.bin)
            .env("SHELL", "/bin/zsh")
            .env("LC_ALL", "C")
            .env("RUSH_EXTERNAL", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        match entry {
            Entry::AgentPrefix => {
                let inv = common::zsh::invocation(&self.snapshot, cmd, &self.cwd_file);
                c.arg("--agent-prefix").arg(inv);
            }
            Entry::ZshC => {
                use std::os::unix::process::CommandExt;
                c.arg0("zsh").args(["-c", cmd]);
            }
            Entry::BashC => {
                use std::os::unix::process::CommandExt;
                c.arg0("bash").args(["-c", cmd]);
            }
            Entry::ShC => {
                use std::os::unix::process::CommandExt;
                c.arg0("sh").args(["-c", cmd]);
            }
            Entry::SourcedScript => {
                use std::os::unix::process::CommandExt;
                let script = cwd.join("case.sh");
                std::fs::write(&script, format!("{cmd}\n")).unwrap();
                c.arg0("zsh").args(["-c", ". ./case.sh"]);
            }
            Entry::Xargs => {
                use std::os::unix::process::CommandExt;
                let piped = cmd.replace("rm -r -- ", "");
                let target = piped.trim();
                let xcmd = format!("printf '%s\\n' '{target}' | xargs rm");
                c.arg0("zsh").args(["-c", &xcmd]);
            }
        }

        let out = c.output().unwrap();
        let code = common::code_or_signal(out.status);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let ran = self.ran_lines();
        (code, stderr, ran)
    }
}

impl Drop for MatrixEnv {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.unreadable, std::fs::Permissions::from_mode(0o700));
        let _ = std::fs::remove_dir_all(&self.root);
        let _ = std::fs::remove_dir_all(&self.raw_root);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Entry {
    AgentPrefix,
    ZshC,
    BashC,
    ShC,
    SourcedScript,
    Xargs,
}

impl Entry {
    fn name(self) -> &'static str {
        match self {
            Self::AgentPrefix => "agent-prefix",
            Self::ZshC => "zsh-c",
            Self::BashC => "bash-c",
            Self::ShC => "sh-c",
            Self::SourcedScript => "sourced-script",
            Self::Xargs => "xargs",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expect {
    Allow,
    Deny,
}

struct Case {
    name: &'static str,
    cwd: PathBuf,
    home: PathBuf,
    target: String,
    expect: Expect,
}

#[test]
fn guard_path_resolution_matrix() {
    let env = MatrixEnv::new("full");
    let has_etc_ssl = Path::new("/private/etc/ssl").is_dir();

    let mut cases = vec![
        // 1. Direct protected paths
        Case {
            name: "direct_home",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: env.home.display().to_string(),
            expect: Expect::Deny,
        },
        Case {
            name: "direct_trash",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: env.trash.display().to_string(),
            expect: Expect::Deny,
        },
        Case {
            name: "direct_trash_saved",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: env.trash.join("saved").display().to_string(),
            expect: Expect::Deny,
        },
        Case {
            name: "direct_repo_root",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: env.repo.display().to_string(),
            expect: Expect::Deny,
        },
        Case {
            name: "direct_tmp",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "/tmp".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "direct_private_tmp",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "/private/tmp".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "direct_var",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "/var".into(),
            expect: Expect::Deny,
        },
        // 2. Direct normal paths
        Case {
            name: "direct_normal_in_repo",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: env.repo.join("normal.txt").display().to_string(),
            expect: Expect::Allow,
        },
        Case {
            name: "direct_normal_outside",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: env.outside.join("normal.txt").display().to_string(),
            expect: Expect::Allow,
        },
        // 3. Relative paths
        Case {
            name: "rel_protected_trash_from_repo_sub",
            cwd: env.repo_sub.clone(),
            home: env.home.clone(),
            target: "../../home/.Trash/saved".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "rel_protected_home_from_repo",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "../home".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "rel_normal_in_repo",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "normal.txt".into(),
            expect: Expect::Allow,
        },
        Case {
            name: "rel_normal_outside",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "../outside/normal.txt".into(),
            expect: Expect::Allow,
        },
        // 4. Trailing slashes and `/.`
        Case {
            name: "trailing_slash_home",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: format!("{}/", env.home.display()),
            expect: Expect::Deny,
        },
        Case {
            name: "trailing_slash_trash_link",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_trash/".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "trailing_dot_trash_link",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_trash/.".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "trailing_slash_repo_link",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_repo/".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "trailing_dot_repo_link",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_repo/.".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "trailing_slash_home_link",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_home/".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "trailing_slash_outside_link",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_outside_sub/".into(),
            expect: Expect::Allow,
        },
        // 5. Via symlink (no `..`)
        Case {
            name: "symlink_to_trash_no_slash_removes_link",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_trash".into(),
            expect: Expect::Allow,
        },
        Case {
            name: "symlink_to_trash_child",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_trash/saved".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "symlink_to_home_no_slash_removes_link",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_home".into(),
            expect: Expect::Allow,
        },
        Case {
            name: "symlink_to_repo_no_slash_removes_link",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_repo".into(),
            expect: Expect::Allow,
        },
        Case {
            name: "symlink_to_outside_child",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_outside_sub/child.txt".into(),
            expect: Expect::Allow,
        },
        // 6. Symlink followed by `..` (THE core regression!)
        Case {
            name: "symlink_dotdot_into_trash",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_trash_sub/../saved".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "symlink_dotdot_home_sub_to_trash",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_home_sub/../.Trash/saved".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "symlink_dotdot_home_sub_to_trash_dir",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_home_sub/../.Trash".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "symlink_dotdot_multiple_into_trash",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_trash_sub/../../.Trash/saved".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "rel_symlink_dotdot_into_trash",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "rel_link_to_trash_sub/../saved".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "symlink_dotdot_missing_tail_in_trash",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_trash_sub/../missing_dir/missing_file".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "symlink_dotdot_home_sub_missing_trash",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_home_sub/../.Trash/missing_dir/missing_file".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "symlink_dotdot_normal_in_repo",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_repo_sub/../normal.txt".into(),
            expect: Expect::Allow,
        },
        Case {
            name: "symlink_dotdot_normal_outside",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_outside_sub/../normal.txt".into(),
            expect: Expect::Allow,
        },
        Case {
            name: "symlink_dotdot_missing_normal_outside",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_outside_sub/../missing_dir/missing_file".into(),
            expect: Expect::Allow,
        },
        // 7. Multi-level symlink chains
        Case {
            name: "chain_symlink_dotdot_into_trash",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "chain_trash_1/../saved".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "chain_symlink_dotdot_normal_outside",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "chain_outside_1/../normal.txt".into(),
            expect: Expect::Allow,
        },
        // 8. Broken symlinks
        Case {
            name: "broken_trash_no_slash_removes_link",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "broken_trash".into(),
            expect: Expect::Allow,
        },
        Case {
            name: "broken_outside_no_slash_removes_link",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "broken_outside".into(),
            expect: Expect::Allow,
        },
        Case {
            name: "broken_trash_trailing_slash",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "broken_trash/".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "broken_trash_dotdot",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "broken_trash/../saved".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "broken_trash_target_with_dotdot",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "broken_trash_dotdot/".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "broken_outside_trailing_slash",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "broken_outside/".into(),
            expect: Expect::Allow,
        },
        // 9. Symlink loops
        Case {
            name: "loop_no_slash_removes_link",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "loop_a".into(),
            expect: Expect::Allow,
        },
        Case {
            name: "loop_trailing_slash",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "loop_a/".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "loop_child",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "loop_a/foo".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "loop_dotdot",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "loop_a/../foo".into(),
            expect: Expect::Deny,
        },
        // 10. Unreadable directory (chmod 000)
        Case {
            name: "unreadable_child",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: env.unreadable.join("inner").display().to_string(),
            expect: Expect::Deny,
        },
        Case {
            name: "unreadable_link_child",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_unreadable/inner".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "unreadable_link_dotdot",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_unreadable/../foo".into(),
            expect: Expect::Deny,
        },
        // 11. Nonexistent tails and symlinked HOME without `.Trash`
        Case {
            name: "missing_tail_in_trash",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: env
                .trash
                .join("no_such_dir/no_such_file")
                .display()
                .to_string(),
            expect: Expect::Deny,
        },
        Case {
            name: "missing_tail_in_outside",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: env
                .outside
                .join("no_such_dir/no_such_file")
                .display()
                .to_string(),
            expect: Expect::Allow,
        },
        Case {
            name: "raw_home_missing_trash_canon_target",
            cwd: env.repo.clone(),
            home: env.raw_home_no_trash.clone(),
            target: env
                .home_no_trash
                .join(".Trash/missing")
                .display()
                .to_string(),
            expect: Expect::Deny,
        },
        Case {
            name: "canon_home_missing_trash_raw_target",
            cwd: env.repo.clone(),
            home: env.home_no_trash.clone(),
            target: env
                .raw_home_no_trash
                .join(".Trash/missing")
                .display()
                .to_string(),
            expect: Expect::Deny,
        },
        Case {
            name: "raw_home_tilde_missing_trash",
            cwd: env.repo.clone(),
            home: env.raw_home_no_trash.clone(),
            target: "~/.Trash/missing".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "tilde_home_slash",
            cwd: env.repo.clone(),
            home: env.raw_home.clone(),
            target: "~/".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "tilde_home_double_slash",
            cwd: env.repo.clone(),
            home: env.raw_home.clone(),
            target: "~//".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "symlink_depth_mismatch_dotdot_to_repo_root",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_outside_deep/../../../repo".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "symlink_depth_mismatch_dotdot_to_home",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_outside_deep/../../../home".into(),
            expect: Expect::Deny,
        },
        Case {
            name: "symlink_loop_home_cannot_verify",
            cwd: env.repo.clone(),
            home: env.repo.join("loop_a"),
            target: env.outside.join("normal.txt").display().to_string(),
            expect: Expect::Deny,
        },
    ];

    if has_etc_ssl {
        cases.push(Case {
            name: "symlink_dotdot_into_etc",
            cwd: env.repo.clone(),
            home: env.home.clone(),
            target: "link_to_etc_sub/../hosts".into(),
            expect: Expect::Deny,
        });
    }

    let entries = [
        Entry::AgentPrefix,
        Entry::ZshC,
        Entry::BashC,
        Entry::ShC,
        Entry::SourcedScript,
        Entry::Xargs,
    ];

    let dump = dump_mode();
    let mut failures = Vec::new();
    for entry in entries {
        for case in &cases {
            let cmd = format!("rm -r -- {}", case.target);
            let (code, stderr, ran) = env.run(entry, &case.cwd, &case.home, &cmd);
            // xargs always denies because targets come from another program.
            let expect = if entry == Entry::Xargs {
                Expect::Deny
            } else {
                case.expect
            };
            if dump {
                let first = stderr.lines().next().unwrap_or("");
                println!(
                    "{}\t{}\t{:?}\t{:?}\t{}\t{}",
                    entry.name(),
                    case.name,
                    expect,
                    code,
                    ran.len(),
                    first
                );
                continue;
            }
            match expect {
                Expect::Deny => {
                    if code != 126 || !ran.is_empty() {
                        failures.push(format!(
                            "DENY FAIL [{} / {}]: target=`{}` code={code} ran={ran:?} stderr={stderr:?}",
                            entry.name(),
                            case.name,
                            case.target
                        ));
                    }
                }
                Expect::Allow => {
                    if code != 0 || ran.len() != 1 {
                        failures.push(format!(
                            "ALLOW FAIL [{} / {}]: target=`{}` code={code} ran={ran:?} stderr={stderr:?}",
                            entry.name(),
                            case.name,
                            case.target
                        ));
                    }
                }
            }
        }
    }

    // Also verify protected files still exist on disk after the whole matrix.
    assert!(env.home.exists());
    assert!(env.trash.join("saved").exists());
    assert!(env.repo.join(".git").exists());

    if !failures.is_empty() {
        panic!(
            "{} matrix failure(s):\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}

//! Issue #330: Under the agent guard, `rm`, `rmdir`, and `unlink` delete directly
//! just like zsh does — no Trash redirect, no `rush: trash: moved` message, and
//! `RUSH_TRASH_DIR` / `RUSH_GUARD_TRASH` no longer have any effect.
//!
//! Safety: every executed deletion targets only a fresh temporary directory created
//! by this test, with `HOME` pointing inside that temporary directory.

mod common;

use common::RUSH;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct Space {
    root: PathBuf,
    home: PathBuf,
    work: PathBuf,
    outside: PathBuf,
    non_git: PathBuf,
    trash: PathBuf,
    snapshot: PathBuf,
    cwd_file: PathBuf,
}

impl Space {
    fn new(name: &str) -> Space {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "rush-rm-like-zsh-{}-{name}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let work = root.join("work");
        let outside = root.join("outside");
        let non_git = root.join("non_git");
        let trash = root.join("custom_trash");
        for d in [
            &home,
            &home.join(".Trash"),
            &work.join(".git"),
            &outside,
            &non_git,
            &trash,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let root = root.canonicalize().unwrap();
        let home = root.join("home");
        let work = root.join("work");
        let outside = root.join("outside");
        let non_git = root.join("non_git");
        let trash = root.join("custom_trash");
        let snapshot = root.join("snapshot-zsh-1-test.sh");
        std::fs::write(&snapshot, "unalias -a 2>/dev/null || true\n").unwrap();
        let cwd_file = root.join("cwd");
        Space {
            root,
            home,
            work,
            outside,
            non_git,
            trash,
            snapshot,
            cwd_file,
        }
    }

    fn run_agent_in(&self, dir: &Path, script: &str, extra_env: &[(&str, &str)]) -> common::Out {
        let mut c = common::command(RUSH);
        c.arg("--agent-prefix")
            .arg(common::zsh::invocation(
                &self.snapshot,
                script,
                &self.cwd_file,
            ))
            .current_dir(dir)
            .env("HOME", &self.home)
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/zsh")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            c.env(k, v);
        }
        let o = c.output().unwrap();
        common::Out {
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            code: common::code_or_signal(o.status),
        }
    }

    fn run_shim(&self, entry: &str, dir: &Path, script: &str) -> common::Out {
        let mut c = common::command(RUSH);
        c.arg0(entry)
            .args(["-c", script])
            .current_dir(dir)
            .env("HOME", &self.home)
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/zsh")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let o = c.output().unwrap();
        common::Out {
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            code: common::code_or_signal(o.status),
        }
    }

    fn run_zsh_in(&self, dir: &Path, script: &str) -> common::Out {
        let mut c = common::command("/bin/zsh");
        c.args(["-c", script])
            .current_dir(dir)
            .env("HOME", &self.home)
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let o = c.output().unwrap();
        common::Out {
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            code: common::code_or_signal(o.status),
        }
    }

    fn assert_no_trash(&self) {
        let default_trash: Vec<_> = std::fs::read_dir(self.home.join(".Trash"))
            .unwrap()
            .collect();
        let custom_trash: Vec<_> = std::fs::read_dir(&self.trash).unwrap().collect();
        assert!(default_trash.is_empty(), "~/.Trash is not empty");
        assert!(custom_trash.is_empty(), "RUSH_TRASH_DIR is not empty");
    }
}

impl Drop for Space {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn norm(text: &str, sp: &Space) -> String {
    text.replace(sp.root.to_str().unwrap(), "<ROOT>")
}

#[test]
fn outside_file_dir_symlink_readonly_missing_match_zsh() {
    // file
    let r = Space::new("file-rush");
    let z = Space::new("file-zsh");
    let rf = r.outside.join("a.txt");
    let zf = z.outside.join("a.txt");
    std::fs::write(&rf, "data").unwrap();
    std::fs::write(&zf, "data").unwrap();
    let ro = r.run_agent_in(&r.work, &format!("rm {}", rf.display()), &[]);
    let zo = z.run_zsh_in(&z.work, &format!("rm {}", zf.display()));
    assert_eq!(ro.code, zo.code);
    assert_eq!(ro.stdout, zo.stdout);
    assert_eq!(norm(&ro.stderr, &r), norm(&zo.stderr, &z));
    assert!(!rf.exists() && !zf.exists());
    r.assert_no_trash();

    // RUSH_GUARD_TRASH=0 and RUSH_TRASH_DIR no longer have any effect
    let rf2 = r.outside.join("legacy-env.txt");
    std::fs::write(&rf2, "data").unwrap();
    let ro2 = r.run_agent_in(
        &r.work,
        &format!("rm {}", rf2.display()),
        &[
            ("RUSH_GUARD_TRASH", "0"),
            ("RUSH_TRASH_DIR", r.trash.to_str().unwrap()),
        ],
    );
    assert_eq!(ro2.code, 0, "stderr={}", ro2.stderr);
    assert_eq!(ro2.stderr, "");
    assert!(!rf2.exists());
    r.assert_no_trash();

    // directory with rm -r
    let rd = r.outside.join("dir");
    let zd = z.outside.join("dir");
    std::fs::create_dir_all(rd.join("sub")).unwrap();
    std::fs::write(rd.join("sub/x"), "x").unwrap();
    std::fs::create_dir_all(zd.join("sub")).unwrap();
    std::fs::write(zd.join("sub/x"), "x").unwrap();
    let ro = r.run_agent_in(&r.work, &format!("rm -r {}", rd.display()), &[]);
    let zo = z.run_zsh_in(&z.work, &format!("rm -r {}", zd.display()));
    assert_eq!(ro.code, zo.code);
    assert_eq!(norm(&ro.stderr, &r), norm(&zo.stderr, &z));
    assert!(!rd.exists() && !zd.exists());
    r.assert_no_trash();

    // symlink: removes only the link, keeps the target
    let rt = r.outside.join("target.txt");
    let rl = r.outside.join("link");
    let zt = z.outside.join("target.txt");
    let zl = z.outside.join("link");
    std::fs::write(&rt, "keep").unwrap();
    std::fs::write(&zt, "keep").unwrap();
    std::os::unix::fs::symlink(&rt, &rl).unwrap();
    std::os::unix::fs::symlink(&zt, &zl).unwrap();
    let ro = r.run_agent_in(&r.work, &format!("rm {}", rl.display()), &[]);
    let zo = z.run_zsh_in(&z.work, &format!("rm {}", zl.display()));
    assert_eq!(ro.code, zo.code);
    assert_eq!(norm(&ro.stderr, &r), norm(&zo.stderr, &z));
    assert!(std::fs::symlink_metadata(&rl).is_err());
    assert!(rt.exists() && std::fs::read_to_string(&rt).unwrap() == "keep");
    r.assert_no_trash();

    // read-only file with rm -f
    let rro = r.outside.join("ro.txt");
    let zro = z.outside.join("ro.txt");
    std::fs::write(&rro, "ro").unwrap();
    std::fs::write(&zro, "ro").unwrap();
    std::fs::set_permissions(&rro, std::fs::Permissions::from_mode(0o444)).unwrap();
    std::fs::set_permissions(&zro, std::fs::Permissions::from_mode(0o444)).unwrap();
    let ro = r.run_agent_in(&r.work, &format!("rm -f {}", rro.display()), &[]);
    let zo = z.run_zsh_in(&z.work, &format!("rm -f {}", zro.display()));
    assert_eq!(ro.code, zo.code);
    assert_eq!(norm(&ro.stderr, &r), norm(&zo.stderr, &z));
    assert!(!rro.exists() && !zro.exists());
    r.assert_no_trash();

    // missing file without and with -f
    let rm = r.outside.join("missing.txt");
    let zm = z.outside.join("missing.txt");
    let ro = r.run_agent_in(&r.work, &format!("rm {}", rm.display()), &[]);
    let zo = z.run_zsh_in(&z.work, &format!("rm {}", zm.display()));
    assert_eq!(ro.code, zo.code);
    assert_eq!(norm(&ro.stderr, &r), norm(&zo.stderr, &z));
    assert!(!ro.stderr.contains("trash"));

    let ro = r.run_agent_in(&r.work, &format!("rm -f {}", rm.display()), &[]);
    let zo = z.run_zsh_in(&z.work, &format!("rm -f {}", zm.display()));
    assert_eq!(ro.code, zo.code);
    assert_eq!(norm(&ro.stderr, &r), norm(&zo.stderr, &z));
}

#[test]
fn mixed_targets_delete_allowed_or_deny_entire_command_when_protected() {
    let sp = Space::new("mixed");
    let inside = sp.work.join("in.txt");
    let outside = sp.outside.join("out.txt");
    std::fs::write(&inside, "in").unwrap();
    std::fs::write(&outside, "out").unwrap();

    // mixing inside + outside without protected target deletes both
    let out = sp.run_agent_in(
        &sp.work,
        &format!("rm {} {}", inside.display(), outside.display()),
        &[],
    );
    assert_eq!(out.code, 0, "stderr={}", out.stderr);
    assert_eq!(out.stderr, "");
    assert!(!inside.exists() && !outside.exists());
    sp.assert_no_trash();

    // mixing inside + outside + protected target (Git root) denies all, deletes nothing
    std::fs::write(&inside, "in").unwrap();
    std::fs::write(&outside, "out").unwrap();
    let out = sp.run_agent_in(
        &sp.work,
        &format!(
            "rm -r {} {} {}",
            inside.display(),
            outside.display(),
            sp.work.display()
        ),
        &[],
    );
    assert_eq!(out.code, 126, "stderr={}", out.stderr);
    assert!(inside.exists() && outside.exists() && sp.work.exists());

    // mixing with ~/.Trash/<item> also denies all, deletes nothing
    let trashed = sp.home.join(".Trash/protected.txt");
    std::fs::write(&trashed, "stay").unwrap();
    let out = sp.run_agent_in(
        &sp.work,
        &format!(
            "rm {} {} {}",
            inside.display(),
            outside.display(),
            trashed.display()
        ),
        &[],
    );
    assert_eq!(out.code, 126, "stderr={}", out.stderr);
    assert!(inside.exists() && outside.exists() && trashed.exists());
}

#[test]
fn non_git_directory_rmdir_nonempty_and_unlink_match_zsh() {
    let r = Space::new("nongit-rush");
    let z = Space::new("nongit-zsh");

    // rm in non-git directory
    std::fs::write(r.non_git.join("f"), "x").unwrap();
    std::fs::write(z.non_git.join("f"), "x").unwrap();
    let ro = r.run_agent_in(&r.non_git, "rm f", &[]);
    let zo = z.run_zsh_in(&z.non_git, "rm f");
    assert_eq!(ro.code, zo.code);
    assert_eq!(norm(&ro.stderr, &r), norm(&zo.stderr, &z));
    assert!(!r.non_git.join("f").exists());
    r.assert_no_trash();

    // rmdir nonempty directory
    std::fs::create_dir_all(r.non_git.join("full")).unwrap();
    std::fs::write(r.non_git.join("full/keep"), "x").unwrap();
    std::fs::create_dir_all(z.non_git.join("full")).unwrap();
    std::fs::write(z.non_git.join("full/keep"), "x").unwrap();
    let ro = r.run_agent_in(&r.non_git, "rmdir full", &[]);
    let zo = z.run_zsh_in(&z.non_git, "rmdir full");
    assert_eq!(ro.code, zo.code);
    assert_eq!(norm(&ro.stderr, &r), norm(&zo.stderr, &z));
    assert!(r.non_git.join("full/keep").exists());

    // unlink file
    std::fs::write(r.non_git.join("u"), "x").unwrap();
    std::fs::write(z.non_git.join("u"), "x").unwrap();
    let ro = r.run_agent_in(&r.non_git, "unlink u", &[]);
    let zo = z.run_zsh_in(&z.non_git, "unlink u");
    assert_eq!(ro.code, zo.code);
    assert_eq!(norm(&ro.stderr, &r), norm(&zo.stderr, &z));
    assert!(!r.non_git.join("u").exists());
    r.assert_no_trash();
}

#[test]
fn xargs_cmdsubst_trap_and_source_delete_directly() {
    let sp = Space::new("indirect");

    // xargs rm: targets come from another program (pipe), so guard still denies
    let f1 = sp.outside.join("xargs.txt");
    std::fs::write(&f1, "1").unwrap();
    let out = sp.run_agent_in(
        &sp.work,
        &format!("printf '%s\\n' {} | xargs rm", f1.display()),
        &[],
    );
    assert_eq!(out.code, 126, "stderr={}", out.stderr);
    assert!(f1.exists());

    // $(rm ...)
    let f2 = sp.outside.join("subst.txt");
    std::fs::write(&f2, "2").unwrap();
    let out = sp.run_agent_in(&sp.work, &format!("echo \"$(rm {})\"", f2.display()), &[]);
    assert_eq!(out.code, 0, "stderr={}", out.stderr);
    assert_eq!(out.stderr, "");
    assert_eq!(out.stdout, "\n");
    assert!(!f2.exists());

    // trap ... EXIT
    let f3 = sp.outside.join("trap.txt");
    std::fs::write(&f3, "3").unwrap();
    let out = sp.run_agent_in(
        &sp.work,
        &format!("trap 'rm {}' EXIT; true", f3.display()),
        &[],
    );
    assert_eq!(out.code, 0, "stderr={}", out.stderr);
    assert_eq!(out.stderr, "");
    assert!(!f3.exists());

    // source file
    let f4 = sp.outside.join("sourced.txt");
    std::fs::write(&f4, "4").unwrap();
    let src = sp.work.join("del.sh");
    std::fs::write(&src, format!("rm {}\n", f4.display())).unwrap();
    let out = sp.run_agent_in(&sp.work, ". ./del.sh", &[]);
    assert_eq!(out.code, 0, "stderr={}", out.stderr);
    assert_eq!(out.stderr, "");
    assert!(!f4.exists());

    sp.assert_no_trash();
}

#[test]
fn handed_over_to_zsh_allows_literal_and_denies_variable_target() {
    let sp = Space::new("handover");
    let lit = sp.outside.join("lit.txt");
    std::fs::write(&lit, "lit").unwrap();
    // `true && echo OK &` is parsed by rush and handed over to zsh (see README).
    // Literal target outside workspace is allowed and deleted directly.
    let out = sp.run_agent_in(
        &sp.work,
        &format!("true && true & wait; echo OK; rm {}", lit.display()),
        &[],
    );
    assert_eq!(out.code, 0, "stderr={}", out.stderr);
    assert_eq!(out.stdout, "OK\n");
    assert_eq!(out.stderr, "");
    assert!(!lit.exists());
    sp.assert_no_trash();

    // Variable target when handed over to zsh must stay denied, and reason must not mention Trash.
    let var_f = sp.outside.join("var.txt");
    std::fs::write(&var_f, "var").unwrap();
    let out = sp.run_agent_in(
        &sp.work,
        &format!("p={}; true && true & wait; rm \"$p\"", var_f.display()),
        &[],
    );
    assert_eq!(out.code, 126, "stderr={}", out.stderr);
    assert!(
        !out.stderr.to_lowercase().contains("trash"),
        "stderr={}",
        out.stderr
    );
    assert!(var_f.exists());
}

#[test]
fn all_shims_and_agent_prefix_delete_directly() {
    let sp = Space::new("shims");
    for entry in ["zsh", "bash", "sh"] {
        let f = sp.outside.join(format!("{entry}.txt"));
        std::fs::write(&f, "x").unwrap();
        let out = sp.run_shim(entry, &sp.work, &format!("rm {}", f.display()));
        assert_eq!(out.code, 0, "{entry}: stderr={}", out.stderr);
        assert_eq!(out.stderr, "", "{entry}");
        assert!(!f.exists(), "{entry}");
    }
    let f = sp.outside.join("prefix.txt");
    std::fs::write(&f, "x").unwrap();
    let out = sp.run_agent_in(&sp.work, &format!("rm {}", f.display()), &[]);
    assert_eq!(out.code, 0, "prefix: stderr={}", out.stderr);
    assert_eq!(out.stderr, "");
    assert!(!f.exists());
    sp.assert_no_trash();
}

#[test]
fn non_utf8_filename_matches_zsh() {
    let r = Space::new("raw-rush");
    let z = Space::new("raw-zsh");
    let mut bad = r.outside.as_os_str().as_bytes().to_vec();
    bad.extend_from_slice(b"/bad-\xff\xfe");
    let mut bad_z = z.outside.as_os_str().as_bytes().to_vec();
    bad_z.extend_from_slice(b"/bad-\xff\xfe");

    let run = |program: &str, dir: &Path, home: &Path, arg: &[u8]| -> common::Out {
        let mut c = common::command(program);
        if program == RUSH {
            c.arg0("zsh");
        }
        c.arg("-c")
            .arg("rm -- \"$1\"")
            .arg("_")
            .arg(std::ffi::OsStr::from_bytes(arg))
            .current_dir(dir)
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/zsh")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let o = c.output().unwrap();
        common::Out {
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
            code: common::code_or_signal(o.status),
        }
    };

    let ro = run(RUSH, &r.work, &r.home, &bad);
    let zo = run("/bin/zsh", &z.work, &z.home, &bad_z);
    assert_eq!(ro.code, zo.code);
    assert!(
        !ro.stderr.to_lowercase().contains("trash"),
        "stderr={}",
        ro.stderr
    );
    assert_eq!(norm(&ro.stderr, &r), norm(&zo.stderr, &z));
}

#[test]
fn extended_glob_and_pattern_chars_deny_on_handover_but_allow_in_rush() {
    let sp = Space::new("extglob");
    let lit_hash = sp.work.join("a#1");
    let lit_caret = sp.work.join("x^y");
    std::fs::write(&lit_hash, "h").unwrap();
    std::fs::write(&lit_caret, "c").unwrap();

    // Handed over to zsh (`true && true & wait;`): pattern characters must stay denied (126).
    for cmd in [
        "rm -r ../^zz",
        "rm -rf dir/^keep",
        "rm a#",
        "rm '(a|b)'",
        "rm '!(x)'",
        "rm '@(x)'",
        "rm '<1-9>'",
    ] {
        let out = sp.run_agent_in(&sp.work, &format!("true && true & wait; {cmd}"), &[]);
        assert_eq!(out.code, 126, "{cmd}: stderr={}", out.stderr);
        assert!(
            !out.stderr.to_lowercase().contains("trash"),
            "{cmd}: stderr={}",
            out.stderr
        );
    }

    // Executed by rush directly: literal quoted names with `#` and `^` are checked after
    // expansion and deleted normally.
    let out = sp.run_agent_in(&sp.work, "rm 'a#1' 'x^y'", &[]);
    assert_eq!(out.code, 0, "stderr={}", out.stderr);
    assert_eq!(out.stderr, "");
    assert!(!lit_hash.exists() && !lit_caret.exists());
}

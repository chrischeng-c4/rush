//! The guard and the files that a command reads with `source` or `.` (#245).
//!
//! Nothing here can delete a file: `rm` in PATH is a program of this test that writes
//! its arguments to a log, and the trash is a directory of the test.

mod common;

use common::RUSH;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

struct Place {
    root: PathBuf,
    /// The Git workspace and current directory.
    work: PathBuf,
    /// A file outside of the workspace.
    victim: PathBuf,
}

struct Seen {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    route: String,
    /// The calls of the `rm` in PATH.
    ran: String,
}

const ENTRIES: [&str; 4] = ["sh", "bash", "zsh", "agent"];

impl Place {
    fn new(name: &str) -> Place {
        let root = std::env::temp_dir().join(format!("rush-sourced-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("work/.git")).unwrap();
        let root = root.canonicalize().unwrap();
        let place = Place {
            work: root.join("work"),
            victim: root.join("outside/f"),
            root,
        };
        for dir in ["home", "bin", "outside", "work/sub"] {
            std::fs::create_dir_all(place.root.join(dir)).unwrap();
        }
        let rm = place.root.join("bin/rm");
        std::fs::write(&rm, "#!/bin/sh\necho \"rm $*\" >> \"$RM_LOG\"\n").unwrap();
        std::fs::set_permissions(&rm, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("../outside", place.work.join("link")).unwrap();
        place
    }

    fn write(&self, name: &str, text: &str) {
        let text = text.replace("ROOT", self.root.to_str().unwrap());
        std::fs::write(self.work.join(name), text).unwrap();
    }

    /// Run `script` with a new victim and an empty trash.
    fn run(&self, entry: &str, script: &str) -> Seen {
        let (log, trace) = (self.root.join("rm.log"), self.root.join("trace"));
        let trash = self.root.join("trash");
        let _ = std::fs::remove_file(&log);
        let _ = std::fs::remove_file(&trace);
        let _ = std::fs::remove_dir_all(&trash);
        std::fs::write(&self.victim, "keep").unwrap();
        let script = script.replace("ROOT", self.root.to_str().unwrap());
        let mut c = common::command(RUSH);
        if entry == "agent" {
            let snapshot = self.root.join("snapshot-zsh-1-test.sh");
            std::fs::write(&snapshot, "unalias -a 2>/dev/null || true\n").unwrap();
            let cwd = self.root.join("cwd");
            c.arg("--agent-prefix")
                .arg(common::zsh::invocation(&snapshot, &script, &cwd));
        } else {
            use std::os::unix::process::CommandExt;
            c.arg0(entry).args(["-c", &script]);
        }
        let out = c
            .current_dir(&self.work)
            .env("HOME", self.root.join("home"))
            .env("PATH", self.root.join("bin"))
            .env("SHELL", "/bin/zsh")
            .env("RM_LOG", &log)
            .env("RUSH_AGENT_TRACE", &trace)
            .env("RUSH_TRASH_DIR", &trash)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
        Seen {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            route: read(&trace),
            ran: read(&log),
        }
    }

    /// The victim is in the trash, and no `rm` ran.
    fn trashed(&self, entry: &str, script: &str) {
        let seen = self.run(entry, script);
        let at = format!("{entry}: {script}: {} {}", seen.stderr, seen.route);
        assert_eq!(seen.ran, "", "{at}");
        assert_eq!(seen.code, Some(0), "{at}");
        assert!(!self.victim.exists(), "{at}");
        let kept = std::fs::read_to_string(self.root.join("trash/f"));
        assert_eq!(kept.ok().as_deref(), Some("keep"), "{at}");
        assert!(seen.route.starts_with("rush"), "{at}");
    }

    /// Nothing ran at all.
    fn blocked(&self, entry: &str, script: &str) {
        let seen = self.run(entry, script);
        let at = format!("{entry}: {script}: {} {}", seen.stderr, seen.route);
        assert_eq!(seen.ran, "", "{at}");
        assert_eq!(seen.code, Some(126), "{at}");
        assert_eq!(seen.stdout, "", "{at}");
        assert_eq!(std::fs::read_to_string(&self.victim).unwrap(), "keep");
        assert!(!self.root.join("trash").exists(), "{at}");
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_deletion_in_a_sourced_file_goes_to_the_trash() {
    let p = Place::new("trash");
    p.write("outer.sh", ". ./s.sh\n");
    p.write("twice.sh", ". ./outer.sh\n");
    for text in [
        "rm link/f\n",
        "rm -f ROOT/outside/f\n",
        "d=link/f; rm \"$d\"\n",
        "zap() { rm link/f; }\nzap\n",
        "if true; then rm link/f; fi\n",
    ] {
        p.write("s.sh", text);
        for entry in ENTRIES {
            for script in [
                ". ./s.sh",
                ". ROOT/work/s.sh",
                ". ./outer.sh",
                ". ./twice.sh",
            ] {
                p.trashed(entry, script);
            }
        }
    }
}

#[test]
fn another_shell_does_not_get_a_sourced_deletion() {
    let p = Place::new("blocked");
    p.write("outer.sh", ". ./s.sh\n");
    p.write("here.sh", "rm f\n");
    p.write("go.sh", "cd ROOT/outside\n");
    p.write("sub/s.sh", "rm ../link/f\n");
    p.write("sub/only.sh", "rm ../link/f\n");
    p.write("named.sh", "c=rm; \"$c\" link/f; rm link/f\n");
    for text in [
        "rm link/f\n",
        "d=link/f; rm \"$d\"\n",
        "echo out; rm -f ROOT/outside/f\n",
    ] {
        p.write("s.sh", text);
        for entry in ENTRIES {
            for script in [
                // rush does not run `typeset -i`, so the real shell gets the command
                ". ./s.sh; typeset -i q=1",
                // also when that is known before the file is reached
                "typeset -i q=1; . ./s.sh",
                "typeset -i q=1; . ROOT/work/s.sh",
                "typeset -i q=1; . ./outer.sh",
                "typeset -i q=1; if true; then . ./s.sh; fi",
                "typeset -i q=1; command . ./s.sh",
                "typeset -i q=1; zap() { . ./s.sh; }; zap",
                "typeset -i q=1; eval '. ./s.sh'",
                "typeset -i q=1; . ./named.sh",
                // the file is found from the directory that the command enters
                "cd sub && . ./only.sh",
                "cd sub && cd .. && . ./s.sh",
                // the file has a relative path, and the command is not where it started
                "cd ../outside; . ROOT/work/here.sh; typeset -i q=1",
                ". ./go.sh; . ROOT/work/here.sh; typeset -i q=1",
            ] {
                p.blocked(entry, script);
            }
        }
    }
    let seen = p.run("zsh", "typeset -i q=1; . ./s.sh");
    assert!(seen.stderr.contains("`./s.sh'"), "{}", seen.stderr);
}

#[test]
fn other_sourced_files_run_as_before() {
    let p = Place::new("other");
    p.write("env.sh", "export A=one\n");
    p.write("odd.sh", "typeset -i n=4; echo $n\n");
    p.write("inside.sh", "rm sub/x\n");
    p.write("sub/near.sh", "rm x\n");
    p.write("sub/env.sh", "B=two\n");
    for entry in ENTRIES {
        for (script, stdout, ran, route) in [
            (". ./env.sh && echo $A", "one\n", "", "rush"),
            (". ./odd.sh", "4\n", "", ""),
            (". ./inside.sh", "", "rm sub/x\n", "rush"),
            (". ./inside.sh; typeset -i q=1", "", "rm sub/x\n", ""),
            ("cd sub && . ./near.sh", "", "rm x\n", ""),
            ("cd sub && . ./env.sh && echo $B", "two\n", "", ""),
            ("f=./env.sh; . \"$f\"; echo $A", "one\n", "", ""),
        ] {
            let seen = p.run(entry, script);
            let at = format!("{entry}: {script}: {} {}", seen.stderr, seen.route);
            assert_eq!(seen.code, Some(0), "{at}");
            assert_eq!(seen.stdout, stdout, "{at}");
            assert_eq!(seen.ran, ran, "{at}");
            assert_eq!(seen.route.starts_with("rush"), route == "rush", "{at}");
        }
    }
}

/// Claude Code reads its snapshot before each command. The functions of the user in it
/// do not run, so what they delete does not stop every command that rush hands over.
#[test]
fn the_functions_of_a_snapshot_stop_nothing() {
    let p = Place::new("snapshot");
    let dir = p.root.join("shell-snapshots");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        dir.join("snapshot-bash-1-test.sh"),
        "zap() { rm -rf \"$1\"; }\n",
    )
    .unwrap();
    for entry in ["bash", "zsh"] {
        let script =
            "source ROOT/shell-snapshots/snapshot-bash-1-test.sh && typeset -i q=1 && echo ok";
        let seen = p.run(entry, script);
        assert_eq!(seen.stdout, "ok\n", "{entry}: {}", seen.stderr);
    }
}

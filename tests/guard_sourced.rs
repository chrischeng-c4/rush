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

    /// Issue #330: non-protected deletion runs directly via `rm` stand-in exactly once, no trash.
    fn trashed(&self, entry: &str, script: &str) {
        let seen = self.run(entry, script);
        let at = format!("{entry}: {script}: {} {}", seen.stderr, seen.route);
        assert_eq!(seen.code, Some(0), "{at}");
        assert!(!seen.stderr.contains("trash"), "{at}");
        assert!(!self.root.join("trash").exists(), "{at}");
        assert_eq!(seen.ran.lines().count(), 1, "{at}: ran={:?}", seen.ran);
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

    /// Strictly check both outcomes: denied (nothing ran, victim kept) or allowed direct
    /// (ran exactly once, no trash). Never skips assertions based on route.
    fn safe(&self, entry: &str, script: &str) {
        let seen = self.run(entry, script);
        let at = format!("{entry}: {script}: {} {}", seen.stderr, seen.route);
        assert!(!seen.stderr.contains("trash"), "{at}");
        assert!(!self.root.join("trash").exists(), "{at}");
        if seen.code == Some(126) {
            assert_eq!(seen.ran, "", "{at}");
            assert_eq!(
                std::fs::read_to_string(&self.victim).unwrap(),
                "keep",
                "{at}"
            );
        } else {
            assert_eq!(seen.code, Some(0), "{at}");
            assert_eq!(seen.ran.lines().count(), 1, "{at}: ran={:?}", seen.ran);
        }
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
    p.write("sub/s.sh", "d=../link/f; rm \"$d\"\n");
    p.write("sub/only.sh", "d=../link/f; rm \"$d\"\n");
    p.write("named.sh", "c=rm; \"$c\" link/f; rm link/f\n");
    for text in [
        "rm ../home/.Trash/f\n",
        "d=link/f; rm \"$d\"\n",
        "echo out; rm -f \"$HOME/.Trash/f\"\n",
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
    p.write("tidy.sh", "tidy() { rm build/x; }\n");
    for entry in ENTRIES {
        for (script, stdout, ran, route) in [
            (". ./env.sh && echo $A", "one\n", "", "rush"),
            (". ./odd.sh", "4\n", "", ""),
            (". ./inside.sh", "", "rm sub/x\n", "rush"),
            (". ./inside.sh; typeset -i q=1", "", "rm sub/x\n", ""),
            ("cd sub && . ./near.sh", "", "rm x\n", ""),
            ("cd sub && . ./env.sh && echo $B", "two\n", "", ""),
            ("f=./env.sh; . \"$f\"; echo $A", "one\n", "", ""),
            ("a=(1 2); . ./inside.sh", "", "rm sub/x\n", ""),
            ("a=(1 2); . ./env.sh; echo $A", "one\n", "", ""),
            ("a=(1 2); . ./tidy.sh; echo .", ".\n", "", ""),
            // the usual way to find the directory of a script
            (
                "D=\"$(cd \"${0%/*}/\" 2>/dev/null && pwd)\"; rm sub/x; typeset -i q=1",
                "",
                "rm sub/x\n",
                "",
            ),
            ("a=(1 2) # don't cd\n. ./tidy.sh; echo ok", "ok\n", "", ""),
            // a function that stays where the file was read
            ("cd sub && . ../tidy.sh && echo ok", "ok\n", "", ""),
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

/// Each of these gives the file to the current shell, whatever stands around it.
#[test]
fn every_form_of_source_is_seen() {
    let p = Place::new("forms");
    p.write("s.sh", "d=link/f; rm \"$d\"\n");
    p.write("sub/only.sh", "d=../link/f; rm \"$d\"\n");
    p.write("arr.sh", "a=(1 2)\n. ./s.sh\n");
    p.write("comment.sh", "# it's for CI\na=(1 2)\n. ./s.sh\n");
    for script in [
        // rush cannot parse some of these for some of the shells
        "[[ -f ./s.sh ]] && . ./s.sh",
        "[[ -f ./s.sh ]] && . './s.sh'",
        "a=(1 2); . ./s.sh",
        "a=(1 2); if true; then source ./s.sh; fi",
        "a=(1 2); cd sub && . ./only.sh",
        ". ./s.sh; : <(echo a)",
        ". ./arr.sh",
        "eval 'a=(1 2); . ./s.sh'",
        "time . ./s.sh",
        "time source ./s.sh",
        "time { . ./s.sh; }",
        "noglob . ./s.sh",
        "typeset -i q=1; command -p . ./s.sh",
        "typeset -i q=1; builtin -- . ./s.sh",
        "typeset -i q=1; ( . ./s.sh )",
        "typeset -i q=1; x=$(. ./s.sh)",
        "typeset -i q=1; for x in $(cd sub && . ./only.sh); do :; done",
        "typeset -i q=1; echo ${x:-$(. ./s.sh)}",
        "typeset -i q=1; eval 'cd sub'; . ./only.sh",
        "( . ./s.sh )",
        "x=$(. ./s.sh)",
        "typeset -i q=1; eval 'x=$(. ./s.sh)'",
        "typeset -i q=1; eval \"eval '. ./s.sh'\"",
        "typeset -i q=1; x=$(cd sub && y=$(. ./only.sh))",
        "typeset -i q=1; time X=1 . ./s.sh",
        // only the text can be searched
        "a=(1 2); eval '. ./s.sh'",
        "a=(1 2); x=\"$(. ./s.sh)\"",
        "a=(1 2); x=\"$(. \"./s.sh\")\"",
        "a=(1 2); x=\"`. ./s.sh`\"",
        "a=(1 2); . \\\n ./s.sh",
        "a=(1 2) # C:\\dir\\\n. ./s.sh",
        "a=(1 2); [[ x == (#i)X ]] ; . ./s.sh",
        "# don't\na=(1 2)\n. ./s.sh",
        "a=(1 2) # it's\n. ./s.sh",
        ". ./comment.sh",
        "a=(1 2); : <<E\nit's\nE\n. ./s.sh",
    ] {
        for entry in ENTRIES {
            if script.starts_with("typeset") {
                p.blocked(entry, script);
            } else {
                p.safe(entry, script);
            }
        }
    }
    // Claude Code with bash: the command is in `eval`
    std::fs::create_dir(p.root.join("shell-snapshots")).unwrap();
    std::fs::write(p.root.join("shell-snapshots/snapshot-bash-1-a.sh"), "").unwrap();
    for script in [". ./s.sh", "x=$(. ./s.sh)", "a=(1 2); . ./s.sh"] {
        let script = format!(
            "source ROOT/shell-snapshots/snapshot-bash-1-a.sh 2>/dev/null || true && eval '{script}' < /dev/null && pwd -P >| ROOT/cwd"
        );
        p.safe("bash", &script);
    }
}

#[test]
fn the_directory_of_a_sourced_deletion_is_not_guessed() {
    let p = Place::new("directory");
    p.write("s.sh", "d=ROOT/outside/f; rm -f \"$d\"\n");
    // called after the command has gone somewhere else
    p.write("lib.sh", "zap() { rm f; }\n");
    p.write("outer.sh", ". ./lib.sh; cd ../outside; zap\n");
    p.write("first.sh", ". ./lib.sh\n");
    p.write("moves.sh", "builtin cd ../outside; rm f\n");
    for dir in ["a", "b", "c", "d"] {
        std::fs::create_dir(p.work.join(dir)).unwrap();
    }
    p.write("d/last.sh", "d=../link/f; rm \"$d\"\n");
    for entry in ENTRIES {
        for script in [
            ". ./lib.sh; cd ../outside; zap; typeset -i q=1",
            ". ./first.sh; cd ../outside; zap; typeset -i q=1",
            ". ./outer.sh; typeset -i q=1",
            "go() { cd ../outside; zap; }; . ./lib.sh; go; typeset -i q=1",
            ". ./moves.sh; typeset -i q=1",
            "builtin cd ../outside; rm f; typeset -i q=1",
            "x=$(cd ../outside && rm f); typeset -i q=1",
            "a=(1 2); go() { cd ../outside; zap; }; . ./lib.sh; go",
            "/bin/mkdir -p new && cd new && . ../s.sh",
            "cd a; cd ..; cd b; cd ..; cd c; cd ..; cd d; . ./last.sh",
        ] {
            let _ = std::fs::remove_dir(p.work.join("new"));
            p.safe(entry, script);
        }
    }
}

#[test]
fn a_deep_or_wide_set_of_files_is_judged_in_time() {
    let p = Place::new("many");
    for k in 1..12 {
        p.write(&format!("n{k}.sh"), &format!(". ./n{}.sh\n", k + 1));
    }
    p.write("n12.sh", "d=link/f; rm \"$d\"\n");
    // the files do not run each other, but the text says that they could
    for k in 1..9 {
        let next = format!(". ./w{}.sh\n", k + 1).repeat(20);
        p.write(&format!("w{k}.sh"), &format!("if false; then\n{next}fi\n"));
    }
    p.write("w9.sh", "A=1\n");
    let all: String = (0..10).map(|k| format!(". ./m{k}.sh\n")).collect();
    for k in 0..10 {
        p.write(&format!("m{k}.sh"), &format!("if false; then\n{all}fi\n"));
    }
    for entry in ENTRIES {
        p.safe(entry, ". ./n1.sh");
    }
    for script in [". ./w1.sh; echo done", ". ./m0.sh; echo done"] {
        // a child of its own, so that a test that never ends can be stopped
        let mut c = common::command(RUSH);
        use std::os::unix::process::CommandExt;
        let mut child = c
            .arg0("bash")
            .args(["-c", script])
            .current_dir(&p.work)
            .env("HOME", p.root.join("home"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if start.elapsed().as_secs() > 60 {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("{script}: no end after 60 seconds");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(0), "{script}");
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
        // and it does not make the directory of what follows unknown
        p.write("inside.sh", "rm sub/x\n");
        let script = "source ROOT/shell-snapshots/snapshot-bash-1-test.sh && typeset -i q=1 && eval '. ROOT/work/inside.sh'";
        let seen = p.run(entry, script);
        assert_eq!(seen.ran, "rm sub/x\n", "{entry}: {}", seen.stderr);
    }
}

/// A query that a file holds is read before the run also next to a `source`.
#[test]
fn a_query_file_next_to_a_source_is_still_read() {
    let p = Place::new("query");
    p.write("env.sh", "A=1\n");
    p.write(
        "del.graphql",
        "mutation { deleteIssue(input: {issueId: \"x\"}) { clientMutationId } }\n",
    );
    for entry in ENTRIES {
        p.blocked(
            entry,
            "x=$(. ./env.sh; gh api graphql -F query=@del.graphql); typeset -i q=1",
        );
    }
}

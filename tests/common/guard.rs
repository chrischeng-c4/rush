//! Runs commands that the guard must deny, or must leave alone, through each entry.
//!
//! No command can destroy anything: the dangerous programs are stand-ins that only write
//! a log, and every target is in a temporary directory.

use super::{zsh, Fixture, Sandbox, RUSH};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

pub const ENTRIES: [&str; 4] = ["agent", "zsh", "bash", "sh"];
const LIMIT: Duration = Duration::from_secs(30);

/// A [`Sandbox`] with each of the ways into rush that the guard is on.
pub struct Env {
    pub fx: Fixture,
    pub sb: Sandbox,
}

pub struct Seen {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Env {
    pub fn new(name: &str) -> Env {
        let fx = Fixture::new(name);
        let sb = Sandbox::new(&fx.dir);
        std::fs::create_dir_all(fx.dir.join("shell-snapshots")).unwrap();
        std::fs::write(
            fx.dir.join("shell-snapshots/snapshot-zsh-1-r.sh"),
            format!("export PATH='{}'\n", sb.stand_ins.path()),
        )
        .unwrap();
        std::fs::write(sb.work.join("s.sh"), "sudo true\n").unwrap();
        Env { fx, sb }
    }

    /// Run in a process group of its own. A command that does not end is stopped with
    /// all that it started: the shell alone would leave its loop or its children behind.
    pub fn output(mut c: Command) -> Seen {
        let child = c
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let group = child.id() as libc::pid_t;
        let (ended, wait) = std::sync::mpsc::channel::<()>();
        let watch = std::thread::spawn(move || {
            let late = wait.recv_timeout(LIMIT) == Err(RecvTimeoutError::Timeout);
            if late {
                unsafe { libc::kill(-group, libc::SIGKILL) };
            }
            late
        });
        let o = child.wait_with_output().unwrap();
        drop(ended);
        assert!(!watch.join().unwrap(), "not finished in {LIMIT:?}: {c:?}");
        Seen {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    pub fn run(&self, entry: &str, script: &str) -> Seen {
        let mut c = self.sb.command(RUSH);
        if entry == "agent" {
            let snapshot = self.fx.dir.join("shell-snapshots/snapshot-zsh-1-r.sh");
            c.arg("--agent-prefix").arg(zsh::invocation(
                &snapshot,
                script,
                &self.fx.dir.join("cwd-out"),
            ));
        } else {
            c.arg0(entry).args(["-c", script]);
        }
        c.env("SHELL", "/bin/zsh");
        Env::output(c)
    }

    /// Every way into rush denies each of the commands, and no stand-in runs.
    pub fn denied(&self, scripts: &[&str]) {
        let mut bad = Vec::new();
        for script in scripts {
            for entry in ENTRIES {
                let seen = self.run(entry, script);
                let ran = self.sb.stand_ins.log();
                let _ = std::fs::remove_file(self.sb.stand_ins.dir().join("ran.log"));
                if seen.code != Some(126)
                    || !seen.stderr.starts_with("rush: guard: not run: ")
                    || !ran.is_empty()
                {
                    bad.push(format!(
                        "{entry}: {script}: {:?} {:?} ran {ran:?}",
                        seen.code, seen.stderr
                    ));
                }
            }
        }
        assert!(bad.is_empty(), "not denied:\n{}", bad.join("\n"));
        self.sb.assert_victim_kept();
    }

    /// The command has the result that it has in zsh.
    pub fn as_zsh(&self, scripts: &[&str]) {
        if !zsh::have_zsh() {
            return;
        }
        for script in scripts {
            let mut c = self.sb.command(zsh::ZSH);
            c.args(["-fc", script]);
            let want = Env::output(c);
            for entry in ["agent", "zsh"] {
                let seen = self.run(entry, script);
                assert_eq!(
                    (seen.code, &seen.stdout),
                    (want.code, &want.stdout),
                    "{entry}: {script}: {}",
                    seen.stderr
                );
            }
        }
    }
}

/// Each of the commands runs, and the stand-ins log what follows it.
pub fn runs(env: &Env, entries: &[&str], scripts: &[(&str, &str)]) {
    let mut bad = Vec::new();
    for (script, want) in scripts {
        for entry in entries {
            let seen = env.run(entry, script);
            let log = env.sb.stand_ins.log();
            let _ = std::fs::remove_file(env.sb.stand_ins.dir().join("ran.log"));
            if seen.code != Some(0) || log != *want {
                bad.push(format!(
                    "{entry}: {script}: {:?} {:?} ran {log:?}",
                    seen.code, seen.stderr
                ));
            }
        }
    }
    assert!(bad.is_empty(), "not as wanted:\n{}", bad.join("\n"));
}

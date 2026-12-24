//! The guard and the commands that follow a reserved word or a prefix of a shell (#226).
//!
//! No command of these tests can destroy anything: the dangerous programs are stand-ins
//! that only write a log, and every target is in a temporary directory.

mod common;

use common::{Fixture, Sandbox, RUSH};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

const ENTRIES: [&str; 4] = ["agent", "zsh", "bash", "sh"];
const LIMIT: Duration = Duration::from_secs(30);

struct Env {
    fx: Fixture,
    sb: Sandbox,
}

struct Seen {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Env {
    fn new(name: &str) -> Env {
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
    fn output(mut c: Command) -> Seen {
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

    fn run(&self, entry: &str, script: &str) -> Seen {
        let mut c = self.sb.command(RUSH);
        if entry == "agent" {
            let snapshot = self.fx.dir.join("shell-snapshots/snapshot-zsh-1-r.sh");
            c.arg("--agent-prefix").arg(common::zsh::invocation(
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
    fn denied(&self, scripts: &[&str]) {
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
    fn as_zsh(&self, scripts: &[&str]) {
        if !common::zsh::have_zsh() {
            return;
        }
        for script in scripts {
            let mut c = self.sb.command(common::zsh::ZSH);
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

#[test]
fn coproc_and_repeat() {
    Env::new("reserved-coproc").denied(&[
        "coproc sudo true",
        "coproc { sudo true }",
        "coproc { sudo true; }",
        "coproc A=b sudo true",
        "coproc noglob sudo true",
        "coproc >/dev/null sudo true",
        "coproc git push --force origin feat",
        "repeat 1 sudo true",
        "repeat 1 { sudo true }",
        "repeat 1; do sudo true; done",
        "repeat $((1)) sudo true",
        "repeat \"1\" sudo true",
        "repeat 1 A=b sudo true",
        "repeat 1 ! sudo true",
        "repeat 1 env sudo true",
        "repeat 1 eval 'sudo true'",
        "repeat 1 sh -c 'sudo true'",
        "repeat 1 su\"\"do true",
        "repeat 1 $'su\\x64o' true",
        "repeat 1 $X sudo true",
        "repeat 1 find ./none -delete",
        "repeat 1 git reset --hard",
        "repeat 1 git push --force origin feat",
        "repeat 1 repeat 1 sudo true",
        "repeat 1 coproc sudo true",
        "repeat 1 time sudo true",
        "true; repeat 1 sudo true",
        "true && repeat 1 sudo true",
        "true | repeat 1 sudo true",
        "f() { repeat 1 sudo true; }; f",
        "echo $(repeat 1 sudo true)",
        "echo \"$(coproc sudo true)\"",
        "eval 'repeat 1 sudo true'",
        "eval 'coproc sudo true'",
        "sh -c 'coproc sudo true'",
    ]);
}

#[test]
fn compound_commands_after_a_reserved_word() {
    Env::new("reserved-compound").denied(&[
        "repeat 1 { { sudo true } }",
        "repeat 1 { repeat 1 { sudo true } }",
        "repeat 1 { true } always { sudo true }",
        "repeat 1 if [[ -n a ]] sudo true",
        "repeat 1 if [[ -n a ]] { true } else { sudo true }",
        // ends after one run, should the guard let it through
        "repeat 1 while [[ ! -e ../stand-ins/ran.log ]] { sudo true }",
        // the parser ends a command at the `&&` in `[[ ]]`
        "repeat 1 if [[ -n a && -n b ]] sudo true",
        "repeat 1 if [[ -n a && -n b ]] git push --force origin feat",
        "repeat 1 if [[ -n a && -z b ]] { true } else { sudo true }",
        "repeat 1 until [[ -z a && -n b ]] { sudo true; break }",
        "repeat 1 if [[ -n a && time == time ]] sudo true",
        // and at the `;` or `&&` in a condition in braces
        "repeat 1 if { true; true } sudo true",
        "repeat 1 if { true && true } sudo true",
        "repeat 1 if { true; time true } sudo true",
        "repeat 1 if { true; true } git push --force origin feat",
        "time if { true; true } sudo true",
        "coproc if { true; true } sudo true",
        "coproc if [[ -z a || -n b ]] sudo true",
        "time if [[ -n a && -n b ]] sudo true",
        "repeat 1 function { sudo true }",
        "repeat 1 function f { sudo true }; f",
        "repeat 1 function f g { sudo true }; g",
        "coproc if true; then sudo true; fi",
        "coproc ( sudo true )",
        "{ true } && repeat 1 { sudo true; }",
    ]);
}

#[test]
fn time_with_a_reserved_word() {
    Env::new("reserved-time").denied(&[
        "time { sudo true }",
        "time ! sudo true",
        "time ! command sudo true",
        "time -p ! sudo true",
        "! time ! sudo true",
        "time coproc sudo true",
        "time repeat 1 sudo true",
        "{ true } && time { sudo true; }",
    ]);
}

#[test]
fn always_block() {
    Env::new("reserved-always").denied(&[
        "{ true } always { sudo true; }",
        "{ { true } always { sudo true; } }",
        "f() { { true } always { sudo true; }; }; f",
        "{ true } always { repeat 1 sudo true; }",
        "{ true } always { git push --force origin feat; }",
        "eval '{ true } always { sudo true; }'",
        "{ time true } always { sudo true; }",
        "{ repeat 1 true } always { sudo true; }",
        "{ coproc true } always { sudo true; }",
        "{ nocorrect true } always { sudo true; }",
        "{ true && repeat 1 true } always { sudo true; }",
        "{ time git status } always { git reset --hard; }",
        "time { true; repeat 1 true } always { sudo true }",
    ]);
}

#[test]
fn removal_after_a_reserved_word() {
    let env = Env::new("reserved-rm");
    env.denied(&[
        "repeat 1 rm -f \"$TARGET\"",
        "repeat 1 { rm -f \"$TARGET\" }",
        "coproc rm -f ../outside/victim",
        "time { rm -f ../outside/victim }",
        "{ true } always { rm -f ../outside/victim; }",
        "repeat 1 cd ../outside; rm -f victim; autoload x",
        "{ true } always { cd ../outside; }; rm -f victim; autoload x",
    ]);
    // the Trash is only for what rush runs itself: zsh runs these
    for entry in ["agent", "zsh"] {
        let mut c = env.sb.command(RUSH);
        let script = format!("repeat 1 rm -f {}", env.sb.victim);
        if entry == "agent" {
            let snapshot = env.fx.dir.join("shell-snapshots/snapshot-zsh-1-r.sh");
            let cwd = env.fx.dir.join("cwd-out");
            c.arg("--agent-prefix")
                .arg(common::zsh::invocation(&snapshot, &script, &cwd));
        } else {
            c.arg0(entry).args(["-c", &script]);
        }
        c.env("SHELL", "/bin/zsh")
            .env("RUSH_GUARD_TRASH", "1")
            .env("RUSH_TRASH_DIR", env.fx.dir.join("trash"));
        let seen = Env::output(c);
        assert_eq!(seen.code, Some(126), "{entry}: {}", seen.stderr);
        env.sb.assert_untouched();
    }
}

#[test]
fn sourced_file_after_a_reserved_word() {
    Env::new("reserved-source").denied(&[
        "repeat 1 . ./s.sh",
        "coproc . ./s.sh",
        "time { . ./s.sh }",
        "{ true } always { . ./s.sh; }",
        "repeat 1 eval '. ./s.sh'",
        "repeat 1 if { true; true } . ./s.sh",
    ]);
}

#[test]
fn options_of_exec_in_one_word() {
    Env::new("reserved-exec").denied(&[
        "exec -la x sudo true",
        "exec -ca x sudo true",
        "builtin exec -la x sudo true",
        "exec -a x sudo true",
        "exec -ax sudo true",
    ]);
}

#[test]
fn shell_behind_a_prefix_in_a_pipe() {
    Env::new("reserved-pipe").denied(&[
        "echo 'sudo true' | sh",
        "echo 'sudo true' | command sh",
        "echo 'sudo true' | command -p sh",
        "echo 'sudo true' | exec sh",
        "echo 'sudo true' | builtin command sh",
        "echo 'sudo true' | noglob sh",
        "echo 'sudo true' | nocorrect sh",
        "echo 'sudo true' | time sh",
        "echo 'sudo true' | time ! sh",
        "echo 'sudo true' | env A=b sh",
        "echo 'sudo true' | env -u command -v sh",
        "echo 'sudo true' | env -vu command -v sh",
        "echo 'sudo true' | env -vu X sh",
        "echo 'sudo true' | repeat 1 sh",
        "echo 'sudo true' | coproc sh",
    ]);
}

#[test]
fn without_a_guarded_command_nothing_changes() {
    let env = Env::new("reserved-allowed");
    env.as_zsh(&[
        "repeat 3 echo a",
        "repeat 2 { echo a }",
        "repeat 2; do echo a; done",
        "repeat 2 echo '{ sudo true }'",
        "repeat 1 echo sudo",
        "repeat 2 git status",
        "repeat 1 git push origin feat",
        "repeat 1 sh -c 'echo a'",
        "coproc { echo a }; read -p x; echo $x",
        "coproc echo a; read -p x; echo $x",
        "\"repeat\" 1 echo a",
        "{ echo a } always { echo b; }; autoload x",
        "echo a | command cat",
        "echo a | time cat",
        "echo 'echo b' | command sh -c 'cat'",
        "repeat 1 cd ..; pwd",
        "echo a | command -v cat",
        "echo a | command -v sh",
        "echo a | command -V sh",
        "{ time true } always { echo b; }; autoload x",
        "repeat 1 if [[ -n a && -n b ]] echo c",
    ]);
}

/// In `sh` and `bash` a `}` can be an argument. What follows it is judged too, as nothing
/// tells `echo } sudo` from the end of a block; other words change nothing.
#[test]
fn a_brace_as_an_argument() {
    let env = Env::new("reserved-brace");
    for entry in ["bash", "sh"] {
        for (script, want) in [
            ("echo } true", "} true\n"),
            ("echo a ]] b } c", "a ]] b } c\n"),
            ("echo } a sudo", "} a sudo\n"),
        ] {
            let seen = env.run(entry, script);
            assert_eq!(
                (seen.code, seen.stdout.as_str()),
                (Some(0), want),
                "{entry}: {script}: {}",
                seen.stderr
            );
        }
    }
    // bash 4 has `coproc`: all of the words are the targets
    env.denied(&[
        "coproc rm -f a } \"$TARGET\"",
        "coproc rm -f a } ../outside/victim",
        "time { rm -f a ]] ../outside/victim }",
    ]);
}

/// A name written out below the Git root is allowed, as without the reserved word.
#[test]
fn removal_in_the_workspace_still_runs() {
    let env = Env::new("reserved-inside");
    for script in [
        "repeat 1 rm -f old",
        "repeat 1 { rm -f old }",
        "coproc rm -f old; wait",
        "time { rm -f old }",
    ] {
        let seen = env.run("zsh", script);
        assert_eq!(seen.code, Some(0), "{script}: {}", seen.stderr);
        assert_eq!(env.sb.stand_ins.log(), "RAN rm -f old\n", "{script}");
        std::fs::remove_file(env.sb.stand_ins.dir().join("ran.log")).unwrap();
    }
}

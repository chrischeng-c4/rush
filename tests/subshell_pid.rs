//! Issue 273: `$$` is the process id of the outermost shell, in a subshell too.
//!
//! A signal goes only to the shell that a test started, by its own process id: never to a
//! group, `0` or `-1`.

mod common;

use common::zsh::{have_zsh, invocation, Env, ZSH};
use common::RUSH;
use std::fs::File;
use std::os::unix::fs::symlink;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};

/// How a command reaches rush, and the shell that it is compared with.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// `rush --agent-prefix` with the invocation of Claude Code.
    Agent,
    /// A link with the name of the shell.
    Shim(&'static str),
    /// `rush -c`, compared with bash.
    Own,
}

const SHIMS: [Mode; 3] = [Mode::Shim("zsh"), Mode::Shim("bash"), Mode::Shim("sh")];
const MODES: [Mode; 5] = [Mode::Agent, SHIMS[0], SHIMS[1], SHIMS[2], Mode::Own];

#[derive(PartialEq, Debug)]
struct Seen {
    stdout: String,
    stderr: String,
    /// The status, or the number of the signal as a negative number.
    code: i32,
}

struct Shells {
    env: Env,
    dir: PathBuf,
    runs: AtomicUsize,
}

impl Shells {
    fn new(name: &str) -> Option<Shells> {
        if !have_zsh() {
            return None;
        }
        let env = Env::new(name, "");
        let dir = env.fx.dir.join("shims");
        std::fs::create_dir_all(&dir).unwrap();
        for shell in ["sh", "bash", "zsh"] {
            symlink(RUSH, dir.join(shell)).unwrap();
        }
        Some(Shells {
            env,
            dir,
            runs: AtomicUsize::new(0),
        })
    }

    /// Run `script` in a new folder. In the output `<shell>` is the process id of the shell,
    /// and `<parent>` is the one of the test. `native`: rush must run the script itself.
    fn run(&self, mode: Mode, by_rush: bool, script: &str, native: bool) -> Seen {
        let base = self
            .dir
            .join(self.runs.fetch_add(1, Ordering::Relaxed).to_string());
        let work = base.join("w");
        let temp = base.join("tmp");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&temp).unwrap();
        let (program, script) = match (mode, by_rush) {
            (Mode::Agent, _) => (
                PathBuf::from(if by_rush { RUSH } else { ZSH }),
                invocation(&self.env.snapshot, script, &base.join("cwd")),
            ),
            (Mode::Shim(shell), true) => (self.dir.join(shell), script.to_string()),
            (Mode::Shim(shell), false) => (PathBuf::from("/bin").join(shell), script.to_string()),
            (Mode::Own, true) => (RUSH.into(), script.to_string()),
            (Mode::Own, false) => ("/bin/bash".into(), script.to_string()),
        };
        let agent = mode == Mode::Agent && by_rush;
        let [out, err, trace] = ["out", "err", "trace"].map(|f| base.join(f));
        let mut cmd = common::command(program);
        cmd.args([if agent { "--agent-prefix" } else { "-c" }, &script])
            .current_dir(&work)
            .env("HOME", &work)
            .env("TMPDIR", &temp)
            .env("RUSH_TRASH_DIR", base.join("trash"))
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("RUSH_AGENT_TRACE", &trace)
            .stdin(Stdio::null())
            // files, not pipes: a process that stays in the background would hold a pipe open
            .stdout(File::create(&out).unwrap())
            .stderr(File::create(&err).unwrap());
        unsafe {
            // what runs the tests may ignore a signal
            cmd.pre_exec(|| {
                for signal in [libc::SIGHUP, libc::SIGTERM, libc::SIGUSR1] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                // a script that hangs ends by itself
                libc::alarm(60);
                Ok(())
            });
        }
        let mut child = cmd.spawn().unwrap();
        let status = child.wait().unwrap();
        // `rush -c` has no trace: there is no other shell to give the script to
        if by_rush && native && mode != Mode::Own {
            let route = std::fs::read_to_string(&trace).unwrap_or_default();
            assert!(
                route.starts_with("rush"),
                "{mode:?} {script:.200}: {route:?}"
            );
        }
        let text = |p| {
            String::from_utf8_lossy(&std::fs::read(p).unwrap())
                .split_inclusive(|c: char| !c.is_ascii_digit())
                .map(|part| {
                    let digits = part.trim_end_matches(|c: char| !c.is_ascii_digit());
                    let rest = &part[digits.len()..];
                    match digits.parse::<u32>() {
                        Ok(n) if n == child.id() => format!("<shell>{rest}"),
                        Ok(n) if n == std::process::id() => format!("<parent>{rest}"),
                        _ => part.to_string(),
                    }
                })
                .collect::<String>()
        };
        Seen {
            stdout: text(&out),
            stderr: text(&err),
            code: common::code_or_signal(status),
        }
    }

    /// The result of the shell itself. The bash of macOS crashes in about 1 of 1000 runs of
    /// a trap that comes while it waits, so such a run is made again. A crash of rush is a result.
    fn original(&self, mode: Mode, script: &str) -> Seen {
        let mut seen = self.run(mode, false, script, false);
        for _ in 0..2 {
            if seen.code == -libc::SIGSEGV {
                seen = self.run(mode, false, script, false);
            }
        }
        seen
    }

    /// The output is `want`, from the shell itself and from rush.
    fn check(&self, modes: &[Mode], cases: &[(&str, &str)], native: bool) {
        let mut bad = Vec::new();
        for &mode in modes {
            for (script, want) in cases {
                let shell = self.original(mode, script);
                assert_eq!(shell.stdout, *want, "{mode:?} {script:.200}: {shell:?}");
                let mut rush = self.run(mode, true, script, native);
                if mode != Mode::Agent && !shell.stderr.is_empty() {
                    // bash and sh name the shell and the line in a message
                    rush.stderr.clone_from(&shell.stderr);
                }
                if rush != shell {
                    bad.push(format!(
                        "{mode:?} {script:.200}\n  want {shell:?}\n  got  {rush:?}"
                    ));
                }
            }
        }
        assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
    }
}

/// Every place that runs in a process of its own.
#[test]
fn the_pid_is_the_one_of_the_outermost_shell() {
    let Some(shells) = Shells::new("subshell-pid") else {
        return;
    };
    shells.check(
        &MODES,
        &[
            ("echo $$; (echo $$)", "<shell>\n<shell>\n"),
            ("(echo $$; true); true", "<shell>\n"),
            ("echo $(echo $$)", "<shell>\n"),
            // more than one command, so that rush needs a process
            ("echo $(echo $$; true) `true; echo $$`", "<shell> <shell>\n"),
            ("x=$(true; echo $$); echo $x", "<shell>\n"),
            // the first, a middle and the last stage
            ("{ echo $$; true; } | cat", "<shell>\n"),
            ("true | { echo $$; true; } | cat", "<shell>\n"),
            ("true | { echo $$; true; }", "<shell>\n"),
            ("true | echo $$", "<shell>\n"),
            (
                "for i in 1 2; do echo $i $$; done | cat",
                "1 <shell>\n2 <shell>\n",
            ),
            ("echo $$ & wait", "<shell>\n"),
            ("(echo $$; true) & wait", "<shell>\n"),
            ("{ (echo $$; true) | cat; } & wait", "<shell>\n"),
            // one in another
            (
                "(echo $$; (echo $$; (echo $$; echo $(true; echo $$)); true); true); echo $$",
                "<shell>\n<shell>\n<shell>\n<shell>\n<shell>\n",
            ),
            // the other ways to write it
            (
                "(echo ${$} \"$$\" $(($$ + 0)) ${x:-$$}; true)",
                "<shell> <shell> <shell> <shell>\n",
            ),
            ("(cat <<X\n$$\nX\ntrue)", "<shell>\n"),
            (
                "(test $$ = $(sh -c 'echo $PPID') || echo other; true); true",
                "other\n",
            ),
        ],
        true,
    );
    // the agent mode gives these to zsh
    let cases = [
        ("(trap 'echo in $$' EXIT; true); true", "in <shell>\n"),
        ("f() { echo $$; }; (f; true); f | cat", "<shell>\n<shell>\n"),
        ("(eval 'echo $$'; true); true", "<shell>\n"),
    ];
    shells.check(&[Mode::Agent, Mode::Own], &cases, false);
    shells.check(&SHIMS, &cases, false);
}

/// A shell that a subshell starts is another shell, and `$PPID` there is the subshell.
#[test]
fn another_shell_has_its_own_pid() {
    let Some(shells) = Shells::new("subshell-pid-other") else {
        return;
    };
    shells.check(
        &MODES,
        &[
            (
                "(test $(sh -c 'echo $$') = $$ || echo other; true); true",
                "other\n",
            ),
            (
                "(sh -c 'test $PPID = '$$ || echo other; true); true",
                "other\n",
            ),
            ("sh -c 'test $PPID = '$$ && echo same; true", "same\n"),
        ],
        true,
    );
}

/// What gives the ids of the parent and of the subshell itself. rush has none of them, so
/// the original shell runs the call.
#[test]
fn the_other_parameters_with_a_pid() {
    let Some(shells) = Shells::new("subshell-pid-params") else {
        return;
    };
    shells.check(
        &MODES[..4],
        &[(
            "echo $PPID; (echo $PPID; true); echo $(true; echo $PPID); { echo $PPID; } | cat",
            "<parent>\n<parent>\n<parent>\n<parent>\n",
        )],
        false,
    );
    shells.check(
        &MODES[..2],
        &[(
            "zmodload zsh/system; echo $sysparams[pid] $sysparams[ppid]\n\
             (test $sysparams[pid] = $$ || echo other; true); true",
            "<shell> <parent>\nother\n",
        )],
        false,
    );
    // bash 3.2 of macOS does not have it, a later one does
    let script = "test \"$BASHPID\" = $$ && echo same; (test \"$BASHPID\" = $$ && echo same; true)";
    let bash = shells.original(Mode::Shim("bash"), script);
    let rush = shells.run(Mode::Shim("bash"), true, script, false);
    assert_eq!(bash, rush);
}

/// The usual way to name a temporary file.
#[test]
fn a_file_with_the_pid_in_its_name_is_the_same_in_a_subshell() {
    let Some(shells) = Shells::new("subshell-pid-file") else {
        return;
    };
    shells.check(
        &MODES,
        &[
            (
                "echo a > f.$$; (cat f.$$; echo b >> f.$$); cat f.$$; ls",
                "a\na\nb\nf.<shell>\n",
            ),
            (
                "(echo a > f.$$; true); { cat f.$$; true; } | cat; echo $(cat f.$$; true); ls",
                "a\na\nf.<shell>\n",
            ),
            (
                "(echo a > f.$$; true) & wait; cat f.$$; ls",
                "a\nf.<shell>\n",
            ),
        ],
        true,
    );
}

/// The signal goes to the outermost shell, not to the subshell that sends it.
#[test]
fn kill_in_a_subshell_reaches_the_outermost_shell() {
    let Some(shells) = Shells::new("subshell-pid-kill") else {
        return;
    };
    for signal in ["HUP", "TERM"] {
        let script = |s: &str| s.replace("KILL", &format!("kill -{signal} $$"));
        let scripts = [
            "(KILL; true); echo after",
            "( (KILL; true); true); echo after",
            "x=$(KILL; true); echo after",
            "{ KILL; true; } | cat; echo after",
            "true | { KILL; true; } | cat; echo after",
            "{ KILL; true; } & wait; echo after",
        ]
        .map(script);
        let cases: Vec<(&str, &str)> = scripts.iter().map(|s| (s.as_str(), "")).collect();
        shells.check(&MODES, &cases, true);
    }
    // the trap of the outermost shell runs, and the subshell goes on
    let cases = [
        (
            "trap 'echo got' USR1; (kill -USR1 $$; echo in); echo after $?",
            "in\ngot\nafter 0\n",
        ),
        (
            "trap 'echo got' USR1; x=$(kill -USR1 $$; echo in); echo $x after",
            "got\nin after\n",
        ),
        (
            "trap 'echo got' USR1; { kill -USR1 $$; true; } | cat; echo after",
            "got\nafter\n",
        ),
        (
            "trap 'echo got' USR1; { kill -USR1 $$; true; } & wait; echo after",
            "got\nafter\n",
        ),
    ];
    shells.check(&SHIMS, &cases, true);
    // the agent mode gives the trap to zsh
    shells.check(&[Mode::Agent, Mode::Own], &cases, false);
    shells.check(
        &MODES[..2],
        &[(
            "trap 'echo bye' EXIT; (kill -HUP $$; true); echo after",
            "bye\n",
        )],
        true,
    );
}

/// A trap does not start again inside itself. bash and sh run it once more when it is over.
/// zsh does so only when the trap itself sends the signal, not a process that it started.
#[test]
fn a_signal_during_its_own_trap_does_not_nest() {
    let Some(shells) = Shells::new("subshell-pid-nest") else {
        return;
    };
    let script = |send: &str| {
        format!(
            "n=0; trap 'n=$((n+1)); echo t$n; test $n -lt 2 && {send}; echo e$n' TERM\n\
             kill -TERM $$; echo a; echo b"
        )
    };
    let (once, twice) = ("t1\ne1\na\nb\n", "t1\ne1\nt2\ne2\na\nb\n");
    let direct = script("kill -TERM $$");
    let sub = script("(kill -TERM $$; true)");
    let pipe = script("kill -TERM $$ | cat");
    let other = script("sh -c \"kill -TERM $$\"");
    shells.check(&SHIMS, &[(&direct, twice)], true);
    shells.check(&[Mode::Agent, Mode::Own], &[(&direct, twice)], false);
    let in_a_process = [&sub, &pipe, &other];
    shells.check(&[SHIMS[0]], &in_a_process.map(|s| (s.as_str(), once)), true);
    shells.check(
        &[Mode::Agent],
        &in_a_process.map(|s| (s.as_str(), once)),
        false,
    );
    let bash = [SHIMS[1], SHIMS[2], Mode::Own];
    shells.check(&bash, &in_a_process.map(|s| (s.as_str(), twice)), true);
    // each trap sends the signal of the other
    shells.check(
        &[SHIMS[0]],
        &[(
            "trap 'echo t; (kill -USR1 $$; true); echo e' TERM\n\
             trap 'echo u; (kill -TERM $$; true)' USR1; kill -TERM $$; echo after",
            "t\nu\ne\nafter\n",
        )],
        true,
    );
    // it always sends the signal again: bash and sh end, and so does rush
    for mode in bash {
        for send in ["kill -TERM $$", "(kill -TERM $$; true)"] {
            let script = format!("trap 'echo t; {send}' TERM; kill -TERM $$; echo after");
            let [shell, rush] = [
                shells.original(mode, &script),
                shells.run(mode, true, &script, true),
            ];
            for seen in [shell, rush] {
                assert_eq!(seen.code, 0, "{mode:?} {script}: {seen:.300?}");
                assert!(
                    seen.stdout.contains("after\n"),
                    "{mode:?} {script}: {seen:.300?}"
                );
            }
        }
    }
}

/// What the trap changes while it runs counts for the signal that comes meanwhile.
#[test]
fn a_trap_that_changes_itself_loses_no_signal() {
    let Some(shells) = Shells::new("subshell-pid-change") else {
        return;
    };
    // "first the slow end, the second time at once": `{}` sends the signal
    let change = |send: &str| {
        format!(
            "trap 'echo t; trap \"echo u\" TERM; {send}; echo z' TERM\n\
             kill -TERM $$; echo a; kill -TERM $$; echo b"
        )
    };
    let [direct, sub] = ["kill -TERM $$", "(kill -TERM $$; true)"].map(change);
    let later = "t\nz\nu\na\nu\nb\n";
    let bash = [SHIMS[1], SHIMS[2], Mode::Own];
    shells.check(&SHIMS, &[(&direct, later)], true);
    shells.check(&bash, &[(&sub, later)], true);
    let zsh = [(sub.as_str(), "t\nu\nz\na\nu\nb\n")];
    shells.check(&[SHIMS[0]], &zsh, true);
    shells.check(&[Mode::Agent], &zsh, false);

    // the trap is gone when the signal has its effect
    let removed = "trap 'echo t; kill -TERM $$; trap - TERM; echo z' TERM; kill -TERM $$; echo a";
    let ignored =
        "trap 'echo t; kill -TERM $$; trap \"\" TERM; echo z' TERM; kill -TERM $$; echo a";
    shells.check(&SHIMS, &[(removed, "t\nz\n"), (ignored, "t\nz\na\n")], true);
    let removed = removed.replace("kill -TERM $$; trap", "(kill -TERM $$; true); trap");
    shells.check(&bash, &[(&removed, "t\nz\n")], true);
    shells.check(&[SHIMS[0]], &[(&removed, "t\nz\na\n")], true);

    // the same with a hangup, which ends zsh by its `EXIT` trap: no command runs before that
    let hangup = "trap 'echo bye' EXIT\n\
                  trap 'echo h; kill -HUP $$; trap - HUP; echo z' HUP; kill -HUP $$; echo a";
    shells.check(&MODES[..2], &[(hangup, "h\nz\nbye\n")], true);

    // the trap ends the function in which the signal came
    let end = "n=0; trap 'n=$((n+1)); echo t$n; test $n -lt 2 && kill -TERM $$; return 1' TERM\n\
               f() { kill -TERM $$; echo in; }; f; echo a; echo b";
    shells.check(&SHIMS, &[(end, "t1\nt2\na\nb\n")], false);
    shells.check(&[Mode::Own], &[(end, "t1\nt2\na\nb\n")], true);

    // a signal that waits is not one of the subshell
    let script =
        "n=0; trap 'n=$((n+1)); test $n -lt 9 && kill -TERM $$; true' TERM; kill -TERM $$\n\
                  (trap 'echo sub' TERM; echo in; true); echo a";
    for mode in [SHIMS[0], SHIMS[1], SHIMS[2], Mode::Own] {
        let seen = shells.run(mode, true, script, false);
        assert_eq!((&*seen.stdout, seen.code), ("in\na\n", 0), "{mode:?}");
    }
}

/// A long here-document is in a file for a moment. Its name must not come from `$$`: two
/// processes with the same `$$` can make one at the same time.
#[test]
fn long_here_documents_of_subshells_do_not_share_a_file() {
    let Some(shells) = Shells::new("subshell-pid-here") else {
        return;
    };
    let text = "0123456789abcde\n".repeat(1000);
    // the names that the outermost shell would take
    let taken = format!(
        "for i in 1 2 3; do echo x > $TMPDIR/rush-here-$$-$i; done\n\
         (wc -c <<X\n{text}X\ntrue)\ncat $TMPDIR/rush-here-$$-1"
    );
    let stage = format!("(cat; cat <<X\n{text}X\n)");
    let many = format!(
        "for i in 1 2 3 4 5; do\ntrue | {}\ndone | wc -c",
        [stage.as_str(); 6].join(" | ")
    );
    let size = text.len();
    let cases = [
        (taken, format!("{size:8}\nx\n")),
        (many, format!("{:8}\n", size * 6 * 5)),
    ];
    let cases: Vec<(&str, &str)> = cases.iter().map(|(s, w)| (&**s, &**w)).collect();
    shells.check(&MODES, &cases, true);
}

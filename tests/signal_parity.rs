//! Issue 274: background jobs, `wait`, `EXIT` traps and the other signal cases, each
//! compared with the shell that rush stands for.
//!
//! No `pre_exec` (issue 319). A signal goes only to a process that a test started.

mod common;

use common::zsh::{have_zsh, invocation, Env, ZSH};
use common::RUSH;
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Agent,
    Shim(&'static str),
    /// `rush -c`, compared with bash.
    Own,
}

const ALL: [Mode; 5] = [
    Mode::Agent,
    Mode::Shim("zsh"),
    Mode::Shim("bash"),
    Mode::Shim("sh"),
    Mode::Own,
];
/// The modes with the rules of bash and sh.
const POSIX: [Mode; 3] = [Mode::Shim("bash"), Mode::Shim("sh"), Mode::Own];
const ZSH_MODES: [Mode; 2] = [Mode::Agent, Mode::Shim("zsh")];

#[derive(PartialEq, Debug)]
struct Seen {
    stdout: String,
    /// The status, or the number of the signal as a negative number.
    code: i32,
}

/// What runs the tests may ignore a signal, and a child would inherit that (issue 323).
/// This changes the test process, which wants the default actions anyway.
fn default_signals() {
    for signal in [
        libc::SIGHUP,
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGTERM,
        libc::SIGUSR1,
        libc::SIGUSR2,
        libc::SIGALRM,
    ] {
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
}

fn wait(child: &mut Child, what: &str) -> ExitStatus {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{what}: it did not end");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Kills what a run has left, also when the test fails. The group is the one of the shell
/// that the test started.
struct Group(i32);

impl Drop for Group {
    fn drop(&mut self) {
        unsafe { libc::killpg(self.0, libc::SIGKILL) };
    }
}

/// The result of the shell that rush stands for. A SIGKILL that the script does not send
/// is one of the shell itself (issue 208): only then, and only this run, is made again.
fn of_shell(script: &str, mut run: impl FnMut() -> Seen) -> Seen {
    let sends = [
        "kill -9",
        "kill -KILL",
        "kill -s KILL",
        "kill -s 9",
        "SIGKILL",
    ];
    if sends.iter().any(|kill| script.contains(kill)) {
        return run();
    }
    let killed = |seen: &Seen| (seen.code == -libc::SIGKILL).then_some(libc::SIGKILL);
    let seen = common::again_after_crash(script, run, killed);
    assert!(
        killed(&seen).is_none(),
        "{script:?}: SIGKILL ended the shell itself three times"
    );
    seen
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
        default_signals();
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

    fn argv(&self, mode: Mode, by_rush: bool, script: &str) -> Vec<String> {
        let text = |p: PathBuf| p.to_str().unwrap().to_string();
        match mode {
            Mode::Agent => {
                let script = invocation(&self.env.snapshot, script, &self.dir.join("cwd"));
                if by_rush {
                    vec![RUSH.into(), "--agent-prefix".into(), script]
                } else {
                    vec![ZSH.into(), "-c".into(), script]
                }
            }
            Mode::Own => {
                let program = if by_rush { RUSH } else { "/bin/bash" };
                vec![program.into(), "-c".into(), script.into()]
            }
            Mode::Shim(shell) => {
                let program = if by_rush {
                    text(self.dir.join(shell))
                } else {
                    format!("/bin/{shell}")
                };
                vec![program, "-c".into(), script.into()]
            }
        }
    }

    /// `ignored`: the signal is ignored when the shell starts.
    fn command(
        &self,
        mode: Mode,
        by_rush: bool,
        script: &str,
        ignored: Option<&str>,
    ) -> (Command, PathBuf, PathBuf) {
        let n = self.runs.fetch_add(1, Ordering::Relaxed);
        let [out, trace] = ["out", "trace"].map(|end| self.dir.join(format!("{n}.{end}")));
        let mut argv = self.argv(mode, by_rush, script);
        if let Some(signal) = ignored {
            let wrapper = format!("trap '' {signal}; exec \"$0\" \"$@\"");
            let start = ["/bin/sh".to_string(), "-c".to_string(), wrapper];
            argv.splice(0..0, start);
        }
        let mut cmd = common::command(&argv[0]);
        cmd.args(&argv[1..])
            .current_dir(&self.env.fx.dir)
            .env("HOME", &self.env.fx.dir)
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("RUSH_AGENT_TRACE", &trace)
            .stdin(Stdio::null())
            // a file and no pipe: a background job would hold a pipe open
            .stdout(File::create(&out).unwrap())
            .stderr(Stdio::null());
        (cmd, out, trace)
    }

    /// The result, the time that it took and the trace of rush.
    fn run(
        &self,
        mode: Mode,
        by_rush: bool,
        script: &str,
        ignored: Option<&str>,
    ) -> (Seen, Duration, String) {
        let (mut cmd, out, trace) = self.command(mode, by_rush, script, ignored);
        let start = Instant::now();
        let what = format!("{mode:?} rush={by_rush} {script}");
        let mut child = cmd.process_group(0).spawn().unwrap();
        let _group = Group(child.id() as i32);
        let status = wait(&mut child, &what);
        let time = start.elapsed();
        let seen = Seen {
            stdout: String::from_utf8_lossy(&std::fs::read(out).unwrap()).into_owned(),
            code: common::code_or_signal(status),
        };
        (
            seen,
            time,
            std::fs::read_to_string(trace).unwrap_or_default(),
        )
    }

    /// Standard output and status are those of the shell. `by_rush`: and rush runs the
    /// script itself.
    fn check(
        &self,
        modes: &[Mode],
        scripts: &[&str],
        ignored: Option<&str>,
        by_rush: bool,
        bad: &mut Vec<String>,
    ) {
        for &mode in modes {
            for script in scripts {
                let want = of_shell(script, || self.run(mode, false, script, ignored).0);
                let (got, _, route) = self.run(mode, true, script, ignored);
                let ours = !by_rush || mode == Mode::Own || route.starts_with("rush");
                if want != got || !ours {
                    bad.push(format!(
                        "{mode:?} ignored={ignored:?} {script:?}\n  want {want:?}\n  got  {got:?} {route:?}"
                    ));
                }
            }
        }
    }

    fn compare(&self, modes: &[Mode], scripts: &[&str]) {
        let mut bad = Vec::new();
        self.check(modes, scripts, None, true, &mut bad);
        report(bad);
    }
}

fn report(bad: Vec<String>) {
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn a_background_job_ignores_int_and_quit() {
    let Some(shells) = Shells::new("sig-background") else {
        return;
    };
    let scripts = [
        "sh -c 'kill -INT $$; echo ignored' & wait $!; echo $?",
        "sh -c 'kill -QUIT $$; echo ignored' & wait $!; echo $?",
        "{ sh -c 'kill -INT $$; echo ignored'; } & wait $!; echo $?",
        "( sh -c 'kill -INT $$; echo ignored' ) & wait $!; echo $?",
        "sh -c 'kill -INT $$; echo ignored' | cat & wait $!; echo $?",
        "f() { sh -c 'kill -QUIT $$; echo ignored'; }; f & wait $!; echo $?",
        "{ sh -c 'kill -INT $$; echo ignored' | cat; echo $?; } & wait",
        "x=$(sh -c 'kill -INT $$; echo ignored' & wait); echo \"$x $?\"",
        "sh -c 'trap \"echo T\" INT; kill -INT $$; echo after' & wait $!; echo $?",
        "{ trap 'echo T' INT; sh -c 'kill -INT $PPID'; echo after; } & wait $!; echo $?",
        "{ trap - INT; sh -c 'kill -INT $$; echo ignored'; echo $?; } & wait $!",
        "{ ( sh -c 'kill -INT $$; echo ignored' ); echo $?; } & wait",
        "{ x=$(sh -c 'kill -QUIT $$; echo ignored'); echo $x $?; } & wait",
        "sh -c 'kill -INT $$; echo no'; echo $?",
        "{ sh -c 'kill -QUIT $$; echo alive'; echo next; } | cat & wait",
        "f() { sh -c 'kill -QUIT $$; echo alive'; }; f | cat & wait",
    ];
    shells.compare(&ALL, &scripts);
    // rush gives this one to zsh in the agent mode
    let mut bad = Vec::new();
    let both = ["true && sh -c 'kill -INT $$; echo ignored' & wait $!; echo $?"];
    shells.check(&ALL, &both, None, false, &mut bad);
    report(bad);
}

/// A background job of 5 seconds, and a signal to the shell after 0.3 seconds.
fn waiting(signal: &str, rest: &str) -> String {
    format!(
        "trap 'echo t $?' {signal}; sleep 30 >/dev/null 2>&1 & a=$!; \
         (sleep 0.3; kill -{signal} $$) & {rest}; echo $?; kill $a"
    )
}

#[test]
fn wait_returns_when_a_trapped_signal_arrives() {
    let Some(shells) = Shells::new("sig-wait") else {
        return;
    };
    let mut bad = Vec::new();
    let mut scripts = Vec::new();
    for signal in ["TERM", "INT", "HUP", "USR1"] {
        for form in ["wait $a", "wait", "wait $a $!"] {
            scripts.push(waiting(signal, form));
        }
    }
    scripts.push(waiting("TERM", "wait $a && echo y"));
    scripts.push(format!("set -e; {}", waiting("TERM", "wait")));
    let list: Vec<&str> = scripts.iter().map(String::as_str).collect();
    shells.check(&POSIX, &list, None, true, &mut bad);
    for mode in ALL {
        let (seen, time, _) = shells.run(mode, true, &waiting("TERM", "wait"), None);
        if time > Duration::from_secs(20) {
            bad.push(format!("{mode:?}: wait took {time:?}: {seen:?}"));
        }
    }
    report(bad);
}

/// Jobs that each say when they end (one written as `-0.2` says nothing), then `TERM` after
/// one second from a process that is no job of the shell, as when an agent sends it, and
/// `HUP` half a second later with `twice`.
fn signalled(jobs: &[&str], twice: bool, rest: &str) -> String {
    let jobs: String = jobs
        .iter()
        .map(|time| match time.strip_prefix('-') {
            Some(time) => format!("(sleep {time}) & "),
            None => format!("(sleep {time}; echo {time}) & "),
        })
        .collect();
    let second = if twice {
        "sleep 0.5; kill -HUP $1; "
    } else {
        ""
    };
    format!(
        "trap 'echo T $?' TERM; trap 'echo H $?' HUP; {jobs}\
         sh -c '(sleep 1; kill -TERM $1; {second}) >/dev/null 2>&1 &' x $$; {rest}"
    )
}

/// zsh waits for one job after the other. A signal ends the wait for one job only, and the
/// status is that of the last job that it waited for.
#[test]
fn a_wait_for_all_jobs_goes_on_after_a_signal_in_zsh() {
    let Some(shells) = Shells::new("sig-wait-all") else {
        return;
    };
    let all = "wait; echo st $?";
    let scripts = [
        signalled(&["5"], false, all),
        signalled(&["3", "5"], false, all),
        // the first job is the one that stops being waited for
        signalled(&["5", "3"], false, all),
        signalled(&["3", "4", "5"], false, all),
        // a job that is over does not count
        signalled(&["5", "0.1"], false, all),
        // two that are over, around one that runs; the second says nothing, as the order
        // of two lines so close together is not fixed
        signalled(&["0.1", "5", "-0.2"], false, all),
        // one that ends after the signal does
        signalled(&["5", "2.5"], false, all),
        signalled(&["5"], true, all),
        signalled(&["3", "5"], true, all),
        signalled(&["3", "4", "5"], true, all),
        signalled(&["5", "3"], false, "wait; echo st $?; wait; echo again $?"),
        signalled(&["5", "4"], false, "wait $!; echo st $?"),
        format!("set -e; {}", signalled(&["5"], false, all)),
        format!("set -e; {}", signalled(&["3", "4"], false, all)),
    ];
    let list: Vec<&str> = scripts.iter().map(String::as_str).collect();
    let mut bad = Vec::new();
    shells.check(&ZSH_MODES, &list, None, true, &mut bad);
    report(bad);
}

/// The words after `--`, `-` or the first one that is no option are no options of `set`.
#[test]
fn set_with_words_that_look_like_monitor_stays_in_rush() {
    let Some(shells) = Shells::new("sig-set") else {
        return;
    };
    shells.compare(
        &ALL,
        &[
            "set -- -name x; echo $# $1 $2",
            "set -- -items; echo $1",
            "set -- -m --x; echo $1 $2",
            "set a -m; echo $2",
            "set -e -o noglob -- -monitor; echo $1",
            "set -o noglob; set -- monitor; echo $1",
        ],
    );
    // zsh has another rule for `-`
    shells.compare(&POSIX, &["set - -m; echo $1"]);
    // these do turn job control on
    let mut bad = Vec::new();
    for mode in [Mode::Shim("bash"), Mode::Shim("sh")] {
        for script in [
            "set -m; echo a",
            "set -em; echo a",
            "set -o monitor; echo a",
            "set -eo monitor; echo a",
            "set -o pipefail -m; echo a",
            "set -o -e -m; echo a",
            "command set -m; echo a",
        ] {
            let (_, _, route) = shells.run(mode, true, script, None);
            if route.starts_with("rush") {
                bad.push(format!("{mode:?} {script:?}: rush ran it"));
            }
        }
    }
    report(bad);
}

/// The guard lets rush remove a file that only the running script names. Handed to the
/// shell, the same call is denied, so words after `--` must not hand it over.
#[test]
fn set_with_words_after_the_end_of_options_is_not_denied_by_the_guard() {
    let Some(shells) = Shells::new("sig-set-guard") else {
        return;
    };
    let fx = common::Fixture::new("sig-set-guard-box");
    let sandbox = common::Sandbox::new(&fx.dir);
    for shell in ["sh", "bash", "zsh"] {
        let out = sandbox
            .command(shells.dir.join(shell))
            .env("RUSH_TRASH_DIR", fx.dir.join("trash"))
            .arg("-c")
            .arg("set -- -m x; d=$(pwd); : >\"$d/made\"; rm \"$d/made\"; echo $? $1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "0 -m\n",
            "{shell}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        sandbox.assert_victim_kept();
    }
}

#[test]
fn a_trap_runs_before_an_error_ends_the_shell() {
    let Some(shells) = Shells::new("sig-errexit") else {
        return;
    };
    let scripts = [
        "set -e; trap 'echo got' USR1; (kill -USR1 $$; exit 4)",
        "set -e; trap 'echo got' USR1; (kill -USR1 $$; exit 4); echo no",
        "set -e; trap 'echo got' USR1; sh -c 'kill -USR1 $PPID; exit 4'; echo no",
        "set -e; trap 'echo got' USR1; trap 'echo bye' EXIT; (kill -USR1 $$; exit 4)",
        "trap 'echo got' USR1; (kill -USR1 $$; exit 4)",
    ];
    shells.compare(
        &[
            Mode::Shim("zsh"),
            Mode::Shim("bash"),
            Mode::Shim("sh"),
            Mode::Own,
        ],
        &scripts,
    );
}

#[test]
fn the_exit_trap_runs_when_a_signal_ends_the_shell() {
    let Some(shells) = Shells::new("sig-exit-trap") else {
        return;
    };
    let mut scripts: Vec<String> = [
        "HUP", "INT", "TERM", "USR1", "USR2", "ALRM", "PIPE", "XCPU", "VTALRM", "QUIT",
    ]
    .iter()
    .map(|s| format!("trap 'echo bye $?' EXIT; kill -{s} $$; echo after $?"))
    .collect();
    scripts.extend(
        [
            "trap 'echo bye' EXIT; (sleep 0.3; kill -TERM $$) & sleep 3 >/dev/null; echo after",
            "trap 'echo bye; exit 5' EXIT; (sleep 0.3; kill -HUP $$) & sleep 3 >/dev/null",
            "trap 'echo bye' EXIT; (sleep 0.3; kill -TERM $$) & wait; echo after",
            "trap 'echo bye' EXIT; { sleep 0.3; kill -TERM $$; } & while :; do :; done",
            "trap 'echo bye' EXIT; x=$(kill -TERM $$; echo k); echo got $x",
            "trap 'echo bye' EXIT; (kill -TERM $$; true); echo after",
            "trap 'echo bye' EXIT; (sleep 0.2; kill -TERM $$) & sleep 1 | cat; echo after",
            "trap 'echo out' EXIT; (trap 'echo in' EXIT; true); echo mid",
            "trap 'echo bye' EXIT; trap '' TERM; kill -TERM $$; echo a",
            "trap 'echo bye' EXIT; trap '' TERM; trap - TERM; kill -TERM $$; echo a",
            "trap 'echo bye' EXIT; trap 'echo T; trap - TERM; kill -TERM $$' TERM; kill -TERM $$; echo a",
            "trap 'echo bye' EXIT; trap - EXIT; kill -TERM $$; echo a",
        ]
        .map(String::from),
    );
    let list: Vec<&str> = scripts.iter().map(String::as_str).collect();
    shells.compare(&POSIX, &list);
    // zsh runs it for HUP only
    let zsh: Vec<&str> = list
        .iter()
        .copied()
        .filter(|s| !s.contains("kill -PIPE"))
        .collect();
    shells.compare(&[Mode::Shim("zsh")], &zsh);
}

#[test]
fn a_signal_that_was_ignored_at_the_start_stays_ignored() {
    let Some(shells) = Shells::new("sig-ignored") else {
        return;
    };
    let mut bad = Vec::new();
    for signal in ["TERM", "INT", "HUP", "QUIT", "USR1"] {
        let scripts = [
            format!("trap 'echo t' {signal}; kill -{signal} $$; echo $?"),
            format!("trap - {signal}; kill -{signal} $$; echo $?"),
            format!("trap 'echo t' {signal}; sh -c 'kill -{signal} $$; echo alive'; echo $?"),
            format!("trap 'echo bye' EXIT; kill -{signal} $$; echo a"),
        ];
        let list: Vec<&str> = scripts.iter().map(String::as_str).collect();
        shells.check(&POSIX, &list, Some(signal), true, &mut bad);
        shells.check(
            &[Mode::Shim("zsh")],
            &list[..2],
            Some(signal),
            true,
            &mut bad,
        );
    }
    // one that the script itself ignores can be taken back
    let scripts = [
        "trap '' TERM; (trap 'echo t' TERM; sh -c 'kill -TERM $PPID'; echo $?)",
        "trap '' TERM; trap 'echo t' TERM; kill -TERM $$; echo $?",
    ];
    shells.check(&ALL[1..], &scripts, None, true, &mut bad);
    report(bad);
}

#[test]
fn return_outside_a_function_does_not_end_bash_and_sh() {
    let Some(shells) = Shells::new("sig-return") else {
        return;
    };
    let scripts = [
        "trap 'echo t; return 1' TERM; kill -TERM $$; echo a $?",
        "trap 'echo t; return 1; echo x' TERM; kill -TERM $$; echo a $?",
        "false; trap 'return; echo x $?' TERM; kill -TERM $$; echo a $?",
        "return 5; echo $?",
        "set -e; return 3; echo no",
        "(return 3; echo in $?); echo out $?",
        "if true; then return 6; echo y $?; fi",
        "f() { return 4; }; f; echo $?",
        "command return 3; echo a $?",
        "f() { trap 'echo t; return 3' TERM; kill -TERM $$; echo in; }; f; echo a $?",
    ];
    shells.compare(&POSIX, &scripts);
}

/// rush does not have these traps, so the shell itself runs the whole call, once.
#[test]
fn what_rush_does_not_have_goes_to_the_shell() {
    let Some(shells) = Shells::new("sig-deferred") else {
        return;
    };
    let scripts = [
        ": >count; echo x >>count; trap 'echo e $?' ERR; false; echo a; wc -l <count",
        "trap 'echo d' DEBUG; true; echo a",
        "trap 'echo r' RETURN; f() { :; }; f; echo a",
        "f() { trap 'echo e' ERR; false; }; f; echo $?",
        "trap -l; echo $?",
        "kill -l TERM; kill -l 15; kill -l 143; echo $?",
        "set -m; sh -c 'kill -INT $$; echo no' & wait $!; echo $?",
    ];
    let mut bad = Vec::new();
    let modes = [
        Mode::Agent,
        Mode::Shim("zsh"),
        Mode::Shim("bash"),
        Mode::Shim("sh"),
    ];
    shells.check(&modes, &scripts, None, false, &mut bad);
    let own = [
        "trap -l; echo $?",
        "kill -l TERM; kill -l SIGINT; kill -l 15; kill -l 143; kill -l 2; echo $?",
        "kill -l; echo $?",
    ];
    shells.check(&[Mode::Own], &own, None, false, &mut bad);
    report(bad);
}

/// The processes with these ids that still run. A zombie has ended.
fn running(pids: &[i32]) -> Vec<i32> {
    pids.iter()
        .copied()
        .filter(|pid| {
            let out = common::command("/bin/ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .unwrap();
            let stat = String::from_utf8_lossy(&out.stdout);
            !stat.trim().is_empty() && !stat.trim().starts_with('Z')
        })
        .collect()
}

fn still_running_after(pids: &[i32], time: Duration) -> Vec<i32> {
    let end = Instant::now() + time;
    loop {
        let left = running(pids);
        if left.is_empty() || Instant::now() > end {
            return left;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn runs_perl(pid: i32) -> bool {
    let out = common::command("/bin/ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).contains("perl -e")
}

/// An agent ends a command with TERM to its process group: nothing stays. INT to the group,
/// as from Ctrl-C in a terminal, ends the shell, and background jobs stay as with the shell.
#[test]
fn a_cancelled_call_ends() {
    let Some(shells) = Shells::new("sig-cancel") else {
        return;
    };
    let mut bad = Vec::new();
    for mode in ALL {
        // the shell itself first: what rush is compared with
        for (signal, by_rush) in [libc::SIGTERM, libc::SIGINT]
            .into_iter()
            .flat_map(|signal| [(signal, false), (signal, true)])
        {
            let pids_file = shells.env.fx.dir.join("pids");
            let _ = std::fs::remove_file(&pids_file);
            let script = format!(
                "perl -e 'sleep 30' >/dev/null 2>&1 & echo $! >>{f}; perl -e 'sleep 30' >/dev/null 2>&1 & echo $! >>{f}; \
                 echo ready >>{f}; wait",
                f = pids_file.display()
            );
            let (mut cmd, _, _) = shells.command(mode, by_rush, &script, None);
            let mut child = cmd.process_group(0).spawn().unwrap();
            let end = Instant::now() + Duration::from_secs(20);
            let jobs: Vec<i32> = loop {
                let text = std::fs::read_to_string(&pids_file).unwrap_or_default();
                if text.ends_with("ready\n") {
                    break text.lines().filter_map(|l| l.parse().ok()).collect();
                }
                assert!(Instant::now() < end, "{mode:?}: it did not start");
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!(jobs.len(), 2);
            // a job ignores INT only once it is what runs `sleep`
            while !jobs.iter().all(|&pid| runs_perl(pid)) {
                assert!(Instant::now() < end, "{mode:?}: the jobs did not start");
                std::thread::sleep(Duration::from_millis(5));
            }
            // the child is not reaped, so its group is still its own
            assert_eq!(unsafe { libc::kill(-(child.id() as i32), signal) }, 0);
            let status = wait(&mut child, &format!("{mode:?} signal {signal}"));
            // bash 3.2 ends a `wait` that INT stopped with status 129
            if by_rush {
                assert_eq!(common::code_or_signal(status), -signal, "{mode:?}");
            }
            let left = if signal == libc::SIGTERM {
                still_running_after(&jobs, Duration::from_secs(10))
            } else {
                std::thread::sleep(Duration::from_millis(200));
                running(&jobs)
            };
            let expected = if signal == libc::SIGTERM { 0 } else { 2 };
            if left.len() != expected {
                bad.push(format!(
                    "{mode:?} rush={by_rush} signal {signal}: left: {left:?}"
                ));
            }
            // our own background jobs
            for pid in running(&jobs) {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }
    report(bad);
}

/// `-i -c` ignores TERM too, and its subshells and jobs do not.
#[test]
fn a_job_of_an_interactive_command_ends_on_term() {
    default_signals();
    let fx = common::Fixture::new("sig-interactive-c");
    let out = fx.dir.join("out");
    let mut child = common::command(RUSH)
        .args(["-i", "-c"])
        .arg(
            "kill -TERM $$; echo alive; { sleep 3; echo survived; } & p=$!; sleep 0.5; \
             kill $p; wait $p; echo st $?",
        )
        .current_dir(&fx.dir)
        .env("HOME", &fx.dir)
        .env("RUSH_NO_RC", "1")
        .stdin(Stdio::null())
        .stdout(File::create(&out).unwrap())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait(&mut child, "rush -i -c");
    assert_eq!(std::fs::read_to_string(out).unwrap(), "alive\nst 143\n");
}

/// A person's shell ignores TERM, as zsh and bash do. What it starts does not.
#[test]
fn the_interactive_shell_ignores_term() {
    default_signals();
    let fx = common::Fixture::new("sig-interactive");
    let script = "kill -TERM $$\n\
        echo one $?\n\
        (kill -TERM $$; true)\n\
        echo two\n\
        trap 'echo caught' TERM\n\
        kill -TERM $$\n\
        trap - TERM\n\
        kill -TERM $$\n\
        echo three\n\
        trap '' TERM\n\
        trap - TERM\n\
        kill -TERM $$\n\
        sh -c 'kill -TERM $$; echo no'\n\
        echo child $?\n\
        (sh -c 'kill -TERM $$; echo no'; echo sub $?)\n\
        trap 'echo bye' EXIT\n\
        kill -TERM $$\n\
        echo four\n";
    let out = fx.dir.join("out");
    let mut child = common::command(RUSH)
        .arg("-i")
        .current_dir(&fx.dir)
        .env("HOME", &fx.dir)
        .env("RUSH_NO_RC", "1")
        .env("RUSH_HISTFILE", fx.dir.join("history"))
        .stdin(Stdio::piped())
        .stdout(File::create(&out).unwrap())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let status = wait(&mut child, "rush -i");
    let text = std::fs::read_to_string(out).unwrap();
    for line in [
        "one 0",
        "two",
        "caught",
        "three",
        "child 143",
        "sub 143",
        "four",
        "bye",
    ] {
        assert!(text.contains(line), "no {line:?} in {text:?} ({status})");
    }
}

/// A stand-in for a shell: SIGKILL ends its first `killed` runs.
fn stand_in(dir: &std::path::Path, killed: usize) -> Seen {
    let script = "echo >>\"$0\"; [ $(wc -l <\"$0\") -gt $1 ] || kill -9 $$; echo end";
    let out = common::command("/bin/sh")
        .args(["-c", script])
        .arg(dir)
        .arg(killed.to_string())
        .output()
        .unwrap();
    Seen {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        code: common::code_or_signal(out.status),
    }
}

fn runs(file: &std::path::Path) -> usize {
    std::fs::read_to_string(file).unwrap().lines().count()
}

/// Issue 208: what is compared with rush is run again after a SIGKILL, rush never.
#[test]
fn only_the_shell_is_run_again_after_a_kill() {
    let fx = common::Fixture::new("sig-again");
    let [shell, rush, sends] = ["shell", "rush", "sends"].map(|name| fx.dir.join(name));
    let end = |code, stdout: &str| Seen {
        stdout: stdout.into(),
        code,
    };
    // the first run is killed, the second one is compared
    let want = of_shell("x", || stand_in(&shell, 1));
    assert_eq!(want, end(0, "end\n"));
    assert_eq!(runs(&shell), 2);
    // the run of rush is taken as it is, so it does not compare equal
    let got = stand_in(&rush, 1);
    assert_eq!(got, end(-libc::SIGKILL, ""));
    assert_ne!(want, got);
    assert_eq!(runs(&rush), 1);
    // a script that sends the signal itself has it in its result
    let want = of_shell("kill -9 $$", || stand_in(&sends, 1));
    assert_eq!(want, end(-libc::SIGKILL, ""));
    assert_eq!(runs(&sends), 1);
}

#[test]
#[should_panic(expected = "ended the shell itself three times")]
fn a_shell_that_is_killed_three_times_fails() {
    let fx = common::Fixture::new("sig-again-thrice");
    let shell = fx.dir.join("shell");
    of_shell("x", || stand_in(&shell, 3));
}

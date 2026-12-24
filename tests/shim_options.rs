//! Issues #246 and #268: options next to `-c` of the `sh`, `bash` and `zsh` shims.
//!
//! The real shell reads options until the first argument that is not one, and takes that
//! argument as the command. The shim gives a call with an option that it does not support
//! to the real shell, after the guard has checked the command.

mod common;
use common::{Fixture, Out, Sandbox, RUSH};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SHELLS: [&str; 3] = ["sh", "bash", "zsh"];
const LIMIT: Duration = Duration::from_secs(30);

/// Prints the name and the arguments, so a command taken from the wrong place shows.
const SHOW: &str = "printf '<%s>' \"$0\" \"$@\"; false; echo after";

struct Shims {
    fx: Fixture,
    sandbox: Sandbox,
    dir: PathBuf,
}

impl Shims {
    fn new(name: &str) -> Shims {
        let fx = Fixture::new(name);
        let dir = fx.dir.join("shims");
        std::fs::create_dir_all(&dir).unwrap();
        for s in SHELLS {
            symlink(RUSH, dir.join(s)).unwrap();
        }
        let sandbox = Sandbox::new(&fx.dir);
        Shims { fx, sandbox, dir }
    }

    /// The result, and the route of the trace (empty for the real shell).
    fn run(&self, program: &Path, args: &[impl AsRef<OsStr>]) -> (Out, String) {
        self.run_as(program, args, None)
    }

    fn run_as(
        &self,
        program: &Path,
        args: &[impl AsRef<OsStr>],
        login: Option<&Path>,
    ) -> (Out, String) {
        let trace = self.fx.dir.join("trace");
        let _ = std::fs::remove_file(&trace);
        let mut cmd = self.sandbox.command(program);
        cmd.args(args)
            .env("LC_ALL", "C")
            .env("RUSH_AGENT_TRACE", &trace)
            .env_remove("ENV")
            .env_remove("BASH_ENV")
            .env_remove("ZDOTDIR");
        if let Some(login) = login {
            cmd.env("RUSH_LOGIN_SHELL", login);
        }
        let out = finish(cmd);
        let text = std::fs::read_to_string(&trace).unwrap_or_default();
        let route = text.split('\t').next().unwrap_or("").to_string();
        (out, route)
    }

    fn shim(&self, shell: &str, args: &[impl AsRef<OsStr>]) -> (Out, String) {
        self.run(&self.dir.join(shell), args)
    }

    fn assert_same(&self, shell: &str, args: &[impl AsRef<OsStr>], route: &str) {
        let shown: Vec<_> = args.iter().map(|a| a.as_ref()).collect();
        let (real, _) = self.run(&Path::new("/bin").join(shell), args);
        let (shim, took) = self.shim(shell, args);
        assert_eq!(took, route, "route of {shell} {shown:?}");
        assert_eq!(shim.code, real.code, "status of {shell} {shown:?}");
        assert_eq!(shim.stdout, real.stdout, "stdout of {shell} {shown:?}");
        assert_eq!(shim.stderr, real.stderr, "stderr of {shell} {shown:?}");
    }

    /// A command that the guard denies. The path of the stand-in is written out, because
    /// a login shell can put the system directories first in `PATH`.
    fn denied(&self) -> String {
        let sudo = self.sandbox.stand_ins.dir().join("sudo");
        format!("'{}' rm -rf '{}'", sudo.display(), self.sandbox.victim)
    }

    fn assert_blocked(&self, shell: &str, args: &[&str]) {
        self.assert_blocked_as(shell, args, None);
    }

    /// `login` is the program that the shim takes as the real shell.
    fn assert_blocked_as(&self, shell: &str, args: &[&str], login: Option<&Path>) {
        let (o, route) = self.run_as(&self.dir.join(shell), args, login);
        assert_eq!(o.code, 126, "{shell} {args:?}: {}", o.stderr);
        assert_eq!(route, "blocked", "{shell} {args:?}");
        assert!(
            o.stderr.starts_with("rush: guard: not run: "),
            "{}",
            o.stderr
        );
        self.sandbox.assert_untouched();
    }
}

/// Wait for the end, but never longer than `LIMIT`. Then the whole process group ends.
fn finish(mut cmd: Command) -> Out {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let end = Instant::now() + LIMIT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > end {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            panic!("no end after {LIMIT:?}: {cmd:?}");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let o = child.wait_with_output().unwrap();
    Out {
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        code: common::code_or_signal(o.status),
    }
}

#[test]
fn unsupported_options_after_c_go_to_the_real_shell() {
    let s = Shims::new("246-options");
    for shell in SHELLS {
        for options in [
            &["-c", "-e"][..],
            &["-ce"],
            &["-c", "-l", "-e"],
            &["-c", "-e", "-u"],
            &["-c", "-e", "-c"],
            &["-c", "-e", "--"],
            &["-c", "-e", "-"],
            &["-c", "+e"],
            &["-c", "+"],
            &["-c", "-o", "errexit"],
            &["-c", "+o", "errexit"],
            &["-c", "-uo", "errexit"],
            &["-c", "-O", "extglob"],
            &["-c", "-e-"],
            &["-c", "-Z"],
            &["-c", "--no-such-option"],
        ] {
            let mut args = options.to_vec();
            args.extend([SHOW, "name", "-e", "two words"]);
            s.assert_same(shell, &args, shell);
        }
        // no command at all
        s.assert_same(shell, &["-c", "-e"], shell);
        s.assert_same(shell, &["-c", "-e", "-o"], shell);
    }
}

#[test]
fn an_option_that_is_not_utf8_goes_to_the_real_shell() {
    let s = Shims::new("246-bytes");
    let args: Vec<OsString> = [&b"-c"[..], b"-\xe9", b"echo hi"]
        .iter()
        .map(|b| OsStr::from_bytes(b).to_os_string())
        .collect();
    for shell in SHELLS {
        s.assert_same(shell, &args, shell);
    }
}

#[test]
fn supported_forms_stay_in_rush() {
    let s = Shims::new("246-supported");
    for shell in SHELLS {
        for options in [
            &["-c"][..],
            &["-lc"],
            &["-c", "-l"],
            &["-c", "--"],
            &["-c", "-l", "--"],
            &["-c", "-"],
            &["-c", "-l", "-"],
        ] {
            let mut args = options.to_vec();
            args.extend([
                "printf '<%s>' $1 $2 $3 $4",
                "name",
                "-e",
                "+e",
                "--",
                "word",
            ]);
            s.assert_same(shell, &args, "rush");
        }
    }
}

#[test]
fn the_command_runs_once() {
    let s = Shims::new("246-once");
    for shell in SHELLS {
        let log = s.sandbox.work.join(format!("log-{shell}"));
        let command = format!("echo ran >> '{}'", log.display());
        let (o, _) = s.shim(shell, &["-c", "-e", &command]);
        assert_eq!(o.code, 0, "{shell}: {}", o.stderr);
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "ran\n", "{shell}");
    }
}

#[test]
fn the_guard_checks_the_command_before_the_real_shell_gets_it() {
    let s = Shims::new("246-guard");
    let victim = s.sandbox.victim.clone();
    std::fs::write(
        s.sandbox.work.join("bad.sh"),
        format!("sudo rm -rf '{victim}'\n"),
    )
    .unwrap();
    let commands = [
        // denied
        format!("sudo rm -rf '{victim}'"),
        // rush cannot parse it
        format!("sudo rm -rf '{victim}' && ("),
        // the target is known only when it runs
        "rm -rf \"$TARGET\"".to_string(),
        // the command is known only when it runs
        format!("eval \"$X\" # rm -rf '{victim}'"),
        // in a file that it reads
        ". ./bad.sh".to_string(),
    ];
    for shell in SHELLS {
        for command in &commands {
            s.assert_blocked(shell, &["-c", "-e", command]);
        }
    }
}

#[test]
fn the_guard_finds_the_command_behind_every_form_of_options() {
    let s = Shims::new("246-guard-forms");
    let command = s.denied();
    for shell in SHELLS {
        for options in [
            &["-c", "-l", "-e"][..],
            &["-c", "-e", "-u"],
            &["-c", "-e", "--"],
            &["-c", "-e", "-"],
            &["-c", "+e"],
            &["-c", "+"],
            &["-c", "-"],
            &["-c", "-o", "errexit"],
            &["-c", "+o", "errexit"],
            &["-c", "-uo", "errexit"],
            &["-c", "-e", "-o", "errexit", "-u"],
        ] {
            let mut args = options.to_vec();
            args.push(&command);
            s.assert_blocked(shell, &args);
        }
    }
    for shell in ["sh", "bash"] {
        for options in [
            &["-c", "-O", "extglob"][..],
            &["-c", "-eO", "extglob"],
            &["-c", "-oo", "errexit", "nounset"],
            &["-c", "-oO", "errexit", "extglob", "-u"],
        ] {
            let mut args = options.to_vec();
            args.push(&command);
            s.assert_blocked(shell, &args);
        }
    }
    // zsh: the name of the option can be in the same argument, `-O` takes no argument, and
    // `-b` and a `-` at the end of an argument end the options
    let dashed = format!("-x; {command}");
    for args in [
        &["-c", "-oerrexit", &command][..],
        &["-c", "-O", &command],
        &["-c", "--no-rcs", &command],
        &["-c", "-b", &dashed],
        &["-c", "-e-", &dashed],
    ] {
        s.assert_blocked("zsh", args);
    }
}

/// An option that rush reads in another way than the real shell must not move the place
/// where the guard stops to a point before the command.
#[test]
fn the_guard_finds_the_command_when_an_option_can_be_read_in_two_ways() {
    let s = Shims::new("246-guard-two-ways");
    let command = s.denied();
    for first in [
        "-oevallineno",
        "-obsdecho",
        "+ofunctionargzero",
        "-oerrexit",
    ] {
        s.assert_blocked("zsh", &["-c", first, "-o", "errexit", &command]);
    }
    // the `sh` of the system can be zsh
    let sh = s.fx.dir.join("other/sh");
    std::fs::create_dir_all(sh.parent().unwrap()).unwrap();
    symlink("/bin/zsh", &sh).unwrap();
    for args in [
        &["-c", "-oerrexit", "-o", "errexit", &command][..],
        &["-c", "-O", "-o", "errexit", &command],
        &["-c", "-oevallineno", "-o", "errexit", "-u", &command],
    ] {
        s.assert_blocked_as("sh", args, Some(&sh));
    }
}

#[test]
fn the_guard_does_not_check_the_arguments_of_the_command() {
    let s = Shims::new("246-guard-args");
    let text = format!("sudo rm -rf '{}'", s.sandbox.victim);
    for shell in SHELLS {
        for options in [&["-c", "-e"][..], &["-c", "-o", "errexit"]] {
            let mut args = options.to_vec();
            args.extend(["printf %s \"$1\"", "name", &text]);
            s.assert_same(shell, &args, shell);
        }
    }
    s.sandbox.assert_untouched();
}

/// Options before `-c`, or in the same argument.
const BEFORE: &[&[&str]] = &[
    &["-ec"],
    &["-ce"],
    &["-e", "-c"],
    &["-l", "-e", "-c"],
    &["-e", "-l", "-c"],
    &["-lec"],
    &["-e", "-u", "-c"],
    &["-euc"],
    &["-ec", "-u"],
    &["-ec", "--"],
    &["-ec", "-o", "errexit", "--"],
    &["-e", "-c", "-"],
    &["-o", "pipefail", "-c"],
    &["-eo", "pipefail", "-c"],
    &["-ceo", "pipefail"],
    &["-euo", "pipefail", "-c"],
    &["-o", "errexit", "-o", "nounset", "-c"],
    &["-o", "errexit", "-c", "-o", "nounset"],
    &["+x", "-c"],
    &["+xc"],
    &["+c"],
    &["-e", "+c"],
    &["-l", "+c"],
    &["+o", "errexit", "-c"],
    &["+", "-c"],
    &["-s", "-c"],
    &["-b", "-c"],
    &["-O", "extglob", "-c"],
    &["+O", "extglob", "-c"],
    &["--norc", "-c"],
    &["-norc", "-c"],
    &["--noprofile", "--norc", "-ec"],
    &["--posix", "-c"],
    &["--login", "-c"],
    &["--rcfile", "rc", "-c"],
    &["--rcfile", "--", "-c"],
    &["--rcfile", "-", "-c"],
    &["--rcfile", "--", "-c", "--"],
    &["-rcfile", "rc", "-c"],
    &["--init-file", "rc", "-c"],
    &["-init-file", "rc", "-c"],
    &["-f", "-c"],
    &["-fc"],
    &["--no-rcs", "-c"],
    &["+-no-rcs", "-c"],
    &["-oerrexit", "-c"],
    &["--emulate", "sh", "-c"],
    &["--emulate", "--", "-c"],
    &["+-emulate", "sh", "-c"],
];

#[test]
fn options_before_c_go_to_the_real_shell() {
    let s = Shims::new("268-options");
    for shell in SHELLS {
        for options in BEFORE {
            let mut args = options.to_vec();
            args.extend([SHOW, "name", "-e", "two words"]);
            s.assert_same(shell, &args, shell);
        }
        // no command at all
        s.assert_same(shell, &["-ec"], shell);
        s.assert_same(shell, &["-e", "-c"], shell);
        s.assert_same(shell, &["-o", "errexit", "-c"], shell);
    }
}

#[test]
fn the_guard_finds_the_command_when_options_are_before_c() {
    let s = Shims::new("268-guard-forms");
    let command = s.denied();
    for shell in SHELLS {
        for options in BEFORE {
            let mut args = options.to_vec();
            args.push(&command);
            s.assert_blocked(shell, &args);
            args.extend(["name", "word"]);
            s.assert_blocked(shell, &args);
        }
    }
    // an argument with a space at the end is an option of zsh
    s.assert_blocked("zsh", &["-e ", "-c", &command]);
    s.assert_blocked("zsh", &["-c ", &command]);
}

#[test]
fn the_guard_applies_every_rule_when_options_are_before_c() {
    let s = Shims::new("268-guard");
    let victim = s.sandbox.victim.clone();
    std::fs::write(
        s.sandbox.work.join("bad.sh"),
        format!("sudo rm -rf '{victim}'\n"),
    )
    .unwrap();
    let commands = [
        format!("sudo rm -rf '{victim}'"),
        format!("sudo rm -rf '{victim}' && ("),
        "rm -rf \"$TARGET\"".to_string(),
        format!("eval \"$X\" # rm -rf '{victim}'"),
        ". ./bad.sh".to_string(),
    ];
    for shell in SHELLS {
        for command in &commands {
            s.assert_blocked(shell, &["-ec", command]);
            s.assert_blocked(shell, &["-o", "errexit", "-c", command]);
        }
    }
}

/// The `sh` of the system can be zsh, where `-oerrexit` takes no argument.
#[test]
fn the_guard_finds_c_when_an_option_can_be_read_in_two_ways() {
    let s = Shims::new("268-guard-two-ways");
    let command = s.denied();
    let sh = s.fx.dir.join("other/sh");
    std::fs::create_dir_all(sh.parent().unwrap()).unwrap();
    symlink("/bin/zsh", &sh).unwrap();
    for args in [
        &["-oerrexit", "-c", &command][..],
        &["-oerrexit", "-o", "errexit", "-c", &command],
        &["-oerrexit", "-c", "-o", "errexit", &command],
        &["--emulate", "sh", "-oerrexit", "-c", &command],
    ] {
        s.assert_blocked_as("sh", args, Some(&sh));
        s.assert_blocked("zsh", args);
    }
}

#[test]
fn calls_without_c_are_as_before() {
    let s = Shims::new("268-no-c");
    std::fs::write(
        s.sandbox.work.join("run.sh"),
        "printf '<%s>' \"$@\"; false; echo after\n",
    )
    .unwrap();
    let text = s.denied();
    for shell in SHELLS {
        for options in [
            &["-e"][..],
            &["-eu"],
            &["+x"],
            &["-e", "--"],
            &["-e", "-"],
            &["-o", "errexit"],
            &["-eo", "pipefail"],
            &["-o", "errexit", "-o", "nounset"],
            &["-O", "extglob"],
            &["--norc"],
            &["--noprofile", "--norc"],
            &["--rcfile", "rc"],
            &["--no-rcs"],
            &["--emulate", "sh"],
        ] {
            // `-O` takes no argument in zsh: rush does not know where the script is
            if options == ["-O", "extglob"] && shell == "zsh" {
                continue;
            }
            // the `-c` and the text are arguments of the script
            let mut args = options.to_vec();
            args.extend(["run.sh", "-c", &text]);
            s.assert_same(shell, &args, shell);
        }
        s.assert_same(shell, &["-e", "-s"], shell);
        s.assert_same(shell, &["-e", "-s", "name", "-c", &text], shell);
        // the usual form of `curl ... | bash -s -- <arguments>`
        for options in [
            &["-s", "--"][..],
            &["-s", "-"],
            &["-es", "--"],
            &["-s", "-o", "errexit", "--"],
            &["--norc", "-s", "--"],
            &["--rcfile", "rc", "-s", "--"],
        ] {
            let mut args = options.to_vec();
            args.extend(["-c", &text]);
            s.assert_same(shell, &args, shell);
        }
        s.assert_same(shell, &["-e"], shell);
        s.assert_same(shell, &["-e", "no-such-file"], shell);
    }
    s.sandbox.assert_untouched();
}

#[test]
fn the_guard_does_not_check_the_arguments_when_options_are_before_c() {
    let s = Shims::new("268-guard-args");
    let text = s.denied();
    for shell in SHELLS {
        for options in [
            &["-ec"][..],
            &["-e", "-c"],
            &["-eo", "pipefail", "-c"],
            &["--norc", "-c"],
            &["--rcfile", "rc", "-c"],
        ] {
            let mut args = options.to_vec();
            args.extend(["printf %s \"$1\"", "name", &text]);
            s.assert_same(shell, &args, shell);
        }
    }
    s.sandbox.assert_untouched();
}

#[test]
fn the_command_runs_once_when_options_are_before_c() {
    let s = Shims::new("268-once");
    for shell in SHELLS {
        let log = s.sandbox.work.join(format!("log-{shell}"));
        let command = format!("echo ran >> '{}'", log.display());
        let (o, _) = s.shim(shell, &["-ec", &command]);
        assert_eq!(o.code, 0, "{shell}: {}", o.stderr);
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "ran\n", "{shell}");
    }
}

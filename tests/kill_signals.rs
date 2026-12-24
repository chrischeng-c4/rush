//! Issue 215: `kill` and `trap` know every signal name of `kill -l`, and rush reacts to a
//! signal as the shell that it stands for.
//!
//! A signal goes only to a process that a test started, by its own process id: never to a
//! group, `0` or `-1`. The process ids in the messages are above the limit of macOS (99999).

mod common;

use common::zsh::{have_zsh, invocation, Env, ZSH};
use common::{Fixture, RUSH};
use std::cell::Cell;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::symlink;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
#[cfg(target_os = "macos")]
use std::sync::Once;
use std::time::{Duration, Instant};

/// `kill -l` of macOS, in the order of the numbers.
const NAMES: &[&str] = &[
    "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "EMT", "FPE", "KILL", "BUS", "SEGV", "SYS",
    "PIPE", "ALRM", "TERM", "URG", "STOP", "TSTP", "CONT", "CHLD", "TTIN", "TTOU", "IO", "XCPU",
    "XFSZ", "VTALRM", "PROF", "WINCH", "INFO", "USR1", "USR2",
];

/// The names that a process can catch.
fn caught() -> impl Iterator<Item = &'static str> {
    NAMES.iter().copied().filter(|n| !uncaught(n))
}

fn uncaught(name: &str) -> bool {
    matches!(name, "KILL" | "STOP")
}

const LIMIT: Duration = Duration::from_secs(60);
/// For a whole command, also for `spawn` and for reads that have no limit of their own.
const MOST: Duration = Duration::from_secs(180);
/// For a whole test that runs its commands through `common`.
const MOST_OF_A_TEST: Duration = Duration::from_secs(600);

/// Ends the test process when a command is not done in time, and says which one.
struct Watch {
    /// The thread waits until this is dropped.
    _done: Sender<()>,
}

impl Watch {
    fn new(what: String, limit: Duration) -> Watch {
        let (done, wait) = channel();
        std::thread::spawn(move || {
            if wait.recv_timeout(limit) == Err(RecvTimeoutError::Timeout) {
                stuck(&what);
            }
        });
        Watch { _done: done }
    }
}

/// Says where the command is, ends what it started and ends the test process: a thread that
/// waits in the system cannot be told to stop.
fn stuck(what: &str) -> ! {
    fn output(program: &str, args: &[&str]) -> String {
        match common::command(program).args(args).output() {
            Ok(out) => String::from_utf8_lossy(&out.stdout).into_owned(),
            Err(e) => format!("{program}: {e}\n"),
        }
    }
    // not `eprintln`, which the test harness holds back
    let say = |text: &str| _ = writeln!(std::io::stderr(), "{text}");
    say(&format!("did not end: {what}"));
    let table = output("/bin/ps", &["-axo", "pid=,ppid="]);
    let mut tree = vec![std::process::id().to_string()];
    let mut next = 0;
    while next < tree.len() {
        for line in table.lines() {
            let mut words = line.split_whitespace();
            if let (Some(pid), Some(parent)) = (words.next(), words.next()) {
                if parent == tree[next] {
                    tree.push(pid.to_string());
                }
            }
        }
        next += 1;
    }
    // should the report itself not end
    let started = tree[1..].to_vec();
    std::thread::spawn(move || {
        std::thread::sleep(MOST);
        end(&started)
    });
    say(&output(
        "/bin/ps",
        &["-o", "pid,ppid,stat,etime,command", "-p", &tree.join(",")],
    ));
    if cfg!(target_os = "macos") {
        for pid in tree.iter().take(30) {
            match stack(pid) {
                Some(stack) => say(&stack),
                None => {
                    say(&format!("sample of {pid} did not end"));
                    break;
                }
            }
        }
    }
    end(&tree[1..])
}

/// The stack of the process. `None`: `sample` did not end, as it can on a busy machine.
fn stack(pid: &str) -> Option<String> {
    let file =
        std::env::temp_dir().join(format!("kill-signals-stack-{}-{pid}", std::process::id()));
    let mut sample = common::command("/usr/bin/sample")
        .args([pid, "1", "-mayDie", "-file"])
        .arg(&file)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let limit = Instant::now() + Duration::from_secs(30);
    let ended = loop {
        if !matches!(sample.try_wait(), Ok(None)) {
            break true;
        }
        if Instant::now() > limit {
            let _ = sample.kill();
            let _ = sample.wait();
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let _ = std::fs::remove_file(&file);
    ended.then_some(text)
}

/// Ends these processes and the test process.
fn end(started: &[String]) -> ! {
    for pid in started {
        if let Ok(pid) = pid.parse() {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
    std::process::exit(101)
}

/// Call before `fork`. macOS can end the new process at once when another thread is in the
/// middle of the first call into `libsystem_notify` ("os_once_t is corrupt"), so that call is
/// over before the test forks.
fn before_fork() {
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn notify_is_valid_token(token: libc::c_int) -> bool;
        }
        static ONCE: Once = Once::new();
        ONCE.call_once(|| unsafe {
            notify_is_valid_token(0);
        });
    }
}

/// The end of the descriptors that a test can have.
fn descriptors() -> libc::c_int {
    unsafe { libc::getdtablesize() }.min(4096)
}

/// The process starts as from a terminal: no signal is ignored, because what runs the tests
/// may ignore one. It writes no core file. A shell has its own session, so that a stop signal
/// has no effect on it.
fn plain(cmd: &mut Command, ignored: Option<libc::c_int>) {
    before_fork();
    let descriptors = descriptors();
    unsafe {
        cmd.pre_exec(move || {
            // another thread can be between `pipe` and close-on-exec: see
            // `a_shell_gets_no_descriptor_of_another_spawn`
            for fd in 3..descriptors {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            for signal in 1..32 {
                libc::signal(signal, libc::SIG_DFL);
            }
            if let Some(signal) = ignored {
                libc::signal(signal, libc::SIG_IGN);
            }
            let none = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            libc::setrlimit(libc::RLIMIT_CORE, &none);
            libc::setsid();
            Ok(())
        });
    }
}

fn wait(child: &mut Child, what: std::fmt::Arguments) -> ExitStatus {
    let end = Instant::now() + LIMIT;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > end {
            // to see whether it hangs or the machine is slow
            let list = common::command("/bin/ps")
                .args(["-axo", "pid,ppid,pgid,stat,etime,command"])
                .output();
            let id = child.id().to_string();
            let list = String::from_utf8_lossy(&list.unwrap().stdout)
                .lines()
                .filter(|l| l.split_whitespace().take(3).any(|w| w == id))
                .collect::<Vec<_>>()
                .join("\n");
            let _ = child.kill();
            let _ = child.wait();
            panic!("{what}: it did not end\n{list}");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[derive(PartialEq, Debug)]
struct Seen {
    stdout: String,
    stderr: String,
    /// The status, or the number of the signal as a negative number.
    code: i32,
}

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

const MODES: [Mode; 4] = [
    Mode::Agent,
    Mode::Shim("zsh"),
    Mode::Shim("bash"),
    Mode::Shim("sh"),
];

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

    /// The command that runs `script` by the shell itself or by rush.
    fn command(&self, mode: Mode, by_rush: bool, script: &str) -> Command {
        let (program, args) = match mode {
            Mode::Agent => {
                let script = invocation(&self.env.snapshot, script, &self.dir.join("cwd"));
                if by_rush {
                    (RUSH.into(), ["--agent-prefix".into(), script])
                } else {
                    (ZSH.into(), ["-c".into(), script])
                }
            }
            Mode::Own => {
                let program = if by_rush { RUSH } else { "/bin/bash" };
                (program.into(), ["-c".to_string(), script.to_string()])
            }
            Mode::Shim(shell) => {
                let program = if by_rush {
                    self.dir.join(shell)
                } else {
                    PathBuf::from("/bin").join(shell)
                };
                (program, ["-c".to_string(), script.to_string()])
            }
        };
        let mut cmd = common::command(program);
        cmd.args(args)
            .current_dir(&self.env.fx.dir)
            .env("HOME", &self.env.fx.dir)
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .stdin(Stdio::null());
        cmd
    }

    fn run(&self, mode: Mode, by_rush: bool, script: &str, ignored: Option<i32>) -> Seen {
        let n = self.runs.fetch_add(1, Ordering::Relaxed);
        // files, not pipes: a process that stays in the background would hold a pipe open
        let [out, err] = ["out", "err"].map(|end| self.dir.join(format!("{n}.{end}")));
        let trace = self.dir.join(format!("{n}.trace"));
        let mut cmd = self.command(mode, by_rush, script);
        cmd.env("RUSH_AGENT_TRACE", &trace)
            .stdout(File::create(&out).unwrap())
            .stderr(File::create(&err).unwrap());
        plain(&mut cmd, ignored);
        let what = format_args!("{mode:?} rush={by_rush} {script}");
        let _watch = Watch::new(what.to_string(), MOST);
        let status = wait(&mut cmd.spawn().unwrap(), what);
        if by_rush {
            let route = std::fs::read_to_string(&trace).unwrap_or_default();
            assert!(route.starts_with("rush"), "{mode:?} {script}: {route}");
        }
        let text = |p| String::from_utf8_lossy(&std::fs::read(p).unwrap()).into_owned();
        Seen {
            stdout: text(&out),
            stderr: text(&err),
            code: common::code_or_signal(status),
        }
    }

    /// rush runs each script itself and has the result of the shell. The messages of bash
    /// name the shell and the line, which rush does not, so only those of the agent mode
    /// are compared.
    fn compare(&self, modes: &[Mode], scripts: &[&str], ignored: Option<i32>) {
        let mut bad = Vec::new();
        for &mode in modes {
            for script in scripts {
                let mut want = self.run(mode, false, script, ignored);
                let mut got = self.run(mode, true, script, ignored);
                if mode != Mode::Agent {
                    want.stderr.clear();
                    got.stderr.clear();
                }
                if want != got {
                    bad.push(format!(
                        "{mode:?} {script:?}\n  want {want:?}\n  got  {got:?}"
                    ));
                }
            }
        }
        assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
    }
}

/// A copy of the test process that writes the number of each signal that it gets.
struct Target {
    pid: libc::pid_t,
    /// It ends when it can read a byte here.
    end: OwnedFd,
    got: File,
    waited: Cell<bool>,
}

impl Drop for Target {
    fn drop(&mut self) {
        if !self.waited.get() {
            // a test failed: the process is still a child, so the number is still its own
            unsafe {
                libc::kill(self.pid, libc::SIGKILL);
                libc::waitpid(self.pid, std::ptr::null_mut(), 0);
            }
        }
    }
}

/// Where the handler of the target writes. Only the target sets it.
static NOTES: AtomicI32 = AtomicI32::new(-1);

static END: u8 = 0xff;

extern "C" fn note(signal: libc::c_int) {
    let byte = signal as u8;
    unsafe { libc::write(NOTES.load(Ordering::SeqCst), (&raw const byte).cast(), 1) };
}

fn pipe() -> [OwnedFd; 2] {
    let mut ends = [0; 2];
    unsafe {
        assert_eq!(libc::pipe(ends.as_mut_ptr()), 0);
        ends.map(|fd| {
            // a shell of another test must not hold it open
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            OwnedFd::from_raw_fd(fd)
        })
    }
}

impl Target {
    fn new() -> Target {
        Target::start(false)
    }

    /// `ends_early`: the copy ends before it is ready, as when the system kills it.
    fn start(ends_early: bool) -> Target {
        let [read, end] = pipe();
        let [got, write] = pipe();
        let _watch = Watch::new("the start of a target".into(), MOST);
        before_fork();
        let descriptors = descriptors();
        // the test has other threads, so the child calls nothing but the system
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            unsafe {
                // It keeps only its two: with `end` it would wait for itself when the test
                // is gone, and with a descriptor of a `spawn` that one would wait for it.
                for fd in 3..descriptors {
                    if fd != read.as_raw_fd() && fd != write.as_raw_fd() {
                        libc::close(fd);
                    }
                }
                if ends_early {
                    libc::_exit(3);
                }
                NOTES.store(write.as_raw_fd(), Ordering::SeqCst);
                for signal in 1..32 {
                    libc::signal(signal, note as extern "C" fn(libc::c_int) as usize);
                }
                let mut byte = 0u8;
                libc::write(write.as_raw_fd(), (&raw const byte).cast(), 1);
                while libc::read(read.as_raw_fd(), (&raw mut byte).cast(), 1) < 0 {}
                libc::write(write.as_raw_fd(), (&raw const END).cast(), 1);
                libc::_exit(0);
            }
        }
        let mut target = Target {
            pid,
            end,
            got: got.into(),
            waited: Cell::new(false),
        };
        // only the copy has these now, so its end shows as the end of the input
        drop((read, write));
        match target.next() {
            Some(byte) => assert_eq!(byte, 0),
            None => panic!("the target ended before it was ready: {}", target.wait(0)),
        }
        target
    }

    /// `None`: the copy is gone.
    fn next(&mut self) -> Option<u8> {
        let mut byte = [0];
        self.got.read_exact(&mut byte).ok().map(|()| byte[0])
    }

    /// The signals that arrived, in the order of the numbers. A signal is there before
    /// `kill` returns, so the target has seen it when it reads the end.
    fn finish(mut self) -> Vec<&'static str> {
        let _watch = Watch::new("the end of a target".into(), MOST);
        let byte = 0u8;
        let end = self.end.as_raw_fd();
        assert_eq!(unsafe { libc::write(end, (&raw const byte).cast(), 1) }, 1);
        let mut signals = Vec::new();
        loop {
            match self.next().expect("the target is gone") {
                byte if byte == END => break,
                signal => signals.push(signal),
            }
        }
        assert_eq!(self.wait(0), 0);
        signals.sort();
        signals.iter().map(|s| NAMES[*s as usize - 1]).collect()
    }

    fn wait(&self, flags: libc::c_int) -> libc::c_int {
        let _watch = Watch::new(format!("the wait for the target {}", self.pid), MOST);
        let mut status = 0;
        let r = unsafe { libc::waitpid(self.pid, &mut status, flags) };
        assert_eq!(r, self.pid);
        self.waited.set(!libc::WIFSTOPPED(status));
        status
    }
}

/// `kill -NAME`, `-s NAME`, `-SIGNAME` and the same in small letters. The shell itself must
/// send all of them, but for sh, which does not know `SIG`.
#[test]
fn kill_sends_every_signal_by_its_name() {
    let Some(shells) = Shells::new("signal-names") else {
        return;
    };
    let all: Vec<&str> = caught().collect();
    let mut bad = Vec::new();
    for mode in MODES {
        for form in ["-", "-s ", "-SIG", "-s SIG", "small -", "small -s sig"] {
            let send = |by_rush| {
                // SIGCONT takes back a SIGTSTP that has not arrived, so it has its own target
                let (target, other) = (Target::new(), Target::new());
                let script: String = caught()
                    .map(|name| {
                        let word = match form.strip_prefix("small ") {
                            Some(form) => format!("{form}{}", name.to_lowercase()),
                            None => format!("{form}{name}"),
                        };
                        let to = if name == "CONT" { &other } else { &target };
                        format!("kill {word} {} || echo {name}\n", to.pid)
                    })
                    .collect();
                let seen = shells.run(mode, by_rush, &script, None);
                (target.finish(), other.finish(), seen.stdout, seen.code)
            };
            let (want, got) = (send(false), send(true));
            let known = mode != Mode::Shim("sh") || !form.to_uppercase().ends_with("SIG");
            let mut sent = [want.0.as_slice(), &want.1].concat();
            sent.sort_by_key(|n| NAMES.iter().position(|name| name == n));
            assert_eq!(
                sent,
                if known { &all[..] } else { &[] },
                "{mode:?} {form:?}"
            );
            if want != got {
                bad.push(format!("{mode:?} {form:?}: {got:?}"));
            }
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

/// The two signals that no process can catch.
#[test]
fn kill_and_stop_arrive() {
    let Some(shells) = Shells::new("signal-uncaught") else {
        return;
    };
    for mode in MODES {
        for form in ["-", "-s "] {
            for (name, signal) in [("STOP", libc::SIGSTOP), ("KILL", libc::SIGKILL)] {
                let target = Target::new();
                let script = format!("kill {form}{name} {}; echo $?", target.pid);
                let seen = shells.run(mode, true, &script, None);
                assert_eq!(seen.stdout, "0\n", "{mode:?} {script}: {seen:?}");
                let status = target.wait(libc::WUNTRACED);
                if name == "STOP" {
                    assert!(libc::WIFSTOPPED(status), "{mode:?} {script}");
                    assert_eq!(libc::WSTOPSIG(status), signal);
                    assert_eq!(unsafe { libc::kill(target.pid, libc::SIGKILL) }, 0);
                    target.wait(0);
                } else {
                    assert!(libc::WIFSIGNALED(status), "{mode:?} {script}");
                    assert_eq!(libc::WTERMSIG(status), signal);
                }
            }
        }
    }
}

/// The messages and the status of `kill`, above all for a name that does not exist.
#[test]
fn kill_reads_its_arguments_as_zsh() {
    let _watch = Watch::new("kill_reads_its_arguments_as_zsh".into(), MOST_OF_A_TEST);
    if !have_zsh() {
        return;
    }
    let env = Env::new("signal-arguments", "");
    let mut scripts: Vec<String> = [
        "-NOSUCH",
        "-s NOSUCH",
        "-SIGNOSUCH",
        "-s SIGNOSUCH",
        "-nosuch",
        "-s nosuch",
        "-n NOSUCH",
        "-EXIT",
        "-s EXIT",
        "-CLD",
        "-POLL",
        "-IOT",
        "-DEBUG",
        "-ZERR",
        "-ERR",
        "-SIG",
        "-s SIG",
        "-SIGSIGHUP",
        "-SIG0",
        "-SIG9",
        "-0",
        "-00",
        "-s 0",
        "-s 00",
        "-n 0",
        "-1",
        "-9",
        "-011",
        "-s 1",
        "-s 9",
        "-s --",
        "-n 9",
        "-n 9x",
        "-n ''",
        "-n 99",
        "-32",
        "-99",
        "-99999999999",
        "-9x",
        "-0x",
        "-0x9",
        "-s 0x",
        "-s ''",
        "-",
        "--",
        "-SEGV --",
        "-s SEGV --",
        "-sSEGV",
        "-n11",
        "-segv",
        "-s Segv",
        "-s sigsegv",
        "-s 'a\nb'",
        "",
    ]
    .iter()
    .map(|form| format!("kill {form} 1000000; echo $?"))
    .collect();
    scripts.extend(
        [
            "kill -0 $$; echo $?",
            "kill -s 0 $$; echo $?",
            "kill -n 0 $$ $$; echo $?",
            "kill -0 $$ 1000000; echo $?",
            "kill -s; echo $?",
            "kill -n; echo $?",
            "kill -SEGV; echo $?",
            "kill -s SEGV; echo $?",
            "kill -s SEGV --; echo $?",
            "kill --; echo $?",
            "kill -0 abc; echo $?",
            "kill -0 ''; echo $?",
            "kill -0 1000000x; echo $?",
            "kill -0 +1000000; echo $?",
            "kill -0 ' 1000000'; echo $?",
            "kill -0 01000000; echo $?",
            "kill -0 0x5f5e100; echo $?",
            "kill -0 1000000 abc 1000001; echo $?",
            "kill -0 99999999999999; echo $?",
            "kill -0 -; echo $?",
            "kill -0 -1000000; echo $?",
            "kill -0 -- -1000000; echo $?",
            "kill -n +0 1000000; echo $?",
            "kill -n ' 0' 1000000; echo $?",
            "kill -n 0 --; echo $?",
            "kill 1000000 -SEGV; echo $?",
        ]
        .map(String::from),
    );
    let scripts: Vec<&str> = scripts.iter().map(|s| s.as_str()).collect();
    env.rush_as_zsh(&scripts, &[("LC_ALL", "C")]);
}

/// bash and sh: the status, and the message without the name of the shell and the line.
#[test]
fn kill_of_an_unknown_name_as_bash() {
    let Some(shells) = Shells::new("signal-bash") else {
        return;
    };
    let mut bad = Vec::new();
    for mode in [Mode::Shim("bash"), Mode::Shim("sh")] {
        for form in [
            "-NOSUCH",
            "-s NOSUCH",
            "-SIGNOSUCH",
            "-s SIGNOSUCH",
            "-nosuch",
            "-n NOSUCH",
            "-CLD",
            "-IOT",
            "-ERR",
            "-SIG",
            "-s ''",
            "-",
            "-32",
            "-s 99",
            "-n 9x",
            "-SIG9",
            "-SIGEXIT",
            "-9x",
            "-sSEGV",
            "-n11",
        ] {
            let script = format!("kill {form} 1000000; echo $?");
            let want = shells.run(mode, false, &script, None);
            let got = shells.run(mode, true, &script, None);
            let text = |s: &str| s.split_once("kill: ").map(|(_, t)| t.to_string());
            if want.stdout != got.stdout || text(&want.stderr) != text(&got.stderr) {
                bad.push(format!("{mode:?} {script:?}\n  {want:?}\n  {got:?}"));
            }
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
    shells.compare(
        &[Mode::Shim("bash"), Mode::Shim("sh")],
        &[
            "kill -s 0 $$; echo $?",
            "kill -n 0 $$; echo $?",
            "kill -EXIT $$; echo $?",
            "kill -0 $$; echo $?",
            "kill -s 15 $$; echo $?",
            "kill -n 15 $$; echo $?",
            "kill -n USR1 $$; echo $?",
            "kill -s; echo $?",
            "kill -n; echo $?",
        ],
        None,
    );
}

/// The shell sends each signal to itself. A signal that makes a crash report is sent in one
/// mode only.
#[test]
fn a_shell_that_signals_itself() {
    let Some(shells) = Shells::new("signal-self") else {
        return;
    };
    let script = |name: &str| format!("kill -{name} $$; echo after $?");
    let all: Vec<String> = NAMES
        .iter()
        // nothing would let it go on
        .filter(|n| **n != "STOP")
        .map(|n| script(n))
        .collect();
    let all: Vec<&str> = all.iter().map(|s| s.as_str()).collect();
    shells.compare(&[Mode::Agent], &all, None);
    let some: Vec<String> = ["HUP", "QUIT", "INT", "TERM", "USR1", "XCPU", "URG", "WINCH"]
        .iter()
        .map(|n| script(n))
        .collect();
    let some: Vec<&str> = some.iter().map(|s| s.as_str()).collect();
    shells.compare(&MODES[1..], &some, None);
}

/// `trap` with every name: an action, `''`, `-`, and the list.
#[test]
fn trap_knows_every_signal() {
    let Some(shells) = Shells::new("signal-trap") else {
        return;
    };
    let mut scripts = vec![
        format!("trap 'echo x' {}; echo $?; trap", NAMES.join(" ")),
        format!("trap 'echo x' SIG{}; echo $?; trap", NAMES.join(" SIG")),
        format!(
            "trap '' {}; trap - {}; trap",
            NAMES.join(" "),
            NAMES.join(" ")
        ),
    ];
    for prefix in ["", "SIG"] {
        scripts.push(
            caught()
                .map(|n| {
                    format!(
                        "trap 'echo got {n}' {prefix}{n}; kill -{n} $$; echo $?\n\
                         trap '' {prefix}{n}; kill -{n} $$; echo $?\n"
                    )
                })
                .collect(),
        );
    }
    scripts.extend(
        [
            "trap 'echo x' NOSUCH; echo $?; trap",
            "trap 'echo x' SIGNOSUCH USR1; echo $?; trap",
            "trap 'echo x' USR1 NOSUCH USR2; echo $?; trap",
            "trap 'echo x' IOT; echo $?; trap",
            "trap 'echo x' CLD; echo $?; trap",
            "trap - NOSUCH; echo $?",
            "trap 'echo x' SIGEXIT; echo $?; trap - EXIT",
            "trap 'echo x' exit; echo $?; trap - EXIT",
            "trap 'echo x' 01; echo $?; trap",
            "trap 'echo x' -1; echo $?; trap",
            "trap 'echo x' ''; echo $?; trap",
            "trap 'echo x' SIG; echo $?; trap",
            "trap 'echo x' SIG1; echo $?; trap",
            "trap 'echo x' 99; echo $?; trap",
            "trap 'echo x' segv int SIGusr1; echo $?; trap",
            "trap 'echo x' 11 10 6; echo $?; trap",
            "trap 'echo x' USR2; trap - USR2; kill -USR2 $$; echo $?",
            "trap 'echo x' USR2; trap 31; kill -USR2 $$; echo $?",
            "trap 'echo x' XCPU; trap - XCPU; kill -XCPU $$; echo $?",
            "trap 'echo x' HUP; trap - HUP; kill -HUP $$; echo $?",
            "trap 'echo x' QUIT; trap - QUIT; kill -QUIT $$; echo $?",
            // the action runs before the next command
            "trap 'echo x' USR1; kill -USR1 $$ && echo after",
            "trap 'echo x' USR1; kill -USR1 $$ || echo no; echo after",
            "trap 'echo x; exit 4' USR1; kill -USR1 $$ && echo after",
            // a child is still a child
            "trap 'echo x' CHLD; /usr/bin/false; echo $?; (exit 3); echo $?",
            "trap '' CHLD; /usr/bin/false; echo $?; (exit 3); echo $?",
            "trap '' CHLD; sh -c 'exit 3' & wait $!; echo $?",
            // a program has the default action, or ignores the signal
            "trap 'echo x' USR1; sh -c 'kill -USR1 $$; echo in'; echo $?",
            "trap '' USR1; sh -c 'kill -USR1 $$; echo in'; echo $?",
            // a subshell does not have the trap
            "trap 'echo x' TERM; (sh -c 'kill -TERM $PPID; sleep 0.2'; echo in); echo $?",
            "trap 'echo x' USR1; (sh -c 'kill -USR1 $PPID; sleep 0.2'; echo in); echo $?",
        ]
        .map(String::from),
    );
    let scripts: Vec<&str> = scripts.iter().map(|s| s.as_str()).collect();
    shells.compare(&MODES[1..], &scripts, None);
    // bash and sh keep on ignoring a signal in a subshell
    shells.compare(
        &[Mode::Shim("bash"), Mode::Shim("sh")],
        &["trap '' TERM; (sh -c 'kill -TERM $PPID; sleep 0.2'; echo in); echo $?"],
        None,
    );
}

/// One word that is a name resets the signal. sh takes only a number there.
#[test]
fn trap_with_one_word_resets_the_signal() {
    let Some(shells) = Shells::new("signal-reset") else {
        return;
    };
    shells.compare(
        &[Mode::Shim("zsh"), Mode::Shim("bash")],
        &[
            "trap 'echo x' USR2; trap USR2; kill -USR2 $$; echo $?",
            "trap 'echo x' XCPU; trap XCPU; trap; kill -XCPU $$; echo $?",
        ],
        None,
    );
}

/// The agent mode gives most of these to zsh: the result is what counts.
#[test]
fn trap_in_the_agent_mode() {
    let _watch = Watch::new("trap_in_the_agent_mode".into(), MOST_OF_A_TEST);
    if !have_zsh() {
        return;
    }
    let env = Env::new("signal-agent-trap", "");
    env.as_zsh(
        &[
            "trap 'echo x' SEGV; kill -SEGV $$; echo $?",
            "trap '' BUS; kill -BUS $$; echo $?",
            "trap 'echo x' NOSUCH; echo $?",
            "trap 'echo x' INT; kill -INT $$ && echo after",
            "trap 'echo x' TERM; kill -TERM $$; echo after; trap - TERM",
            "trap 'echo x' TERM; (sh -c 'kill -TERM $PPID; sleep 0.2'; echo in); echo $?",
        ],
        &[("LC_ALL", "C")],
    );
}

/// zsh ends with status 1 on a hangup and runs the `EXIT` trap. It ignores SIGQUIT. What it
/// starts has the default of the system.
#[test]
fn hangup_and_quit_as_zsh() {
    let Some(shells) = Shells::new("signal-hup") else {
        return;
    };
    let zsh = [Mode::Agent, Mode::Shim("zsh")];
    shells.compare(
        &zsh,
        &[
            "kill -HUP $$; echo after $?",
            "kill -1 $$; echo after $?",
            "kill -HUP $$ && echo after",
            "{ kill -HUP $$; echo in; }; echo after",
            "f() { kill -HUP $$; echo in; }; f; echo after",
            "trap 'echo bye $?' EXIT; kill -HUP $$; echo after $?",
            "trap 'echo bye $?' EXIT; kill -HUP $$ && echo after $?",
            "trap 'echo bye $?' EXIT; kill -HUP $$ || echo after $?",
            "trap 'echo bye $?' EXIT; { kill -HUP $$; echo in; }; echo after",
            "trap 'echo bye $?' EXIT; if kill -HUP $$; then echo in; fi; echo after",
            "trap 'echo bye $?' EXIT; for i in 1 2; do kill -HUP $$; echo $i; done",
            "trap 'echo bye' EXIT; trap - EXIT; kill -HUP $$; echo after",
            "trap 'kill -HUP $$; echo bye' EXIT; kill -HUP $$; echo after",
            "trap \"sh -c 'kill -HUP \\$\\$; echo in'; echo bye\" EXIT; kill -HUP $$; echo after",
            "trap 'echo hup' HUP; kill -HUP $$; echo after $?",
            "trap 'echo hup' HUP; trap - HUP; kill -HUP $$; echo after $?",
            "trap '' HUP; kill -HUP $$; echo after $?",
            "kill -QUIT $$; echo after $?",
            "trap 'echo quit' QUIT; kill -QUIT $$; echo after $?",
            "trap 'echo quit' QUIT; trap - QUIT; kill -QUIT $$; echo after $?",
            "sh -c 'kill -HUP $$; echo in'; echo after $?",
            "sh -c 'kill -QUIT $$; echo in'; echo after $?",
            "trap '' HUP; sh -c 'kill -HUP $$; echo in'; echo after $?",
            "trap '' QUIT; sh -c 'kill -QUIT $$; echo in'; echo after $?",
            "(sh -c 'kill -HUP $PPID; sleep 0.2'; echo in); echo after $?",
            "(sh -c 'kill -QUIT $PPID; sleep 0.2'; echo in); echo after $?",
            "x=$(sh -c 'kill -HUP $PPID; sleep 0.2'; echo in); echo after $? $x",
            "trap 'echo x' HUP; (sh -c 'kill -HUP $PPID; sleep 0.2'; echo in); echo $?",
            "trap 'echo x' QUIT; (sh -c 'kill -QUIT $PPID; sleep 0.2'; echo in); echo $?",
        ],
        None,
    );
    // the message of the trap names the place where the shell ended
    shells.compare(
        &[Mode::Agent],
        &[
            "trap 'nosuchcmd' EXIT; kill -HUP $$",
            "trap 'cd /nosuch' EXIT\necho a\nkill -HUP $$",
        ],
        None,
    );
    // the agent mode gives a trap with `exit` to zsh
    shells.compare(
        &[Mode::Shim("zsh")],
        &["trap 'echo bye $?; exit 5' EXIT; kill -HUP $$; echo after $?"],
        None,
    );
    // as under `nohup`
    for (name, signal) in [("HUP", libc::SIGHUP), ("QUIT", libc::SIGQUIT)] {
        shells.compare(
            &zsh,
            &[
                &format!("kill -{name} $$; echo after $?"),
                &format!("sh -c 'kill -{name} $$; echo in'; echo after $?"),
            ],
            Some(signal),
        );
    }
}

/// Another process sends the hangup while rush waits. rush does not wait for the end, and does
/// nothing with the half of the data that it has.
#[test]
fn a_hangup_ends_rush_while_it_waits() {
    let Some(shells) = Shells::new("signal-hup-wait") else {
        return;
    };
    // descriptor 3 is a pipe with one line in it that the test does not end
    let waits = [
        "/bin/cat <&3 >/dev/null",
        "cat <&3 >/dev/null",
        "command cat <&3 >/dev/null",
        // longer than the time that the test gives the shell to end
        "sleep 90",
        "read x <&3; read y <&3",
        "x=$(/bin/cat <&3); echo got $x",
        "x=$(cat <&3); echo got $x",
        "echo got $(cat <&3)",
        "/bin/cat <&3 | cat >/dev/null",
        "cat <&3 | sort",
        "cat <&3 | xargs echo got",
        "xargs echo got <&3",
        "{ cat <&3 >/dev/null; echo in; } | cat",
        "{ cat <&3; } >/dev/null || echo or",
        "timeout 60 /bin/cat <&3 >/dev/null",
        // nobody writes to the fifo
        "/bin/cat <fifo",
        "cat <fifo",
        "cat fifo",
        "echo a >fifo",
        "x=$(cat <fifo)",
        "x=$(<fifo)",
        // the pipe is descriptor 1 of the shell while it waits
        "/bin/cat <fifo | cat",
        "/bin/echo $(cat <&3) | cat",
        "/bin/echo a $(/bin/cat <fifo) | cat",
    ];
    let shells = &shells;
    let differ = |mode: Mode| {
        let mut bad = Vec::new();
        for wait_for in waits {
            // zsh runs the trap here only when the command is in `eval`, and rush always does
            if wait_for == "x=$(<fifo)" && mode != Mode::Agent {
                continue;
            }
            // not every macOS has it, and then rush does not know it either
            if wait_for.starts_with("timeout") && !Path::new("/usr/bin/timeout").exists() {
                common::skipped("no /usr/bin/timeout");
                continue;
            }
            for trap in ["", "trap 'echo bye $?' EXIT; "] {
                let script = format!("{trap}echo ready; {wait_for}; echo after");
                let want = hang_up(shells, mode, false, &script);
                assert_eq!(want.seen.1, Some(1), "{mode:?} {script}: {want:?}");
                let got = hang_up(shells, mode, true, &script);
                if want.seen != got.seen {
                    bad.push(format!("{mode:?} {script}: {want:?} {got:?}"));
                }
            }
        }
        bad
    };
    let bad: Vec<String> = std::thread::scope(|scope| {
        let agent = scope.spawn(|| differ(Mode::Agent));
        let mut bad = differ(Mode::Shim("zsh"));
        bad.extend(agent.join().unwrap());
        bad
    });
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

/// A trap for the hangup itself: the shell goes on, with and without an `EXIT` trap.
#[test]
fn a_trapped_hangup_does_not_end_the_shell() {
    let Some(shells) = Shells::new("signal-hup-trap") else {
        return;
    };
    let shells = &shells;
    let differ = |mode: Mode| {
        let mut bad = Vec::new();
        for traps in [
            "trap 'echo hup' HUP",
            "trap 'echo hup' HUP; trap 'echo bye $?' EXIT",
            "trap 'echo bye $?' EXIT; trap 'echo hup' HUP",
            "trap 'echo clean' EXIT HUP INT TERM",
            "trap 'echo bye $?' EXIT; trap '' HUP",
        ] {
            // longer than the time after which a hangup ends the shell without its trap
            for wait_for in ["sleep 1.3", "/bin/sleep 1.3", "x=$(/bin/sleep 1.3; echo v)"] {
                let script = format!("{traps}; echo ready; {wait_for}; echo after $? $x");
                let (want, got) = std::thread::scope(|scope| {
                    let want = scope.spawn(|| hang_up(shells, mode, false, &script));
                    let got = hang_up(shells, mode, true, &script);
                    (want.join().unwrap(), got)
                });
                // bash is not the same each time: a signal near its `fork` can also run the
                // trap in the child. So rush, which runs once, must do what the shell can do.
                let mut wants = vec![want];
                let same = |wants: &[HangUp]| wants.iter().any(|w| w.seen == got.seen);
                while !same(&wants) && wants.len() < 3 {
                    wants.push(hang_up(shells, mode, false, &script));
                }
                assert!(
                    wants.iter().all(|w| w.seen.1 == Some(0)),
                    "{mode:?} {script}: {wants:?}"
                );
                if !same(&wants) {
                    bad.push(format!("{mode:?} {script}: {wants:?} {got:?}"));
                }
            }
        }
        bad
    };
    // most of the time is `sleep`
    let bad: Vec<String> = std::thread::scope(|scope| {
        let runs: Vec<_> = MODES
            .into_iter()
            .chain([Mode::Own])
            .map(|mode| scope.spawn(move || differ(mode)))
            .collect();
        runs.into_iter().flat_map(|r| r.join().unwrap()).collect()
    });
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

/// rush uses SIGALRM until the `EXIT` trap runs. Then the signal is as the script left it.
#[test]
fn a_hangup_keeps_the_trap_of_sigalrm() {
    let Some(shells) = Shells::new("signal-hup-alarm") else {
        return;
    };
    for script in [
        // zsh runs no other trap in this one after a hangup, and rush does: no output there
        "trap ': al' ALRM; trap 'kill -ALRM $$; echo bye' EXIT; echo ready; sleep 90",
        "trap '' ALRM; trap \"sh -c 'kill -ALRM \\$\\$; echo in'; echo bye\" EXIT; \
         echo ready; sleep 90",
        "trap \"sh -c 'kill -ALRM \\$\\$; echo in'; echo \\$?\" EXIT; echo ready; sleep 90",
    ] {
        let mode = Mode::Shim("zsh");
        let want = hang_up(&shells, mode, false, script);
        let got = hang_up(&shells, mode, true, script);
        assert_eq!(got.seen, want.seen, "{script}: {want:?} {got:?}");
        assert_eq!(want.seen.1, Some(1), "{script}: {want:?}");
    }
}

/// A hangup that the test sends too late says nothing about the shell, so the command runs
/// again. One that is in time counts, whatever the shell does with it.
#[test]
fn only_a_hangup_in_time_counts() {
    let Some(shells) = Shells::new("signal-hup-late") else {
        return;
    };
    let (soon, late) = (Duration::from_millis(100), Duration::from_millis(1500));
    let mode = Mode::Shim("zsh");
    let trapped = "trap 'echo hup' HUP; echo ready; /bin/sleep 1.3; echo after $?";
    for by_rush in [false, true] {
        let pauses = Cell::new(0);
        let first_late = || {
            pauses.set(pauses.get() + 1);
            if pauses.get() == 1 {
                late
            } else {
                soon
            }
        };
        let got = hang_up_after(&shells, mode, by_rush, trapped, first_late).unwrap();
        assert_eq!(got.seen, ("hup\nafter 0\n".into(), Some(0)), "{got:?}");
        assert!(pauses.get() > 1, "the late one counted: {got:?}");
    }
    // always too late: no result, and not for ever
    let pauses = Cell::new(0);
    let always_late = || {
        pauses.set(pauses.get() + 1);
        late
    };
    let sent = hang_up_after(&shells, mode, true, trapped, always_late).unwrap_err();
    assert_eq!((sent.len(), pauses.get()), (TRIES, TRIES), "{sent:?}");
    assert!(sent.iter().all(|s| s.after_ready >= late), "{sent:?}");
    // a shell that does not react: the result is there, for the test to compare
    let ignored = "trap '' HUP; echo ready; /bin/sleep 1.3; echo after $?";
    let got = hang_up(&shells, mode, true, ignored);
    assert_eq!(got.seen, ("after 0\n".into(), Some(0)), "{got:?}");
}

/// When the test sent the hangup.
#[derive(Clone, Copy, Debug)]
struct Sent {
    /// From the start of the shell until the test read `ready`.
    ready: Duration,
    /// From then until `kill` returned.
    after_ready: Duration,
}

impl Sent {
    /// The shell waited for its `sleep` when the signal came. The time counts from the start of
    /// the shell: a busy machine can also delay the test before it reads `ready`. A command
    /// without `sleep` waits until the signal comes.
    fn in_time(&self, script: &str) -> bool {
        let Some((_, rest)) = script.split_once("sleep ") else {
            return true;
        };
        let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.');
        let secs = rest[..end.unwrap_or(rest.len())].parse().unwrap();
        let margin = Duration::from_millis(200);
        self.ready + self.after_ready + margin < Duration::from_secs_f64(secs)
    }
}

#[derive(Debug)]
struct HangUp {
    /// The output between `ready` and the end of the shell, and the status. `None`: it did not
    /// end.
    seen: (String, Option<i32>),
    sent: Sent,
}

/// How often a command runs when the hangup is too late.
const TRIES: usize = 5;

fn hang_up(shells: &Shells, mode: Mode, by_rush: bool, script: &str) -> HangUp {
    // most often it waits now; when it does not yet, the result must be the same
    let pause = || Duration::from_millis(100);
    hang_up_after(shells, mode, by_rush, script, pause).unwrap_or_else(|sent| {
        panic!(
            "{mode:?} rush={by_rush} {script}: the test is too slow, no hangup in time: {sent:?}"
        )
    })
}

/// The first run with the hangup in time, or the times of all runs. Only the time decides:
/// a result that is wrong is never a reason to run again.
fn hang_up_after(
    shells: &Shells,
    mode: Mode,
    by_rush: bool,
    script: &str,
    pause: impl Fn() -> Duration,
) -> Result<HangUp, Vec<Sent>> {
    let mut late = Vec::new();
    while late.len() < TRIES {
        let run = hang_up_once(shells, mode, by_rush, script, pause());
        if run.sent.in_time(script) {
            return Ok(run);
        }
        late.push(run.sent);
    }
    Err(late)
}

fn hang_up_once(
    shells: &Shells,
    mode: Mode,
    by_rush: bool,
    script: &str,
    pause: Duration,
) -> HangUp {
    // one of its own: what the last shell started can still wait for the other end
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let name = format!("fifo{}", RUNS.fetch_add(1, Ordering::Relaxed));
    let fifo = shells.env.fx.dir.join(&name);
    if script.contains("fifo") {
        let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }
    let script = &script.replace("fifo", &name);
    let _watch = Watch::new(format!("{mode:?} rush={by_rush} {script}"), MOST);
    let mut cmd = shells.command(mode, by_rush, script);
    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
    let [read, write] = pipe();
    assert_eq!(
        unsafe { libc::write(write.as_raw_fd(), c"half\n".as_ptr().cast(), 5) },
        5
    );
    plain(&mut cmd, None);
    let fd = read.as_raw_fd();
    unsafe {
        cmd.pre_exec(move || {
            if fd == 3 {
                libc::fcntl(3, libc::F_SETFD, 0);
            } else {
                libc::dup2(fd, 3);
            }
            Ok(())
        });
    }
    let start = Instant::now();
    let mut child = cmd.spawn().unwrap();
    let mut out = child.stdout.take().unwrap();
    let mut ready = [0; 6];
    out.read_exact(&mut ready).unwrap();
    let ready = start.elapsed();
    std::thread::sleep(pause);
    let pid = child.id() as libc::pid_t;
    assert_eq!(unsafe { libc::kill(pid, libc::SIGHUP) }, 0);
    let after_ready = start.elapsed() - ready;
    // long for a busy machine: a shell that does not react shows also after this time
    let end = Instant::now() + LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(common::code_or_signal(status));
        }
        if Instant::now() > end {
            child.kill().unwrap();
            child.wait().unwrap();
            break None;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    // what zsh started is still there and can write when the pipe ends, so not to the end
    let mut rest = [0; 100];
    let n = unsafe {
        libc::fcntl(out.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        libc::read(out.as_raw_fd(), rest.as_mut_ptr().cast(), rest.len())
    };
    drop((read, write));
    if fifo.exists() {
        // The same for what waits for the other end of the fifo. Not closed before the test ends:
        // what zsh started can be late.
        let both = File::options().read(true).write(true).open(&fifo).unwrap();
        std::mem::forget(both);
    }
    let rest = &rest[..n.max(0) as usize];
    HangUp {
        seen: (String::from_utf8_lossy(rest).into_owned(), status),
        sent: Sent { ready, after_ready },
    }
}

/// `rush -c` is no zsh: the hangup ends it, and `kill -l` is still the one of the system.
#[test]
fn rush_itself_keeps_the_defaults() {
    let fx = Fixture::new("signal-rush");
    for (script, code, stdout) in [
        ("kill -HUP $$; echo after", -libc::SIGHUP, ""),
        ("kill -QUIT $$; echo after", -libc::SIGQUIT, ""),
        ("kill -s XCPU $$; echo after", -libc::SIGXCPU, ""),
        ("kill -NOSUCH 1000000; echo $?", 0, "1\n"),
        ("kill -l 11", 0, "SEGV\n"),
    ] {
        let mut cmd = common::command(RUSH);
        cmd.args(["-c", script])
            .current_dir(&fx.dir)
            .env("HOME", &fx.dir)
            .stdin(Stdio::null());
        plain(&mut cmd, None);
        let _watch = Watch::new(format!("rush -c {script:?}"), MOST);
        let o = cmd.output().unwrap();
        assert_eq!(common::code_or_signal(o.status), code, "{script}");
        assert_eq!(
            String::from_utf8_lossy(&o.stdout).to_uppercase(),
            stdout,
            "{script}"
        );
    }
}

/// Issue 319: two threads that start shells at the same time can give one shell the
/// descriptor with which `spawn` of the other one waits. There is no `pipe2`, so it is not
/// close-on-exec at once. A shell that keeps it, and what that shell starts, held `spawn` for
/// ever.
#[test]
fn a_shell_gets_no_descriptor_of_another_spawn() {
    let [_read, write] = pipe();
    // a copy that is not close-on-exec, like the other one just after `pipe`
    let fd = unsafe { libc::fcntl(write.as_raw_fd(), libc::F_DUPFD, 200) };
    assert!(fd >= 200);
    let leaked = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut cmd = common::command("/bin/sh");
    let script = format!("if [ -e /dev/fd/{fd} ]; then echo held; else echo closed; fi");
    cmd.args(["-c", &script]).stdin(Stdio::null());
    plain(&mut cmd, None);
    let _watch = Watch::new("sh with the leaked descriptor".into(), MOST);
    let out = cmd.output().unwrap();
    drop(leaked);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "closed\n");
}

/// Set in the copy of the test process that `a_command_that_does_not_end_is_named` starts.
const STUCK: &str = "KILL_SIGNALS_TEST_STUCK";

/// Issue 319: the job ran until its own limit and did not say which command it waited for.
#[test]
fn a_command_that_does_not_end_is_named() {
    if std::env::var_os(STUCK).is_some() {
        let mut cmd = common::command("/bin/sleep");
        cmd.arg("600");
        plain(&mut cmd, None);
        let mut child = cmd.spawn().unwrap();
        let _watch = Watch::new("the command that stays".into(), Duration::from_secs(2));
        child.wait().unwrap();
        // the report ends `sleep` first, and only the report ends this process
        loop {
            std::thread::park();
        }
    }
    let mut cmd = common::command(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "a_command_that_does_not_end_is_named",
        "--nocapture",
    ])
    .env(STUCK, "1");
    let out = cmd.output().unwrap();
    let report = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{report}");
    for part in ["did not end: the command that stays", "STAT", "sleep 600"] {
        assert!(report.contains(part), "no `{part}` in {report}");
    }
    if cfg!(target_os = "macos") {
        // the stacks, or that the system could not give them
        let stacks = report.contains("Call graph") || report.contains("did not end\n");
        assert!(stacks, "{report}");
    }
}

/// Issue 319: the system killed the copy just after `fork`, and the test waited for ever for
/// the byte that says it is ready.
#[test]
fn a_target_that_ends_early_is_reported() {
    let start = std::panic::catch_unwind(|| Target::start(true).pid);
    let message = start.expect_err("a target that ended is ready");
    let message = message.downcast_ref::<String>().map(String::as_str);
    let message = message.unwrap_or_default();
    assert!(message.contains("ended before it was ready"), "{message}");
}

//! The names of the signals, and what the shell does when it gets one.
//! What zsh, bash and sh do is in docs/issues/011-agent-mode-differs-from-zsh.md (issue 215).

use std::any::Any;
use std::cell::Cell;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

/// The names of `kill -l` on macOS. Linux has other numbers, and no EMT or INFO.
const SIGNALS: &[(&str, i32)] = &[
    ("HUP", libc::SIGHUP),
    ("INT", libc::SIGINT),
    ("QUIT", libc::SIGQUIT),
    ("ILL", libc::SIGILL),
    ("TRAP", libc::SIGTRAP),
    ("ABRT", libc::SIGABRT),
    #[cfg(target_os = "macos")]
    ("EMT", libc::SIGEMT),
    ("FPE", libc::SIGFPE),
    ("KILL", libc::SIGKILL),
    ("BUS", libc::SIGBUS),
    ("SEGV", libc::SIGSEGV),
    ("SYS", libc::SIGSYS),
    ("PIPE", libc::SIGPIPE),
    ("ALRM", libc::SIGALRM),
    ("TERM", libc::SIGTERM),
    ("URG", libc::SIGURG),
    ("STOP", libc::SIGSTOP),
    ("TSTP", libc::SIGTSTP),
    ("CONT", libc::SIGCONT),
    ("CHLD", libc::SIGCHLD),
    ("TTIN", libc::SIGTTIN),
    ("TTOU", libc::SIGTTOU),
    ("IO", libc::SIGIO),
    ("XCPU", libc::SIGXCPU),
    ("XFSZ", libc::SIGXFSZ),
    ("VTALRM", libc::SIGVTALRM),
    ("PROF", libc::SIGPROF),
    ("WINCH", libc::SIGWINCH),
    #[cfg(target_os = "macos")]
    ("INFO", libc::SIGINFO),
    ("USR1", libc::SIGUSR1),
    ("USR2", libc::SIGUSR2),
];

/// The number of a name in capitals and without `SIG`.
pub fn number(name: &str) -> Option<i32> {
    SIGNALS.iter().find(|(n, _)| *n == name).map(|(_, i)| *i)
}

/// The name of a number, without `SIG`. The number 0 is the end of the shell.
pub fn name(signal: i32) -> String {
    match SIGNALS.iter().find(|(_, i)| *i == signal) {
        Some((n, _)) => n.to_string(),
        None if signal == 0 => "EXIT".into(),
        None => signal.to_string(),
    }
}

/// A number in decimal digits that is a signal, or 0.
pub fn digits(s: &str) -> Option<i32> {
    let plain = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let n = s.parse().ok().filter(|n| plain && (0..32).contains(n))?;
    Some(n)
}

/// A person uses these keys for the job, not for the shell.
pub const IGNORED_AT_THE_PROMPT: [i32; 4] =
    [libc::SIGQUIT, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU];

const NSIG: usize = 32;
static PENDING: [AtomicBool; NSIG] = [const { AtomicBool::new(false) }; NSIG];
static ANY_PENDING: AtomicBool = AtomicBool::new(false);

/// The shell has an `EXIT` trap, so a hangup cannot end it inside the handler.
static EXIT_TRAP: AtomicBool = AtomicBool::new(false);

/// The signal arrived.
pub fn note(signal: i32) {
    if let Some(pending) = PENDING.get(signal as usize) {
        pending.store(true, Ordering::Relaxed);
        ANY_PENDING.store(true, Ordering::Relaxed);
    }
}

/// How often a signal of a fault came while its trap waited to run.
static REPEATS: AtomicU32 = AtomicU32::new(0);

extern "C" fn on_signal(signal: libc::c_int) {
    // When rush itself has a fault, the same fault comes again as soon as the handler returns,
    // for ever. macOS gives no other sign: `siginfo_t` is the same as for a signal of `kill`.
    let fault = matches!(
        signal,
        libc::SIGSEGV | libc::SIGBUS | libc::SIGILL | libc::SIGFPE | libc::SIGTRAP
    );
    if fault && pending(signal) && REPEATS.fetch_add(1, Ordering::Relaxed) > 1000 {
        unsafe { libc::signal(signal, libc::SIG_DFL) };
        return;
    }
    note(signal);
}

/// A signal that ends the shell came, and the shell has an `EXIT` trap: it ends as soon as it
/// can run the trap. 0: none. It is a hangup in a shell that stands for zsh, and one of
/// `ENDS_BASH` in bash and sh. A signal with a trap of its own is only in `PENDING`.
static HUNG_UP: AtomicI32 = AtomicI32::new(0);

/// bash and sh run the `EXIT` trap when one of these ends them. Not for QUIT, and not for the
/// signals of a fault.
const ENDS_BASH: [libc::c_int; 11] = [
    libc::SIGHUP,
    libc::SIGINT,
    libc::SIGTERM,
    libc::SIGUSR1,
    libc::SIGUSR2,
    libc::SIGALRM,
    libc::SIGPIPE,
    libc::SIGXCPU,
    libc::SIGXFSZ,
    libc::SIGVTALRM,
    libc::SIGPROF,
];
/// The handlers for `ENDS_BASH` are set: after the trap, the shell ends by the signal.
static ENDS_BY_SIGNAL: AtomicBool = AtomicBool::new(false);
/// The signal that the shell must end by, after its `EXIT` trap.
static DEATH: AtomicI32 = AtomicI32::new(0);
/// What the script did with SIGALRM, while a hangup needs the signal.
static mut ALARM: std::mem::MaybeUninit<libc::sigaction> = std::mem::MaybeUninit::uninit();

extern "C" fn on_hangup(signal: libc::c_int) {
    if !EXIT_TRAP.load(Ordering::Relaxed) {
        end_now(signal);
    }
    if !hung_up() {
        unsafe { libc::sigaction(libc::SIGALRM, std::ptr::null(), (&raw mut ALARM).cast()) };
        HUNG_UP.store(signal, Ordering::Relaxed);
        wake();
        TICKS.store(0, Ordering::Relaxed);
        set(libc::SIGALRM, on_tick as extern "C" fn(_) as usize, 0);
        set_timer(TICK_MICROSECONDS);
    }
}

pub fn hung_up() -> bool {
    HUNG_UP.load(Ordering::Relaxed) != 0
}

fn end_now(signal: libc::c_int) -> ! {
    crate::git::remove_held_locks();
    if ENDS_BY_SIGNAL.load(Ordering::Relaxed) {
        die(signal);
    }
    unsafe { libc::_exit(1) }
}

/// End by the signal, so that the caller sees which one it was.
pub fn die(signal: libc::c_int) -> ! {
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        let mut one: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut one);
        libc::sigaddset(&mut one, signal);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &one, std::ptr::null_mut());
        libc::raise(signal);
        libc::_exit(128 + signal)
    }
}

/// The signal that the shell must end by, now that its `EXIT` trap is over.
pub fn death() -> Option<libc::c_int> {
    Some(DEATH.swap(0, Ordering::Relaxed)).filter(|&signal| signal != 0)
}

/// A hangup interrupts what the shell waits for. It can come just before the shell waits, so
/// it interrupts again and again until the shell gets to the `EXIT` trap.
const TICK_MICROSECONDS: libc::suseconds_t = 20_000;
/// After this time (1 second) the shell ends without the trap. It would have to wait for
/// something that cannot be interrupted, and a hangup must end it.
const MOST_TICKS: u32 = 50;
static TICKS: AtomicU32 = AtomicU32::new(0);

extern "C" fn on_tick(_: libc::c_int) {
    if !CLEANS_UP.load(Ordering::Relaxed) && TICKS.fetch_add(1, Ordering::Relaxed) >= MOST_TICKS {
        end_now(HUNG_UP.load(Ordering::Relaxed));
    }
    // the shell could be in `take_all` when the hangup came
    wake();
}

/// A tool looks at `hung_up` itself and must clean up, however long that takes.
static CLEANS_UP: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")] // for `lighthouse`
pub fn set_cleans_up(on: bool) {
    CLEANS_UP.store(on, Ordering::Relaxed);
}

fn set_timer(microseconds: libc::suseconds_t) {
    let every = libc::timeval {
        tv_sec: 0,
        tv_usec: microseconds,
    };
    let timer = libc::itimerval {
        it_interval: every,
        it_value: every,
    };
    unsafe { libc::setitimer(libc::ITIMER_REAL, &timer, std::ptr::null_mut()) };
}

/// The shell runs the `EXIT` trap now. If a hangup came, the trap has the time that it needs, and
/// another hangup ends neither it nor, as in zsh, a program that it starts.
pub fn take_hangup() {
    let signal = HUNG_UP.load(Ordering::Relaxed);
    if signal == 0 {
        return;
    }
    set_timer(0);
    unsafe {
        libc::sigaction(
            libc::SIGALRM,
            (&raw const ALARM).cast(),
            std::ptr::null_mut(),
        );
    }
    if ENDS_BY_SIGNAL.load(Ordering::Relaxed) {
        // bash: another signal during the trap ends the shell at once
        DEATH.store(signal, Ordering::Relaxed);
        watch_end(false);
    } else {
        unsafe {
            let mut hangup: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut hangup);
            libc::sigaddset(&mut hangup, libc::SIGHUP);
            libc::pthread_sigmask(libc::SIG_BLOCK, &hangup, std::ptr::null_mut());
        }
    }
    HUNG_UP.store(0, Ordering::Relaxed);
}

/// Before `fork` in a shell with an `EXIT` trap: hold a hangup back, so that each process
/// knows whether one came to it. The value is for `release_hangup`.
pub fn hold_hangup() -> Option<libc::sigset_t> {
    if !EXIT_TRAP.load(Ordering::Relaxed) {
        return None;
    }
    unsafe {
        let mut old: libc::sigset_t = std::mem::zeroed();
        let mut hangup: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut hangup);
        libc::sigaddset(&mut hangup, libc::SIGHUP);
        if ENDS_BY_SIGNAL.load(Ordering::Relaxed) {
            for signal in ENDS_BASH {
                libc::sigaddset(&mut hangup, signal);
            }
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &hangup, &mut old);
        Some(old)
    }
}

/// After `fork`, in both processes.
pub fn release_hangup(held: Option<libc::sigset_t>) {
    if let Some(old) = held {
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &old, std::ptr::null_mut()) };
    }
}

/// In the child after `fork`, before `release_hangup`. The hangup of the parent is none of the
/// child: it must do its work to the end, or the next stage of a pipeline would take the half
/// of the data for all of it.
pub fn forget_hangup() {
    DEATH.store(0, Ordering::Relaxed);
    if HUNG_UP.swap(0, Ordering::Relaxed) != 0 {
        // the timer stays with the parent
        unsafe {
            libc::sigaction(
                libc::SIGALRM,
                (&raw const ALARM).cast(),
                std::ptr::null_mut(),
            )
        };
    }
}

/// Whether the shell itself does what the default action does: for a tool that must clean up
/// first. Not when it runs an `EXIT` trap: `hung_up` tells the tool about that.
#[cfg(target_os = "macos")] // for `lighthouse`
pub fn is_default(action: libc::sighandler_t) -> bool {
    action == libc::SIG_DFL
        || action == on_quit as extern "C" fn(_) as usize
        || is_hangup(action) && !EXIT_TRAP.load(Ordering::Relaxed)
}

/// Whether this is the handler with which a hangup ends a shell that stands for zsh.
pub fn is_hangup(action: libc::sighandler_t) -> bool {
    action == on_hangup as extern "C" fn(_) as usize
}

/// What `interruptible` was doing did not end: a hangup came.
pub struct HungUp;

thread_local! {
    /// This thread is in `interruptible`.
    static LEAVES: Cell<bool> = const { Cell::new(false) };
}

/// Run something of the shell that can wait. After a hangup, `leave_if_hung_up` stops it where
/// it is: it must not go on with the half of its input, such as `xargs rm`.
pub fn interruptible<T>(run: impl FnOnce() -> T) -> Result<T, HungUp> {
    if !EXIT_TRAP.load(Ordering::Relaxed) {
        // the handler ends the shell
        return Ok(run());
    }
    let outer = LEAVES.replace(true);
    let result = catch_unwind(AssertUnwindSafe(run));
    LEAVES.set(outer);
    result.or_else(|panic| match panic.downcast::<HungUp>() {
        Ok(_) => Err(HungUp),
        Err(panic) => resume_unwind(panic),
    })
}

/// For a system call that a signal interrupted, before it starts again, and for the end of the
/// input: the hangup can have ended the program that wrote it.
pub fn leave_if_hung_up() {
    if hung_up() && LEAVES.get() {
        resume_unwind(Box::new(HungUp));
    }
}

/// For code that goes on after a panic: this is none.
pub fn pass_on(panic: Box<dyn Any + Send>) -> Box<dyn Any + Send> {
    if panic.is::<HungUp>() {
        resume_unwind(panic);
    }
    panic
}

/// For SIGQUIT, which zsh ignores. This is a handler and not `SIG_IGN`, because a program that the
/// shell starts must have the default action.
extern "C" fn on_quit(_: libc::c_int) {}

fn set(signal: i32, handler: libc::sighandler_t, flags: libc::c_int) {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler;
        libc::sigemptyset(&mut action.sa_mask);
        if handler == on_hangup as extern "C" fn(_) as usize {
            // it must not come into itself for another of the signals that end the shell
            for other in ENDS_BASH {
                libc::sigaddset(&mut action.sa_mask, other);
            }
        }
        action.sa_flags = flags;
        libc::sigaction(signal, &action, std::ptr::null_mut());
    }
}

/// Note the signal, for its trap to run after the command.
pub fn catch(signal: i32) {
    set(signal, on_signal as extern "C" fn(_) as usize, 0);
}

pub fn ignore(signal: i32) {
    unsafe { libc::signal(signal, libc::SIG_IGN) };
}

/// The action that a shell without a trap has. `zsh`: the shell stands for zsh.
pub fn reset(signal: i32, zsh: bool) {
    let watched = ENDS_BY_SIGNAL.load(Ordering::Relaxed) && ENDS_BASH.contains(&signal);
    if zsh && signal == libc::SIGHUP || watched {
        set(signal, on_hangup as extern "C" fn(_) as usize, 0);
    } else {
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
}

/// The shell stands for zsh from now on. Only the first call has an effect: a subshell gets
/// its actions in `Shell::fork`. A signal that is ignored, as under `nohup`, stays ignored.
pub fn start_zsh() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let is_default = |signal| unsafe {
        let mut now: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &mut now) == 0
            && now.sa_sigaction == libc::SIG_DFL
    };
    if is_default(libc::SIGHUP) {
        reset(libc::SIGHUP, true);
    }
    if is_default(libc::SIGQUIT) {
        let handler = on_quit as extern "C" fn(_) as usize;
        set(libc::SIGQUIT, handler, libc::SA_RESTART);
    }
}

pub fn set_exit_trap(there: bool) {
    EXIT_TRAP.store(there, Ordering::Relaxed);
    if !there && ENDS_BY_SIGNAL.load(Ordering::Relaxed) {
        watch_end(false);
    }
}

fn action_of(signal: i32) -> Option<libc::sighandler_t> {
    unsafe {
        let mut now: libc::sigaction = std::mem::zeroed();
        (libc::sigaction(signal, std::ptr::null(), &mut now) == 0).then_some(now.sa_sigaction)
    }
}

pub fn is_ignored(signal: i32) -> bool {
    action_of(signal) == Some(libc::SIG_IGN)
}

/// For an `EXIT` trap of bash and sh: a signal that would end the shell runs the trap first.
/// A signal that is ignored or has a trap of its own stays as it is.
pub fn watch_end(on: bool) {
    ENDS_BY_SIGNAL.store(on, Ordering::Relaxed);
    let ours = on_hangup as extern "C" fn(_) as usize;
    for signal in ENDS_BASH {
        match action_of(signal) {
            Some(libc::SIG_DFL) if on => set(signal, ours, 0),
            Some(action) if !on && action == ours => {
                unsafe { libc::signal(signal, libc::SIG_DFL) };
            }
            _ => {}
        }
    }
}

/// The prompt goes on after the signal. A handler and not `SIG_IGN`: a program that the shell
/// starts gets the default action.
pub fn shrug(signal: i32) {
    set(
        signal,
        on_quit as extern "C" fn(_) as usize,
        libc::SA_RESTART,
    );
}

/// In a subshell: the default action again for a signal of `shrug`.
pub fn unshrug(signal: i32) {
    if action_of(signal) == Some(on_quit as extern "C" fn(_) as usize) {
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
}

extern "C" fn on_child(_: libc::c_int) {}

/// Whether the child `pid` has ended. It does not reap the child.
pub fn has_ended(pid: i32) -> bool {
    let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) != 0 || info.si_pid() != 0
    }
}

/// Sleep until the child `pid` has ended (or has stopped, with `stopped`), or one of `signals`
/// has arrived. It does not reap the child. None of them is lost between the look and the
/// sleep: they are blocked but during the sleep.
pub fn wait_for_child(pid: i32, stopped: bool, signals: &[i32]) -> Option<i32> {
    unsafe {
        let mut block: libc::sigset_t = std::mem::zeroed();
        let mut before: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut block);
        libc::sigaddset(&mut block, libc::SIGCHLD);
        for &signal in signals {
            libc::sigaddset(&mut block, signal);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &block, &mut before);
        // without a handler, the end of a child does not end the sleep
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut old);
        set(libc::SIGCHLD, on_child as extern "C" fn(_) as usize, 0);
        let mut awake = before;
        libc::sigdelset(&mut awake, libc::SIGCHLD);
        let flags = libc::WEXITED
            | libc::WNOHANG
            | libc::WNOWAIT
            | if stopped { libc::WSTOPPED } else { 0 };
        let arrived = loop {
            if let Some(&signal) = signals.iter().find(|&&signal| pending(signal)) {
                break Some(signal);
            }
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let found = libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags);
            // an error: the caller finds it when it waits
            if found != 0 || info.si_pid() != 0 || hung_up() {
                break None;
            }
            libc::sigsuspend(&awake);
        };
        libc::sigaction(libc::SIGCHLD, &old, std::ptr::null_mut());
        libc::pthread_sigmask(libc::SIG_SETMASK, &before, std::ptr::null_mut());
        arrived
    }
}

/// True once for each time the signal arrived since the last call.
pub fn take(signal: i32) -> bool {
    PENDING[signal as usize].swap(false, Ordering::Relaxed)
}

/// Whether the signal arrived and its trap, or the `EXIT` trap after a hangup, has not run yet.
pub fn pending(signal: i32) -> bool {
    PENDING[signal as usize].load(Ordering::Relaxed) || HUNG_UP.load(Ordering::Relaxed) == signal
}

pub fn any_pending() -> bool {
    ANY_PENDING.load(Ordering::Relaxed)
}

/// The shell has something to do after the command that is no signal.
pub fn wake() {
    ANY_PENDING.store(true, Ordering::Relaxed);
}

/// The signals that arrived. Each one is taken.
pub fn take_all() -> impl Iterator<Item = i32> {
    ANY_PENDING.store(false, Ordering::Relaxed);
    REPEATS.store(0, Ordering::Relaxed);
    (1..NSIG as i32).filter(|signal| take(*signal))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn the_names_are_those_of_the_system() {
        let list = std::process::Command::new("/bin/kill").arg("-l").output();
        let list = String::from_utf8(list.unwrap().stdout).unwrap();
        let names: Vec<&str> = list.split_whitespace().collect();
        assert_eq!(names.len(), 31);
        for (n, i) in names.into_iter().zip(1..) {
            assert_eq!(number(n), Some(i));
            assert_eq!(name(i), n);
        }
    }

    #[test]
    fn numbers_and_names_at_the_edge() {
        assert_eq!(number("EXIT"), None);
        assert_eq!(name(0), "EXIT");
        for (text, want) in [("0", Some(0)), ("011", Some(11)), ("31", Some(31))] {
            assert_eq!(digits(text), want);
        }
        for text in ["", "32", "-1", "+1", "9x", "99999999999"] {
            assert_eq!(digits(text), None);
        }
    }

    /// A tool that waits looks for the signal, and must also see the hangup that ends the shell.
    #[test]
    fn a_hangup_is_pending_until_the_exit_trap_runs() {
        let child = unsafe { libc::fork() };
        if child == 0 {
            set_exit_trap(true);
            reset(libc::SIGHUP, true);
            unsafe { libc::raise(libc::SIGHUP) };
            let before = pending(libc::SIGHUP);
            take_hangup();
            unsafe { libc::_exit((!before || pending(libc::SIGHUP)) as i32) };
        }
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
        assert_eq!(status, 0);
    }

    /// A trap must not keep a rush alive that has a fault. In a child process, because it
    /// ends by the signal.
    #[test]
    fn a_fault_ends_the_process_in_spite_of_a_trap() {
        for sent in [false, true] {
            let child = unsafe { libc::fork() };
            if child == 0 {
                unsafe {
                    let none: libc::rlimit = std::mem::zeroed();
                    libc::setrlimit(libc::RLIMIT_CORE, &none);
                    // instead of a loop without an end
                    libc::signal(libc::SIGALRM, libc::SIG_DFL);
                    libc::alarm(20);
                    for signal in [libc::SIGSEGV, libc::SIGBUS] {
                        catch(signal);
                    }
                    if sent {
                        libc::kill(libc::getpid(), libc::SIGSEGV);
                        libc::_exit(!pending(libc::SIGSEGV) as i32);
                    }
                    let page = libc::mmap(
                        std::ptr::null_mut(),
                        1,
                        libc::PROT_NONE,
                        libc::MAP_ANON | libc::MAP_PRIVATE,
                        -1,
                        0,
                    );
                    std::ptr::read_volatile(page.cast::<u8>());
                    libc::_exit(1);
                }
            }
            let mut status = 0;
            assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
            if sent {
                assert_eq!(status, 0);
            } else {
                assert!(libc::WIFSIGNALED(status), "{status}");
                let signal = libc::WTERMSIG(status);
                assert!([libc::SIGSEGV, libc::SIGBUS].contains(&signal), "{signal}");
            }
        }
    }
}

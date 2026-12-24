//! The names of the signals, and what the shell does when it gets one.
//! What zsh, bash and sh do is in docs/issues/011-agent-mode-differs-from-zsh.md (issue 215).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// The names of `kill -l` on macOS. The first one has the number 1.
const NAMES: [&str; 31] = [
    "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "EMT", "FPE", "KILL", "BUS", "SEGV", "SYS",
    "PIPE", "ALRM", "TERM", "URG", "STOP", "TSTP", "CONT", "CHLD", "TTIN", "TTOU", "IO", "XCPU",
    "XFSZ", "VTALRM", "PROF", "WINCH", "INFO", "USR1", "USR2",
];

/// The number of a name in capitals and without `SIG`.
pub fn number(name: &str) -> Option<i32> {
    let i = NAMES.iter().position(|n| *n == name)?;
    Some(i as i32 + 1)
}

/// The name of a number, without `SIG`. The number 0 is the end of the shell.
pub fn name(signal: i32) -> &'static str {
    match signal {
        1..=31 => NAMES[signal as usize - 1],
        _ => "EXIT",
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

extern "C" fn on_hangup(signal: libc::c_int) {
    if EXIT_TRAP.load(Ordering::Relaxed) {
        note(signal);
        return;
    }
    crate::git::remove_held_locks();
    unsafe { libc::_exit(1) }
}

/// zsh ignores SIGQUIT. This is a handler and not `SIG_IGN`, because a program that the
/// shell starts must have the default action.
extern "C" fn on_quit(_: libc::c_int) {}

fn set(signal: i32, handler: libc::sighandler_t, flags: libc::c_int) {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler;
        libc::sigemptyset(&mut action.sa_mask);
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
    if zsh && signal == libc::SIGHUP {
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
}

/// True once for each time the signal arrived since the last call.
pub fn take(signal: i32) -> bool {
    PENDING[signal as usize].swap(false, Ordering::Relaxed)
}

/// Whether the signal arrived and its trap has not run yet.
pub fn pending(signal: i32) -> bool {
    PENDING[signal as usize].load(Ordering::Relaxed)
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

    #[test]
    fn the_names_have_the_numbers_of_the_system() {
        for (n, want) in [
            ("HUP", libc::SIGHUP),
            ("INT", libc::SIGINT),
            ("QUIT", libc::SIGQUIT),
            ("ILL", libc::SIGILL),
            ("TRAP", libc::SIGTRAP),
            ("ABRT", libc::SIGABRT),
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
            ("INFO", libc::SIGINFO),
            ("USR1", libc::SIGUSR1),
            ("USR2", libc::SIGUSR2),
        ] {
            assert_eq!(number(n), Some(want));
            assert_eq!(name(want), n);
        }
        assert_eq!(number("EXIT"), None);
        assert_eq!(name(0), "EXIT");
        for (text, want) in [("0", Some(0)), ("011", Some(11)), ("31", Some(31))] {
            assert_eq!(digits(text), want);
        }
        for text in ["", "32", "-1", "+1", "9x", "99999999999"] {
            assert_eq!(digits(text), None);
        }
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

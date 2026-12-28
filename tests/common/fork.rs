//! What a test with more than one thread does so that `fork` does not hang it. `spawn` with a
//! `pre_exec` is a `fork` too.

use std::os::unix::process::CommandExt;
use std::process::Command;
#[cfg(target_os = "macos")]
use std::sync::Once;

/// Call before `fork`. macOS can end the new process at once when another thread is in the
/// middle of the first call into `libsystem_notify` ("os_once_t is corrupt"), so that call is
/// over before the test forks.
pub fn before_fork() {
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
pub fn descriptors() -> libc::c_int {
    unsafe { libc::getdtablesize() }.min(4096)
}

/// The child of `cmd` gets no descriptor but 0, 1, 2 and what a later `pre_exec` gives it.
/// Another thread can be between `pipe` and close-on-exec, and a child that keeps the pipe with
/// which `spawn` of that thread waits holds it for ever (issue 319).
pub fn no_other_descriptors(cmd: &mut Command) {
    before_fork();
    let descriptors = descriptors();
    unsafe {
        cmd.pre_exec(move || {
            for fd in 3..descriptors {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
}

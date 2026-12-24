//! SIGINT, SIGTERM, SIGHUP and SIGQUIT while Chrome runs: rush first ends Chrome and removes its
//! files (027 section 6.2). `Drop` does not run when a signal ends rush, so the handler only
//! notes the signal; whoever waits for Chrome looks for it.

use crate::sys;
use std::sync::atomic::{AtomicI32, Ordering};

const SIGNALS: [libc::c_int; 4] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];

static RECEIVED: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_signal(signal: libc::c_int) {
    // The first one counts.
    let _ = RECEIVED.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst);
}

/// Holds the signals that would end rush. When it is dropped, a signal that came ends rush,
/// with 128 and its number as the status: official Lighthouse has that for SIGINT and SIGTERM. It must be the last to go.
pub(super) struct Hold {
    old: Vec<(libc::c_int, libc::sigaction)>,
}

impl Hold {
    /// A signal that is ignored, or that the shell catches, keeps its handler.
    pub fn new() -> Hold {
        RECEIVED.store(0, Ordering::SeqCst);
        crate::signal::set_cleans_up(true);
        let mut old = Vec::new();
        for signal in SIGNALS {
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, std::ptr::null(), &mut action) != 0
                    || !crate::signal::is_default(action.sa_sigaction)
                {
                    continue;
                }
                old.push((signal, action));
                action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
                action.sa_flags = 0;
                libc::sigaction(signal, &action, std::ptr::null_mut());
            }
        }
        Hold { old }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        for (signal, action) in &self.old {
            unsafe { libc::sigaction(*signal, action, std::ptr::null_mut()) };
        }
        crate::signal::set_cleans_up(false);
        let signal = RECEIVED.swap(0, Ordering::SeqCst);
        if signal != 0 {
            sys::exit_process(128 + signal);
        }
    }
}

/// The signal that asks to stop: one that `Hold` holds, or one that the shell caught.
pub(super) fn received() -> Option<libc::c_int> {
    match RECEIVED.load(Ordering::SeqCst) {
        0 if crate::signal::hung_up() => Some(libc::SIGHUP),
        0 => SIGNALS
            .into_iter()
            .find(|&signal| crate::signal::pending(signal)),
        signal => Some(signal),
    }
}

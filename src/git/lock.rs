//! The lock files of native git writes. The design is in
//! docs/issues/015-git-writes-and-network.md (issue 197).
//!
//! `Drop` does not run when a signal ends rush, so while a lock is held a handler removes it.
//! rush runs native git on its only thread, so the handler never runs beside the code here.

use std::ffi::CString;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, Ordering};

const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

/// The locks that the handler removes. Today at most two are held at the same time.
static HELD: [AtomicPtr<Held>; 4] = [const { AtomicPtr::new(std::ptr::null_mut()) }; 4];

/// Which file rush created, so that no other one is removed.
struct Held {
    path: CString,
    dev: libc::dev_t,
    ino: libc::ino_t,
}

impl Held {
    /// Async-signal-safe.
    fn remove(&self) {
        unsafe {
            let mut now: libc::stat = std::mem::zeroed();
            if libc::lstat(self.path.as_ptr(), &mut now) == 0
                && now.st_dev == self.dev
                && now.st_ino == self.ino
            {
                libc::unlink(self.path.as_ptr());
            }
        }
    }
}

/// For a handler that ends rush. The handler here is set only where the action is the default.
/// Async-signal-safe.
pub fn remove_held_locks() {
    for slot in &HELD {
        if let Some(held) = unsafe { slot.load(Ordering::SeqCst).as_ref() } {
            held.remove();
        }
    }
}

/// Removes the locks, and then lets the signal end rush as it does without a handler.
extern "C" fn on_signal(signal: libc::c_int) {
    remove_held_locks();
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        // the signal is blocked until the handler returns
        libc::raise(signal);
    }
}

fn handler() -> libc::sighandler_t {
    on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t
}

fn signal_set() -> libc::sigset_t {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in SIGNALS {
            libc::sigaddset(&mut set, signal);
        }
        // after a hangup it ends a shell that stands for zsh: see `signal::on_tick`
        libc::sigaddset(&mut set, libc::SIGALRM);
        set
    }
}

/// Changes the handler of each signal whose handler is `from`.
fn replace_handler(from: libc::sighandler_t, to: libc::sighandler_t) {
    for signal in SIGNALS {
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signal, std::ptr::null(), &mut action) == 0
                && action.sa_sigaction == from
            {
                action.sa_sigaction = to;
                action.sa_mask = signal_set();
                action.sa_flags = 0;
                libc::sigaction(signal, &action, std::ptr::null_mut());
            }
        }
    }
}

/// Holds the signals back: between the creation of a lock and its entry in `HELD`, and while a
/// command has steps that belong together.
pub(crate) struct HeldSignals(libc::sigset_t);

impl HeldSignals {
    pub(crate) fn new() -> Self {
        unsafe {
            let mut old: libc::sigset_t = std::mem::zeroed();
            libc::pthread_sigmask(libc::SIG_BLOCK, &signal_set(), &mut old);
            HeldSignals(old)
        }
    }

    /// Whether a signal waits that ends rush when it is let through. Not one that is ignored or
    /// trapped, or that was held back before, as in the `EXIT` trap after a hangup. A lock must
    /// be held: then the handler shows which ones end rush.
    pub(crate) fn will_end_rush(&self) -> bool {
        if crate::signal::hung_up() {
            return true;
        }
        unsafe {
            let mut waiting: libc::sigset_t = std::mem::zeroed();
            libc::sigpending(&mut waiting);
            SIGNALS.into_iter().any(|signal| {
                let mut action: libc::sigaction = std::mem::zeroed();
                libc::sigismember(&waiting, signal) == 1
                    && libc::sigismember(&self.0, signal) == 0
                    && libc::sigaction(signal, std::ptr::null(), &mut action) == 0
                    && (action.sa_sigaction == handler()
                        || crate::signal::is_hangup(action.sa_sigaction))
            })
        }
    }
}

impl Drop for HeldSignals {
    fn drop(&mut self) {
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut());
        }
    }
}

/// A lock file that rush created. It is removed on drop and when a signal ends rush, unless
/// it was renamed. It stays open, so that no other file can get its inode.
pub(crate) struct LockFile {
    path: PathBuf,
    file: File,
    held: *mut Held,
    renamed: bool,
}

impl LockFile {
    pub(crate) fn create(path: &Path) -> io::Result<Self> {
        let c_path = CString::new(path.as_os_str().as_bytes())?;
        let blocked = HeldSignals::new();
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let meta = file.metadata().inspect_err(|_| {
            let _ = std::fs::remove_file(path);
        })?;
        let held = Box::into_raw(Box::new(Held {
            path: c_path,
            dev: meta.dev() as libc::dev_t,
            ino: meta.ino() as libc::ino_t,
        }));
        for slot in &HELD {
            if slot
                .compare_exchange(
                    std::ptr::null_mut(),
                    held,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                )
                .is_ok()
            {
                break;
            }
        }
        // a signal that is ignored or trapped does not end rush: its handler stays
        replace_handler(libc::SIG_DFL, handler());
        drop(blocked);
        pause_for_test(path);
        Ok(LockFile {
            path: path.to_path_buf(),
            file,
            held,
            renamed: false,
        })
    }

    pub(crate) fn write(&self, data: &[u8]) -> io::Result<()> {
        (&self.file).write_all(data)
    }

    pub(crate) fn metadata(&self) -> io::Result<Metadata> {
        self.file.metadata()
    }

    /// Makes the lock file the file that it locks.
    pub(crate) fn rename(mut self, to: &Path) -> io::Result<()> {
        std::fs::rename(&self.path, to)?;
        self.renamed = true;
        Ok(())
    }
}

impl Drop for LockFile {
    fn drop(&mut self) {
        let _blocked = HeldSignals::new();
        // the box lives until the end of this function
        let held = unsafe { Box::from_raw(self.held) };
        if !self.renamed {
            held.remove();
        }
        for slot in &HELD {
            let _ = slot.compare_exchange(
                self.held,
                std::ptr::null_mut(),
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
        if HELD
            .iter()
            .all(|slot| slot.load(Ordering::SeqCst).is_null())
        {
            replace_handler(handler(), libc::SIG_DFL);
        }
    }
}

/// Stops after a lock was taken, so that a test can act while rush holds it. With
/// `RUSH_TEST_LOCK_PAUSE=<dir>`, rush writes `<dir>/ready` and waits for `<dir>/go`. A file
/// `<dir>/at` limits this to the locks with the name in it. Not in the unit tests: one takes a
/// lock after `fork`, where to read the environment can block for ever.
#[cfg(all(debug_assertions, not(test)))]
fn pause_for_test(lock: &Path) {
    let Some(dir) = std::env::var_os("RUSH_TEST_LOCK_PAUSE") else {
        return;
    };
    let dir = Path::new(&dir);
    if std::fs::read_to_string(dir.join("at"))
        .is_ok_and(|name| lock.file_name() != Some(name.as_ref()))
    {
        return;
    }
    if let Err(e) = std::fs::write(dir.join("ready"), lock.as_os_str().as_encoded_bytes()) {
        // nobody would know to let rush go on
        eprintln!("rush: RUSH_TEST_LOCK_PAUSE: cannot write ready: {e}");
        return;
    }
    // not for ever, if the test is gone
    for _ in 0..6000 {
        if dir.join("go").exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(any(not(debug_assertions), test))]
fn pause_for_test(_lock: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn handlers() -> [libc::sighandler_t; 3] {
        SIGNALS.map(|signal| unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut action);
            action.sa_sigaction
        })
    }

    /// In a child process: other tests change the handlers and take locks at the same time.
    #[test]
    fn the_handlers_are_set_only_while_a_lock_is_held() {
        let dir = std::env::temp_dir().join(format!("rush-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (index, head) = (dir.join("index.lock"), dir.join("HEAD.lock"));
        let child = unsafe { libc::fork() };
        if child == 0 {
            for slot in &HELD {
                slot.store(std::ptr::null_mut(), Ordering::SeqCst);
            }
            unsafe {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::signal(libc::SIGTERM, libc::SIG_IGN);
                libc::signal(libc::SIGHUP, libc::SIG_DFL);
            }
            let before = [libc::SIG_DFL, libc::SIG_IGN, libc::SIG_DFL];
            let during = [handler(), libc::SIG_IGN, handler()];
            let outer = LockFile::create(&index);
            let inner = LockFile::create(&head);
            let mut ok = handlers() == during;
            drop(inner);
            ok &= handlers() == during && !head.exists();
            drop(outer);
            ok &= handlers() == before && !index.exists();
            unsafe { libc::_exit(!ok as libc::c_int) };
        }
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(status, 0);
    }

    #[test]
    fn drop_removes_only_the_file_that_was_created() {
        let dir = std::env::temp_dir().join(format!("rush-lock-other-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.lock");
        let lock = LockFile::create(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "theirs").unwrap();
        drop(lock);
        let left = std::fs::read_to_string(&path);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(left.unwrap(), "theirs");
    }
}

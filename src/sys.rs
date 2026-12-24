//! Thin wrappers over libc calls.

use crate::raw;
use std::ffi::{CStr, CString};

/// Flush LLVM source-based coverage counters when built under `cargo llvm-cov`.
/// Compiles to a zero-cost no-op in non-coverage builds.
#[inline]
pub fn flush_coverage() {
    #[cfg(coverage)]
    unsafe {
        extern "C" {
            fn __llvm_profile_write_file() -> libc::c_int;
        }
        __llvm_profile_write_file();
    }
}

/// Terminate the process immediately with `code`, flushing LLVM coverage data first
/// when built under `#[cfg(coverage)]`.
#[inline]
pub fn exit_process(code: i32) -> ! {
    flush_coverage();
    unsafe { libc::_exit(code) }
}

pub fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

pub fn strerror(e: i32) -> String {
    unsafe {
        let p = libc::strerror(e);
        if p.is_null() {
            return format!("error {e}");
        }
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

pub fn write_all(fd: i32, mut b: &[u8]) -> bool {
    while !b.is_empty() {
        let n = unsafe { libc::write(fd, b.as_ptr() as *const libc::c_void, b.len()) };
        if n < 0 {
            if errno() == libc::EINTR {
                continue;
            }
            return false;
        }
        b = &b[n as usize..];
    }
    true
}

pub fn read_fd(fd: i32, buf: &mut [u8]) -> isize {
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n < 0 && errno() == libc::EINTR {
            crate::signal::leave_if_hung_up();
            continue;
        }
        if n == 0 {
            crate::signal::leave_if_hung_up();
        }
        return n;
    }
}

/// Write a message with the `rush: ` prefix to standard error.
pub fn err(msg: &str) {
    let mut s = String::with_capacity(msg.len() + 8);
    s.push_str("rush: ");
    s.push_str(msg);
    s.push('\n');
    write_all(2, &raw::bytes(&s));
}

/// Write a message to standard error with no prefix.
pub fn err_raw(msg: &str) {
    let mut s = String::with_capacity(msg.len() + 1);
    s.push_str(msg);
    s.push('\n');
    write_all(2, &raw::bytes(&s));
}

/// A string for the system: the bytes that `s` stands for (see `raw`).
pub fn cstr(s: &str) -> CString {
    c_bytes(&raw::bytes(s))
}

/// A string for the system that did not come from the shell: a name that a tool read in
/// a folder, or a value of `std::env`. It is its own bytes.
pub fn plain(s: &str) -> CString {
    c_bytes(s.as_bytes())
}

fn c_bytes(b: &[u8]) -> CString {
    CString::new(b).unwrap_or_else(|_| {
        let b: Vec<u8> = b.iter().copied().filter(|b| *b != 0).collect();
        CString::new(b).unwrap_or_default()
    })
}

pub fn set_cloexec(fd: i32) {
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFD);
        if fl >= 0 {
            libc::fcntl(fd, libc::F_SETFD, fl | libc::FD_CLOEXEC);
        }
    }
}

pub fn pipe_cloexec() -> Option<(i32, i32)> {
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return None;
    }
    set_cloexec(fds[0]);
    set_cloexec(fds[1]);
    Some((fds[0], fds[1]))
}

/// Duplicate `fd` to a descriptor >= 10 that closes on exec. Returns -1 if `fd` is not open.
pub fn dup_cloexec(fd: i32) -> i32 {
    unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10) }
}

pub fn close(fd: i32) {
    unsafe {
        libc::close(fd);
    }
}

pub fn dup2(from: i32, to: i32) -> bool {
    loop {
        let r = unsafe { libc::dup2(from, to) };
        if r < 0 && errno() == libc::EINTR {
            continue;
        }
        return r >= 0;
    }
}

pub fn open(path: &str, flags: i32, mode: u32) -> i32 {
    open_c(&cstr(path), flags, mode)
}

/// `open` for a path that did not come from the shell (see `plain`).
pub fn open_plain(path: &str, flags: i32, mode: u32) -> i32 {
    open_c(&plain(path), flags, mode)
}

fn open_c(c: &CStr, flags: i32, mode: u32) -> i32 {
    loop {
        let fd = unsafe { libc::open(c.as_ptr(), flags, mode as libc::c_uint) };
        if fd < 0 && errno() == libc::EINTR {
            // the other end of a fifo
            crate::signal::leave_if_hung_up();
            continue;
        }
        return fd;
    }
}

pub fn isatty(fd: i32) -> bool {
    unsafe { libc::isatty(fd) == 1 }
}

pub fn read_all(fd: i32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 16384];
    loop {
        let n = read_fd(fd, &mut buf);
        if n <= 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
    }
    out
}

/// A pipeline consumer owns its parsing state. Leave only unconsumed bytes in
/// the buffer and return the exit status at EOF (or earlier to stop upstream).
pub(crate) type Filter = Box<dyn FnMut(&mut Vec<u8>, bool, &mut Io) -> Option<i32>>;

struct Link {
    filter: Filter,
    out: Io,
    status: Option<i32>,
}

/// Buffered output for builtins. Capture and pipeline destinations both
/// count as non-terminal output, even when the shell itself has a tty.
pub struct Io {
    pub buf: Vec<u8>,
    pub capture: bool,
    pub failed: bool,
    flush_at: usize,
    next: Option<Box<Link>>,
}

impl Io {
    const BLOCK: usize = 65536;

    pub fn fd() -> Io {
        Io {
            buf: Vec::new(),
            capture: false,
            failed: false,
            flush_at: Self::BLOCK,
            next: None,
        }
    }
    pub fn capture() -> Io {
        Io {
            capture: true,
            flush_at: usize::MAX,
            ..Io::fd()
        }
    }
    pub fn pipe(filter: Filter, out: Io) -> Io {
        Io {
            capture: true,
            next: Some(Box::new(Link {
                filter,
                out,
                status: None,
            })),
            ..Io::fd()
        }
    }

    pub fn is_pipe(&self) -> bool {
        self.next.is_some()
    }

    pub fn write(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
        if self.buf.len() >= self.flush_at {
            self.flush();
        }
    }
    pub fn str(&mut self, s: &str) {
        self.write(s.as_bytes());
    }
    /// Text of the shell: the bytes that it stands for (see `raw`).
    pub fn text(&mut self, s: &str) {
        self.write(&raw::bytes(s));
    }
    pub fn flush(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        if self.next.is_some() {
            self.push(false);
        } else if !self.capture {
            if !self.failed && !write_all(1, &self.buf) {
                self.failed = true;
            }
            self.buf.clear();
        }
    }

    // Flush a chunk before another possibly blocking read. A consumer such
    // as head may have enough data without the writer ever reaching EOF.
    pub fn pipe_closed(&mut self) -> bool {
        if self.next.is_some() && !self.buf.is_empty() {
            self.push(false);
        }
        self.failed
    }

    fn push(&mut self, eof: bool) {
        let link = self.next.as_mut().unwrap();
        if !self.failed {
            link.status = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (link.filter)(&mut self.buf, eof, &mut link.out)
            })) {
                Ok(status) => status,
                Err(panic) => {
                    crate::signal::pass_on(panic);
                    err("pipeline: internal error");
                    Some(1)
                }
            };
            self.failed = link.status.is_some() || (!eof && link.out.pipe_closed());
        }
        if self.failed {
            self.buf.clear();
        }
        // A partial line, or the input of a tool like sort, stays here.
        self.flush_at = self.buf.len().saturating_add(Self::BLOCK);
    }

    /// Deliver EOF in logical stage order. A closed consumer is never
    /// called again, including when its upstream still had buffered bytes.
    pub fn finish_pipe(mut self, mut status: i32, pipefail: bool) -> i32 {
        while self.next.is_some() {
            self.push(true);
            let link = self.next.take().unwrap();
            let code = link.status.unwrap_or(0);
            if code != 0 || !pipefail {
                status = code;
            }
            self = link.out;
        }
        self.flush();
        status
    }
}

/// Read the file from its start.
pub fn seek_start(fd: i32) {
    unsafe {
        libc::lseek(fd, 0, libc::SEEK_SET);
    }
}

/// True if this process may read the file.
pub fn readable(path: &str) -> bool {
    unsafe { libc::access(plain(path).as_ptr(), libc::R_OK) == 0 }
}

/// Outcome of an APFS Copy-on-Write `clonefileat` attempt.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[allow(dead_code)]
pub enum CloneOutcome {
    Cloned,
    UnsupportedFs,
    Failed(i32),
}

/// Clone a single file entry from `src_dirfd/src_name` to `dst_dirfd/dst_name`
/// without following symlinks (`CLONE_NOFOLLOW`).
#[cfg(target_os = "macos")]
pub fn clonefileat_nofollow(
    src_dirfd: i32,
    src_name: &CStr,
    dst_dirfd: i32,
    dst_name: &CStr,
) -> CloneOutcome {
    const CLONE_NOFOLLOW: u32 = 0x0001;
    extern "C" {
        fn clonefileat(
            src_dirfd: libc::c_int,
            src: *const libc::c_char,
            dst_dirfd: libc::c_int,
            dst: *const libc::c_char,
            flags: u32,
        ) -> libc::c_int;
    }

    loop {
        let rc = unsafe {
            clonefileat(
                src_dirfd,
                src_name.as_ptr(),
                dst_dirfd,
                dst_name.as_ptr(),
                CLONE_NOFOLLOW,
            )
        };
        if rc == 0 {
            return CloneOutcome::Cloned;
        }
        let e = errno();
        if e == libc::EINTR {
            continue;
        }
        if e == libc::EXDEV || e == libc::ENOTSUP || e == libc::EOPNOTSUPP {
            return CloneOutcome::UnsupportedFs;
        }
        return CloneOutcome::Failed(e);
    }
}

/// Non-macOS fallback: APFS `clonefileat` is unavailable.
#[cfg(not(target_os = "macos"))]
pub fn clonefileat_nofollow(
    _src_dirfd: i32,
    _src_name: &CStr,
    _dst_dirfd: i32,
    _dst_name: &CStr,
) -> CloneOutcome {
    CloneOutcome::UnsupportedFs
}

/// Open a directory read-only with `O_DIRECTORY | O_CLOEXEC`.
pub fn open_dir_ro_cloexec(path: &std::path::Path) -> Option<i32> {
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    loop {
        let fd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            if errno() == libc::EINTR {
                continue;
            }
            return None;
        }
        return Some(fd);
    }
}

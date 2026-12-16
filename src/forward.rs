//! Run a single external filter on input already accepted by a group.
//! Write the buffered prefix and subsequent chunks once. When the output
//! feeds another in-process stage, drain it while writing to avoid deadlock.
use crate::sys::{self, Io};
use crate::tools;
use std::process::{Command, Stdio};

pub fn exit_status_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    if let Some(code) = status.code() {
        code
    } else if let Some(sig) = status.signal() {
        128 + sig
    } else {
        1
    }
}

pub struct Forward(std::process::Child);

impl Forward {
    pub fn new(cmd: &mut Command, capture: bool) -> std::io::Result<Self> {
        use std::os::fd::AsRawFd;
        cmd.stdin(Stdio::piped());
        if capture {
            cmd.stdout(Stdio::piped());
        }
        let mut host = Self(cmd.spawn()?);
        let fd = host.0.stdin.as_mut().unwrap().as_raw_fd();
        #[cfg(target_os = "macos")]
        unsafe {
            libc::fcntl(fd, libc::F_SETNOSIGPIPE, 1);
        }
        if capture && unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(host)
    }

    pub fn push(&mut self, data: &mut Vec<u8>, eof: bool, io: &mut Io) -> Option<i32> {
        let ok = self.send(data, io);
        data.clear();
        (eof || !ok).then(|| self.finish(io, ok))
    }

    fn send(&mut self, mut bytes: &[u8], io: &mut Io) -> bool {
        use std::io::{ErrorKind, Write};
        use std::os::fd::AsRawFd;
        let stdin = self.0.stdin.as_mut().unwrap();
        let Some(stdout) = &self.0.stdout else {
            return stdin.write_all(bytes).is_ok();
        };
        let mut fds = [
            libc::pollfd {
                fd: stdin.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            },
            libc::pollfd {
                fd: stdout.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let mut buf = [0u8; 16384];
        while !bytes.is_empty() {
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                if sys::errno() == libc::EINTR {
                    continue;
                }
                return false;
            }
            if fds[1].revents != 0 {
                let n = sys::read_fd(fds[1].fd, &mut buf);
                if n <= 0 {
                    return false;
                }
                io.write(&buf[..n as usize]);
                if io.pipe_closed() {
                    return false;
                }
            }
            if fds[0].revents != 0 {
                match stdin.write(bytes) {
                    Ok(0) => return false,
                    Ok(n) => bytes = &bytes[n..],
                    Err(e)
                        if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                    Err(_) => return false,
                }
            }
        }
        true
    }

    fn finish(&mut self, io: &mut Io, mut ok: bool) -> i32 {
        use std::os::fd::AsRawFd;
        drop(self.0.stdin.take());
        if let Some(stdout) = self.0.stdout.take() {
            ok &= tools::copy_fd(stdout.as_raw_fd(), io).is_ok();
        }
        match self.0.wait() {
            Ok(status) if ok || !status.success() => exit_status_code(status),
            _ => 1,
        }
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        // Also reap on a read error or when downstream stopped early.
        drop(self.0.stdin.take());
        drop(self.0.stdout.take());
        let _ = self.0.wait();
    }
}

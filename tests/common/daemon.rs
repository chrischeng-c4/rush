//! `gh`／`glab` 測試共用：啟動自己的 `rush --daemon`，結束時停掉它。

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Waits until the daemon `child` itself answers on `rpc.sock`. `rush stats` cannot show this:
/// when no daemon runs, it reads the `stats.json` that the last one left.
pub fn wait_for_reply(child: &mut Child, dir: &Path) {
    let pid = format!("\"daemon_pid\":{},", child.id());
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let reply = status_reply(dir).unwrap_or_else(|e| e.to_string());
        if reply.contains(&pid) {
            return;
        }
        let ended = child.try_wait().unwrap();
        assert!(ended.is_none(), "the daemon ended: {ended:?}");
        assert!(Instant::now() < end, "no reply with {pid} in time: {reply}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn status_reply(dir: &Path) -> std::io::Result<String> {
    let mut stream = UnixStream::connect(dir.join("rpc.sock"))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(b"{\"op\":\"status\"}\n")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    Ok(line)
}

pub struct DaemonGuard {
    child: Child,
    pub dir: PathBuf,
}

impl DaemonGuard {
    pub fn start(dir: &Path, extra_env: &[(&str, &str)]) -> Self {
        Self::start_with(super::command(super::RUSH), dir, extra_env)
    }

    pub fn start_forge(dir: &Path, extra_env: &[(&str, &str)]) -> Self {
        Self::start_with(super::forge_command(super::RUSH), dir, extra_env)
    }

    fn start_with(mut cmd: std::process::Command, dir: &Path, extra_env: &[(&str, &str)]) -> Self {
        cmd.args(["--daemon", "--dir"])
            .arg(dir)
            .args(["--gate-limit", "4"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn rush --daemon");
        let sock = dir.join("rpc.sock");
        let fifo = dir.join("rpc.fifo");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if (sock.exists() && UnixStream::connect(&sock).is_ok()) || fifo.exists() {
                let guard = DaemonGuard {
                    child,
                    dir: dir.to_path_buf(),
                };
                let resp = guard.rpc("{\"op\":\"status\"}");
                if resp.contains("\"ok\":true") {
                    return guard;
                }
                std::mem::forget(guard);
                unreachable!();
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("rush --daemon did not start in time");
    }

    pub fn rpc(&self, req_line: &str) -> String {
        if let Ok(mut stream) = UnixStream::connect(self.dir.join("rpc.sock")) {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream.write_all(req_line.as_bytes()).unwrap();
            stream.write_all(b"\n").unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            return line;
        }
        // FIFO fallback when UDS is blocked
        let pid = std::process::id();
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let reply_name = format!("test-reply-{pid}-{seq}.fifo");
        let reply_path = self.dir.join(&reply_name);
        let c = std::ffi::CString::new(reply_path.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&reply_path);
        unsafe {
            assert_eq!(libc::mkfifo(c.as_ptr(), 0o600), 0);
        }
        let rfd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        assert!(rfd >= 0);

        let trimmed = req_line.trim();
        let injected = format!(
            "{},\"reply\":\"{reply_name}\"}}\n",
            trimmed.trim_end_matches('}')
        );
        let rpc_fifo = self.dir.join("rpc.fifo");
        let rc = std::ffi::CString::new(rpc_fifo.to_str().unwrap()).unwrap();
        let wfd = unsafe { libc::open(rc.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
        assert!(wfd >= 0);
        unsafe {
            libc::write(
                wfd,
                injected.as_ptr() as *const libc::c_void,
                injected.len(),
            );
            libc::close(wfd);
        }

        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let n = unsafe { libc::read(rfd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n > 0 {
                out.extend_from_slice(&buf[..n as usize]);
                if out.contains(&b'\n') {
                    break;
                }
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
        unsafe {
            libc::close(rfd);
        }
        let _ = std::fs::remove_file(&reply_path);
        String::from_utf8_lossy(&out).into_owned()
    }

    pub fn stop(mut self) {
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let _ = self.child.wait();
    }
}

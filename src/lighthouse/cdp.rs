//! The Chrome DevTools Protocol over `--remote-debugging-pipe`: JSON messages, each with a
//! NUL after it (027 section 6.3). No wait is without an end.

use super::{js, signals};
use crate::ipc::{set_nonblock, Json};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

/// More than Chrome sends in one message; without a limit it could fill the memory.
const MAX_MESSAGE: usize = 512 << 20;

/// How deep a message can be nested. Chrome itself cannot send more than 300 levels.
const DEEPEST: usize = 512;

#[derive(Debug)]
pub(super) enum Error {
    /// A signal asks to stop.
    Interrupted(libc::c_int),
    /// Chrome closed the pipe or ended.
    Closed,
    /// No answer to this method: `PROTOCOL_TIMEOUT` of official Lighthouse.
    Timeout(String),
    Failed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Interrupted(signal) => write!(f, "interrupted by signal {signal}"),
            Error::Closed => f.write_str("Chrome closed the connection."),
            Error::Timeout(method) => write!(
                f,
                "Waiting for DevTools protocol response has exceeded the allotted time. (Method: {method})"
            ),
            Error::Failed(message) => f.write_str(message),
        }
    }
}

pub(super) struct Cdp {
    to: std::fs::File,
    from: std::fs::File,
    chrome: libc::pid_t,
    /// What Chrome did not take yet. After a timeout the rest of a message still has to go out.
    output: Vec<u8>,
    /// What Chrome sent and nobody took yet; the first `searched` bytes have no NUL.
    input: Vec<u8>,
    searched: usize,
    events: VecDeque<Json>,
    last_id: i64,
}

impl Cdp {
    /// `chrome` is a child of rush that nobody waited for yet.
    pub fn new(to: std::fs::File, from: std::fs::File, chrome: libc::pid_t) -> Cdp {
        set_nonblock(to.as_raw_fd());
        set_nonblock(from.as_raw_fd());
        // SIGPIPE would end rush before it cleans up.
        unsafe { libc::fcntl(to.as_raw_fd(), libc::F_SETNOSIGPIPE, 1) };
        Cdp {
            to,
            from,
            chrome,
            output: Vec::new(),
            input: Vec::new(),
            searched: 0,
            events: VecDeque::new(),
            last_id: 0,
        }
    }

    /// Send a command to the browser, or to the target of a session. It goes out while rush
    /// waits for something. The result is the `id` of its answer.
    pub fn send(&mut self, session: Option<&str>, method: &str, params: Json) -> i64 {
        self.last_id += 1;
        let mut message = vec![
            ("id".into(), Json::Int(self.last_id)),
            ("method".into(), Json::Str(method.into())),
            ("params".into(), params),
        ];
        if let Some(session) = session {
            message.push(("sessionId".into(), Json::Str(session.into())));
        }
        self.output
            .extend_from_slice(Json::Object(message).to_json_string().as_bytes());
        self.output.push(0);
        self.last_id
    }

    /// The next message, an answer or an event, or `None` when the time is up.
    pub fn receive(&mut self, until: Instant) -> Result<Option<Json>, Error> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Ok(Some(event));
            }
            if let Some(message) = self.message()? {
                return Ok(Some(message));
            }
            if !self.exchange(until)? {
                return Ok(None);
            }
        }
    }

    /// What an answer to `method` says.
    pub fn answer(mut message: Json, method: &str) -> Result<Json, Error> {
        if let Some(error) = message.get("error") {
            let why = error.get_str("message").unwrap_or("unknown error");
            let data = error.get("data").and_then(Json::as_str);
            let data = data.map_or(String::new(), |data| format!(" {data}"));
            return Err(Error::Failed(format!(
                "Protocol error ({method}): {why}{data}"
            )));
        }
        Ok(take(&mut message, "result"))
    }

    /// Send a command to the browser and wait for its result. Events that arrive before it
    /// are kept.
    pub fn call(&mut self, method: &str, params: Json, limit: Duration) -> Result<Json, Error> {
        let sent = self.send(None, method, params);
        let until = Instant::now() + limit;
        loop {
            while let Some(message) = self.message()? {
                match message.get_i64("id") {
                    None => self.events.push_back(message),
                    Some(id) if id == sent => return Cdp::answer(message, method),
                    // The late answer to a command that timed out.
                    Some(_) => {}
                }
            }
            if !self.exchange(until)? {
                return Err(Error::Timeout(method.into()));
            }
        }
    }

    /// The next event, or `None` when none arrives in time.
    pub fn event(&mut self, limit: Duration) -> Result<Option<Json>, Error> {
        let until = Instant::now() + limit;
        loop {
            if let Some(event) = self.events.pop_front() {
                return Ok(Some(event));
            }
            while let Some(message) = self.message()? {
                if message.get("id").is_none() {
                    self.events.push_back(message);
                }
            }
            if self.events.is_empty() && !self.exchange(until)? {
                return Ok(None);
            }
        }
    }

    /// Take a complete message out of the input.
    fn message(&mut self) -> Result<Option<Json>, Error> {
        let Some(at) = self.input[self.searched..].iter().position(|&b| b == 0) else {
            self.searched = self.input.len();
            if self.searched > MAX_MESSAGE {
                return Err(Error::Failed(
                    "Chrome sent a message that is too long.".into(),
                ));
            }
            return Ok(None);
        };
        let end = self.searched + at;
        let text = String::from_utf8_lossy(&self.input[..end]).into_owned();
        // A page can have half of a character in its texts.
        let message = Json::parse_deep(&js::whole_characters(text), DEEPEST);
        self.input.drain(..=end);
        self.searched = 0;
        message
            .map(Some)
            .map_err(|e| Error::Failed(format!("Chrome sent a message that is not JSON: {e}")))
    }

    /// Wait until Chrome sent something or took some of the output; false when the time is up.
    fn exchange(&mut self, until: Instant) -> Result<bool, Error> {
        // Short waits: a signal can come just before `poll`, and a process that Chrome
        // started can keep the pipe open after Chrome ended.
        const SLICE: Duration = Duration::from_millis(200);
        loop {
            if let Some(signal) = signals::received() {
                return Err(Error::Interrupted(signal));
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            let poll = |file: &std::fs::File, events| libc::pollfd {
                fd: file.as_raw_fd(),
                events,
                revents: 0,
            };
            let mut fds = [
                poll(&self.from, libc::POLLIN),
                poll(&self.to, libc::POLLOUT),
            ];
            let count = if self.output.is_empty() { 1 } else { 2 };
            let wait = left.min(SLICE).as_millis() as libc::c_int + 1;
            match unsafe { libc::poll(fds.as_mut_ptr(), count, wait) } {
                0 if ended(self.chrome) => return Err(Error::Closed),
                n if n <= 0 => continue,
                _ => {}
            }
            let mut moved = false;
            if fds[0].revents != 0 {
                let mut chunk = [0u8; 65536];
                match self.from.read(&mut chunk) {
                    Ok(0) => return Err(Error::Closed),
                    Ok(n) => {
                        self.input.extend_from_slice(&chunk[..n]);
                        moved = true;
                    }
                    Err(e) if again(&e) => {}
                    Err(_) => return Err(Error::Closed),
                }
            }
            // Also when there is input: a page can send without an end.
            if fds[1].revents != 0 {
                match self.to.write(&self.output) {
                    Ok(n) => {
                        self.output.drain(..n);
                        moved = true;
                    }
                    Err(e) if again(&e) => {}
                    Err(_) => return Err(Error::Closed),
                }
            }
            if moved {
                return Ok(true);
            }
        }
    }
}

fn again(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}

fn take(object: &mut Json, key: &str) -> Json {
    if let Json::Object(entries) = object {
        if let Some(at) = entries.iter().position(|(k, _)| k == key) {
            return entries.swap_remove(at).1;
        }
    }
    Json::Null
}

/// How a child ended, if it did. It stays a zombie, so its number is not used again.
pub(super) fn exit_of(pid: libc::pid_t) -> Option<String> {
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        if libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) != 0 || info.si_pid == 0 {
            return None;
        }
        let what = match info.si_code {
            libc::CLD_EXITED => "exit status",
            _ => "signal",
        };
        Some(format!("{what} {}", info.si_status))
    }
}

fn ended(pid: libc::pid_t) -> bool {
    exit_of(pid).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::OwnedFd;

    /// A frame in 100 frames has 200 levels.
    #[test]
    fn messages_are_nested_as_deep_as_chrome_can_send_them() {
        let (_chrome_reads, to) = pipe();
        let (from, mut chrome_writes) = pipe();
        let mut cdp = Cdp::new(to, from, unsafe { libc::getpid() });
        let nested = |n| {
            format!(
                "{{\"id\":1,\"result\":{}{}}}\0",
                "[".repeat(n),
                "]".repeat(n)
            )
        };
        let until = Instant::now() + Duration::from_secs(5);
        chrome_writes
            .write_all(nested(DEEPEST - 1).as_bytes())
            .unwrap();
        assert!(cdp.receive(until).unwrap().is_some());
        chrome_writes.write_all(nested(5000).as_bytes()).unwrap();
        assert!(matches!(cdp.receive(until), Err(Error::Failed(_))));
    }

    fn pipe() -> (std::fs::File, std::fs::File) {
        let (read, write) = std::io::pipe().unwrap();
        (OwnedFd::from(read).into(), OwnedFd::from(write).into())
    }

    /// Official Lighthouse goes on after some timeouts, so the pipe must stay usable.
    #[test]
    fn a_command_that_timed_out_half_sent_does_not_break_the_next_one() {
        let (mut chrome_reads, to) = pipe();
        let (from, mut chrome_writes) = pipe();
        // Not a child of this process: it counts as running.
        let mut cdp = Cdp::new(to, from, unsafe { libc::getpid() });
        let long = "x".repeat(1 << 20);
        let params = Json::Object(vec![("s".into(), Json::Str(long.clone()))]);
        let first = cdp.call("First", params, Duration::from_millis(100));
        assert!(matches!(first, Err(Error::Timeout(m)) if m == "First"));
        let chrome = std::thread::spawn(move || {
            let mut input = Vec::new();
            let mut chunk = [0u8; 65536];
            while input.iter().filter(|&&b| b == 0).count() < 2 {
                let n = chrome_reads.read(&mut chunk).unwrap();
                assert!(n > 0);
                input.extend_from_slice(&chunk[..n]);
            }
            chrome_writes
                .write_all(b"{\"id\":1,\"result\":1}\0{\"id\":2,\"result\":2}\0")
                .unwrap();
            input
        });
        let second = cdp.call("Second", Json::Null, Duration::from_secs(20));
        assert_eq!(second.unwrap(), Json::Int(2));
        let sent = chrome.join().unwrap();
        let sent: Vec<Json> = sent
            .split(|&b| b == 0)
            .filter(|m| !m.is_empty())
            .map(|m| Json::parse(std::str::from_utf8(m).unwrap()).unwrap())
            .collect();
        assert_eq!(sent[0].get("params").unwrap().get_str("s"), Some(&*long));
        assert_eq!(sent[1].get_str("method"), Some("Second"));
    }
}

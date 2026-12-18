//! PTY and non-interactive tests for OSC 133 shell integration marks (Issue #5).

mod common;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const RUSH: &str = env!("CARGO_BIN_EXE_rush");

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rush-osc133-test-{}-{}-{id}",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct Pty {
    master: i32,
    pid: i32,
    child: Child,
    seen: Vec<u8>,
    all: Vec<u8>,
}

impl Pty {
    fn spawn(dir: &Path, cols: u16, ps1: Option<&str>) -> Self {
        let (mut master, mut slave) = (0, 0);
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        ws.ws_col = cols;
        ws.ws_row = 24;
        let r = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::addr_of_mut!(ws),
            )
        };
        assert_eq!(r, 0, "openpty failed");
        unsafe {
            libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let mut c = common::command(RUSH);
        unsafe {
            c.pre_exec(move || {
                if libc::login_tty(slave) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        c.current_dir(dir)
            .env("HOME", dir)
            .env("PWD", dir)
            .env("TERM", "xterm-256color")
            .env("RUSH_NO_RC", "1");
        match ps1 {
            Some(p) => {
                c.env("PS1", p);
            }
            None => {
                c.env_remove("PS1");
            }
        }
        let child = c.spawn().unwrap();
        unsafe {
            libc::close(slave);
        }
        Self {
            master,
            pid: child.id() as i32,
            child,
            seen: Vec::new(),
            all: Vec::new(),
        }
    }

    fn send(&self, text: &str) {
        let b = text.as_bytes();
        let n = unsafe { libc::write(self.master, b.as_ptr() as *const libc::c_void, b.len()) };
        assert_eq!(n as usize, b.len());
    }

    fn resize(&self, cols: u16) {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        ws.ws_col = cols;
        ws.ws_row = 24;
        unsafe {
            libc::ioctl(self.master, libc::TIOCSWINSZ, &ws);
        }
    }

    fn expect(&mut self, needle: &str) -> String {
        let start = Instant::now();
        let mut buf = [0u8; 4096];
        loop {
            let text = String::from_utf8_lossy(&self.seen).into_owned();
            if let Some(p) = text.find(needle) {
                let consumed = p + needle.len();
                let out = text[..consumed].to_string();
                self.seen = text.as_bytes()[consumed..].to_vec();
                return out;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timeout waiting for {needle:?}; saw {text:?}"
            );
            let mut fds = libc::pollfd {
                fd: self.master,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut fds, 1, 100) } > 0 {
                let n = unsafe {
                    libc::read(
                        self.master,
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                };
                if n > 0 {
                    self.seen.extend_from_slice(&buf[..n as usize]);
                    self.all.extend_from_slice(&buf[..n as usize]);
                }
            }
        }
    }

    fn settle(&mut self) {
        let mut buf = [0u8; 4096];
        loop {
            let mut fds = libc::pollfd {
                fd: self.master,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut fds, 1, 150) } <= 0 {
                break;
            }
            let n = unsafe {
                libc::read(
                    self.master,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                )
            };
            if n <= 0 {
                break;
            }
            self.seen.extend_from_slice(&buf[..n as usize]);
            self.all.extend_from_slice(&buf[..n as usize]);
        }
    }

    fn wait(&mut self) -> i32 {
        let start = Instant::now();
        let mut buf = [0u8; 4096];
        loop {
            let mut st = 0;
            if unsafe { libc::waitpid(self.pid, &mut st, libc::WNOHANG) } == self.pid {
                self.settle();
                return libc::WEXITSTATUS(st);
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "the shell did not exit"
            );
            let mut fds = libc::pollfd {
                fd: self.master,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut fds, 1, 20) } > 0 {
                let n = unsafe {
                    libc::read(
                        self.master,
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                };
                if n > 0 {
                    self.seen.extend_from_slice(&buf[..n as usize]);
                    self.all.extend_from_slice(&buf[..n as usize]);
                }
            }
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.pid, libc::SIGKILL);
            libc::close(self.master);
        }
        let _ = self.child.wait();
    }
}

/// Extract all OSC 133 payloads (the part after `ESC ] 133 ;` up to BEL or `ESC \`) in order.
fn extract_osc133(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut marks = Vec::new();
    let mut rest = text.as_ref();
    while let Some(pos) = rest.find("\x1b]133;") {
        let after = &rest[pos + "\x1b]133;".len()..];
        let bel = after.find('\x07');
        let st = after.find("\x1b\\");
        let (end, skip) = match (bel, st) {
            (Some(b), Some(s)) if b < s => (b, 1),
            (Some(b), None) => (b, 1),
            (_, Some(s)) => (s, 2),
            (None, None) => break,
        };
        marks.push(after[..end].to_string());
        rest = &after[end + skip..];
    }
    marks
}

/// Minimal terminal screen model for verifying prompt width, wrap, and redraw with OSC 133.
struct Screen {
    cols: usize,
    rows: Vec<Vec<char>>,
    row: usize,
    col: usize,
}

fn char_width(c: char) -> usize {
    let u = c as u32;
    if u < 0x20 || u == 0x7f {
        return 0;
    }
    if (0x1100..=0x115f).contains(&u)
        || (0x2e80..=0xa4cf).contains(&u)
        || (0xac00..=0xd7a3).contains(&u)
        || (0xf900..=0xfaff).contains(&u)
        || (0xfe30..=0xfe4f).contains(&u)
        || (0xff00..=0xff60).contains(&u)
        || (0xffe0..=0xffe6).contains(&u)
        || (0x1f300..=0x1faff).contains(&u)
        || (0x20000..=0x3fffd).contains(&u)
    {
        return 2;
    }
    1
}

impl Screen {
    fn replay(bytes: &[u8], cols: usize) -> Self {
        let mut s = Self {
            cols,
            rows: vec![Vec::new()],
            row: 0,
            col: 0,
        };
        let text = String::from_utf8_lossy(bytes);
        let mut it = text.chars();
        while let Some(c) = it.next() {
            match c {
                '\r' => s.col = 0,
                '\n' => {
                    s.row += 1;
                    if s.row >= s.rows.len() {
                        s.rows.resize(s.row + 1, Vec::new());
                    }
                }
                '\x1b' => match it.next() {
                    Some('[') => {
                        let mut params = String::new();
                        let mut fin = '\0';
                        for d in it.by_ref() {
                            if ('@'..='~').contains(&d) {
                                fin = d;
                                break;
                            }
                            params.push(d);
                        }
                        let n = || params.parse::<usize>().unwrap_or(1).max(1);
                        match fin {
                            'A' => s.row = s.row.saturating_sub(n()),
                            'C' => s.col = (s.col + n()).min(s.cols - 1),
                            'H' => {
                                s.row = 0;
                                s.col = 0;
                            }
                            'J' => {
                                if params == "2" {
                                    s.rows = vec![Vec::new()];
                                    s.row = 0;
                                    s.col = 0;
                                } else {
                                    s.rows.truncate(s.row + 1);
                                    s.rows[s.row].truncate(s.col);
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(']') => {
                        while let Some(d) = it.next() {
                            if d == '\x07' {
                                break;
                            }
                            if d == '\x1b' && it.as_str().starts_with('\\') {
                                it.next();
                                break;
                            }
                        }
                    }
                    _ => {}
                },
                _ => {
                    let w = char_width(c);
                    if w == 0 {
                        continue;
                    }
                    if s.col + w > s.cols {
                        s.row += 1;
                        s.col = 0;
                        if s.row >= s.rows.len() {
                            s.rows.resize(s.row + 1, Vec::new());
                        }
                    }
                    let line = &mut s.rows[s.row];
                    if line.len() < s.col + w {
                        line.resize(s.col + w, ' ');
                    }
                    line[s.col] = c;
                    if w == 2 {
                        line[s.col + 1] = '\0';
                    }
                    s.col += w;
                }
            }
        }
        s
    }

    fn lines(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .rows
            .iter()
            .map(|r| {
                r.iter()
                    .filter(|&&c| c != '\0')
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        while out.last().is_some_and(|l| l.is_empty()) {
            out.pop();
        }
        out
    }

    fn cursor(&self) -> (usize, usize) {
        (self.row, self.col.min(self.cols - 1))
    }
}

#[test]
fn osc133_full_lifecycle_sequence_and_exit_statuses() {
    let d = TempDir::new("lifecycle");
    let mut p = Pty::spawn(&d.path, 80, Some("PROMPT> "));
    // Initial prompt: A -> PROMPT> -> B -> bracketed paste on
    p.expect("\x1b[?2004h");

    // 1. Normal command (exit 0)
    p.send("echo hello_133\r");
    p.expect("hello_133");
    p.expect("\x1b[?2004h");

    // 2. Non-zero exit status (exit 42)
    p.send("sh -c 'exit 42'\r");
    p.expect("\x1b[?2004h");

    // 3. Empty line and whitespace-only line: no C or D emitted
    p.send("\r");
    p.expect("\x1b[?2004h");
    p.send("   \r");
    p.expect("\x1b[?2004h");

    // 4. Ctrl-C at prompt: no C or D emitted, next prompt still gets A and B
    p.send("echo dropped\x03");
    p.expect("^C");
    p.expect("\x1b[?2004h");

    // 5. Signal-killed child (SIGTERM => 128 + 15 = 143)
    p.send("sh -c 'kill -TERM $$'\r");
    p.expect("\x1b[?2004h");

    // 6. Foreground command interrupted by Ctrl-C (SIGINT => 128 + 2 = 130)
    p.send("sleep 10\r");
    p.expect("\x1b]133;C\x07");
    std::thread::sleep(Duration::from_millis(120));
    p.send("\x03");
    p.expect("\x1b[?2004h");

    // 7. Multiline continuation (PS2): no extra A/B/C/D on PS2, single C/D around execution
    p.send("for x in ok; do\r");
    p.expect("> ");
    p.send("echo cont_$x; done\r");
    p.expect("cont_ok");
    p.expect("\x1b[?2004h");

    // 8. Exit command
    p.send("exit 0\r");
    assert_eq!(p.wait(), 0);

    let marks = extract_osc133(&p.all);
    let expected: Vec<&str> = vec![
        // Initial prompt
        "A", "B", // 1. echo hello_133
        "C", "D;0", "A", "B", // 2. sh -c 'exit 42'
        "C", "D;42", "A", "B", // 3. empty line + whitespace line
        "A", "B", "A", "B", // 4. Ctrl-C at prompt
        "A", "B", // 5. SIGTERM child
        "C", "D;143", "A", "B", // 6. sleep 10 + Ctrl-C
        "C", "D;130", "A", "B", // 7. multiline for loop
        "C", "D;0", "A", "B", // 8. exit 0
        "C", "D;0",
    ];
    assert_eq!(
        marks,
        expected,
        "unexpected OSC 133 sequence; raw output: {:?}",
        String::from_utf8_lossy(&p.all)
    );
}

#[test]
fn osc133_prompt_width_wrap_redraw_narrow_and_cjk() {
    // 1. Narrow window with CJK prompt and CJK input + cursor movement + redraw
    let d = TempDir::new("cjk-narrow");
    let mut p = Pty::spawn(&d.path, 16, Some("中文提示❯ "));
    p.expect("\x1b[?2004h");
    // Prompt width: 中(2)+文(2)+提(2)+示(2)+❯(1)+space(1) = 10 cols
    // Type "測試ab" (2+2+1+1 = 6 cols -> fills row 0 exactly at col 16), then Left arrow.
    p.send("測試ab\x1b[D");
    p.settle();
    let s = Screen::replay(&p.all, 16);
    assert_eq!(s.lines(), vec!["中文提示❯ 測試ab"]);
    assert_eq!(s.cursor(), (0, 15));

    // Resize to 12 cols: prompt (10) + "測"(2) = 12 cols on row 0; "試ab" on row 1.
    p.resize(12);
    p.settle();
    // Redraws must NOT emit duplicate OSC 133;A or B marks.
    let marks_before_enter = extract_osc133(&p.all);
    assert_eq!(
        marks_before_enter,
        vec!["A", "B"],
        "cursor move and resize redraw must not duplicate OSC 133 A/B: {marks_before_enter:?}"
    );
    p.send("\x03");
    p.expect("\x1b[?2004h");
    p.send("exit 0\r");
    assert_eq!(p.wait(), 0);

    // 2. Narrow window with wrapping multi-line CJK prompt + Ctrl-L redraw
    let d2 = TempDir::new("cjk-multiline");
    let mut p2 = Pty::spawn(&d2.path, 12, Some("標題\n中文PROMPT> "));
    p2.expect("\x1b[?2004h");
    p2.send("xy\x0c");
    p2.settle();
    let s2 = Screen::replay(&p2.all, 12);
    assert_eq!(s2.lines(), vec!["標題", "中文PROMPT>", "xy"]);
    assert_eq!(s2.cursor(), (2, 2));
    p2.send("\x03");
    p2.expect("\x1b[?2004h");
    p2.send("exit 0\r");
    assert_eq!(p2.wait(), 0);
}

#[test]
fn osc133_custom_ps1_with_existing_osc133_does_not_duplicate_a() {
    let cases = [
        (
            "bel-a",
            "\x1b]133;A\x07CUSTOM_BEL> ",
            vec!["A", "B", "C", "D;0"],
        ),
        (
            "st-a",
            "\x1b]133;A\x1b\\CUSTOM_ST> ",
            vec!["A", "B", "C", "D;0"],
        ),
        (
            "params-and-b",
            "\x1b[32m\x1b]133;A;aid=7\x07CUSTOM_AB> \x1b]133;B\x07",
            vec!["A;aid=7", "B", "C", "D;0"],
        ),
    ];
    for (tag, ps1, expected) in cases {
        let d = TempDir::new(tag);
        let mut p = Pty::spawn(&d.path, 80, Some(ps1));
        p.expect("\x1b[?2004h");
        p.send("exit 0\r");
        assert_eq!(p.wait(), 0);
        let marks = extract_osc133(&p.all);
        assert_eq!(
            marks, expected,
            "case {tag}: unexpected OSC 133 marks (must not duplicate A or B): {marks:?}"
        );
    }
}

#[test]
fn osc133_never_emitted_in_out_of_scope_modes() {
    let d = TempDir::new("out-of-scope");
    let script = d.path.join("s.sh");
    std::fs::write(&script, "echo from_script\n").unwrap();

    // 1. -c mode
    let out = common::command(RUSH)
        .args(["-c", "echo from_c"])
        .current_dir(&d.path)
        .env("HOME", &d.path)
        .env("RUSH_NO_RC", "1")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(extract_osc133(&out.stdout).is_empty(), "stdout had OSC 133");
    assert!(extract_osc133(&out.stderr).is_empty(), "stderr had OSC 133");

    // 2. Script file mode
    let out = common::command(RUSH)
        .arg(&script)
        .current_dir(&d.path)
        .env("HOME", &d.path)
        .env("RUSH_NO_RC", "1")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(extract_osc133(&out.stdout).is_empty());
    assert!(extract_osc133(&out.stderr).is_empty());

    // 3. Non-TTY stdin/stdout stream mode
    let mut child = common::command(RUSH)
        .current_dir(&d.path)
        .env("HOME", &d.path)
        .env("RUSH_NO_RC", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"echo from_pipe\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(extract_osc133(&out.stdout).is_empty());
    assert!(extract_osc133(&out.stderr).is_empty());

    // 4. Explicit -i with non-TTY (piped) stdout
    let mut child = common::command(RUSH)
        .arg("-i")
        .current_dir(&d.path)
        .env("HOME", &d.path)
        .env("RUSH_NO_RC", "1")
        .env("PS1", "PROMPT> ")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"echo from_dash_i_pipe\nexit 0\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(
        extract_osc133(&out.stdout).is_empty(),
        "rush -i with non-TTY stdout must not emit OSC 133: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(extract_osc133(&out.stderr).is_empty());

    // 5. --agent-prefix mode
    let out = common::command(RUSH)
        .args(["--agent-prefix", "echo from_agent_prefix"])
        .current_dir(&d.path)
        .env("HOME", &d.path)
        .env("RUSH_NO_RC", "1")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(extract_osc133(&out.stdout).is_empty());
    assert!(extract_osc133(&out.stderr).is_empty());
}

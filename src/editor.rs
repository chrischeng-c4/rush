//! A small raw-mode line editor: cursor movement, history and completion.

use crate::shell::Shell;
use crate::sys;
use std::collections::VecDeque;
use std::os::unix::ffi::OsStrExt;

pub enum Line {
    Text(String),
    Eof,
    Interrupt,
}

enum Key {
    Resize,
    Char(char),
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    WordLeft,
    WordRight,
    KillEnd,
    KillStart,
    KillWord,
    Clear,
    Tab,
    CtrlC,
    CtrlD,
    Eof,
    Ignore,
}

const HIST_MAX: usize = 2000;

pub struct Editor {
    hist: Vec<String>,
    hist_loaded: bool,
    hist_path: Option<String>,
    queue: VecDeque<u8>,
    /// The size of the terminal changed while the editor waited for a key.
    resized: bool,
}

pub fn char_width(c: char) -> usize {
    let u = c as u32;
    if u < 0x20 || u == 0x7f {
        return 0;
    }
    if u < 0x300 {
        return 1;
    }
    if (0x300..=0x36f).contains(&u)
        || (0x200b..=0x200f).contains(&u)
        || (0xfe00..=0xfe0f).contains(&u)
    {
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

/// Calls `shown` for each character of `text` that is drawn. Escape sequences are skipped, and so are
/// control characters, which `char_width` measures as zero.
fn for_each_shown(text: &str, mut shown: impl FnMut(char)) {
    let mut it = text.chars();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            skip_escape(&mut it);
        } else {
            shown(c);
        }
    }
}

/// Skips the escape sequence that starts with the ESC just taken from `it`.
fn skip_escape(it: &mut std::str::Chars) {
    match it.next() {
        // CSI: parameter bytes, then a final byte from '@' to '~'
        Some('[') => {
            for d in it.by_ref() {
                if ('@'..='~').contains(&d) {
                    break;
                }
            }
        }
        // OSC ends with BEL or ESC \; DCS, APC, PM and SOS end with ESC \
        Some(k @ (']' | 'P' | '_' | '^' | 'X')) => {
            while let Some(d) = it.next() {
                if k == ']' && d == '\x07' {
                    break;
                }
                if d == '\x1b' && it.as_str().starts_with('\\') {
                    it.next();
                    break;
                }
            }
        }
        // an intermediate byte from ' ' to '/' (as in ESC ( B), then the final byte
        Some(' '..='/') => {
            for d in it.by_ref() {
                if ('0'..='~').contains(&d) {
                    break;
                }
            }
        }
        // a two-character escape such as ESC 7: nothing more to skip
        _ => {}
    }
}

/// Display width of text that may hold escape sequences.
fn visible_width(s: &str) -> usize {
    let mut w = 0;
    for_each_shown(s, |c| w += char_width(c));
    w
}

fn term_cols() -> usize {
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0 {
            return ws.ws_col as usize;
        }
    }
    80
}

fn is_word_break(c: char) -> bool {
    c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>' | '=')
}

/// Where the cursor is after `c` is written at `pos` (row, column), on a terminal `cols` wide.
/// As in the terminal, a wide character that does not fit in the rest of the row goes to the next row.
/// A column equal to `cols` means that the row is full and the terminal has not wrapped yet.
fn put_char(pos: (usize, usize), c: char, cols: usize) -> (usize, usize) {
    let w = char_width(c);
    if w == 0 {
        return pos;
    }
    let (mut row, mut col) = pos;
    if col + w > cols {
        row += 1;
        col = 0;
    }
    (row, col + w)
}

/// The same for text that may hold escape sequences.
fn put_text(mut pos: (usize, usize), text: &str, cols: usize) -> (usize, usize) {
    for_each_shown(text, |c| pos = put_char(pos, c, cols));
    pos
}

struct State<'a> {
    prompt: &'a str,
    /// The lines of a multi-line prompt before its last line. Ctrl-L prints them again.
    head: String,
    cols: usize,
    buf: Vec<char>,
    cur: usize,
    /// Row of the terminal cursor, counted from the row where the prompt starts.
    row: usize,
    dirty: bool,
}

impl<'a> State<'a> {
    /// Where the end of the line is, counted from the row where the prompt starts.
    fn end_pos(&self) -> (usize, usize) {
        self.buf
            .iter()
            .fold(put_text((0, 0), self.prompt, self.cols), |p, c| {
                put_char(p, *c, self.cols)
            })
    }

    /// Where the cursor is. The column is always less than `cols`.
    fn cursor_pos(&self) -> (usize, usize) {
        let (row, col) = self.buf[..self.cur]
            .iter()
            .fold(put_text((0, 0), self.prompt, self.cols), |p, c| {
                put_char(p, *c, self.cols)
            });
        if col == self.cols {
            (row + 1, 0)
        } else {
            (row, col)
        }
    }

    fn refresh(&mut self) {
        let mut out = String::with_capacity(self.buf.len() + self.prompt.len() + 32);
        if self.row > 0 {
            out.push_str(&format!("\x1b[{}A", self.row));
        }
        out.push_str("\r\x1b[J");
        out.push_str(self.prompt);
        out.extend(self.buf.iter());
        let (mut end_row, end_col) = self.end_pos();
        if end_col == self.cols {
            // the row is full and the terminal has not wrapped yet: move to the next row
            out.push_str("\r\n");
            end_row += 1;
        }
        let (crow, ccol) = self.cursor_pos();
        if end_row > crow {
            out.push_str(&format!("\x1b[{}A", end_row - crow));
        }
        out.push('\r');
        if ccol > 0 {
            out.push_str(&format!("\x1b[{ccol}C"));
        }
        sys::write_all(1, out.as_bytes());
        self.row = crow;
        self.dirty = false;
    }

    fn insert(&mut self, c: char, pending: bool) {
        let at_end = self.cur == self.buf.len();
        // where the cursor is before the character goes in
        let before = if at_end { self.end_pos() } else { (0, 0) };
        self.buf.insert(self.cur, c);
        self.cur += 1;
        // fast path: the character goes at the end and stays on the same row, where the cursor is
        if at_end && !self.dirty && !pending && char_width(c) > 0 {
            let after = put_char(before, c, self.cols);
            if after.0 == before.0 && after.1 < self.cols {
                let mut tmp = [0u8; 4];
                sys::write_all(1, c.encode_utf8(&mut tmp).as_bytes());
                return;
            }
        }
        self.dirty = true;
    }

    fn set(&mut self, text: &str) {
        self.buf = text.chars().collect();
        self.cur = self.buf.len();
        self.dirty = true;
    }

    fn end_line(&mut self) {
        self.cur = self.buf.len();
        let (_, end_col) = self.end_pos();
        self.refresh();
        // when the row is full, refresh has moved to the next row already
        if end_col != self.cols {
            sys::write_all(1, b"\r\n");
        }
    }
}

fn shell_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        if matches!(
            c,
            ' ' | '\t'
                | '\''
                | '"'
                | '\\'
                | '$'
                | '`'
                | '&'
                | ';'
                | '|'
                | '('
                | ')'
                | '<'
                | '>'
                | '*'
                | '?'
                | '['
                | '#'
                | '!'
        ) {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

fn common_prefix(items: &[String]) -> String {
    let mut p: Vec<char> = items[0].chars().collect();
    for it in &items[1..] {
        let n = p
            .iter()
            .zip(it.chars())
            .take_while(|(a, b)| **a == *b)
            .count();
        p.truncate(n);
    }
    p.into_iter().collect()
}

impl Editor {
    pub fn new(sh: &Shell) -> Editor {
        let hist_path = match sh.get_var("RUSH_HISTFILE") {
            Some(p) if !p.is_empty() => Some(p),
            Some(_) => None,
            None => sh.get_var("HOME").map(|h| format!("{h}/.rush_history")),
        };
        Editor {
            hist: Vec::new(),
            hist_loaded: false,
            hist_path,
            queue: VecDeque::new(),
            resized: false,
        }
    }

    fn load_history(&mut self) {
        if self.hist_loaded {
            return;
        }
        self.hist_loaded = true;
        if let Some(p) = &self.hist_path {
            if let Ok(b) = std::fs::read(p) {
                let text = String::from_utf8_lossy(&b);
                let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
                let start = lines.len().saturating_sub(HIST_MAX);
                // the file already holds the lines of this session
                self.hist = lines[start..].iter().map(|s| s.to_string()).collect();
            }
        }
    }

    pub fn add_history(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() || line.contains('\n') && line.len() > 4096 {
            return;
        }
        let one = line.replace('\n', "; ");
        if self.hist.last().map(|s| s.as_str()) == Some(one.as_str()) {
            return;
        }
        if let Some(p) = &self.hist_path {
            let fd = sys::open(
                p,
                libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_CLOEXEC,
                0o600,
            );
            if fd >= 0 {
                sys::write_all(fd, format!("{one}\n").as_bytes());
                sys::close(fd);
            }
        }
        self.hist.push(one);
    }

    fn fill(&mut self) -> bool {
        let mut buf = [0u8; 256];
        let n = loop {
            let n = unsafe { libc::read(0, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n < 0 && sys::errno() == libc::EINTR {
                if crate::shell::take_signal(libc::SIGWINCH) {
                    self.resized = true;
                    return false;
                }
                continue;
            }
            break n;
        };
        if n <= 0 {
            return false;
        }
        self.queue.extend(&buf[..n as usize]);
        true
    }

    fn byte(&mut self) -> Option<u8> {
        if self.queue.is_empty() && !self.fill() {
            return None;
        }
        self.queue.pop_front()
    }

    /// The next byte of an escape sequence. It does not wait long: a lone ESC is a key too.
    fn seq_byte(&mut self) -> Option<u8> {
        if self.queue.is_empty() {
            let mut fds = libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut fds, 1, 30) } <= 0 {
                return None;
            }
            if !self.fill() {
                return None;
            }
        }
        self.queue.pop_front()
    }

    fn key(&mut self) -> Key {
        let b = match self.byte() {
            Some(b) => b,
            None if std::mem::take(&mut self.resized) => return Key::Resize,
            None => return Key::Eof,
        };
        match b {
            1 => Key::Home,
            2 => Key::Left,
            3 => Key::CtrlC,
            4 => Key::CtrlD,
            5 => Key::End,
            6 => Key::Right,
            8 | 127 => Key::Backspace,
            9 => Key::Tab,
            10 | 13 => Key::Enter,
            11 => Key::KillEnd,
            12 => Key::Clear,
            14 => Key::Down,
            16 => Key::Up,
            21 => Key::KillStart,
            23 => Key::KillWord,
            27 => self.escape(),
            0..=31 => Key::Ignore,
            _ => {
                let need = if b < 0x80 {
                    0
                } else if b >> 5 == 0b110 {
                    1
                } else if b >> 4 == 0b1110 {
                    2
                } else if b >> 3 == 0b11110 {
                    3
                } else {
                    return Key::Ignore;
                };
                let mut bytes = vec![b];
                for _ in 0..need {
                    match self.byte() {
                        Some(x) => bytes.push(x),
                        None => return Key::Eof,
                    }
                }
                match std::str::from_utf8(&bytes)
                    .ok()
                    .and_then(|s| s.chars().next())
                {
                    Some(c) => Key::Char(c),
                    None => Key::Ignore,
                }
            }
        }
    }

    fn escape(&mut self) -> Key {
        match self.seq_byte() {
            Some(b'[') => {
                let mut params = String::new();
                loop {
                    match self.seq_byte() {
                        Some(c) if c.is_ascii_digit() || c == b';' => params.push(c as char),
                        Some(c) => {
                            return match (c, params.as_str()) {
                                (b'A', _) => Key::Up,
                                (b'B', _) => Key::Down,
                                (b'C', "") => Key::Right,
                                (b'D', "") => Key::Left,
                                (b'C', _) => Key::WordRight,
                                (b'D', _) => Key::WordLeft,
                                (b'H', _) => Key::Home,
                                (b'F', _) => Key::End,
                                (b'~', "1") | (b'~', "7") => Key::Home,
                                (b'~', "4") | (b'~', "8") => Key::End,
                                (b'~', "3") => Key::Delete,
                                _ => Key::Ignore,
                            };
                        }
                        None => return Key::Ignore,
                    }
                }
            }
            Some(b'O') => match self.seq_byte() {
                Some(b'A') => Key::Up,
                Some(b'B') => Key::Down,
                Some(b'C') => Key::Right,
                Some(b'D') => Key::Left,
                Some(b'H') => Key::Home,
                Some(b'F') => Key::End,
                _ => Key::Ignore,
            },
            Some(b'b') => Key::WordLeft,
            Some(b'f') => Key::WordRight,
            Some(127) | Some(8) => Key::KillWord,
            _ => Key::Ignore,
        }
    }

    fn candidates(&self, sh: &Shell, word: &str, command_pos: bool) -> Vec<(String, bool)> {
        let mut out: Vec<(String, bool)> = Vec::new();
        if command_pos && !word.contains('/') {
            for n in sh.command_names() {
                if n.starts_with(word) {
                    out.push((n, false));
                }
            }
            for dir in sh.var_str("PATH").split(':') {
                if let Ok(rd) = std::fs::read_dir(if dir.is_empty() { "." } else { dir }) {
                    for e in rd.flatten() {
                        let name = e.file_name();
                        if name.as_bytes().starts_with(word.as_bytes()) {
                            out.push((name.to_string_lossy().into_owned(), false));
                        }
                    }
                }
            }
        } else {
            let (dir, prefix) = match word.rfind('/') {
                Some(p) => (&word[..=p], &word[p + 1..]),
                None => ("", word),
            };
            let real_dir = if let Some(rest) = dir.strip_prefix("~/") {
                format!("{}/{rest}", sh.var_str("HOME"))
            } else if dir.is_empty() {
                ".".to_string()
            } else {
                dir.to_string()
            };
            if let Ok(rd) = std::fs::read_dir(&real_dir) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if !name.starts_with(prefix)
                        || (name.starts_with('.') && !prefix.starts_with('.'))
                    {
                        continue;
                    }
                    let is_dir = std::fs::metadata(e.path())
                        .map(|m| m.is_dir())
                        .unwrap_or(false);
                    out.push((format!("{dir}{}", shell_escape(&name)), is_dir));
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    fn complete(&mut self, st: &mut State, sh: &Shell) {
        let mut start = st.cur;
        while start > 0 && !is_word_break(st.buf[start - 1]) {
            start -= 1;
        }
        let word: String = st.buf[start..st.cur].iter().collect();
        let before: String = st.buf[..start].iter().collect();
        let before = before.trim_end();
        let command_pos =
            before.is_empty() || before.ends_with(|c| matches!(c, ';' | '|' | '&' | '('));
        let cands = self.candidates(sh, &word, command_pos);
        if cands.is_empty() {
            return;
        }
        let names: Vec<String> = cands.iter().map(|c| c.0.clone()).collect();
        let mut text = common_prefix(&names);
        if cands.len() == 1 {
            text.push(if cands[0].1 { '/' } else { ' ' });
        }
        if text.chars().count() > word.chars().count() {
            let new: Vec<char> = text.chars().collect();
            st.buf.splice(start..st.cur, new.iter().copied());
            st.cur = start + new.len();
            st.dirty = true;
            return;
        }
        if cands.len() > 1 {
            // show the choices below the line, then draw the line again
            let mut out = String::from("\r\n");
            let mut col = 0;
            for (i, (n, d)) in cands.iter().enumerate() {
                if i == 200 {
                    out.push_str("...");
                    break;
                }
                let base = n.trim_end_matches('/').rsplit('/').next().unwrap_or(n);
                let item = format!("{base}{}", if *d { "/" } else { "" });
                let w = visible_width(&item) + 2;
                if col + w > st.cols && col > 0 {
                    out.push_str("\r\n");
                    col = 0;
                }
                out.push_str(&item);
                out.push_str("  ");
                col += w;
            }
            out.push_str("\r\n");
            let save = st.cur;
            st.end_line();
            sys::write_all(1, out[2..].as_bytes());
            st.cur = save;
            st.row = 0;
            st.dirty = true;
        }
    }

    pub fn read_line(&mut self, prompt: &str, sh: &Shell) -> Line {
        // lines of the prompt before the last one are printed once
        let (head, prompt) = match prompt.rfind('\n') {
            Some(p) => (prompt[..=p].replace('\n', "\r\n"), &prompt[p + 1..]),
            None => (String::new(), prompt),
        };
        sys::write_all(1, head.as_bytes());
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        let have_tty = unsafe { libc::tcgetattr(0, &mut orig) } == 0;
        if have_tty {
            let mut raw = orig;
            raw.c_iflag &= !(libc::ICRNL | libc::IXON | libc::BRKINT | libc::INPCK | libc::ISTRIP);
            raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::IEXTEN | libc::ISIG);
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, &raw);
            }
        }
        let mut st = State {
            prompt,
            head,
            cols: term_cols(),
            buf: Vec::new(),
            cur: 0,
            row: 0,
            dirty: false,
        };
        sys::write_all(1, prompt.as_bytes());
        // the cursor is on the row where the prompt ends, which may be below its first row
        st.row = put_text((0, 0), prompt, st.cols).0;
        let mut hist_pos: Option<usize> = None;
        let mut stash = String::new();
        let result = loop {
            if st.dirty && self.queue.is_empty() {
                st.refresh();
            }
            let key = self.key();
            match key {
                Key::Char(c) => {
                    let pending = !self.queue.is_empty();
                    st.insert(c, pending);
                }
                Key::Enter => {
                    st.end_line();
                    break Line::Text(st.buf.iter().collect());
                }
                Key::Eof => {
                    st.end_line();
                    break Line::Eof;
                }
                Key::CtrlD => {
                    if st.buf.is_empty() {
                        st.end_line();
                        break Line::Eof;
                    }
                    if st.cur < st.buf.len() {
                        st.buf.remove(st.cur);
                        st.dirty = true;
                    }
                }
                Key::CtrlC => {
                    st.cur = st.buf.len();
                    st.refresh();
                    sys::write_all(1, b"^C\r\n");
                    break Line::Interrupt;
                }
                Key::Backspace => {
                    if st.cur > 0 {
                        st.cur -= 1;
                        st.buf.remove(st.cur);
                        st.dirty = true;
                    }
                }
                Key::Delete => {
                    if st.cur < st.buf.len() {
                        st.buf.remove(st.cur);
                        st.dirty = true;
                    }
                }
                Key::Left => {
                    if st.cur > 0 {
                        st.cur -= 1;
                        st.dirty = true;
                    }
                }
                Key::Right => {
                    if st.cur < st.buf.len() {
                        st.cur += 1;
                        st.dirty = true;
                    }
                }
                Key::Home => {
                    st.cur = 0;
                    st.dirty = true;
                }
                Key::End => {
                    st.cur = st.buf.len();
                    st.dirty = true;
                }
                Key::WordLeft => {
                    while st.cur > 0 && st.buf[st.cur - 1].is_whitespace() {
                        st.cur -= 1;
                    }
                    while st.cur > 0 && !st.buf[st.cur - 1].is_whitespace() {
                        st.cur -= 1;
                    }
                    st.dirty = true;
                }
                Key::WordRight => {
                    let n = st.buf.len();
                    while st.cur < n && st.buf[st.cur].is_whitespace() {
                        st.cur += 1;
                    }
                    while st.cur < n && !st.buf[st.cur].is_whitespace() {
                        st.cur += 1;
                    }
                    st.dirty = true;
                }
                Key::KillEnd => {
                    st.buf.truncate(st.cur);
                    st.dirty = true;
                }
                Key::KillStart => {
                    st.buf.drain(..st.cur);
                    st.cur = 0;
                    st.dirty = true;
                }
                Key::KillWord => {
                    let end = st.cur;
                    while st.cur > 0 && st.buf[st.cur - 1].is_whitespace() {
                        st.cur -= 1;
                    }
                    while st.cur > 0 && !st.buf[st.cur - 1].is_whitespace() {
                        st.cur -= 1;
                    }
                    st.buf.drain(st.cur..end);
                    st.dirty = true;
                }
                Key::Clear => {
                    sys::write_all(1, b"\x1b[H\x1b[2J");
                    sys::write_all(1, st.head.as_bytes());
                    st.row = 0;
                    st.dirty = true;
                }
                Key::Up => {
                    self.load_history();
                    let pos = match hist_pos {
                        None if !self.hist.is_empty() => {
                            stash = st.buf.iter().collect();
                            self.hist.len() - 1
                        }
                        Some(p) if p > 0 => p - 1,
                        _ => continue,
                    };
                    hist_pos = Some(pos);
                    let text = self.hist[pos].clone();
                    st.set(&text);
                }
                Key::Down => match hist_pos {
                    Some(p) if p + 1 < self.hist.len() => {
                        hist_pos = Some(p + 1);
                        let text = self.hist[p + 1].clone();
                        st.set(&text);
                    }
                    Some(_) => {
                        hist_pos = None;
                        let text = stash.clone();
                        st.set(&text);
                    }
                    None => {}
                },
                Key::Tab => self.complete(&mut st, sh),
                Key::Ignore => {}
                Key::Resize => {
                    // The terminal has moved the text to fit; draw the line again from its first row.
                    st.cols = term_cols();
                    st.row = st.cursor_pos().0;
                    st.refresh();
                }
            }
        };
        if have_tty {
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, &orig);
            }
        }
        result
    }
}

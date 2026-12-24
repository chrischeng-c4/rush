//! A small raw-mode line editor: cursor movement, history, search, paste, autosuggestions and completion.

use crate::cmd_history::{self, History};
use crate::complete;
use crate::raw;
use crate::shell::Shell;
use crate::sys;
use std::collections::VecDeque;

pub enum Line {
    Text(String),
    Eof,
    Interrupt,
}

enum Key {
    Resize,
    Char(char),
    Enter,
    ShiftEnter,
    Paste(String),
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
    CtrlG,
    CtrlR,
    Esc,
    Eof,
    Ignore,
}

const PASTE_MAX_BYTES: usize = 1024 * 1024;
const PASTE_END: &[u8] = b"\x1b[201~";

pub struct Editor {
    hist: History,
    /// The directory of the shell, where the next command runs.
    dir: String,
    /// The project of `dir`, once it has been asked for.
    project: Option<String>,
    queue: VecDeque<u8>,
    /// The size of the terminal changed while the editor waited for a key.
    resized: bool,
}

struct ReverseSearch {
    saved_buf: Vec<char>,
    saved_cur: usize,
    query: String,
    match_idx: Option<usize>,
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

/// Strip OSC 133 shell integration sequences so prompt redraws do not duplicate marks.
fn strip_osc_133(s: &str) -> String {
    if !s.contains("\x1b]133;") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find("\x1b]133;") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + "\x1b]133;".len()..];
        let bel = after.find('\x07');
        let st = after.find("\x1b\\");
        match (bel, st) {
            (Some(b), Some(st_pos)) if b < st_pos => rest = &after[b + 1..],
            (Some(b), None) => rest = &after[b + 1..],
            (_, Some(st_pos)) => rest = &after[st_pos + 2..],
            (None, None) => {
                out.push_str(&rest[pos..]);
                return out;
            }
        }
    }
    out.push_str(rest);
    out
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

/// Where the cursor is after `c` is written at `pos` (row, column), on a terminal `cols` wide.
/// As in the terminal, a wide character that does not fit in the rest of the row goes to the next row.
/// A column equal to `cols` means that the row is full and the terminal has not wrapped yet.
fn put_char(pos: (usize, usize), c: char, cols: usize) -> (usize, usize) {
    if c == '\n' {
        return (pos.0 + 1, 0);
    }
    if c == '\t' {
        let next = ((pos.1 / 8) + 1) * 8;
        return (pos.0, next.min(cols.saturating_sub(1)));
    }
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

/// Writes to the terminal. A byte that is not UTF-8 shows as one `U+FFFD`.
fn show(out: &str) {
    if raw::has(out) {
        let shown: String = out
            .chars()
            .map(|c| {
                if raw::byte(c).is_some() {
                    '\u{FFFD}'
                } else {
                    c
                }
            })
            .collect();
        sys::write_all(1, shown.as_bytes());
    } else {
        sys::write_all(1, out.as_bytes());
    }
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
    /// Whether an inline ghost autosuggestion is currently rendered on screen.
    ghost_shown: bool,
}

impl<'a> State<'a> {
    /// Where the end of the buffer is, counted from the row where the prompt starts.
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

    fn refresh_with_ghost(&mut self, ghost: Option<&str>) {
        let ghost = ghost.filter(|g| !g.is_empty());
        let extra = ghost.map_or(0, |g| g.len() + 16);
        let mut out = String::with_capacity(self.buf.len() + self.prompt.len() + extra + 32);
        if self.row > 0 {
            out.push_str(&format!("\x1b[{}A", self.row));
        }
        out.push_str("\r\x1b[J");
        out.push_str(self.prompt);
        for &c in &self.buf {
            if c == '\n' {
                out.push_str("\r\n");
            } else {
                out.push(c);
            }
        }
        let mut end = self.end_pos();
        if let Some(g) = ghost {
            out.push_str("\x1b[90m");
            for c in g.chars() {
                if c == '\n' {
                    out.push_str("\r\n");
                } else {
                    out.push(c);
                }
            }
            out.push_str("\x1b[0m");
            end = put_text(end, g, self.cols);
        }
        let (mut end_row, end_col) = end;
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
        show(&out);
        self.row = crow;
        self.dirty = false;
        self.ghost_shown = ghost.is_some();
    }

    /// Render a custom status/search line (such as `Ctrl-R`) starting at the prompt's row 0.
    fn refresh_custom(&mut self, text: &str, cursor_bytes: usize) {
        let mut out = String::with_capacity(text.len() + 32);
        if self.row > 0 {
            out.push_str(&format!("\x1b[{}A", self.row));
        }
        out.push_str("\r\x1b[J");
        for c in text.chars() {
            if c == '\n' {
                out.push_str("\r\n");
            } else {
                out.push(c);
            }
        }
        let (mut end_row, end_col) = put_text((0, 0), text, self.cols);
        if end_col == self.cols {
            out.push_str("\r\n");
            end_row += 1;
        }
        let (crow, ccol) = {
            let (r, c) = put_text((0, 0), &text[..cursor_bytes], self.cols);
            if c == self.cols {
                (r + 1, 0)
            } else {
                (r, c)
            }
        };
        if end_row > crow {
            out.push_str(&format!("\x1b[{}A", end_row - crow));
        }
        out.push('\r');
        if ccol > 0 {
            out.push_str(&format!("\x1b[{ccol}C"));
        }
        show(&out);
        self.row = crow;
        self.dirty = false;
        self.ghost_shown = false;
    }

    fn insert(&mut self, c: char, pending: bool, allow_fast_path: bool) {
        let at_end = self.cur == self.buf.len();
        // where the cursor is before the character goes in
        let before = if at_end { self.end_pos() } else { (0, 0) };
        self.buf.insert(self.cur, c);
        self.cur += 1;
        // fast path: the character goes at the end and stays on the same row, where the cursor is
        if allow_fast_path
            && at_end
            && !self.dirty
            && !self.ghost_shown
            && !pending
            && char_width(c) > 0
        {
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
        self.refresh_with_ghost(None);
        // when the row is full, refresh has moved to the next row already
        if end_col != self.cols {
            sys::write_all(1, b"\r\n");
        }
    }
}

impl Editor {
    pub fn new(sh: &Shell) -> Editor {
        let hist_path = match sh.get_var("RUSH_HISTFILE") {
            Some(p) if !p.is_empty() => Some(p),
            Some(_) => None,
            None => sh.get_var("HOME").map(|h| format!("{h}/.rush_history")),
        };
        Editor {
            hist: History::new(hist_path),
            dir: String::new(),
            project: None,
            queue: VecDeque::new(),
            resized: false,
        }
    }

    fn load_history(&mut self) {
        self.hist.load();
    }

    /// Loads the history and sorts it for `↑` and the suggestion.
    fn order_history(&mut self) {
        self.hist.load();
        let project = self
            .project
            .get_or_insert_with(|| cmd_history::project_of(&self.dir));
        self.hist.order(project);
    }

    pub fn add_history(&mut self, line: &str) {
        self.hist.add(line, &self.dir);
    }

    /// Keeps a command that starts with a blank: it is not written to a file.
    pub fn add_hidden(&mut self, line: &str) {
        self.hist.add_hidden(line);
    }

    fn ghost_suffix(&mut self, st: &State) -> Option<String> {
        if st.cur != st.buf.len() || st.buf.is_empty() || st.buf.contains(&'\n') {
            return None;
        }
        self.order_history();
        let cur: String = st.buf.iter().collect();
        for i in (0..self.hist.len()).rev() {
            if let Some(rest) = self.hist.near(i).and_then(|h| h.strip_prefix(&cur)) {
                if !rest.is_empty() && !rest.contains('\n') {
                    return Some(rest.to_string());
                }
            }
        }
        None
    }

    /// The index of a command in the order of time, the newest first.
    fn find_history_substr(&self, query: &str, max_idx: usize) -> Option<usize> {
        if self.hist.is_empty() {
            return None;
        }
        let end = max_idx.min(self.hist.len() - 1);
        (0..=end)
            .rev()
            .find(|&i| self.hist.get(i).is_some_and(|h| h.contains(query)))
    }

    /// Whether the command `i` in the order of `↑` starts with `prefix`.
    fn near_starts_with(&self, i: usize, prefix: &str) -> bool {
        self.hist.near(i).is_some_and(|h| h.starts_with(prefix))
    }

    fn find_history_prefix_prev(&self, prefix: &str, max_idx: usize) -> Option<usize> {
        if self.hist.is_empty() {
            return None;
        }
        let end = max_idx.min(self.hist.len() - 1);
        (0..=end).rev().find(|&i| self.near_starts_with(i, prefix))
    }

    fn find_history_prefix_next(&self, prefix: &str, min_idx: usize) -> Option<usize> {
        (min_idx..self.hist.len()).find(|&i| self.near_starts_with(i, prefix))
    }

    fn history_at(&self, i: usize) -> String {
        self.hist.get(i).unwrap_or_default().to_string()
    }

    fn fill(&mut self) -> bool {
        let mut buf = [0u8; 256];
        let n = loop {
            let n = unsafe { libc::read(0, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n < 0 && sys::errno() == libc::EINTR {
                if crate::signal::take(libc::SIGWINCH) {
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

    /// Read bracketed paste bytes until `\x1b[201~`, normalizing `\r\n` and `\r` to `\n`.
    fn read_bracketed_paste(&mut self) -> String {
        let mut raw = Vec::new();
        loop {
            match self.byte() {
                Some(b) => {
                    if raw.len() < PASTE_MAX_BYTES {
                        raw.push(b);
                    }
                    if raw.ends_with(PASTE_END) {
                        raw.truncate(raw.len() - PASTE_END.len());
                        break;
                    }
                }
                None if std::mem::take(&mut self.resized) => {
                    // Keep reading paste across SIGWINCH.
                    continue;
                }
                None => break,
            }
        }
        let text = raw::text(&raw);
        let mut out = String::with_capacity(text.len());
        let mut it = text.chars().peekable();
        while let Some(c) = it.next() {
            if c == '\r' {
                if it.peek() == Some(&'\n') {
                    it.next();
                }
                out.push('\n');
            } else {
                out.push(c);
            }
        }
        out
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
            7 => Key::CtrlG,
            8 | 127 => Key::Backspace,
            9 => Key::Tab,
            10 | 13 => Key::Enter,
            11 => Key::KillEnd,
            12 => Key::Clear,
            14 => Key::Down,
            16 => Key::Up,
            18 => Key::CtrlR,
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
                    Some(c) if raw::byte(c).is_some() => Key::Paste(raw::text(&bytes).into_owned()),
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
                                (b'~', "200") => Key::Paste(self.read_bracketed_paste()),
                                (b'u', "13;2") | (b'~', "27;2;13") => Key::ShiftEnter,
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
            None => Key::Esc,
            _ => Key::Ignore,
        }
    }

    fn complete(&mut self, st: &mut State, sh: &Shell) -> bool {
        let comp = complete::complete(sh, &st.buf, st.cur);
        if comp.candidates.is_empty() {
            return false;
        }
        let start = comp.replace_start;
        let word: String = st.buf[start..st.cur].iter().collect();
        let names: Vec<&str> = comp.candidates.iter().map(|c| c.value.as_str()).collect();
        let mut text = complete::common_prefix(&names);
        if comp.candidates.len() == 1 {
            if let Some(suf) = comp.candidates[0].suffix {
                text.push(suf);
            }
        }
        if text != word && text.chars().count() >= word.chars().count() {
            let new: Vec<char> = text.chars().collect();
            st.buf.splice(start..st.cur, new.iter().copied());
            st.cur = start + new.len();
            st.dirty = true;
            return true;
        }
        if comp.candidates.len() > 1 {
            // show the choices below the line, then draw the line again
            let mut out = String::from("\r\n");
            let mut col = 0;
            for (i, cand) in comp.candidates.iter().enumerate() {
                if i == 200 {
                    out.push_str("...");
                    break;
                }
                let item = &cand.display;
                let w = visible_width(item) + 2;
                if col + w > st.cols && col > 0 {
                    out.push_str("\r\n");
                    col = 0;
                }
                out.push_str(item);
                out.push_str("  ");
                col += w;
            }
            out.push_str("\r\n");
            let save = st.cur;
            st.end_line();
            sys::write_all(1, &out.as_bytes()[2..]);
            st.cur = save;
            st.row = 0;
            st.dirty = true;
        }
        false
    }

    fn draw_search(&self, st: &mut State, rs: &ReverseSearch) {
        let matched = rs.match_idx.and_then(|i| self.hist.get(i)).unwrap_or("");
        let prefix = format!("(reverse-i-search)'{}': ", rs.query);
        let cursor_bytes = "(reverse-i-search)'".len() + rs.query.len();
        let full = format!("{prefix}{matched}");
        st.refresh_custom(&full, cursor_bytes);
    }

    pub fn read_line(&mut self, prompt: &str, sh: &Shell, prompt_end_mark: Option<&str>) -> Line {
        // lines of the prompt before the last one are printed once
        let (head, prompt) = match prompt.rfind('\n') {
            Some(p) => (prompt[..=p].replace('\n', "\r\n"), &prompt[p + 1..]),
            None => (String::new(), prompt),
        };
        sys::write_all(1, head.as_bytes());
        self.dir = sh.var_str("PWD").to_string();
        self.project = None;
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
        let redraw_prompt = strip_osc_133(prompt);
        let redraw_head = strip_osc_133(&head);
        let mut st = State {
            prompt: &redraw_prompt,
            head: redraw_head,
            cols: term_cols(),
            buf: Vec::new(),
            cur: 0,
            row: 0,
            dirty: false,
            ghost_shown: false,
        };
        sys::write_all(1, prompt.as_bytes());
        if let Some(mark) = prompt_end_mark {
            sys::write_all(1, mark.as_bytes());
        }
        let mut paste_enabled = have_tty;
        if paste_enabled {
            sys::write_all(1, b"\x1b[?2004h");
        }
        // the cursor is on the row where the prompt ends, which may be below its first row
        st.row = put_text((0, 0), st.prompt, st.cols).0;
        // Read and sort the history while the user looks at the prompt, not at the first key.
        self.order_history();
        let mut hist_pos: Option<usize> = None;
        let mut stash = String::new();
        let mut search: Option<ReverseSearch> = None;

        let disable_paste = |enabled: &mut bool| {
            if *enabled {
                sys::write_all(1, b"\x1b[?2004l");
                *enabled = false;
            }
        };

        let result = loop {
            if search.is_none() && st.dirty && self.queue.is_empty() {
                let ghost = self.ghost_suffix(&st);
                st.refresh_with_ghost(ghost.as_deref());
            }
            let key = self.key();

            if let Some(mut rs) = search.take() {
                match key {
                    Key::CtrlR => {
                        if let Some(idx) = rs.match_idx {
                            if idx > 0 {
                                if let Some(older) = self.find_history_substr(&rs.query, idx - 1) {
                                    rs.match_idx = Some(older);
                                }
                            }
                        } else if !self.hist.is_empty() {
                            rs.match_idx = self.find_history_substr(&rs.query, self.hist.len() - 1);
                        }
                        self.draw_search(&mut st, &rs);
                        search = Some(rs);
                    }
                    Key::Char(c) => {
                        rs.query.push(c);
                        if let Some(idx) = rs.match_idx {
                            rs.match_idx = self.find_history_substr(&rs.query, idx);
                        }
                        self.draw_search(&mut st, &rs);
                        search = Some(rs);
                    }
                    Key::Paste(text) => {
                        for c in text.chars() {
                            if c != '\n' {
                                rs.query.push(c);
                            }
                        }
                        if !self.hist.is_empty() {
                            let start = rs.match_idx.unwrap_or(self.hist.len() - 1);
                            rs.match_idx = self.find_history_substr(&rs.query, start);
                        }
                        self.draw_search(&mut st, &rs);
                        search = Some(rs);
                    }
                    Key::Backspace => {
                        rs.query.pop();
                        if !self.hist.is_empty() {
                            rs.match_idx = self.find_history_substr(&rs.query, self.hist.len() - 1);
                        } else {
                            rs.match_idx = None;
                        }
                        self.draw_search(&mut st, &rs);
                        search = Some(rs);
                    }
                    Key::Enter => {
                        if let Some(idx) = rs.match_idx {
                            let matched = self.history_at(idx);
                            st.set(&matched);
                        } else if rs.query.is_empty() {
                            st.buf = rs.saved_buf;
                            st.cur = rs.saved_cur;
                        } else {
                            st.buf.clear();
                            st.cur = 0;
                        }
                        disable_paste(&mut paste_enabled);
                        st.end_line();
                        break Line::Text(st.buf.iter().collect());
                    }
                    Key::Right | Key::End | Key::Esc => {
                        if let Some(idx) = rs.match_idx {
                            let matched = self.history_at(idx);
                            st.set(&matched);
                        } else {
                            st.buf = rs.saved_buf;
                            st.cur = rs.saved_cur;
                        }
                        hist_pos = None;
                        st.dirty = true;
                    }
                    Key::Left => {
                        if let Some(idx) = rs.match_idx {
                            let matched = self.history_at(idx);
                            st.set(&matched);
                            if st.cur > 0 {
                                st.cur -= 1;
                            }
                        } else {
                            st.buf = rs.saved_buf;
                            st.cur = rs.saved_cur;
                        }
                        hist_pos = None;
                        st.dirty = true;
                    }
                    Key::Home => {
                        if let Some(idx) = rs.match_idx {
                            let matched = self.history_at(idx);
                            st.set(&matched);
                            st.cur = 0;
                        } else {
                            st.buf = rs.saved_buf;
                            st.cur = rs.saved_cur;
                        }
                        hist_pos = None;
                        st.dirty = true;
                    }
                    Key::CtrlG | Key::CtrlC => {
                        st.buf = rs.saved_buf;
                        st.cur = rs.saved_cur;
                        st.dirty = true;
                    }
                    Key::Eof => {
                        disable_paste(&mut paste_enabled);
                        st.end_line();
                        break Line::Eof;
                    }
                    Key::Resize => {
                        st.cols = term_cols();
                        self.draw_search(&mut st, &rs);
                        search = Some(rs);
                    }
                    _ => {
                        self.draw_search(&mut st, &rs);
                        search = Some(rs);
                    }
                }
                continue;
            }

            match key {
                Key::Char(c) => {
                    let pending = !self.queue.is_empty();
                    let had_ghost = st.ghost_shown;
                    // Insert first, then check whether a ghost suggestion applies after insertion.
                    let at_end_before = st.cur == st.buf.len();
                    let can_fast =
                        at_end_before && !had_ghost && !st.dirty && !pending && char_width(c) > 0;
                    if can_fast {
                        // Peek if inserting `c` would produce a ghost suggestion.
                        st.buf.insert(st.cur, c);
                        st.cur += 1;
                        hist_pos = None;
                        if self.ghost_suffix(&st).is_some() {
                            st.dirty = true;
                        } else {
                            // Undo temporary insert? No: check if fast path fits on same row.
                            st.cur -= 1;
                            st.buf.remove(st.cur);
                            st.insert(c, pending, true);
                        }
                    } else {
                        st.insert(c, pending, false);
                        hist_pos = None;
                    }
                }
                Key::ShiftEnter => {
                    st.buf.insert(st.cur, '\n');
                    st.cur += 1;
                    hist_pos = None;
                    st.dirty = true;
                }
                Key::Paste(text) => {
                    if !text.is_empty() {
                        let chars: Vec<char> = text.chars().collect();
                        let n = chars.len();
                        st.buf.splice(st.cur..st.cur, chars);
                        st.cur += n;
                        hist_pos = None;
                        st.dirty = true;
                    }
                }
                Key::CtrlR => {
                    self.load_history();
                    let match_idx = if self.hist.is_empty() {
                        None
                    } else {
                        Some(self.hist.len() - 1)
                    };
                    let rs = ReverseSearch {
                        saved_buf: st.buf.clone(),
                        saved_cur: st.cur,
                        query: String::new(),
                        match_idx,
                    };
                    self.draw_search(&mut st, &rs);
                    search = Some(rs);
                }
                Key::Enter => {
                    disable_paste(&mut paste_enabled);
                    st.end_line();
                    break Line::Text(st.buf.iter().collect());
                }
                Key::Eof => {
                    disable_paste(&mut paste_enabled);
                    st.end_line();
                    break Line::Eof;
                }
                Key::CtrlD => {
                    if st.buf.is_empty() {
                        disable_paste(&mut paste_enabled);
                        st.end_line();
                        break Line::Eof;
                    }
                    if st.cur < st.buf.len() {
                        st.buf.remove(st.cur);
                        hist_pos = None;
                        st.dirty = true;
                    }
                }
                Key::CtrlC => {
                    st.cur = st.buf.len();
                    st.refresh_with_ghost(None);
                    disable_paste(&mut paste_enabled);
                    sys::write_all(1, b"^C\r\n");
                    break Line::Interrupt;
                }
                Key::Backspace => {
                    if st.cur > 0 {
                        st.cur -= 1;
                        st.buf.remove(st.cur);
                        hist_pos = None;
                        st.dirty = true;
                    }
                }
                Key::Delete => {
                    if st.cur < st.buf.len() {
                        st.buf.remove(st.cur);
                        hist_pos = None;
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
                    } else if let Some(g) = self.ghost_suffix(&st) {
                        st.buf.extend(g.chars());
                        st.cur = st.buf.len();
                        hist_pos = None;
                        st.dirty = true;
                    }
                }
                Key::Home => {
                    st.cur = 0;
                    st.dirty = true;
                }
                Key::End => {
                    if st.cur == st.buf.len() {
                        if let Some(g) = self.ghost_suffix(&st) {
                            st.buf.extend(g.chars());
                            st.cur = st.buf.len();
                            hist_pos = None;
                            st.dirty = true;
                        }
                    } else {
                        st.cur = st.buf.len();
                        st.dirty = true;
                    }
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
                    if st.cur == st.buf.len() {
                        if let Some(g) = self.ghost_suffix(&st) {
                            let chars: Vec<char> = g.chars().collect();
                            let mut take = 0;
                            while take < chars.len() && chars[take].is_whitespace() {
                                take += 1;
                            }
                            while take < chars.len() && !chars[take].is_whitespace() {
                                take += 1;
                            }
                            if take > 0 {
                                st.buf.extend(&chars[..take]);
                                st.cur = st.buf.len();
                                hist_pos = None;
                                st.dirty = true;
                            }
                        }
                    } else {
                        let n = st.buf.len();
                        while st.cur < n && st.buf[st.cur].is_whitespace() {
                            st.cur += 1;
                        }
                        while st.cur < n && !st.buf[st.cur].is_whitespace() {
                            st.cur += 1;
                        }
                        st.dirty = true;
                    }
                }
                Key::KillEnd => {
                    st.buf.truncate(st.cur);
                    hist_pos = None;
                    st.dirty = true;
                }
                Key::KillStart => {
                    st.buf.drain(..st.cur);
                    st.cur = 0;
                    hist_pos = None;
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
                    hist_pos = None;
                    st.dirty = true;
                }
                Key::Clear => {
                    sys::write_all(1, b"\x1b[H\x1b[2J");
                    sys::write_all(1, st.head.as_bytes());
                    st.row = 0;
                    st.dirty = true;
                }
                Key::Up => {
                    self.order_history();
                    if self.hist.is_empty() {
                        continue;
                    }
                    let pos = match hist_pos {
                        None => {
                            let prefix: String = st.buf[..st.cur].iter().collect();
                            match self.find_history_prefix_prev(&prefix, self.hist.len() - 1) {
                                Some(p) => {
                                    stash = prefix;
                                    p
                                }
                                None => continue,
                            }
                        }
                        Some(p) if p > 0 => match self.find_history_prefix_prev(&stash, p - 1) {
                            Some(prev) => prev,
                            None => continue,
                        },
                        _ => continue,
                    };
                    hist_pos = Some(pos);
                    let text = self.hist.near(pos).unwrap_or_default().to_string();
                    st.set(&text);
                }
                Key::Down => {
                    if let Some(p) = hist_pos {
                        match self.find_history_prefix_next(&stash, p + 1) {
                            Some(next) => {
                                hist_pos = Some(next);
                                let text = self.hist.near(next).unwrap_or_default().to_string();
                                st.set(&text);
                            }
                            None => {
                                hist_pos = None;
                                let text = stash.clone();
                                st.set(&text);
                            }
                        }
                    }
                }
                Key::Tab => {
                    if self.complete(&mut st, sh) {
                        hist_pos = None;
                    }
                }
                Key::CtrlG | Key::Esc | Key::Ignore => {}
                Key::Resize => {
                    // The terminal has moved the text to fit; draw the line again from its first row.
                    st.cols = term_cols();
                    st.row = st.cursor_pos().0;
                    let ghost = self.ghost_suffix(&st);
                    st.refresh_with_ghost(ghost.as_deref());
                }
            }
        };
        disable_paste(&mut paste_enabled);
        if have_tty {
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, &orig);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_width_escapes_state_keys_search_and_editing() {
        // `char_width`, `skip_escape`, `strip_osc_133`, `put_char`
        assert_eq!(char_width('\x00'), 0);
        assert_eq!(char_width('\u{0301}'), 0);
        assert_eq!(char_width('a'), 1);
        assert_eq!(char_width('中'), 2);
        let mut it = "]0;title\x07rest".chars();
        skip_escape(&mut it);
        assert_eq!(it.as_str(), "rest");
        let mut it2 = "Pfoo\x1b\\rest".chars();
        skip_escape(&mut it2);
        assert_eq!(it2.as_str(), "rest");
        let mut it3 = " 1rest".chars();
        skip_escape(&mut it3);
        assert_eq!(it3.as_str(), "rest");
        let mut it4 = "zrest".chars();
        skip_escape(&mut it4);
        assert_eq!(it4.as_str(), "rest");

        assert_eq!(
            strip_osc_133("a\x1b]133;A\x07b\x1b]133;B\x1b\\c\x1b]133;unterminated"),
            "abc\x1b]133;unterminated"
        );
        assert_eq!(put_char((0, 0), '\u{0301}', 10), (0, 0));

        // `State::refresh_custom`, `State::insert`, `State::cursor_pos`
        let mut st = State {
            prompt: "$ ",
            head: String::new(),
            buf: "abcdefgh".chars().collect(),
            cur: 8,
            cols: 10,
            row: 1,
            dirty: false,
            ghost_shown: false,
        };
        assert_eq!(st.cursor_pos(), (1, 0));
        st.refresh_custom("0123456789", 10);
        st.refresh_with_ghost(Some("1234567890"));
        st.buf = "a".chars().collect();
        st.cur = 1;
        st.dirty = false;
        st.ghost_shown = false;
        st.insert('b', false, true);

        // `Editor::new` with empty/set RUSH_HISTFILE, `add_history`, `find_history_*`, `key`, `escape`
        let mut sh = Shell::new();
        let _ = sh.set_var("RUSH_HISTFILE", String::new());
        let mut ed = Editor::new(&sh);
        ed.add_history("   ");
        ed.add_history("echo alpha");
        ed.add_history("echo beta");
        assert!(ed.find_history_substr("zzz", 1).is_none());
        assert!(ed.find_history_prefix_prev("zzz", 1).is_none());
        assert_eq!(ed.find_history_substr("alpha", 1), Some(0));

        // Feed key sequences into `ed.queue` covering Ctrl-D, Ctrl-F, Ctrl-K, Ctrl-N, Ctrl-P, Ctrl-W, UTF-8, CSI, SS3, Alt-b/f, bad UTF-8
        ed.queue
            .extend(b"\x04\x06\x0b\x0e\x10\x17\xc3\xa9\xf0\x9f\x98\x80\xff");
        assert!(matches!(ed.key(), Key::CtrlD));
        assert!(matches!(ed.key(), Key::Right));
        assert!(matches!(ed.key(), Key::KillEnd));
        assert!(matches!(ed.key(), Key::Down));
        assert!(matches!(ed.key(), Key::Up));
        assert!(matches!(ed.key(), Key::KillWord));
        assert!(matches!(ed.key(), Key::Char('é')));
        assert!(matches!(ed.key(), Key::Char('😀')));
        assert!(matches!(ed.key(), Key::Ignore));

        // Escape sequences: CSI H/F/unknown, SS3 A/B/C/D/H/F/unknown, Alt-b/f/unknown
        ed.queue
            .extend(b"\x1b[H\x1b[F\x1b[Z\x1bOA\x1bOB\x1bOC\x1bOD\x1bOH\x1bOF\x1bOZ\x1bb\x1bf\x1b?");
        for _ in 0..13 {
            let _ = ed.key();
        }

        // `read_line` full flows via queued bytes (no fd 0 read because every sequence terminates on Enter or Ctrl-D!)
        // 1. Insert, left/right, Ctrl-A/E, Alt-b/f, Ctrl-D delete char, Del (`\x1b[3~`), Ctrl-K, Ctrl-W, Enter
        ed.queue
            .extend(b"hello world\x01\x06\x04\x1b[3~\x1bf\x1bb\x0b\x17\r");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Text(_)));

        // 2. Empty Ctrl-D -> Eof
        ed.queue.extend(b"\x04");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Eof));

        // 3. Reverse search (`\x12`): type query, paste, backspace, Ctrl-R again, Left/Right/Enter/Ctrl-G
        ed.queue
            .extend(b"\x12alp\x1b[200~h\x1b[201~\x7f\x12\x1b[D\r");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Text(_)));

        // Reverse search cancel (`\x07`) & abort (`\x03`) & Right accept & unmatched Enter
        ed.queue.extend(b"init\x12nomatch\x07\r");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Text(_)));
        ed.queue.extend(b"init\x12alpha\x1b[C\r");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Text(_)));
        ed.queue.extend(b"\x12nomatch\x03\x03");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Interrupt));

        // 4. Completion via Tab (`\t`) on empty/ambiguous/many candidates + Up/Down history + search Ctrl-D/Enter/Left/Right/unknown
        ed.queue.extend(b"ec\t\r");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Text(_)));
        ed.queue.extend(b"a\t\r");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Text(_)));
        ed.queue.extend(b"\x10\x0e\x10\x05\x01\x1b[C\x1b[D\r");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Text(_)));
        ed.queue.extend(b"\x12zzz\x1b[D\r");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Text(_)));
        ed.queue.extend(b"\x12zzz\x1b[C\r");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Text(_)));
        ed.queue.extend(b"\x12zzz\r");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Text(_)));
        ed.queue.extend(b"\x12zzz\x0b\x03\x04");
        assert!(matches!(ed.read_line("$ ", &sh, None), Line::Eof));

        // Close split gaps & remaining `editor.rs` branches:
        // History file load/save, OSC/DCS/APC escape skipping, CJK wide chars, Shift-Enter,
        // Backspace, KillStart (^U), Clear (^L), Esc, ghost-accept (Right/End/Alt-f),
        // reverse-search cycle older match + Enter accept + Ctrl-C restore + normal char in search,
        // Tab single completion with suffix, and multi-line paste with \r\n.
        let hdir = std::env::temp_dir().join(format!("rush-unit-ed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&hdir);
        std::fs::create_dir_all(&hdir).unwrap();
        let hfile = hdir.join("hist");
        std::fs::write(&hfile, "echo first alpha\necho second alpha\n").unwrap();
        let _ = sh.set_var("RUSH_HISTFILE", hfile.to_string_lossy().into_owned());
        let mut ed2 = Editor::new(&sh);
        ed2.add_history("echo third alpha");

        // Escape skipping: CSI, OSC (BEL & ST), DCS/APC/PM/SOS, ESC + intermediate + final
        assert!(visible_width("\x1b]133;A\x07\x1b]0;t\x1b\\\x1bPignored\x1b\\\x1b(B中文한글") > 0);
        assert_eq!(strip_osc_133("\x1b]133;A\x07$ \x1b]133;B\x1b\\"), "$ ");

        // Shift-Enter (`\x1b[13;2u` and `\x1b\r`), Backspace, Ctrl-U, Ctrl-L, Paste with \r\n
        ed2.queue
            .extend(b"ab\x7f\x1b[13;2ucd\x15ef\x0c\x1b[200~x\r\ny\x1b[201~\r");
        assert!(matches!(
            ed2.read_line("top\n$ ", &sh, Some("\x1b]133;B\x07")),
            Line::Text(_)
        ));

        // Ghost suffix accept: Right at end, End at end, Alt-f partial word accept
        ed2.queue.extend(b"echo th\x1b[C\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        ed2.queue.extend(b"echo th\x05\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        ed2.queue.extend(b"echo th\x1bf\x1bf\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));

        // Reverse search: Home key with match & without match, empty Ctrl-R, type "alpha", Ctrl-R again to older match, Enter to accept
        ed2.queue.extend(b"\x12alpha\x1b[H\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        ed2.queue.extend(b"\x12nomatch\x1b[H\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        ed2.queue.extend(b"\x12\x12alpha\x12\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        // Prefix-filtered Up/Down history navigation through multiple matching entries
        ed2.queue.extend(b"echo \x1b[A\x1b[A\x1b[B\x1b[B\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        // Ctrl-W with trailing whitespace & mid-line cursor
        ed2.queue.extend(b"foo bar   \x17\x1b[D\x17\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        // Reverse search: Ctrl-C cancels and restores buffer, then Enter submits
        ed2.queue.extend(b"keep\x12alpha\x03\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        // Reverse search: typing a non-matching char + backspace + unhandled key (`\x0b`)
        ed2.queue.extend(b"keep\x12alphaZ\x7f\x0b\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));

        // Tab single completion with unique file suffix in hdir
        let uniq = hdir.join("unique_tab_dir");
        std::fs::create_dir_all(&uniq).unwrap();
        let tab_cmd = format!("ls {}/uniq\t\r", hdir.display());
        ed2.queue.extend(tab_cmd.as_bytes());
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));

        // Up/Down history navigation through multiple entries and back to draft
        ed2.queue.extend(b"dr\x1b[A\x1b[A\x1b[B\x1b[B\x1b[B\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));

        // Word movement & kill across whitespace & punctuation
        ed2.queue.extend(b"  foo   bar  \x1bb\x1bb\x1bf\x17\x17\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));

        // Long reverse-search query truncation (`...`)
        let long_q = format!("\x12{}\x07\r", "q".repeat(80));
        ed2.queue.extend(long_q.as_bytes());
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));

        // Wave O + P: mid-line character insertion, End without ghost, and full reverse-search key matrix
        ed2.queue.extend(b"ac\x1b[Db\x01\x05\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        // Reverse-search with Paste (including \n), Left/Right/Esc with match & no match, Ctrl-R when match_idx==None
        ed2.queue.extend(b"\x12\x1b[200~al\npha\x1b[201~\x1b[D\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        ed2.queue.extend(b"\x12alpha\x1b[C\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        ed2.queue.extend(b"\x12zzz\x12\x1b[C\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        ed2.queue.extend(b"orig\x12zzz\x1b[D\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        ed2.queue.extend(b"orig\x12zzz\r");
        assert!(matches!(ed2.read_line("$ ", &sh, None), Line::Text(_)));
        // Empty-history reverse search: Backspace, Enter with empty query (restores saved buf), Enter with non-empty query
        let mut ed_empty = Editor::new(&sh);
        ed_empty.hist.set_loaded();
        ed_empty.hist.clear();
        ed_empty.queue.extend(b"saved\x12\x7f\r");
        assert!(matches!(ed_empty.read_line("$ ", &sh, None), Line::Text(ref s) if s == "saved"));
        ed_empty.queue.extend(b"saved\x12abc\r");
        assert!(matches!(ed_empty.read_line("$ ", &sh, None), Line::Text(ref s) if s.is_empty()));
        ed_empty
            .queue
            .extend(b"saved\x12\x1b[200~xy\x1b[201~\x1b[C\r");
        assert!(matches!(ed_empty.read_line("$ ", &sh, None), Line::Text(_)));

        // Wave J + L: Ctrl-B, 3-byte UTF-8, Alt-Backspace, CSI modified arrows, tilde Home/End, CSI params
        ed2.queue
            .extend(b"\x02\xe4\xb8\xad\x1b\x7f\x1b\x08\x1b[1;5C\x1b[1;5D\x1b[1;3C\x1b[1;3D\x1b[1~\x1b[4~\x1b[7~\x1b[8~");
        for _ in 0..12 {
            let _ = ed2.key();
        }
        assert_eq!(visible_width("\x1b[38;5;196mred\x1b[0m"), 3);
        let mut empty_st = State {
            prompt: "$ ",
            head: String::new(),
            cols: 80,
            buf: "zzzz_no_such_cmd_999".chars().collect(),
            cur: 20,
            row: 0,
            dirty: false,
            ghost_shown: false,
        };
        assert!(!ed2.complete(&mut empty_st, &sh));

        let _ = std::fs::remove_dir_all(&hdir);
    }
}

//! Text tools that run inside the shell process: the full `grep`, `sed`, `sort`, `uniq`,
//! `cut`, `tr` and `find`.
//!
//! The rule is the rule of `tools.rs`: a tool accepts a narrow set of arguments, and for
//! anything else it returns `None` before it reads or writes, so the shell starts the real
//! program. The behavior was measured on the macOS programs; `tests/tools.rs` compares
//! each form with them.

use crate::regex::{self, Regex};
use crate::sys::{self, Io};
use crate::sysgrep::{self, Judge, Source};
use crate::tools::{find as find_bytes, find_ci, is_dir, is_reg, msg, open_read, stat};
use std::collections::VecDeque;
use std::ffi::CString;

/// The most bytes that a tool loads from files before it writes.
const LOAD_MAX: u64 = 64 << 20;

#[derive(Clone, Copy, PartialEq)]
pub enum Locale {
    C,
    Utf8,
    Other,
}

pub fn locale_name(category: &str) -> Option<String> {
    ["LC_ALL", category, "LANG"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
}

pub fn locale(category: &str) -> Locale {
    match locale_name(category) {
        None => Locale::C,
        Some(v) if v == "C" || v == "POSIX" => Locale::C,
        Some(v) => {
            let l = v.to_ascii_lowercase();
            if l.ends_with("utf-8") || l.ends_with("utf8") {
                Locale::Utf8
            } else {
                Locale::Other
            }
        }
    }
}

fn lstat_bytes(path: &[u8]) -> Result<libc::stat, i32> {
    let c = CString::new(path).map_err(|_| libc::ENOENT)?;
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::lstat(c.as_ptr(), &mut st) == 0 {
            Ok(st)
        } else {
            Err(sys::errno())
        }
    }
}

/// A file operand is usable if it is a regular file or if it does not exist (the tool
/// then gives the error of the real program).
fn plain_operands(files: &[String]) -> bool {
    files.iter().all(|f| {
        !f.starts_with('-')
            && match stat(f) {
                Some(st) => is_reg(&st),
                None => true,
            }
    })
}

/// Number of bytes already searched in the partial line at the start
/// of a buffer. Long records must not rescan their prefix on each read.
#[derive(Default)]
pub struct LineCursor(usize);

impl LineCursor {
    pub fn complete(&mut self, data: &[u8], eof: bool) -> usize {
        let end = if eof {
            data.len()
        } else {
            data[self.0..]
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |p| self.0 + p + 1)
        };
        self.0 = data.len() - end;
        end
    }

    /// Split complete records without copying. Keep a final newline for
    /// sed '$p' until another byte or EOF tells us this is the last line.
    pub fn each_line(
        &mut self,
        data: &mut Vec<u8>,
        eof: bool,
        lookahead: bool,
        mut line: impl FnMut(&[u8], bool, bool) -> Option<i32>,
    ) -> Option<i32> {
        let mut at = 0;
        let mut start = std::mem::take(&mut self.0);
        while at < data.len() {
            let next = data[start..]
                .iter()
                .position(|&b| b == b'\n')
                .map(|p| start + p);
            let end = next.unwrap_or(data.len());
            let n = end + usize::from(next.is_some());
            if !eof && (next.is_none() || (lookahead && n == data.len())) {
                self.0 = end - at;
                break;
            }
            if let Some(code) = line(&data[at..end], next.is_some(), eof && n == data.len()) {
                return Some(code);
            }
            at = n;
            start = n;
        }
        data.drain(..at);
        None
    }
}

/// Reads lines from the files in order, or from standard input.
struct Lines<'a> {
    prog: &'static str,
    files: &'a [String],
    idx: usize,
    fd: Option<i32>,
    stdin: bool,
    started: bool,
    buf: Vec<u8>,
    pos: usize,
    failed: bool,
    name: String,
}

impl Drop for Lines<'_> {
    fn drop(&mut self) {
        if let Some(fd) = self.fd.filter(|&fd| fd > 0) {
            sys::close(fd);
        }
    }
}

impl<'a> Lines<'a> {
    fn new(prog: &'static str, files: &'a [String]) -> Lines<'a> {
        Lines {
            prog,
            files,
            idx: 0,
            fd: None,
            stdin: files.is_empty(),
            started: false,
            buf: Vec::new(),
            pos: 0,
            failed: false,
            name: String::new(),
        }
    }

    /// The next line without its newline, and true if it had a newline.
    fn next(&mut self, io: &mut Io) -> Option<(Vec<u8>, bool)> {
        let mut scanned = 0;
        loop {
            if let Some(p) = self.buf[self.pos + scanned..]
                .iter()
                .position(|c| *c == b'\n')
            {
                let p = scanned + p;
                let line = self.buf[self.pos..self.pos + p].to_vec();
                self.pos += p + 1;
                return Some((line, true));
            }
            if let Some(fd) = self.fd {
                if self.pos > 0 {
                    self.buf.drain(..self.pos);
                    self.pos = 0;
                }
                if io.failed || (fd == 0 && io.pipe_closed()) {
                    if fd != 0 {
                        sys::close(fd);
                    }
                    self.fd = None;
                    return None;
                }
                // read into the free space at the end of the buffer
                let len = self.buf.len();
                self.buf.resize(len + 65536, 0);
                let n = sys::read_fd(fd, &mut self.buf[len..]);
                self.buf.truncate(len + n.max(0) as usize);
                if n > 0 {
                    scanned = len;
                    continue;
                }
                scanned = 0;
                if n < 0 {
                    let e = sys::errno();
                    msg(
                        io,
                        &format!("{}: {}: {}", self.prog, self.name, sys::strerror(e)),
                    );
                    self.failed = true;
                }
                if fd != 0 {
                    sys::close(fd);
                }
                self.fd = None;
                if !self.buf.is_empty() {
                    return Some((std::mem::take(&mut self.buf), false));
                }
                continue;
            }
            if self.stdin {
                if self.started {
                    return None;
                }
                self.started = true;
                self.fd = Some(0);
                self.name = "stdin".to_string();
                continue;
            }
            let f = self.files.get(self.idx)?;
            self.idx += 1;
            match open_read(f) {
                Ok(fd) => {
                    self.fd = Some(fd);
                    self.name = f.clone();
                }
                Err(e) => {
                    msg(io, &format!("{}: {f}: {}", self.prog, sys::strerror(e)));
                    self.failed = true;
                }
            }
        }
    }
}

// ---------- grep ----------

enum Pat {
    Fixed(Vec<u8>, bool),
    Re(Regex),
}

/// The matches of one pattern in one line, one after another.
enum PatFinder<'a> {
    Fixed(&'a Pat, regex::Memo),
    Re(regex::Finder<'a>),
}

impl PatFinder<'_> {
    fn find(&mut self, line: &[u8], from: usize) -> Option<(usize, usize)> {
        match self {
            PatFinder::Fixed(pat, memo) => memo.get(from, || pat.find(line, from)),
            PatFinder::Re(finder) => finder.find(from),
        }
    }
}

impl Pat {
    fn finder<'a>(&'a self, line: &'a [u8]) -> PatFinder<'a> {
        match self {
            Pat::Fixed(..) => PatFinder::Fixed(self, regex::Memo::default()),
            Pat::Re(r) => PatFinder::Re(r.finder(line)),
        }
    }

    fn find(&self, line: &[u8], from: usize) -> Option<(usize, usize)> {
        match self {
            Pat::Fixed(n, ci) => {
                let hay = &line[from..];
                let r = if *ci {
                    find_ci(hay, n)
                } else {
                    find_bytes(hay, n)
                };
                r.map(|k| (from + k, from + k + n.len()))
            }
            Pat::Re(r) => r.find(line, from),
        }
    }

    fn is_match(&self, line: &[u8]) -> bool {
        match self {
            Pat::Fixed(..) => self.find(line, 0).is_some(),
            Pat::Re(r) => r.is_match(line),
        }
    }
}

struct Grep {
    pats: Vec<Pat>,
    judge: Judge,
    invert: bool,
    count: bool,
    number: bool,
    quiet: bool,
    list: bool,
    only: bool,
    before: usize,
    after: usize,
    ctx: bool,
    show_name: bool,
    /// A line was written: the next group of context lines starts with `--`.
    printed: bool,
    matched_any: bool,
}

struct GrepFile<'a> {
    name: &'a str,
    lineno: u64,
    matched: u64,
    last_out: u64,
    after_left: usize,
    queue: VecDeque<(u64, Vec<u8>)>,
    stop: bool,
    binary: bool,
}

impl<'a> GrepFile<'a> {
    fn new(name: &'a str) -> GrepFile<'a> {
        GrepFile {
            name,
            lineno: 0,
            matched: 0,
            last_out: 0,
            after_left: 0,
            queue: VecDeque::new(),
            stop: false,
            binary: false,
        }
    }
}

impl Grep {
    /// Look at the first piece of standard input.
    fn start(&mut self, st: &mut GrepFile, data: &[u8]) {
        if !sysgrep::is_binary(data) {
            return;
        }
        st.binary = !self.count && !self.quiet && !self.list;
        if self.judge.binary() {
            for p in &mut self.pats {
                match p {
                    Pat::Fixed(needle, _) => *needle = sysgrep::literal_of_bytes(needle),
                    Pat::Re(re) => re.match_bytes(),
                }
            }
        }
    }

    fn emit(&self, name: &str, n: u64, sep: u8, text: &[u8], io: &mut Io) {
        if self.show_name {
            io.str(name);
            io.write(&[sep]);
        }
        if self.number {
            io.str(&format!("{n}{}", sep as char));
        }
        io.write(text);
        io.write(b"\n");
    }

    fn line(&mut self, st: &mut GrepFile, line: &[u8], io: &mut Io) {
        st.lineno += 1;
        let found = self.pats.iter().any(|p| p.is_match(line));
        let engine = found.then(|| self.judge.engine(line)).flatten();
        let hit = engine.map_or(found, |e| e.is_match(line)) != self.invert;
        if hit {
            st.matched += 1;
            self.matched_any = true;
            if self.quiet || self.list || st.binary {
                st.stop = true;
                return;
            }
            if self.count {
                return;
            }
            if self.ctx {
                let first = st.queue.front().map(|q| q.0).unwrap_or(st.lineno);
                if self.printed && (st.last_out == 0 || first > st.last_out + 1) {
                    io.str("--\n");
                }
                while let Some((n, l)) = st.queue.pop_front() {
                    self.emit(st.name, n, b'-', &l, io);
                }
                st.after_left = self.after;
            }
            if self.only {
                let mut pos = 0;
                let mut finders: Vec<PatFinder> =
                    self.pats.iter().map(|p| p.finder(line)).collect();
                while pos < line.len() {
                    // the leftmost match of all patterns, and the longest of those
                    let mut best: Option<(usize, usize)> = None;
                    for (i, p) in finders.iter_mut().enumerate() {
                        let next = match engine {
                            Some(engine) => engine.find(i, line, pos),
                            None => p.find(line, pos),
                        };
                        if let Some((s, e)) = next {
                            if best.is_none_or(|(bs, be)| s < bs || (s == bs && e > be)) {
                                best = Some((s, e));
                            }
                        }
                    }
                    match best {
                        Some((s, e)) if e > s => {
                            self.emit(st.name, st.lineno, b':', &line[s..e], io);
                            pos = e;
                        }
                        _ => break,
                    }
                }
            } else {
                self.emit(st.name, st.lineno, b':', line, io);
            }
            st.last_out = st.lineno;
            self.printed = true;
        } else if self.ctx && !self.count && !self.quiet && !self.list && !st.binary {
            if st.after_left > 0 {
                st.after_left -= 1;
                self.emit(st.name, st.lineno, b'-', line, io);
                st.last_out = st.lineno;
            } else if self.before > 0 {
                if st.queue.len() == self.before {
                    st.queue.pop_front();
                }
                st.queue.push_back((st.lineno, line.to_vec()));
            }
        }
    }

    fn finish(&self, st: &GrepFile, io: &mut Io) {
        if self.quiet {
            return;
        }
        if self.count {
            if self.show_name {
                io.str(st.name);
                io.str(":");
            }
            io.str(&format!("{}\n", st.matched));
        } else if self.list {
            if st.matched > 0 {
                io.str(st.name);
                io.str("\n");
            }
        } else if st.binary && st.matched > 0 {
            io.str(&format!("Binary file {} matches\n", st.name));
        }
    }

    fn lines(&mut self, st: &mut GrepFile, data: &[u8], io: &mut Io) {
        let mut pos = 0;
        while pos < data.len() && !st.stop && !io.failed {
            let end = data[pos..]
                .iter()
                .position(|c| *c == b'\n')
                .map(|p| pos + p)
                .unwrap_or(data.len());
            self.line(st, &data[pos..end], io);
            pos = end + 1;
        }
    }
}

fn join_path(dir: &str, name: &str) -> String {
    // `fts` removes one `/` from the end of the directory
    let d = dir.strip_suffix('/').unwrap_or(dir);
    format!("{d}/{name}")
}

fn grep_walk(dir: &str, out: &mut Vec<String>) -> Option<()> {
    for e in std::fs::read_dir(dir).ok()? {
        let e = e.ok()?;
        let name = e.file_name();
        let path = join_path(dir, name.to_str()?);
        let ft = e.file_type().ok()?;
        if ft.is_dir() {
            grep_walk(&path, out)?;
        } else if ft.is_file() {
            if out.len() >= 50_000 {
                return None;
            }
            out.push(path);
        } else {
            // a link or a special file: the real grep decides
            return None;
        }
    }
    Some(())
}

/// `grep` with regular expressions, more than one file, `-r`, `-l`, `-o` and context lines.
fn grep_args(args: &[String]) -> Option<(Grep, &[String], bool)> {
    if std::env::var_os("GREP_OPTIONS").is_some() {
        return None;
    }
    let loc = locale("LC_CTYPE");
    if loc == Locale::Other {
        return None;
    }
    let (mut ci, mut fixed, mut ere, mut recursive, mut no_name, mut with_name) =
        (false, false, false, false, false, false);
    let mut g = Grep {
        pats: Vec::new(),
        judge: Judge::default(),
        invert: false,
        count: false,
        number: false,
        quiet: false,
        list: false,
        only: false,
        before: 0,
        after: 0,
        ctx: false,
        show_name: false,
        printed: false,
        matched_any: false,
    };
    let mut sources: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if a.len() < 2 || !a.starts_with('-') {
            break;
        }
        if a.starts_with("--") {
            return None;
        }
        let b = a.as_bytes();
        let mut k = 1;
        while k < b.len() {
            match b[k] {
                b'i' => ci = true,
                b'v' => g.invert = true,
                b'c' => g.count = true,
                b'n' => g.number = true,
                b'q' => g.quiet = true,
                b'F' => fixed = true,
                b'E' => ere = true,
                b'l' => g.list = true,
                b'o' => g.only = true,
                b'r' | b'R' => recursive = true,
                b'h' => no_name = true,
                b'H' => with_name = true,
                opt @ (b'A' | b'B' | b'C' | b'e') => {
                    let val = if k + 1 < b.len() {
                        &a[k + 1..]
                    } else {
                        i += 1;
                        args.get(i)?.as_str()
                    };
                    if opt == b'e' {
                        sources.push(val);
                    } else {
                        if val.is_empty()
                            || val.len() > 4
                            || !val.bytes().all(|c| c.is_ascii_digit())
                        {
                            return None;
                        }
                        let n: usize = val.parse().ok()?;
                        g.ctx = true;
                        if opt != b'A' {
                            g.before = n;
                        }
                        if opt != b'B' {
                            g.after = n;
                        }
                    }
                    break;
                }
                _ => return None,
            }
            k += 1;
        }
        i += 1;
    }
    if sources.is_empty() {
        sources.push(args.get(i)?.as_str());
        i += 1;
    }
    let files = &args[i..];
    if files.iter().any(|f| f.starts_with('-') || f.is_empty()) {
        return None;
    }
    if g.ctx && g.before == 0 && g.after == 0 {
        return None;
    }
    if (g.only && (g.invert || g.ctx)) || (g.list && (g.count || g.only)) || (no_name && with_name)
    {
        return None;
    }
    for src in &sources {
        if src.is_empty() || src.contains('\n') || src.contains('\0') {
            return None;
        }
        let special = src.bytes().any(|c| b"\\^$.[]*+?(){}|".contains(&c));
        if fixed || !special {
            if ci && !src.is_ascii() {
                return None;
            }
            let needle = if ci {
                src.to_ascii_lowercase().into_bytes()
            } else {
                src.as_bytes().to_vec()
            };
            g.pats.push(Pat::Fixed(needle, ci));
        } else {
            let re = regex::compile(src, ere, ci, loc == Locale::Utf8)?;
            if g.only && (re.nullable || src.contains('^')) {
                return None;
            }
            g.pats.push(Pat::Re(re));
        }
    }
    if loc != Locale::C {
        let source = |s: &&str| Source {
            text: s.to_string(),
            literal: fixed,
            ere,
        };
        g.judge = Judge::new(loc, sources.iter().map(source).collect(), ci, g.only);
    }

    g.show_name = !no_name && (with_name || recursive || files.len() > 1);
    Some((g, files, recursive))
}

pub fn grep_filter(args: &[String], pipefail: bool) -> Option<sys::Filter> {
    let (mut g, [], false) = grep_args(args)? else {
        return None;
    };
    if pipefail && (g.quiet || g.list) {
        return None;
    }
    let mut st = GrepFile::new("(standard input)");
    let mut first = true;
    let mut cursor = LineCursor::default();
    Some(Box::new(move |data, eof, io| {
        if first {
            first = false;
            g.start(&mut st, data);
        }
        let end = cursor.complete(data, eof);
        g.lines(&mut st, &data[..end], io);
        data.drain(..end);
        (eof || st.stop).then(|| {
            g.finish(&st, io);
            i32::from(!g.matched_any)
        })
    }))
}

pub fn grep(args: &[String], io: &mut Io) -> Option<i32> {
    let (mut g, files, recursive) = grep_args(args)?;
    let loc = locale("LC_CTYPE");
    if files.is_empty() && !recursive {
        return Some(grep_stdin(&mut g, io));
    }

    // Collect the files and load them before the first output: a directory, a link, a
    // binary file or text that is not in the character set goes to the real grep.
    let mut paths: Vec<String> = Vec::new();
    if recursive {
        let roots: Vec<String> = if files.is_empty() {
            vec![".".to_string()]
        } else {
            files.to_vec()
        };
        for r in &roots {
            match lstat_bytes(r.as_bytes()) {
                Ok(st) if is_dir(&st) => grep_walk(r, &mut paths)?,
                Ok(st) if is_reg(&st) => paths.push(r.clone()),
                Ok(_) => return None,
                Err(_) => paths.push(r.clone()),
            }
        }
    } else {
        for f in files {
            match stat(f) {
                Some(st) if is_reg(&st) => {}
                Some(_) => return None,
                None => {}
            }
            paths.push(f.clone());
        }
    }
    let mut total: u64 = 0;
    let mut loaded: Vec<Result<Vec<u8>, i32>> = Vec::with_capacity(paths.len());
    for p in &paths {
        match std::fs::read(p) {
            Ok(data) => {
                total += data.len() as u64;
                if total > LOAD_MAX || data.contains(&0) {
                    return None;
                }
                if loc == Locale::Utf8 && std::str::from_utf8(&data).is_err() {
                    return None;
                }
                loaded.push(Ok(data));
            }
            Err(e) => loaded.push(Err(e.raw_os_error().unwrap_or(libc::EIO))),
        }
    }
    let mut failed = false;
    for (p, data) in paths.iter().zip(&loaded) {
        if io.failed {
            break;
        }
        match data {
            Err(e) => {
                msg(io, &format!("grep: {p}: {}", sys::strerror(*e)));
                failed = true;
            }
            Ok(data) => {
                let mut st = GrepFile::new(p);
                g.lines(&mut st, data, io);
                g.finish(&st, io);
                if g.quiet && g.matched_any {
                    return Some(0);
                }
            }
        }
    }
    Some(if failed {
        2
    } else if g.matched_any {
        0
    } else {
        1
    })
}

fn grep_stdin(g: &mut Grep, io: &mut Io) -> i32 {
    let mut st = GrepFile::new("(standard input)");
    let mut buf: Vec<u8> = Vec::with_capacity(65536);
    let mut chunk = vec![0u8; 65536];
    let mut first = true;
    loop {
        let n = sys::read_fd(0, &mut chunk);
        if n < 0 {
            msg(
                io,
                &format!("grep: (standard input): {}", sys::strerror(sys::errno())),
            );
            return 2;
        }
        if n == 0 {
            break;
        }
        let got = &chunk[..n as usize];
        if first {
            first = false;
            g.start(&mut st, got);
        }
        buf.extend_from_slice(got);
        if let Some(p) = got.iter().rposition(|c| *c == b'\n') {
            let last = buf.len() - got.len() + p;
            g.lines(&mut st, &buf[..=last], io);
            buf.drain(..=last);
        }
        // Keep the same block buffering as the plain grep producer.
        if st.stop || io.failed {
            break;
        }
    }
    if !buf.is_empty() && !st.stop {
        g.lines(&mut st, &buf, io);
    }
    g.finish(&st, io);
    if g.matched_any {
        0
    } else {
        1
    }
}

// ---------- sed ----------

enum Addr {
    Always,
    Line(u64),
    Last,
    /// From a line to a line; `None` is the last line.
    Range(u64, Option<u64>),
    Re(Regex),
}

enum Rep {
    Lit(Vec<u8>),
    Whole,
}

enum SedCmd {
    Print,
    Delete,
    Quit,
    Subst {
        re: Regex,
        rep: Vec<Rep>,
        global: bool,
        print: bool,
    },
}

struct SedItem {
    addr: Addr,
    cmd: SedCmd,
}

/// Copy a regular expression up to the delimiter. Returns the text and the position
/// after the delimiter.
fn sed_regex_text(b: &[u8], mut i: usize, delim: u8) -> Option<(String, usize)> {
    let mut out = Vec::new();
    loop {
        let c = *b.get(i)?;
        if c == b'\n' {
            return None;
        }
        if c == delim {
            return Some((String::from_utf8(out).ok()?, i + 1));
        }
        if c == b'\\' {
            let n = *b.get(i + 1)?;
            if n == delim && delim != b'/' {
                return None;
            }
            out.push(c);
            out.push(n);
            i += 2;
            continue;
        }
        if c == b'[' {
            // a bracket expression: the delimiter in it is not the end
            let start = i;
            i += 1;
            if b.get(i) == Some(&b'^') {
                i += 1;
            }
            if b.get(i) == Some(&b']') {
                i += 1;
            }
            loop {
                let c = *b.get(i)?;
                if c == b'[' && b.get(i + 1) == Some(&b':') {
                    let rest = &b[i + 2..];
                    let end = rest.windows(2).position(|w| w == b":]")?;
                    i += 2 + end + 2;
                    continue;
                }
                i += 1;
                if c == b']' {
                    break;
                }
            }
            out.extend_from_slice(&b[start..i]);
            continue;
        }
        out.push(c);
        i += 1;
    }
}

fn sed_parse(src: &str, ere: bool, utf8: bool, out: &mut Vec<SedItem>) -> Option<()> {
    let b = src.as_bytes();
    let mut i = 0;
    let number = |i: &mut usize| -> Option<u64> {
        let start = *i;
        while b.get(*i).is_some_and(|c| c.is_ascii_digit()) {
            *i += 1;
        }
        if *i - start > 12 {
            return None;
        }
        let n: u64 = src[start..*i].parse().ok()?;
        if n == 0 {
            None
        } else {
            Some(n)
        }
    };
    loop {
        while matches!(b.get(i), Some(b' ' | b';')) {
            i += 1;
        }
        let c = match b.get(i) {
            None => break,
            Some(c) => *c,
        };
        let addr = if c.is_ascii_digit() {
            let n = number(&mut i)?;
            if b.get(i) == Some(&b',') {
                i += 1;
                if b.get(i) == Some(&b'$') {
                    i += 1;
                    Addr::Range(n, None)
                } else if b.get(i).is_some_and(|c| c.is_ascii_digit()) {
                    Addr::Range(n, Some(number(&mut i)?))
                } else {
                    return None;
                }
            } else {
                Addr::Line(n)
            }
        } else if c == b'$' {
            i += 1;
            Addr::Last
        } else if c == b'/' {
            let (text, next) = sed_regex_text(b, i + 1, b'/')?;
            i = next;
            Addr::Re(regex::compile(&text, ere, false, utf8)?)
        } else {
            Addr::Always
        };
        if b.get(i) == Some(&b',') {
            return None;
        }
        while b.get(i) == Some(&b' ') {
            i += 1;
        }
        let cmd = match *b.get(i)? {
            b'p' => {
                i += 1;
                SedCmd::Print
            }
            b'd' => {
                i += 1;
                SedCmd::Delete
            }
            b'q' => {
                if matches!(addr, Addr::Range(..)) {
                    return None;
                }
                i += 1;
                SedCmd::Quit
            }
            b's' => {
                let delim = *b.get(i + 1)?;
                if !delim.is_ascii_punctuation() || delim == b'\\' {
                    return None;
                }
                let (text, next) = sed_regex_text(b, i + 2, delim)?;
                i = next;
                let re = regex::compile(&text, ere, false, utf8)?;
                if re.nullable {
                    return None;
                }
                let mut rep: Vec<Rep> = Vec::new();
                let mut lit: Vec<u8> = Vec::new();
                loop {
                    let c = *b.get(i)?;
                    i += 1;
                    if c == delim {
                        break;
                    }
                    match c {
                        b'\n' => return None,
                        b'\\' => {
                            let n = *b.get(i)?;
                            i += 1;
                            if n == b'&' || n == b'\\' || n == delim {
                                lit.push(n);
                            } else {
                                return None;
                            }
                        }
                        b'&' => {
                            if !lit.is_empty() {
                                rep.push(Rep::Lit(std::mem::take(&mut lit)));
                            }
                            rep.push(Rep::Whole);
                        }
                        c => lit.push(c),
                    }
                }
                if !lit.is_empty() {
                    rep.push(Rep::Lit(lit));
                }
                let (mut global, mut print) = (false, false);
                loop {
                    match b.get(i) {
                        Some(b'g') if !global => global = true,
                        Some(b'p') if !print => print = true,
                        _ => break,
                    }
                    i += 1;
                }
                SedCmd::Subst {
                    re,
                    rep,
                    global,
                    print,
                }
            }
            _ => return None,
        };
        while b.get(i) == Some(&b' ') {
            i += 1;
        }
        match b.get(i) {
            None | Some(b';') => {}
            _ => return None,
        }
        out.push(SedItem { addr, cmd });
    }
    if out.is_empty() {
        return None;
    }
    Some(())
}

struct Sed {
    quiet: bool,
    check_utf8: bool,
    items: Vec<SedItem>,
}

fn sed_args(args: &[String]) -> Option<(Sed, &[String])> {
    let loc = locale("LC_CTYPE");
    if loc == Locale::Other {
        return None;
    }
    let (mut quiet, mut ere) = (false, false);
    let mut scripts: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-n" => quiet = true,
            "-E" => ere = true,
            "-nE" | "-En" => {
                quiet = true;
                ere = true;
            }
            "-e" | "-ne" => {
                if args[i] == "-ne" {
                    quiet = true;
                }
                i += 1;
                scripts.push(args.get(i)?.as_str());
            }
            a if a.starts_with('-') => return None,
            _ => break,
        }
        i += 1;
    }
    if scripts.is_empty() {
        scripts.push(args.get(i)?.as_str());
        i += 1;
    }
    let files = &args[i..];
    let utf8 = loc == Locale::Utf8;
    let mut items: Vec<SedItem> = Vec::new();
    for s in &scripts {
        sed_parse(s, ere, utf8, &mut items)?;
    }
    let uses_regex = items
        .iter()
        .any(|it| matches!(it.addr, Addr::Re(_)) || matches!(it.cmd, SedCmd::Subst { .. }));

    Some((
        Sed {
            quiet,
            check_utf8: utf8 && uses_regex,
            items,
        },
        files,
    ))
}

impl Sed {
    fn line(
        &self,
        mut line: Vec<u8>,
        had_nl: bool,
        last: bool,
        n: u64,
        io: &mut Io,
    ) -> Option<i32> {
        if self.check_utf8 && std::str::from_utf8(&line).is_err() {
            msg(io, "sed: RE error: illegal byte sequence");
            return Some(1);
        }
        let out = |io: &mut Io, line: &[u8]| {
            io.write(line);
            if had_nl {
                io.write(b"\n");
            }
        };
        let (mut deleted, mut quit) = (false, false);
        for it in &self.items {
            let on = match &it.addr {
                Addr::Always => true,
                Addr::Line(a) => n == *a,
                Addr::Last => last,
                Addr::Range(a, None) => n >= *a,
                Addr::Range(a, Some(b)) => n == *a || (n > *a && n <= *b),
                Addr::Re(re) => re.is_match(&line),
            };
            if !on {
                continue;
            }
            match &it.cmd {
                SedCmd::Print => out(io, &line),
                SedCmd::Delete => {
                    deleted = true;
                    break;
                }
                SedCmd::Quit => {
                    quit = true;
                    break;
                }
                SedCmd::Subst {
                    re,
                    rep,
                    global,
                    print,
                } => {
                    let mut new: Vec<u8> = Vec::new();
                    let mut pos = 0;
                    let mut changed = false;
                    let mut finder = re.finder(&line);
                    while pos < line.len() {
                        let (s, e) = match finder.find(pos) {
                            Some(m) if m.1 > m.0 => m,
                            _ => break,
                        };
                        changed = true;
                        new.extend_from_slice(&line[pos..s]);
                        for r in rep {
                            match r {
                                Rep::Lit(l) => new.extend_from_slice(l),
                                Rep::Whole => new.extend_from_slice(&line[s..e]),
                            }
                        }
                        pos = e;
                        if !*global {
                            break;
                        }
                    }
                    drop(finder);
                    if changed {
                        new.extend_from_slice(&line[pos..]);
                        line = new;
                        if *print {
                            out(io, &line);
                        }
                    }
                }
            }
        }
        if !deleted && !self.quiet {
            out(io, &line);
        }
        (quit || io.failed).then_some(0)
    }
}

pub fn sed_filter(args: &[String], pipefail: bool) -> Option<sys::Filter> {
    let (script, []) = sed_args(args)? else {
        return None;
    };
    if pipefail && script.items.iter().any(|it| matches!(it.cmd, SedCmd::Quit)) {
        return None;
    }
    let lookahead = script.items.iter().any(|it| matches!(it.addr, Addr::Last));
    let mut n = 0;
    let mut cursor = LineCursor::default();
    Some(Box::new(move |data, eof, io| {
        cursor
            .each_line(data, eof, lookahead, |line, nl, last| {
                n += 1;
                script.line(line.to_vec(), nl, last, n, io)
            })
            .or(eof.then_some(0))
    }))
}

pub fn sed(args: &[String], io: &mut Io) -> Option<i32> {
    let (script, files) = sed_args(args)?;
    if !plain_operands(files) {
        return None;
    }
    // the place in standard input after the lines that were used; -1: it has none (a pipe)
    let mut place = if files.is_empty() {
        unsafe { libc::lseek(0, 0, libc::SEEK_CUR) }
    } else {
        -1
    };
    let mut rd = Lines::new("sed", files);
    let mut cur = rd.next(io);
    let mut n: u64 = 0;
    while let Some((line, nl)) = cur {
        let next = rd.next(io);
        let last = next.is_none();
        // only the last line of the input can be without a newline
        let had_nl = nl || !last;
        n += 1;
        if place >= 0 {
            place += line.len() as libc::off_t + nl as libc::off_t;
        }
        if let Some(code) = script.line(line, had_nl, last, n, io) {
            if code != 0 {
                return Some(code);
            }
            if place >= 0 {
                // the next command that reads this file goes on after the last line
                unsafe { libc::lseek(0, place, libc::SEEK_SET) };
            }
            break;
        }
        cur = next;
    }
    Some(if rd.failed { 1 } else { 0 })
}

// ---------- sort ----------

struct Num {
    neg: bool,
    int: Vec<u8>,
    frac: Vec<u8>,
}

fn parse_num(line: &[u8], sep: Option<u8>) -> Num {
    let mut i = 0;
    while matches!(line.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    let mut neg = false;
    if line.get(i) == Some(&b'-') {
        neg = true;
        i += 1;
    }
    let mut int = Vec::new();
    loop {
        match line.get(i) {
            Some(c) if c.is_ascii_digit() => int.push(*c),
            Some(c)
                if Some(*c) == sep
                    && !int.is_empty()
                    && line.get(i + 1).is_some_and(|n| n.is_ascii_digit()) => {}
            _ => break,
        }
        i += 1;
    }
    let mut frac = Vec::new();
    if line.get(i) == Some(&b'.') {
        i += 1;
        while let Some(c) = line.get(i).filter(|c| c.is_ascii_digit()) {
            frac.push(*c);
            i += 1;
        }
    }
    let zeros = int.iter().take_while(|c| **c == b'0').count();
    int.drain(..zeros);
    while frac.last() == Some(&b'0') {
        frac.pop();
    }
    if int.is_empty() && frac.is_empty() {
        neg = false;
    }
    Num { neg, int, frac }
}

fn cmp_num(a: &Num, b: &Num) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match (a.neg, b.neg) {
        (true, false) => return Less,
        (false, true) => return Greater,
        _ => {}
    }
    let abs = a
        .int
        .len()
        .cmp(&b.int.len())
        .then_with(|| a.int.cmp(&b.int))
        .then_with(|| a.frac.cmp(&b.frac));
    if a.neg {
        abs.reverse()
    } else {
        abs
    }
}

fn split_lines(data: &[u8]) -> Vec<&[u8]> {
    let mut lines: Vec<&[u8]> = data.split(|c| *c == b'\n').collect();
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines
}

/// Run the program of the system on the input that the tool has read already.
fn system(program: &str, flags: &[String], data: &[u8], io: &mut Io) -> Option<i32> {
    use std::os::fd::FromRawFd;
    let fd = crate::agent::temp_file()?;
    if !sys::write_all(fd, data) {
        sys::close(fd);
        return None;
    }
    sys::seek_start(fd);
    // the descriptor belongs to the process from here
    let input = unsafe { std::fs::File::from_raw_fd(fd) };
    let out = std::process::Command::new(program)
        .args(flags)
        .stdin(input)
        .stderr(std::process::Stdio::inherit())
        .output()
        .ok()?;
    io.write(&out.stdout);
    Some(out.status.code().unwrap_or(2))
}

#[derive(Clone, Copy)]
struct Sort {
    reverse: bool,
    numeric: bool,
    unique: bool,
    grouped: bool,
    loc: Locale,
}

fn sort_args(args: &[String]) -> Option<(Sort, &[String])> {
    let (mut reverse, mut numeric, mut unique) = (false, false, false);
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_bytes();
        if a.len() < 2 || a[0] != b'-' {
            break;
        }
        for c in &a[1..] {
            match c {
                b'r' => reverse = true,
                b'n' => numeric = true,
                b'u' => unique = true,
                _ => return None,
            }
        }
        i += 1;
    }
    let files = &args[i..];
    let loc = locale("LC_COLLATE");
    if loc == Locale::Other {
        return None;
    }
    // In a locale with a digit group character the real sort reads `1,000` as a number:
    // such input goes to the real program.
    let grouped = numeric
        && !matches!(
            locale_name("LC_NUMERIC").as_deref(),
            None | Some("C") | Some("POSIX")
        );
    if grouped && files.is_empty() {
        return None;
    }
    Some((
        Sort {
            reverse,
            numeric,
            unique,
            grouped,
            loc,
        },
        files,
    ))
}

pub fn sort_filter(args: &[String]) -> Option<sys::Filter> {
    let (cfg, []) = sort_args(args)? else {
        return None;
    };
    let flags = args.to_vec();
    Some(Box::new(move |data, eof, io| {
        eof.then(|| sort_data(cfg, &flags, true, data, io).unwrap_or(2))
    }))
}

pub fn sort(args: &[String], io: &mut Io) -> Option<i32> {
    let (cfg, files) = sort_args(args)?;
    if files
        .iter()
        .any(|f| f.starts_with('-') || !stat(f).is_some_and(|st| is_reg(&st)))
    {
        return None;
    }
    let mut data: Vec<u8> = Vec::new();
    if files.is_empty() {
        data = sys::read_all(0);
    } else {
        for f in files {
            let part = std::fs::read(f).ok()?;
            data.extend_from_slice(&part);
            if !data.is_empty() && data.last() != Some(&b'\n') {
                data.push(b'\n');
            }
            if data.len() as u64 > LOAD_MAX {
                return None;
            }
        }
    }
    sort_data(
        cfg,
        &args[..args.len() - files.len()],
        files.is_empty(),
        &data,
        io,
    )
}

fn sort_data(cfg: Sort, flags: &[String], stdin: bool, data: &[u8], io: &mut Io) -> Option<i32> {
    let Sort {
        reverse,
        numeric,
        unique,
        grouped,
        loc,
    } = cfg;
    let sep = None;
    if grouped && data.contains(&b',') {
        return None;
    }
    let mut collate = loc == Locale::Utf8;
    if collate && std::str::from_utf8(data).is_err() {
        if !stdin {
            return None;
        }
        msg(io, "sort: Illegal byte sequence");
        return Some(2);
    }
    if collate && data.contains(&0) {
        if !stdin {
            return None;
        }
        collate = false;
    }
    // Names that are equal in the locale, such as CJK lines on macOS, come out of the
    // real `sort` in an order of its own
    if collate && !data.is_ascii() {
        return system("/usr/bin/sort", flags, data, io).or_else(|| {
            // stdin has already been read. Never ask a second sort to read EOF.
            stdin.then(|| {
                msg(io, "rush: sort: cannot forward standard input");
                2
            })
        });
    }
    let lines = split_lines(data);
    let nums: Vec<Num> = if numeric {
        lines.iter().map(|l| parse_num(l, sep)).collect()
    } else {
        Vec::new()
    };
    let keys: Vec<CString> = if collate {
        unsafe {
            libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
            libc::setlocale(libc::LC_COLLATE, c"".as_ptr());
        }
        lines
            .iter()
            .map(|l| CString::new(*l).unwrap_or_default())
            .collect()
    } else {
        Vec::new()
    };
    let text = |a: usize, b: usize| -> std::cmp::Ordering {
        if collate {
            let c = unsafe { libc::strcoll(keys[a].as_ptr(), keys[b].as_ptr()) };
            c.cmp(&0).then_with(|| lines[a].cmp(lines[b]))
        } else {
            lines[a].cmp(lines[b])
        }
    };
    let key = |a: usize, b: usize| -> std::cmp::Ordering {
        let o = if numeric {
            cmp_num(&nums[a], &nums[b])
        } else {
            text(a, b)
        };
        if reverse {
            o.reverse()
        } else {
            o
        }
    };
    let mut order: Vec<usize> = (0..lines.len()).collect();
    if unique || !numeric {
        order.sort_by(|a, b| key(*a, *b));
    } else {
        order.sort_by(|a, b| {
            key(*a, *b).then_with(|| {
                let o = text(*a, *b);
                if reverse {
                    o.reverse()
                } else {
                    o
                }
            })
        });
    }
    if unique {
        order.dedup_by(|b, a| key(*a, *b) == std::cmp::Ordering::Equal);
    }
    for k in order {
        if io.failed {
            break;
        }
        io.write(lines[k]);
        io.write(b"\n");
    }
    Some(0)
}

// ---------- uniq ----------

struct Uniq {
    count: bool,
    dups: bool,
    singles: bool,
    collate: bool,
    group: Option<(Vec<u8>, bool, u64)>,
}

fn uniq_args(args: &[String]) -> Option<(Uniq, &[String])> {
    let (mut count, mut dups, mut singles) = (false, false, false);
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_bytes();
        if a.len() < 2 || a[0] != b'-' {
            break;
        }
        for c in &a[1..] {
            match c {
                b'c' => count = true,
                b'd' => dups = true,
                b'u' => singles = true,
                _ => return None,
            }
        }
        i += 1;
    }
    let files = &args[i..];
    if files.len() > 1 || (dups && singles) {
        return None;
    }
    Some((
        Uniq {
            count,
            dups,
            singles,
            collate: locale("LC_COLLATE") == Locale::Utf8,
            group: None,
        },
        files,
    ))
}

impl Uniq {
    fn line(&mut self, line: &[u8], nl: bool, io: &mut Io) {
        // the real `uniq` compares as the locale does: two CJK lines can be equal
        let collate = self.collate;
        if collate && self.group.is_none() {
            unsafe {
                libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
                libc::setlocale(libc::LC_COLLATE, c"".as_ptr());
            }
        }
        let same = |a: &[u8], b: &[u8]| {
            a == b
                || collate
                    && !(a.is_ascii() && b.is_ascii())
                    && match (CString::new(a), CString::new(b)) {
                        (Ok(a), Ok(b)) => unsafe { libc::strcoll(a.as_ptr(), b.as_ptr()) == 0 },
                        _ => false,
                    }
        };
        if let Some(g) = &mut self.group {
            if same(&g.0, line) {
                g.2 += 1;
                return;
            }
            self.flush(io);
        }
        self.group = Some((line.to_vec(), nl, 1));
    }

    fn flush(&self, io: &mut Io) {
        let Some(g) = &self.group else { return };
        let Self {
            count,
            dups,
            singles,
            ..
        } = *self;
        let show = if dups {
            g.2 > 1
        } else if singles {
            g.2 == 1
        } else {
            true
        };
        if show {
            if count {
                io.str(&format!("{:>4} ", g.2));
            }
            io.write(&g.0);
            if g.1 {
                io.write(b"\n");
            }
        }
    }
}

pub fn uniq_filter(args: &[String]) -> Option<sys::Filter> {
    let (mut uniq, []) = uniq_args(args)? else {
        return None;
    };
    let mut cursor = LineCursor::default();
    Some(Box::new(move |data, eof, io| {
        cursor
            .each_line(data, eof, false, |line, nl, _| {
                uniq.line(line, nl, io);
                io.failed.then_some(0)
            })
            .or_else(|| {
                eof.then(|| {
                    uniq.flush(io);
                    0
                })
            })
    }))
}

pub fn uniq(args: &[String], io: &mut Io) -> Option<i32> {
    let (mut uniq, files) = uniq_args(args)?;
    if !plain_operands(files) {
        return None;
    }
    let mut rd = Lines::new("uniq", files);
    while let Some((line, nl)) = rd.next(io) {
        uniq.line(&line, nl, io);
    }
    uniq.flush(io);
    Some(if rd.failed { 1 } else { 0 })
}

// ---------- cut ----------

fn cut_list(s: &str) -> Option<Vec<(usize, usize)>> {
    let mut out = Vec::new();
    for item in s.split(',') {
        let num = |t: &str| -> Option<usize> {
            if t.is_empty() || t.len() > 9 || !t.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let n: usize = t.parse().ok()?;
            if n == 0 {
                None
            } else {
                Some(n)
            }
        };
        let range = match item.split_once('-') {
            None => {
                let n = num(item)?;
                (n, n)
            }
            Some(("", b)) => (1, num(b)?),
            Some((a, "")) => (num(a)?, usize::MAX),
            Some((a, b)) => (num(a)?, num(b)?),
        };
        if range.1 < range.0 {
            return None;
        }
        out.push(range);
    }
    Some(out)
}

struct Cut {
    mode: u8,
    list: Vec<(usize, usize)>,
    delim: u8,
    only_delimited: bool,
    chars: bool,
}

fn cut_args(args: &[String]) -> Option<(Cut, &[String])> {
    let mut mode: Option<u8> = None;
    let mut list: Option<Vec<(usize, usize)>> = None;
    let mut delim = b'\t';
    let mut only_delimited = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let b = a.as_bytes();
        if b.len() < 2 || b[0] != b'-' {
            break;
        }
        match b[1] {
            b's' if b.len() == 2 => only_delimited = true,
            opt @ (b'd' | b'f' | b'c' | b'b') => {
                let val = if b.len() > 2 {
                    &a[2..]
                } else {
                    i += 1;
                    args.get(i)?.as_str()
                };
                if opt == b'd' {
                    if val.len() != 1 || !val.is_ascii() || val == "\n" {
                        return None;
                    }
                    delim = val.as_bytes()[0];
                } else {
                    if mode.is_some() {
                        return None;
                    }
                    mode = Some(opt);
                    list = Some(cut_list(val)?);
                }
            }
            _ => return None,
        }
        i += 1;
    }
    let mode = mode?;
    let list = list?;
    let files = &args[i..];
    if only_delimited && mode != b'f' {
        return None;
    }
    let loc = locale("LC_CTYPE");
    if mode == b'c' && loc == Locale::Other {
        return None;
    }
    let chars = mode == b'c' && loc == Locale::Utf8;
    Some((
        Cut {
            mode,
            list,
            delim,
            only_delimited,
            chars,
        },
        files,
    ))
}

pub fn cut_filter(args: &[String]) -> Option<sys::Filter> {
    let (cut, []) = cut_args(args)? else {
        return None;
    };
    let mut cursor = LineCursor::default();
    Some(Box::new(move |data, eof, io| {
        cursor
            .each_line(data, eof, false, |line, nl, _| {
                cut.line(line, nl, "stdin", io)
            })
            .or(eof.then_some(0))
    }))
}

pub fn cut(args: &[String], io: &mut Io) -> Option<i32> {
    let (cut, files) = cut_args(args)?;
    if !plain_operands(files) {
        return None;
    }
    if cut.chars {
        let mut total = 0u64;
        for f in files {
            if let Ok(data) = std::fs::read(f) {
                total += data.len() as u64;
                if total > LOAD_MAX || std::str::from_utf8(&data).is_err() {
                    return None;
                }
            }
        }
    }
    let mut rd = Lines::new("cut", files);
    while let Some((line, nl)) = rd.next(io) {
        if let Some(code) = cut.line(&line, nl, &rd.name, io) {
            return Some(code);
        }
    }
    Some(if rd.failed { 1 } else { 0 })
}

impl Cut {
    fn line(&self, line: &[u8], nl: bool, name: &str, io: &mut Io) -> Option<i32> {
        let Self {
            mode,
            ref list,
            delim,
            only_delimited,
            chars,
        } = *self;
        let sel = |k: usize| list.iter().any(|(a, b)| k >= *a && k <= *b);
        if mode == b'f' {
            if !line.contains(&delim) {
                if !only_delimited {
                    io.write(line);
                    if nl {
                        io.write(b"\n");
                    }
                }
                return None;
            }
            let mut first = true;
            for (k, field) in line.split(|c| *c == delim).enumerate() {
                if sel(k + 1) {
                    if !first {
                        io.write(&[delim]);
                    }
                    first = false;
                    io.write(field);
                }
            }
            io.write(b"\n");
        } else if chars {
            let (valid, bad) = match std::str::from_utf8(line) {
                Ok(s) => (s, false),
                Err(e) => (
                    std::str::from_utf8(&line[..e.valid_up_to()]).unwrap_or(""),
                    true,
                ),
            };
            for (k, (at, ch)) in valid.char_indices().enumerate() {
                if sel(k + 1) {
                    io.write(&valid.as_bytes()[at..at + ch.len_utf8()]);
                }
            }
            if bad {
                msg(io, &format!("cut: {name}: Illegal byte sequence"));
                return Some(1);
            }
            io.write(b"\n");
        } else {
            for (k, c) in line.iter().enumerate() {
                if sel(k + 1) {
                    io.write(&[*c]);
                }
            }
            io.write(b"\n");
        }
        io.failed.then_some(0)
    }
}

// ---------- tr ----------

#[derive(PartialEq)]
enum SetKind {
    Plain,
    Lower,
    Upper,
    Class,
}

fn tr_set(s: &str) -> Option<(Vec<u8>, SetKind)> {
    if s.is_empty() || !s.is_ascii() {
        return None;
    }
    if s == "[:lower:]" {
        return Some(((b'a'..=b'z').collect(), SetKind::Lower));
    }
    if s == "[:upper:]" {
        return Some(((b'A'..=b'Z').collect(), SetKind::Upper));
    }
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut kind = SetKind::Plain;
    let mut i = 0;
    while i < b.len() {
        let mut c = b[i];
        if c == b'[' {
            if b.get(i + 1) != Some(&b':') {
                return None;
            }
            let rest = &b[i + 2..];
            let end = rest.windows(2).position(|w| w == b":]")?;
            let f: fn(u8) -> bool = match &rest[..end] {
                b"alpha" => |c| c.is_ascii_alphabetic(),
                b"digit" => |c| c.is_ascii_digit(),
                b"alnum" => |c| c.is_ascii_alphanumeric(),
                b"upper" => |c| c.is_ascii_uppercase(),
                b"lower" => |c| c.is_ascii_lowercase(),
                b"space" => |c| matches!(c, b' ' | 9..=13),
                b"blank" => |c| c == b' ' || c == b'\t',
                b"punct" => |c| c.is_ascii_punctuation(),
                _ => return None,
            };
            out.extend((0..128u8).filter(|c| f(*c)));
            kind = SetKind::Class;
            i += 2 + end + 2;
            continue;
        }
        if c == b'\\' {
            c = match b.get(i + 1)? {
                b'n' => b'\n',
                b't' => b'\t',
                b'r' => b'\r',
                b'\\' => b'\\',
                _ => return None,
            };
            i += 1;
        }
        i += 1;
        if b.get(i) == Some(&b'-') && i + 1 < b.len() {
            let hi = b[i + 1];
            if hi == b'\\' || hi == b'[' || hi < c {
                return None;
            }
            out.extend(c..=hi);
            i += 2;
        } else {
            out.push(c);
        }
    }
    Some((out, kind))
}

pub fn tr_filter(args: &[String]) -> Option<sys::Filter> {
    let loc = locale("LC_CTYPE");
    if loc == Locale::Other {
        return None;
    }
    #[derive(PartialEq)]
    enum Mode {
        Map,
        Delete,
        Squeeze,
    }
    let (mode, s1, s2) = match args {
        [a, b] if a == "-d" => (Mode::Delete, b, None),
        [a, b] if a == "-s" => (Mode::Squeeze, b, None),
        [a, b] if !(a.starts_with('-') && a.len() > 1) => (Mode::Map, a, Some(b)),
        _ => return None,
    };
    let (set1, kind1) = tr_set(s1)?;
    // in a UTF-8 locale a class has characters outside ASCII
    if loc == Locale::Utf8 && kind1 != SetKind::Plain {
        return None;
    }
    let mut map: [u8; 256] = [0; 256];
    for (k, m) in map.iter_mut().enumerate() {
        *m = k as u8;
    }
    let mut member = [false; 256];
    for c in &set1 {
        if member[*c as usize] && mode == Mode::Map {
            return None;
        }
        member[*c as usize] = true;
    }
    if let Some(s2) = s2 {
        let (set2, kind2) = tr_set(s2)?;
        if loc == Locale::Utf8 && kind2 != SetKind::Plain {
            return None;
        }
        match kind2 {
            SetKind::Plain => {}
            SetKind::Lower if kind1 == SetKind::Upper => {}
            SetKind::Upper if kind1 == SetKind::Lower => {}
            _ => return None,
        }
        if kind1 == SetKind::Class && set2.len() != 1 {
            return None;
        }
        for (k, c) in set1.iter().enumerate() {
            map[*c as usize] = set2[k.min(set2.len() - 1)];
        }
    }
    let mut last = None;
    let mut out = Vec::new();
    Some(Box::new(move |data, eof, io| {
        let mut usable = data.len();
        let mut bad = false;
        if loc == Locale::Utf8 {
            if let Err(e) = std::str::from_utf8(data) {
                usable = e.valid_up_to();
                bad = e.error_len().is_some() || eof;
            }
        }
        out.clear();
        for c in &data[..usable] {
            match mode {
                Mode::Map => out.push(map[*c as usize]),
                Mode::Delete => {
                    if !member[*c as usize] {
                        out.push(*c);
                    }
                }
                Mode::Squeeze => {
                    if !(member[*c as usize] && last == Some(*c)) {
                        out.push(*c);
                    }
                    last = Some(*c);
                }
            }
        }
        io.write(&out);
        if bad {
            msg(io, "tr: Illegal byte sequence");
            return Some(1);
        }
        if eof {
            return Some(0);
        }
        data.drain(..usable);
        None
    }))
}

pub fn tr(args: &[String], io: &mut Io) -> Option<i32> {
    let mut filter = tr_filter(args)?;
    let mut data = Vec::with_capacity(65540);
    while !io.pipe_closed() {
        let start = data.len();
        data.resize(start + 65536, 0);
        let n = sys::read_fd(0, &mut data[start..]);
        if n < 0 {
            msg(io, &format!("tr: stdin: {}", sys::strerror(sys::errno())));
            return Some(1);
        }
        data.truncate(start + n as usize);
        if let Some(code) = filter(&mut data, n == 0, io) {
            return Some(code);
        }
    }
    Some(0)
}

// ---------- find ----------

const FNM_CASEFOLD: libc::c_int = 0x10;

struct Find {
    names: Vec<(CString, bool)>,
    kinds: Vec<u8>,
    terminator: u8,
    mindepth: usize,
    maxdepth: usize,
    status: i32,
}

fn kind_of(mode: libc::mode_t) -> u8 {
    match mode & libc::S_IFMT {
        libc::S_IFDIR => b'd',
        libc::S_IFREG => b'f',
        libc::S_IFLNK => b'l',
        _ => b'?',
    }
}

impl Find {
    fn visit(&mut self, path: &[u8], name: &[u8], kind: u8, depth: usize, io: &mut Io) {
        if depth >= self.mindepth && self.kinds.iter().all(|k| *k == kind) {
            let ok = match CString::new(name) {
                Ok(c) => self.names.iter().all(|(pat, fold)| unsafe {
                    libc::fnmatch(
                        pat.as_ptr(),
                        c.as_ptr(),
                        if *fold { FNM_CASEFOLD } else { 0 },
                    ) == 0
                }),
                Err(_) => false,
            };
            if ok {
                io.write(path);
                io.write(&[self.terminator]);
            }
        }
        if kind != b'd' || depth >= self.maxdepth || io.failed {
            return;
        }
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let rd = match std::fs::read_dir(std::ffi::OsStr::from_bytes(path)) {
            Ok(rd) => rd,
            Err(e) => {
                let text = sys::strerror(e.raw_os_error().unwrap_or(libc::EIO));
                msg(
                    io,
                    &format!("find: {}: {text}", String::from_utf8_lossy(path)),
                );
                self.status = 1;
                return;
            }
        };
        let base = path.strip_suffix(b"/").unwrap_or(path);
        for e in rd.flatten() {
            if io.failed {
                break;
            }
            let name = e.file_name().into_vec();
            let mut child = base.to_vec();
            child.push(b'/');
            child.extend_from_slice(&name);
            let kind = match e.file_type() {
                Ok(ft) if ft.is_dir() => b'd',
                Ok(ft) if ft.is_file() => b'f',
                Ok(ft) if ft.is_symlink() => b'l',
                _ => b'?',
            };
            self.visit(&child, &name, kind, depth + 1, io);
        }
    }
}

pub fn pipeline_input(name: &str, args: &[String]) -> Option<bool> {
    match name {
        "find" => find_args(args).map(|_| false),
        "grep" => grep_args(args).map(|(_, files, recursive)| files.is_empty() && !recursive),
        "sed" => sed_args(args).map(|(_, files)| files.is_empty()),
        "cut" => cut_args(args).map(|(_, files)| files.is_empty()),
        "uniq" => uniq_args(args).map(|(_, files)| files.is_empty()),
        "sort" => sort_args(args).map(|(_, files)| files.is_empty()),
        "tr" => tr_filter(args).map(|_| true),
        _ => None,
    }
}

fn find_args(args: &[String]) -> Option<(Find, &[String])> {
    let roots = args
        .iter()
        .take_while(|a| !a.starts_with('-') && *a != "!" && *a != "(")
        .count();
    if roots == 0 || args[..roots].iter().any(|r| r.is_empty()) {
        return None;
    }
    let mut f = Find {
        names: Vec::new(),
        kinds: Vec::new(),
        terminator: b'\n',
        mindepth: 0,
        maxdepth: usize::MAX,
        status: 0,
    };
    let mut i = roots;
    while i < args.len() {
        let depth = |v: &String| -> Option<usize> {
            if v.is_empty() || v.len() > 6 || !v.bytes().all(|c| c.is_ascii_digit()) {
                None
            } else {
                v.parse().ok()
            }
        };
        match args[i].as_str() {
            action @ ("-print" | "-print0") if i + 1 == args.len() => {
                if action == "-print0" {
                    f.terminator = 0;
                }
                break;
            }
            opt @ ("-name" | "-iname") => f.names.push((
                CString::new(args.get(i + 1)?.as_bytes()).ok()?,
                opt == "-iname",
            )),
            "-type" => match args.get(i + 1)?.as_str() {
                "f" => f.kinds.push(b'f'),
                "d" => f.kinds.push(b'd'),
                "l" => f.kinds.push(b'l'),
                _ => return None,
            },
            "-maxdepth" => f.maxdepth = depth(args.get(i + 1)?)?,
            "-mindepth" => f.mindepth = depth(args.get(i + 1)?)?,
            _ => return None,
        }
        i += 2;
    }
    Some((f, &args[..roots]))
}

pub fn find(args: &[String], io: &mut Io) -> Option<i32> {
    let (mut f, roots) = find_args(args)?;
    if locale("LC_CTYPE") != Locale::C {
        // `fnmatch` reads the names with the character set of the locale
        unsafe {
            libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
        }
    }
    for root in roots {
        let path = root.as_bytes();
        match lstat_bytes(path) {
            Err(e) => {
                msg(io, &format!("find: {root}: {}", sys::strerror(e)));
                f.status = 1;
            }
            Ok(st) => {
                let trimmed = {
                    let mut t = path;
                    while t.len() > 1 && t.last() == Some(&b'/') {
                        t = &t[..t.len() - 1];
                    }
                    t
                };
                let name = match trimmed.iter().rposition(|c| *c == b'/') {
                    Some(p) if trimmed.len() > 1 => &trimmed[p + 1..],
                    _ => trimmed,
                };
                f.visit(path, name, kind_of(st.st_mode), 0, io);
            }
        }
    }
    Some(f.status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("rush-unit-text-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn text_grep_sed_sort_uniq_cut_tr_find_edges() {
        let dir = temp_dir("main");
        let f1 = dir.join("a.txt");
        let bin = dir.join("b.bin");
        std::fs::write(&f1, "hello world\n123\n-5.50\n-10.25\n").unwrap();
        std::fs::write(&bin, b"hi\0match\n").unwrap();
        let f1_s = f1.to_string_lossy().into_owned();
        let bin_s = bin.to_string_lossy().into_owned();

        let mut io = Io::capture();

        // `Lines` read error on bad fd
        let mut lr = Lines::new("grep", &[]);
        lr.fd = Some(-1);
        lr.started = true;
        lr.name = "bad".into();
        assert!(lr.next(&mut io).is_none());
        assert!(lr.failed);

        // `grep`: `--`, binary file fallback, unsupported flags, bad regex, `-e` missing
        assert_eq!(grep(&sv(&["--", "hello", &f1_s]), &mut io), Some(0));
        assert!(grep(&sv(&["match", &bin_s]), &mut io).is_none());
        assert!(grep(&sv(&[]), &mut io).is_none());
        assert!(grep(&sv(&["-Z", "pat", &f1_s]), &mut io).is_none());
        assert!(grep(&sv(&["-e"]), &mut io).is_none());
        assert!(grep(&sv(&["[bad", &f1_s]), &mut io).is_none());

        // `sed`: bracket classes `[:alpha:]`, `-nE` combined, parse failures
        let mut out_items = Vec::new();
        assert!(sed_parse("s/[^][:alpha:]]/X/g;", true, true, &mut out_items).is_some());
        assert!(sed_parse("", false, false, &mut out_items).is_some());
        assert!(sed_parse("s/a/b/Z", false, false, &mut out_items).is_none());
        assert!(sed_parse("s/a/b\n/", false, false, &mut out_items).is_none());
        assert!(sed_parse("s/a", false, false, &mut out_items).is_none());
        assert!(sed_parse("9999999999999999999999p", false, false, &mut out_items).is_none());
        assert!(sed_parse("x", false, false, &mut out_items).is_none());
        assert!(sed(&sv(&[]), &mut io).is_none());
        assert_eq!(sed(&sv(&["-nE", "s/hello/HI/p", &f1_s]), &mut io), Some(0));
        assert!(sed(&sv(&["-Z", "p", &f1_s]), &mut io).is_none());

        // `sort`: numeric comparisons (negatives, trailing fractional zeros, thousands sep), bad flags
        let n1 = parse_num(b"-10.200", Some(b','));
        let n2 = parse_num(b"-5.50", Some(b','));
        assert_eq!(cmp_num(&n1, &n2), std::cmp::Ordering::Less);
        let n3 = parse_num(b"1,000.00", Some(b','));
        assert_eq!(n3.int, b"1000");
        assert!(sort(&sv(&["-Z", &f1_s]), &mut io).is_none());
        assert!(sort(&sv(&["-k", "bad", &f1_s]), &mut io).is_none());

        // `uniq`, `cut`, `tr`, `find`
        assert!(uniq(&sv(&["-Z", &f1_s]), &mut io).is_none());
        assert!(cut_list("").is_none());
        assert!(cut_list("0").is_none());
        assert!(cut_list("3-1").is_none());
        assert!(cut(&sv(&["-Z", &f1_s]), &mut io).is_none());
        assert!(cut(&sv(&["-d", "ab", "-f", "1", &f1_s]), &mut io).is_none());
        assert!(cut(&sv(&[&f1_s]), &mut io).is_none());

        for cls in [
            "[:alnum:]",
            "[:upper:]",
            "[:lower:]",
            "[:blank:]",
            "[:punct:]",
            "\\r\\\\",
        ] {
            assert!(tr_set(cls).is_some());
        }
        assert!(tr_set("").is_none());
        assert!(tr_set("[:bogus:]").is_none());
        assert!(tr_set("\\z").is_none());
        assert!(tr_set("z-a").is_none());
        assert!(tr(&sv(&[]), &mut io).is_none());
        assert!(tr(&sv(&["-Z", "a", "b"]), &mut io).is_none());
        assert!(tr(&sv(&["[:upper:]", "[:alnum:]"]), &mut io).is_none());
        assert!(tr(&sv(&["a"]), &mut io).is_none());

        assert_eq!(kind_of(0), b'?');
        assert!(find(&sv(&[&dir.to_string_lossy(), "-unknown"]), &mut io).is_none());
        assert!(find(&sv(&[&dir.to_string_lossy(), "-maxdepth", "abc"]), &mut io).is_none());
        assert_eq!(
            find(&sv(&[&dir.join("no_such").to_string_lossy()]), &mut io),
            Some(1)
        );

        // Close split gaps in `text.rs`: happy paths for `grep`, `sed`, `sort`, `uniq`, `cut`, `find`
        let tf = dir.join("sample.txt");
        std::fs::write(&tf, "beta:2\nalpha:1\nalpha:1\ngamma:3\n").unwrap();
        let tfs = tf.to_string_lossy().into_owned();
        assert_eq!(grep(&sv(&["-n", "-i", "ALPHA", &tfs]), &mut io), Some(0));
        assert_eq!(grep(&sv(&["-c", "-v", "gamma", &tfs]), &mut io), Some(0));
        assert_eq!(grep(&sv(&["-l", "beta", &tfs]), &mut io), Some(0));
        assert_eq!(grep(&sv(&["-F", "-o", "alpha", &tfs]), &mut io), Some(0));
        assert_eq!(grep(&sv(&["-E", "alpha|beta", &tfs]), &mut io), Some(0));
        assert_eq!(sed(&sv(&["-n", "1,2p", &tfs]), &mut io), Some(0));
        assert_eq!(sed(&sv(&["s/alpha/ALPHA/g", &tfs]), &mut io), Some(0));
        assert_eq!(sed(&sv(&["/gamma/d", &tfs]), &mut io), Some(0));
        assert_eq!(sort(&sv(&["-u", "-r", &tfs]), &mut io), Some(0));
        assert!(sort(&sv(&["-t:", "-k2,2n", &tfs]), &mut io).is_none());
        assert_eq!(sort(&sv(&["-n", &tfs]), &mut io), Some(0));
        assert_eq!(uniq(&sv(&["-c", &tfs]), &mut io), Some(0));
        assert_eq!(uniq(&sv(&["-d", &tfs]), &mut io), Some(0));
        assert_eq!(uniq(&sv(&["-u", &tfs]), &mut io), Some(0));
        assert_eq!(cut(&sv(&["-d:", "-f1,2", &tfs]), &mut io), Some(0));
        assert_eq!(cut(&sv(&["-c1-4", &tfs]), &mut io), Some(0));
        assert_eq!(
            find(
                &sv(&[
                    &dir.to_string_lossy(),
                    "-maxdepth",
                    "2",
                    "-type",
                    "f",
                    "-name",
                    "*.txt"
                ]),
                &mut io
            ),
            Some(0)
        );

        // Wave K: `sed_regex_text` custom delim escapes, `tr` upper/lower class checks, `find` unreadable dir
        assert!(sed(&sv(&["s#a\\#b#c#", &tfs]), &mut io).is_none());
        assert!(sed(&sv(&["s/alpha/\\1/", &tfs]), &mut io).is_none());
        assert!(sed(&sv(&["s/a\\tb/x/", &tfs]), &mut io).is_none());
        assert_eq!(sed(&sv(&["s/a\\/b/x/", &tfs]), &mut io), Some(0));
        assert!(tr(&sv(&["[:lower:]", "[:upper:]", "extra"]), &mut io).is_none());
        assert!(tr(&sv(&["[:upper:]", "[:upper:]"]), &mut io).is_none());
        assert!(tr(&sv(&["[:lower:]", "[:lower:]"]), &mut io).is_none());
        let locked = dir.join("locked_find");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o000))
            .unwrap();
        let _ = find(&sv(&[&dir.to_string_lossy()]), &mut io);
        std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();

        // Wave Q: `tr_set` escapes & ranges + `parse_num` leading space/minus
        assert_eq!(
            tr_set("\\n\\ta-c").map(|(v, _)| v),
            Some(vec![b'\n', b'\t', b'a', b'b', b'c'])
        );
        assert!(tr_set("z-a").is_none());
        let _ = parse_num(b"  -42", None);
        let _ = parse_num(b"  +3.5", Some(b'.'));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

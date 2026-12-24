//! Common external commands that the shell runs inside its own process.
//!
//! Each tool accepts only a narrow set of arguments. For anything else `run` returns
//! `None` before it reads or writes, and the shell starts the real program.

use crate::captools;
use crate::fs_tools;
use crate::sys::{self, Io};
use crate::sysgrep::{self, Judge, Source};
use crate::text;

const TOOLS: &[&str] = &[
    "awk", "base64", "basename", "cat", "chmod", "cp", "cut", "date", "df", "diff", "dirname",
    "du", "env", "find", "grep", "head", "hostname", "id", "jq", "ls", "mkdir", "mv", "pgrep",
    "printenv", "rm", "sed", "seq", "shasum", "sleep", "sort", "tail", "tee", "timeout", "touch",
    "tr", "uname", "uniq", "wc", "which", "whoami", "xargs",
];

/// The variables of the environment that change the result of a tool.
pub const ENV_NAMES: &[&str] = &[
    "LC_ALL",
    "LC_CTYPE",
    "LC_COLLATE",
    "LC_NUMERIC",
    "LC_TIME",
    "LANG",
    "GREP_OPTIONS",
    "CLICOLOR_FORCE",
    "BLOCKSIZE",
    "TZ",
];

pub fn is_tool(name: &str) -> bool {
    let n = name.len();
    (2..=8).contains(&n) && TOOLS.contains(&name)
}

/// Returns whether this supported form reads stdin. Used only by the
/// dry-run classifier, without checking the working directory or PATH.
pub fn pipeline_input(name: &str, args: &[String]) -> Option<bool> {
    match name {
        "cat" => Some(cat_args(args)?.1.iter().all(|f| f == "-")),
        "wc" => Some(wc_args(args)?.1.is_empty()),
        "head" | "tail" => {
            let (count, files) = line_args(args, name == "tail")?;
            if name == "head" && matches!(count, Count::N(0)) {
                return None;
            }
            Some(files.is_empty())
        }
        "base64" => Some(base64_args(args)?.1.is_none_or(|file| file == "-")),
        "shasum" => Some(shasum_args(args)?.1.is_empty()),
        "xargs" => crate::awk_xargs::can_pipe_xargs(args).then_some(true),
        "awk" => crate::awk_xargs::awk_input(args),
        "jq" => crate::jq::pipeline_input(args),
        "ls" => Some(false),
        n if crate::builtins::is_builtin(n) => {
            (!crate::builtins::needs_zsh(n, args)).then_some(false)
        }
        _ => text::pipeline_input(name, args),
    }
}

/// Inputs suitable for validating the snapshot's grep after a complete
/// transfer. The offline classifier must not inspect the host filesystem.
pub fn snapshot_source(name: &str, args: &[String], dry_run: bool) -> bool {
    match name {
        "echo" | "printf" | "pwd" | "ls" | "find" => true,
        "cat" => cat_args(args).is_some_and(|(_, files)| {
            !files.is_empty()
                && files
                    .iter()
                    .all(|f| f != "-" && (dry_run || stat(f).is_some_and(|st| is_reg(&st))))
        }),
        "jq" => crate::jq::pipeline_input(args) == Some(false),
        "xargs" => crate::awk_xargs::nul_jq(args),
        _ => false,
    }
}

pub const MAX_GROUP: usize = 32;

/// Producers write only to Io. Commands with effects (including tee and
/// arbitrary xargs children) must keep their ordinary execution path.
pub fn can_produce(name: &str) -> bool {
    can_consume(name)
        || matches!(
            name,
            "find" | "ls" | "echo" | "printf" | "pwd" | "true" | "false" | ":"
        )
}

pub fn can_consume(name: &str) -> bool {
    matches!(
        name,
        "cat"
            | "grep"
            | "head"
            | "tail"
            | "wc"
            | "cut"
            | "sed"
            | "sort"
            | "uniq"
            | "tr"
            | "awk"
            | "base64"
            | "shasum"
            | "jq"
            | "xargs"
    )
}

/// Consumers must commit to their stdin form before any upstream command
/// runs. A file operand, unsupported flag or early close under pipefail
/// leaves a real pipe at that particular edge.
pub fn stdin_filter(
    name: &str,
    args: &[String],
    pipefail: bool,
    guard: bool,
    output: Option<i32>,
) -> Option<sys::Filter> {
    match name {
        "cat" => {
            let (number, files) = cat_args(args)?;
            if files.iter().any(|f| f != "-") {
                return None;
            }
            let mut lines = Numbering::default();
            Some(Box::new(move |data, eof, out| {
                if number {
                    lines.write(data, out);
                } else {
                    out.write(data);
                }
                data.clear();
                eof.then_some(0)
            }))
        }
        "head" if !pipefail => {
            let (Count::N(mut left), []) = line_args(args, false)? else {
                return None;
            };
            if left == 0 {
                return None;
            }
            Some(Box::new(move |data, eof, out| {
                let end = head_end(data, &mut left);
                out.write(&data[..end]);
                data.clear();
                (left == 0 || eof).then_some(0)
            }))
        }
        "tail" => {
            let (count, []) = line_args(args, true)? else {
                return None;
            };
            Some(Box::new(move |data, eof, out| {
                eof.then(|| {
                    out.write(&data[tail_start(data, &count)..]);
                    0
                })
            }))
        }
        "wc" => {
            let (flags, []) = wc_args(args)? else {
                return None;
            };
            let mut total = Counts::default();
            Some(Box::new(move |data, eof, out| {
                total.add(&flags, data);
                data.clear();
                eof.then(|| {
                    total.emit(&flags, out, None);
                    0
                })
            }))
        }
        "grep" => {
            if let Some((mut g, None)) = grep_args(args) {
                if pipefail && g.quiet {
                    return None;
                }
                let mut first = true;
                let mut cursor = text::LineCursor::default();
                Some(Box::new(move |data, eof, out| {
                    if first {
                        first = false;
                        g.start(data);
                    }
                    let end = cursor.complete(data, eof);
                    g.feed(&data[..end], out);
                    data.drain(..end);
                    (eof || g.stop).then(|| g.finish(out))
                }))
            } else {
                text::grep_filter(args, pipefail)
            }
        }
        "cut" => text::cut_filter(args),
        "sed" => text::sed_filter(args, pipefail),
        "sort" => text::sort_filter(args),
        "uniq" => text::uniq_filter(args),
        "tr" => text::tr_filter(args),
        "awk" => crate::awk_xargs::awk_filter(args),
        "xargs" => crate::awk_xargs::xargs_filter(args, guard),
        "jq" if !output.is_some_and(sys::isatty) => crate::jq::stdin_filter(args),
        "base64" => {
            let (decode, file) = base64_args(args)?;
            if file.is_some_and(|f| f != "-") {
                return None;
            }
            Some(Box::new(move |data, eof, out| {
                if data.len() as u64 > MAX_B64 {
                    return Some(1);
                }
                eof.then(|| base64_data(data, decode, out))
            }))
        }
        "shasum" => {
            let (sha256, []) = shasum_args(args)? else {
                return None;
            };
            let mut h = Digest::new(sha256);
            Some(Box::new(move |data, eof, out| {
                h.update(data);
                data.clear();
                eof.then(|| {
                    out.str(&format!(
                        "{}  -\n",
                        std::mem::replace(&mut h, Digest::new(sha256)).finish()
                    ));
                    0
                })
            }))
        }
        _ => None,
    }
}

/// True if the program of the system writes an error before output that comes first
/// here. It holds its output back, and writes the errors at once: when the two go to
/// one place, as in Claude Code, the order of the lines is its own.
fn late_error(name: &str, args: &[String]) -> bool {
    let holds = matches!(name, "wc" | "head" | "grep" | "cut" | "sed")
        || (name == "cat" && args.iter().any(|a| a.len() > 1 && a.starts_with('-')));
    if !holds || !one_place() {
        return false;
    }
    let mut operands = args.iter().filter(|a| !a.starts_with('-'));
    // the first operand of `grep` and of `sed` is not a file
    if matches!(name, "grep" | "sed") {
        operands.next();
    }
    let readable = |a: &&String| stat(a).is_some() && sys::readable(a);
    operands.skip_while(|a| !readable(a)).any(|a| !readable(&a))
}

/// True if standard output and standard error are one file or pipe, not a terminal.
pub(crate) fn one_place() -> bool {
    let id = |fd| fstat(fd).map(|s| (s.st_dev, s.st_ino));
    unsafe { libc::isatty(1) == 0 && id(1) == id(2) }
}

pub fn run_with_guard(name: &str, args: &[String], io: &mut Io, guard_active: bool) -> Option<i32> {
    // the message for a folder is not the same in each program: the program gives it
    let folder = matches!(
        name,
        "cat" | "wc" | "head" | "tail" | "sed" | "sort" | "uniq" | "cut"
    ) && args.iter().any(|a| stat(a).is_some_and(|st| is_dir(&st)));
    let hidden = name == "wc" && byte_order_locale() && args.iter().any(|a| !a.is_ascii());
    let r = if folder || hidden || late_error(name, args) {
        None
    } else {
        run_inproc_direct(name, args, io, guard_active)
    };
    if r.is_none() && std::env::var_os("RUSH_TOOL_STRICT").is_some() {
        // for the tests: show that the form is not run in the process
        msg(io, &format!("rush: {name}: not an in-process form"));
        return Some(125);
    }
    r
}

/// Run an in-process tool directly without triggering `RUSH_TOOL_STRICT` exit 125.
/// Used internally by `xargs` so a batch with an unproven child form can fall back
/// cleanly to executing the child binary externally.
pub fn run_inproc_direct(
    name: &str,
    args: &[String],
    io: &mut Io,
    guard_active: bool,
) -> Option<i32> {
    // the tools do not know a byte that is not UTF-8: the program gets it unchanged
    if args.iter().any(|a| crate::raw::has(a)) {
        return None;
    }
    let had_output = !io.buf.is_empty();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_tool(name, args, io, guard_active)
    })) {
        Ok(res) => res,
        Err(panic) => {
            crate::signal::pass_on(panic);
            if !had_output && io.buf.is_empty() && !io.failed && !io.is_pipe() {
                None
            } else {
                msg(io, &format!("rush: {name}: internal error"));
                Some(1)
            }
        }
    }
}

fn run_tool(name: &str, args: &[String], io: &mut Io, guard_active: bool) -> Option<i32> {
    match name {
        "awk" => crate::awk_xargs::run_awk(args, io),
        "xargs" => crate::awk_xargs::run_xargs(args, io, guard_active),
        "cat" => cat(args, io),
        "wc" => wc(args, io),
        "head" => head(args, io),
        "tail" => tail(args, io),
        "basename" => basename(args, io),
        "dirname" => dirname(args, io),
        "mkdir" => mkdir(args, io),
        "touch" => touch(args, io),
        "grep" => grep(args, io).or_else(|| text::grep(args, io)),
        "ls" => ls(args, io),
        "sed" => text::sed(args, io),
        "sort" => text::sort(args, io),
        "uniq" => text::uniq(args, io),
        "cut" => text::cut(args, io),
        "tr" => text::tr(args, io),
        "find" => text::find(args, io),
        "seq" => captools::seq(args, io),
        "id" => captools::id(args, io),
        "whoami" => captools::whoami(args, io),
        "uname" => captools::uname(args, io),
        "hostname" => captools::hostname(args, io),
        "env" => captools::env(args, io),
        "printenv" => captools::printenv(args, io),
        "which" => captools::which(args, io),
        "sleep" => sleep_tool(args),
        "cp" => cp_tool(args, io),
        "date" => date_tool(args, io),
        "base64" => base64_tool(args, io),
        "tee" => tee_tool(args, io),
        "shasum" => shasum_tool(args, io),
        "timeout" => timeout_tool(args, io),
        "jq" => crate::jq::run(args, io),
        "diff" => fs_tools::diff(args, io),
        "du" => fs_tools::du(args, io),
        "df" => fs_tools::df(args, io),
        "pgrep" => fs_tools::pgrep(args, io),
        "rm" => fs_tools::rm(args, io),
        "mv" => fs_tools::mv(args, io),
        "chmod" => fs_tools::chmod(args, io),
        _ => None,
    }
}

pub fn msg(io: &mut Io, text: &str) {
    io.flush();
    sys::write_all(2, format!("{text}\n").as_bytes());
}

/// `msg` with text of the shell, such as an argument (see `raw`).
pub fn msg_text(io: &mut Io, text: &str) {
    io.flush();
    sys::err_raw(text);
}

pub fn open_read(path: &str) -> Result<i32, i32> {
    let fd = sys::open_plain(path, libc::O_RDONLY | libc::O_CLOEXEC, 0);
    if fd < 0 {
        Err(sys::errno())
    } else {
        Ok(fd)
    }
}

fn fstat(fd: i32) -> Option<libc::stat> {
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut st) == 0 {
            Some(st)
        } else {
            None
        }
    }
}

pub fn stat(path: &str) -> Option<libc::stat> {
    let c = sys::plain(path);
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::stat(c.as_ptr(), &mut st) == 0 {
            Some(st)
        } else {
            None
        }
    }
}

pub fn is_dir(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFDIR
}

pub fn is_reg(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFREG
}

/// Keep short regular files in the same block, including across operands.
/// Flushing the first file too soon can suppress diagnostics for later
/// operands (cat f missing | head). Pipes must flush before a blocking read.
fn copy_stopped(fd: i32, io: &mut Io) -> bool {
    io.failed
        || (io.is_pipe()
            && !io.buf.is_empty()
            && (fd == 0 || !fstat(fd).is_some_and(|st| is_reg(&st)))
            && io.pipe_closed())
}

/// Copy a descriptor to the output. Returns the errno of a failed read.
pub(crate) fn copy_fd(fd: i32, io: &mut Io) -> Result<(), i32> {
    let mut buf = vec![0u8; 65536];
    loop {
        if copy_stopped(fd, io) {
            return Ok(());
        }
        let n = sys::read_fd(fd, &mut buf);
        if n < 0 {
            return Err(sys::errno());
        }
        if n == 0 {
            return Ok(());
        }
        io.write(&buf[..n as usize]);
    }
}

/// Copy a descriptor with a line number before each line (`cat -n`).
fn number_fd(fd: i32, io: &mut Io) -> Result<(), i32> {
    let mut buf = vec![0u8; 65536];
    let mut lines = Numbering::default();
    loop {
        if copy_stopped(fd, io) {
            return Ok(());
        }
        let n = sys::read_fd(fd, &mut buf);
        if n < 0 {
            return Err(sys::errno());
        }
        if n == 0 {
            return Ok(());
        }
        lines.write(&buf[..n as usize], io);
    }
}

#[derive(Default)]
struct Numbering {
    line: u64,
    in_line: bool,
}

impl Numbering {
    fn write(&mut self, mut rest: &[u8], io: &mut Io) {
        while !rest.is_empty() {
            if !self.in_line {
                self.line += 1;
                io.str(&format!("{:>6}\t", self.line));
            }
            match rest.iter().position(|c| *c == b'\n') {
                Some(p) => {
                    io.write(&rest[..=p]);
                    rest = &rest[p + 1..];
                    self.in_line = false;
                }
                None => {
                    io.write(rest);
                    rest = &[];
                    self.in_line = true;
                }
            }
        }
    }
}

fn cat_args(args: &[String]) -> Option<(bool, &[String])> {
    let number = args.first().is_some_and(|a| a == "-n");
    let args = if number { &args[1..] } else { args };
    if args.iter().any(|a| a.starts_with('-') && a != "-") {
        return None;
    }
    Some((number, args))
}

fn cat(args: &[String], io: &mut Io) -> Option<i32> {
    let (number, args) = cat_args(args)?;
    let copy_fd = if number { number_fd } else { copy_fd };
    if args.is_empty() {
        return Some(match copy_fd(0, io) {
            Ok(()) => 0,
            Err(e) => {
                msg(io, &format!("cat: stdin: {}", sys::strerror(e)));
                1
            }
        });
    }
    let mut st = 0;
    for a in args {
        if io.failed {
            break;
        }
        let r = if a == "-" {
            copy_fd(0, io)
        } else {
            match open_read(a) {
                Ok(fd) => {
                    let r = copy_fd(fd, io);
                    sys::close(fd);
                    r
                }
                Err(e) => Err(e),
            }
        };
        if let Err(e) = r {
            msg(io, &format!("cat: {a}: {}", sys::strerror(e)));
            st = 1;
        }
    }
    Some(st)
}

fn count_lines(b: &[u8]) -> u64 {
    b.iter().filter(|c| **c == b'\n').count() as u64
}

struct Wc {
    lines: bool,
    words: bool,
    bytes: bool,
    ascii_only: bool,
}

#[derive(Default)]
struct Counts {
    lines: u64,
    words: u64,
    bytes: u64,
    in_word: bool,
    not_ascii: bool,
}

impl Counts {
    fn add(&mut self, flags: &Wc, data: &[u8]) {
        self.bytes += data.len() as u64;
        if flags.lines {
            self.lines += count_lines(data);
        }
        if flags.words {
            for b in data {
                if matches!(b, b' ' | 9..=13) {
                    self.in_word = false;
                } else {
                    if !self.in_word {
                        self.words += 1;
                    }
                    self.in_word = true;
                    self.not_ascii |= *b >= 0x80;
                }
            }
        }
    }

    fn emit(&self, flags: &Wc, io: &mut Io, name: Option<&str>) {
        let mut s = String::new();
        for (show, n) in [
            (flags.lines, self.lines),
            (flags.words, self.words),
            (flags.bytes, self.bytes),
        ] {
            if show {
                s.push_str(&format!(" {n:>7}"));
            }
        }
        if let Some(n) = name {
            s.push(' ');
            s.push_str(n);
        }
        s.push('\n');
        io.str(&s);
    }
}

fn wc_args(args: &[String]) -> Option<(Wc, &[String])> {
    let mut lines = false;
    let mut bytes = false;
    let mut words = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_bytes();
        if a.len() < 2 || a[0] != b'-' {
            break;
        }
        for c in &a[1..] {
            match c {
                b'l' => lines = true,
                b'c' => bytes = true,
                b'w' => words = true,
                _ => return None,
            }
        }
        i += 1;
    }
    if !lines && !bytes && !words {
        return None;
    }
    let files = &args[i..];
    if files.iter().any(|f| f.starts_with('-')) {
        return None;
    }
    // In a locale that is not C a word can end at a space outside ASCII: count only
    // files that are ASCII, and decide before the first output.
    let ascii_only = words && text::locale("LC_CTYPE") != text::Locale::C;
    if ascii_only && files.is_empty() {
        return None;
    }
    Some((
        Wc {
            lines,
            words,
            bytes,
            ascii_only,
        },
        files,
    ))
}

fn wc(args: &[String], io: &mut Io) -> Option<i32> {
    let (flags, files) = wc_args(args)?;
    let count = |fd: i32| -> Result<Counts, i32> {
        let mut total = Counts::default();
        if !flags.lines && !flags.words {
            if let Some(st) = fstat(fd) {
                if is_reg(&st) {
                    total.bytes = st.st_size as u64;
                    return Ok(total);
                }
            }
        }
        let mut buf = vec![0u8; 65536];
        loop {
            let n = sys::read_fd(fd, &mut buf);
            if n < 0 {
                return Err(sys::errno());
            }
            if n == 0 {
                return Ok(total);
            }
            total.add(&flags, &buf[..n as usize]);
        }
    };
    if files.is_empty() {
        return Some(match count(0) {
            Ok(n) => {
                n.emit(&flags, io, None);
                0
            }
            Err(e) => {
                msg(io, &format!("wc: stdin: read: {}", sys::strerror(e)));
                1
            }
        });
    }
    let mut st = 0;
    let mut total = Counts::default();
    let mut results = Vec::with_capacity(files.len());
    for f in files {
        results.push(match open_read(f) {
            Ok(fd) => {
                let r = count(fd).map_err(|e| (e, "read"));
                sys::close(fd);
                r
            }
            Err(e) => Err((e, "open")),
        });
    }
    if flags.ascii_only && results.iter().flatten().any(|n| n.not_ascii) {
        return None;
    }
    for (f, r) in files.iter().zip(results) {
        match r {
            Ok(n) => {
                total.lines += n.lines;
                total.words += n.words;
                total.bytes += n.bytes;
                n.emit(&flags, io, Some(f));
            }
            Err((e, what)) => {
                msg(io, &format!("wc: {f}: {what}: {}", sys::strerror(e)));
                st = 1;
            }
        }
    }
    if files.len() > 1 {
        total.emit(&flags, io, Some("total"));
    }
    Some(st)
}

enum Count {
    /// The first or last N lines.
    N(u64),
    /// From line N to the end (`tail -n +N`).
    From(u64),
}

/// Parse `[-n N | -nN | -N] [file ...]`.
fn line_args(args: &[String], plus_ok: bool) -> Option<(Count, &[String])> {
    let mut count = Count::N(10);
    let mut i = 0;
    if let Some(a) = args.first() {
        if let Some(rest) = a.strip_prefix('-') {
            if rest.is_empty() {
                return None;
            }
            let num = if rest == "n" {
                i = 2;
                args.get(1)?.as_str()
            } else if let Some(n) = rest.strip_prefix('n') {
                i = 1;
                n
            } else {
                i = 1;
                if !rest.bytes().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                rest
            };
            if let Some(n) = num.strip_prefix('+') {
                if !plus_ok || rest != "n" {
                    return None;
                }
                count = Count::From(n.parse().ok()?);
            } else {
                if num.is_empty() || !num.bytes().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                count = Count::N(num.parse().ok()?);
            }
        }
    }
    let rest = &args[i..];
    if rest.iter().any(|f| f.starts_with('-')) {
        return None;
    }
    Some((count, rest))
}

/// The line before the content of each file when there is more than one file.
fn file_header(io: &mut Io, name: &str, first: &mut bool) {
    io.str(&format!(
        "{}==> {name} <==\n",
        if *first { "" } else { "\n" }
    ));
    *first = false;
}

fn head(args: &[String], io: &mut Io) -> Option<i32> {
    let (count, files) = line_args(args, false)?;
    let n = match count {
        Count::N(n) if n > 0 => n,
        _ => return None,
    };
    if files.len() > 1 {
        let mut st = 0;
        let mut first = true;
        for f in files {
            match open_read(f) {
                Ok(fd) => {
                    file_header(io, f, &mut first);
                    st |= head_fd(fd, Some(f), n, io);
                }
                Err(e) => {
                    msg(io, &format!("head: {f}: {}", sys::strerror(e)));
                    st = 1;
                }
            }
        }
        return Some(st);
    }
    let file = files.first();
    let fd = match file {
        None => 0,
        Some(f) => match open_read(f) {
            Ok(fd) => fd,
            Err(e) => {
                msg(io, &format!("head: {f}: {}", sys::strerror(e)));
                return Some(1);
            }
        },
    };
    Some(head_fd(fd, file, n, io))
}

fn head_end(chunk: &[u8], left: &mut u64) -> usize {
    let mut start = 0;
    while let Some(p) = chunk[start..].iter().position(|&c| c == b'\n') {
        start += p + 1;
        *left -= 1;
        if *left == 0 {
            return start;
        }
    }
    chunk.len()
}

fn head_fd(fd: i32, file: Option<&String>, n: u64, io: &mut Io) -> i32 {
    let mut buf = vec![0u8; 32768];
    let mut left = n;
    let mut st = 0;
    while !io.pipe_closed() {
        let got = sys::read_fd(fd, &mut buf);
        if got < 0 {
            let name = file.map(|s| s.as_str()).unwrap_or("stdin");
            msg(
                io,
                &format!("head: {name}: {}", sys::strerror(sys::errno())),
            );
            st = 1;
            break;
        }
        if got == 0 {
            break;
        }
        let chunk = &buf[..got as usize];
        let end = head_end(chunk, &mut left);
        io.write(&chunk[..end]);
        if left == 0 {
            if fd == 0 && end < chunk.len() {
                unsafe { libc::lseek(0, -((chunk.len() - end) as libc::off_t), libc::SEEK_CUR) };
            }
            break;
        }
    }
    if fd != 0 {
        sys::close(fd);
    }
    st
}

const TAIL_MAX: i64 = 8 << 20;

fn tail(args: &[String], io: &mut Io) -> Option<i32> {
    let (count, files) = line_args(args, true)?;
    if files.len() > 1 {
        // decide before the first output: a large file goes to the real tail
        for f in files {
            match stat(f) {
                Some(st) if is_reg(&st) && st.st_size <= TAIL_MAX => {}
                Some(_) => return None,
                None => {}
            }
        }
        let mut st = 0;
        let mut first = true;
        for f in files {
            match open_read(f) {
                Ok(fd) => {
                    file_header(io, f, &mut first);
                    let data = sys::read_all(fd);
                    sys::close(fd);
                    io.write(&data[tail_start(&data, &count)..]);
                }
                Err(e) => {
                    msg(io, &format!("tail: {f}: {}", sys::strerror(e)));
                    st = 1;
                }
            }
        }
        return Some(st);
    }
    let file = files.first();
    let fd = match file {
        None => 0,
        Some(f) => {
            // decide before reading: a large file goes to the real tail
            match stat(f) {
                Some(st) if is_reg(&st) && st.st_size <= TAIL_MAX => {}
                Some(_) => return None,
                None => {
                    msg(io, &format!("tail: {f}: {}", sys::strerror(sys::errno())));
                    return Some(1);
                }
            }
            match open_read(f) {
                Ok(fd) => fd,
                Err(e) => {
                    msg(io, &format!("tail: {f}: {}", sys::strerror(e)));
                    return Some(1);
                }
            }
        }
    };
    if fd == 0 {
        match fstat(0) {
            Some(st) if is_reg(&st) && st.st_size > TAIL_MAX => return None,
            Some(st) if is_dir(&st) => return None,
            _ => {}
        }
    }
    let data = sys::read_all(fd);
    if fd != 0 {
        sys::close(fd);
    }
    io.write(&data[tail_start(&data, &count)..]);
    Some(0)
}

/// Where the output of `tail` starts in the data.
fn tail_start(data: &[u8], count: &Count) -> usize {
    match *count {
        Count::From(n) => {
            let mut skip = n.saturating_sub(1);
            let mut pos = 0;
            while skip > 0 && pos < data.len() {
                match data[pos..].iter().position(|c| *c == b'\n') {
                    Some(p) => pos += p + 1,
                    None => pos = data.len(),
                }
                skip -= 1;
            }
            pos
        }
        Count::N(0) => data.len(),
        Count::N(n) => {
            let mut end = data.len();
            if end > 0 && data[end - 1] == b'\n' {
                end -= 1;
            }
            let mut left = n;
            let mut pos = 0;
            while end > 0 {
                match data[..end].iter().rposition(|c| *c == b'\n') {
                    Some(p) => {
                        left -= 1;
                        if left == 0 {
                            pos = p + 1;
                            break;
                        }
                        end = p;
                    }
                    None => break,
                }
            }
            pos
        }
    }
}

fn base_of(s: &str) -> &str {
    if s.is_empty() {
        return "";
    }
    let t = s.trim_end_matches('/');
    if t.is_empty() {
        return "/";
    }
    match t.rfind('/') {
        Some(p) => &t[p + 1..],
        None => t,
    }
}

fn basename(args: &[String], io: &mut Io) -> Option<i32> {
    if args.is_empty() || args.len() > 2 || args[0].starts_with('-') {
        return None;
    }
    let mut b = base_of(&args[0]);
    if let Some(suffix) = args.get(1) {
        if b != suffix.as_str() && !suffix.is_empty() {
            b = b.strip_suffix(suffix.as_str()).unwrap_or(b);
        }
    }
    io.str(b);
    io.str("\n");
    Some(0)
}

fn dirname(args: &[String], io: &mut Io) -> Option<i32> {
    if args.len() != 1 || args[0].starts_with('-') {
        return None;
    }
    let s = args[0].as_str();
    let t = s.trim_end_matches('/');
    let d = if s.is_empty() {
        "."
    } else if t.is_empty() {
        "/"
    } else {
        match t.rfind('/') {
            None => ".",
            Some(p) => {
                let d = t[..p].trim_end_matches('/');
                if d.is_empty() {
                    "/"
                } else {
                    d
                }
            }
        }
    };
    io.str(d);
    io.str("\n");
    Some(0)
}

fn mkdir(args: &[String], io: &mut Io) -> Option<i32> {
    let mut parents = false;
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        match args[i].as_str() {
            "-p" => parents = true,
            _ => return None,
        }
        i += 1;
    }
    let dirs = &args[i..];
    if dirs.is_empty() {
        return None;
    }
    let make = |p: &str| -> i32 {
        let c = sys::plain(p);
        if unsafe { libc::mkdir(c.as_ptr(), 0o777) } == 0 {
            0
        } else {
            sys::errno()
        }
    };
    let mut st = 0;
    for d in dirs {
        if !parents {
            let e = make(d);
            if e != 0 {
                // like mkdir(1): a missing parent is what the message names
                let shown = if e == libc::ENOENT || e == libc::ENOTDIR {
                    dirname_of(d)
                } else {
                    d.clone()
                };
                msg(io, &format!("mkdir: {shown}: {}", sys::strerror(e)));
                st = 1;
            }
            continue;
        }
        if make(d) == 0 {
            continue;
        }
        // create the missing parents from the top
        let comps: Vec<&str> = d.split('/').collect();
        let last = comps.iter().rposition(|c| !c.is_empty()).unwrap_or(0);
        let mut prefix = String::new();
        for (k, comp) in comps.iter().enumerate() {
            if k > 0 {
                prefix.push('/');
            }
            prefix.push_str(comp);
            if comp.is_empty() || k > last {
                continue;
            }
            let mut e = make(&prefix);
            if e == libc::EEXIST || e == libc::EISDIR {
                e = match stat(&prefix) {
                    Some(s) if is_dir(&s) => 0,
                    Some(_) if k < last => libc::ENOTDIR,
                    Some(_) => libc::EEXIST,
                    None => sys::errno(),
                };
            }
            if e != 0 {
                msg(io, &format!("mkdir: {prefix}: {}", sys::strerror(e)));
                st = 1;
                break;
            }
        }
    }
    Some(st)
}

fn dirname_of(p: &str) -> String {
    let t = p.trim_end_matches('/');
    match t.rfind('/') {
        Some(0) => "/".to_string(),
        Some(i) => t[..i].trim_end_matches('/').to_string(),
        None => ".".to_string(),
    }
}

fn touch(args: &[String], io: &mut Io) -> Option<i32> {
    if args.is_empty() || args.iter().any(|a| a.starts_with('-')) {
        return None;
    }
    let mut st = 0;
    for a in args {
        let c = sys::plain(a);
        let mut ok =
            unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), std::ptr::null(), 0) == 0 };
        if !ok && sys::errno() == libc::ENOENT {
            let fd = sys::open_plain(a, libc::O_WRONLY | libc::O_CREAT | libc::O_CLOEXEC, 0o666);
            if fd >= 0 {
                sys::close(fd);
                ok = true;
            }
        }
        if !ok {
            msg(io, &format!("touch: {a}: {}", sys::strerror(sys::errno())));
            st = 1;
        }
    }
    Some(st)
}

// ---------- grep ----------

/// The first place of a byte. `memchr` of the system is much faster than a loop.
pub fn find_byte(hay: &[u8], byte: u8) -> Option<usize> {
    let p = unsafe { libc::memchr(hay.as_ptr().cast(), byte.into(), hay.len()) };
    (!p.is_null()).then(|| p as usize - hay.as_ptr() as usize)
}

/// The bytes that `find` looks at one by one before it calls `memchr`.
const NEAR: usize = 16;

pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let n = needle.len();
    if n == 0 {
        return Some(0);
    }
    if n > hay.len() {
        return None;
    }
    let first = needle[0];
    let last_start = hay.len() - n;
    let mut i = 0;
    while i <= last_start {
        // a call for each place costs more than a loop if the byte is frequent
        let (near, far) = hay[i..=last_start].split_at(NEAR.min(last_start - i + 1));
        let p = match near.iter().position(|c| *c == first) {
            Some(p) => p,
            None => near.len() + find_byte(far, first)?,
        };
        i += p;
        if hay[i + 1..i + n] == needle[1..] {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub fn find_ci(hay: &[u8], needle_lower: &[u8]) -> Option<usize> {
    let n = needle_lower.len();
    if n > hay.len() {
        return None;
    }
    let first = needle_lower[0];
    let upper = first.to_ascii_uppercase();
    let last_start = hay.len() - n;
    let mut i = 0;
    while i <= last_start {
        let p = hay[i..=last_start]
            .iter()
            .position(|c| *c == first || *c == upper)?;
        i += p;
        if hay[i..i + n]
            .iter()
            .zip(needle_lower)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

struct Grep {
    needle: Vec<u8>,
    judge: Judge,
    ci: bool,
    invert: bool,
    count: bool,
    number: bool,
    quiet: bool,
    binary: bool,
    matched: u64,
    lineno: u64,
    stop: bool,
}

impl Grep {
    fn hit(&self, line: &[u8]) -> bool {
        let m = if self.ci {
            find_ci(line, &self.needle).is_some()
        } else {
            find(line, &self.needle).is_some()
        };
        (m && self.judge.confirm(line)) != self.invert
    }

    /// Look at the first piece of the input.
    fn start(&mut self, data: &[u8]) {
        if !sysgrep::is_binary(data) {
            return;
        }
        self.binary = !self.count && !self.quiet;
        if self.judge.binary() {
            self.needle = sysgrep::literal_of_bytes(&self.needle);
        }
    }

    fn select(&mut self, line: &[u8], io: &mut Io) {
        self.matched += 1;
        if self.quiet || self.binary {
            self.stop = true;
            return;
        }
        if self.count {
            return;
        }
        if self.number {
            io.str(&format!("{}:", self.lineno));
        }
        io.write(line);
        io.write(b"\n");
    }

    /// Process whole lines. `data` ends with a newline, or it is the last piece of input.
    fn feed(&mut self, data: &[u8], io: &mut Io) {
        let mut pos = 0;
        // fast path: search the block, then find the line around each match
        if !self.invert && !self.ci && !self.number {
            while pos < data.len() && !self.stop {
                let k = match find(&data[pos..], &self.needle) {
                    Some(k) => pos + k,
                    None => return,
                };
                let start = data[pos..k]
                    .iter()
                    .rposition(|c| *c == b'\n')
                    .map(|p| pos + p + 1)
                    .unwrap_or(pos);
                let end = find_byte(&data[k..], b'\n').map_or(data.len(), |p| k + p);
                if end < k + self.needle.len() {
                    // the match crosses a line end: it is not a match
                    pos = end + 1;
                    continue;
                }
                if self.judge.confirm(&data[start..end]) {
                    self.select(&data[start..end], io);
                }
                pos = end + 1;
            }
            return;
        }
        while pos < data.len() && !self.stop {
            let end = find_byte(&data[pos..], b'\n').map_or(data.len(), |p| pos + p);
            self.lineno += 1;
            let line = &data[pos..end];
            if self.hit(line) {
                self.select(line, io);
            }
            pos = end + 1;
        }
    }
}

fn grep_args(args: &[String]) -> Option<(Grep, Option<&String>)> {
    if std::env::var_os("GREP_OPTIONS").is_some() {
        return None;
    }
    let mut g = Grep {
        needle: Vec::new(),
        judge: Judge::default(),
        ci: false,
        invert: false,
        count: false,
        number: false,
        quiet: false,
        binary: false,
        matched: 0,
        lineno: 0,
        stop: false,
    };
    let mut fixed = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_bytes();
        if a.len() < 2 || a[0] != b'-' {
            break;
        }
        for c in &a[1..] {
            match c {
                b'i' => g.ci = true,
                b'v' => g.invert = true,
                b'c' => g.count = true,
                b'n' => g.number = true,
                b'q' => g.quiet = true,
                b'F' => fixed = true,
                b'E' => {}
                _ => return None,
            }
        }
        i += 1;
    }
    let pat = args.get(i)?;
    let rest = &args[i + 1..];
    if rest.len() > 1
        || pat.is_empty()
        || pat.contains('\n')
        || rest.iter().any(|f| f.starts_with('-'))
    {
        return None;
    }
    if !fixed && pat.bytes().any(|c| b"\\^$.[]*+?(){}|".contains(&c)) {
        return None;
    }
    let locale = text::locale("LC_CTYPE");
    if !pat.is_ascii() && (g.ci || locale == text::Locale::Other) {
        return None;
    }
    if locale != text::Locale::C {
        g.judge = Judge::new(locale, vec![Source::literal(pat)], g.ci, false);
    }
    g.needle = if g.ci {
        pat.to_ascii_lowercase().into_bytes()
    } else {
        pat.clone().into_bytes()
    };
    let file = rest.first();
    if file.is_some() && locale != text::Locale::C {
        // the full form checks that the file is in the character set of the locale
        return None;
    }
    Some((g, file))
}

fn grep(args: &[String], io: &mut Io) -> Option<i32> {
    let (mut g, file) = grep_args(args)?;
    let fd = match file {
        None => 0,
        Some(f) => {
            match stat(f) {
                Some(st) if is_dir(&st) => return None,
                _ => {}
            }
            match open_read(f) {
                Ok(fd) => fd,
                Err(e) => {
                    msg(io, &format!("grep: {f}: {}", sys::strerror(e)));
                    return Some(2);
                }
            }
        }
    };
    let mut buf: Vec<u8> = Vec::with_capacity(65536);
    let mut chunk = vec![0u8; 65536];
    let mut first = true;
    loop {
        let n = sys::read_fd(fd, &mut chunk);
        if n < 0 {
            let name = file.map(|s| s.as_str()).unwrap_or("(standard input)");
            msg(
                io,
                &format!("grep: {name}: {}", sys::strerror(sys::errno())),
            );
            if fd != 0 {
                sys::close(fd);
            }
            return Some(2);
        }
        if n == 0 {
            break;
        }
        let got = &chunk[..n as usize];
        if first {
            first = false;
            if fd != 0 && got.contains(&0) {
                // a binary file: the real grep handles it
                sys::close(fd);
                return None;
            }
            g.start(got);
        }
        buf.extend_from_slice(got);
        if let Some(p) = got.iter().rposition(|c| *c == b'\n') {
            let last = buf.len() - got.len() + p;
            g.feed(&buf[..=last], io);
            buf.drain(..=last);
        }
        // Preserve grep's block buffering on an actual pipe. Closing on the
        // first short read can send SIGPIPE to a still-running xargs writer.
        if g.stop || io.failed {
            break;
        }
    }
    if !buf.is_empty() && !g.stop {
        g.feed(&buf, io);
    }
    if fd != 0 {
        sys::close(fd);
    }
    Some(g.finish(io))
}

impl Grep {
    fn finish(&self, io: &mut Io) -> i32 {
        if self.binary && self.matched > 0 {
            io.str("Binary file (standard input) matches\n");
        } else if self.count {
            io.str(&format!("{}\n", self.matched));
        }
        i32::from(self.matched == 0)
    }
}

// ---------- ls ----------

/// `ls` sorts with `strcoll`. In the C locale that is the order of the bytes.
fn byte_order_locale() -> bool {
    let pick = ["LC_ALL", "LC_COLLATE", "LANG"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()));
    match pick {
        None => true,
        Some(v) => v == "C" || v == "POSIX",
    }
}

fn sort_names(names: &mut Vec<Vec<u8>>) {
    if byte_order_locale() {
        names.sort();
        return;
    }
    unsafe {
        // the character type too: `strcoll` decodes the names with it
        libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
        libc::setlocale(libc::LC_COLLATE, c"".as_ptr());
    }
    // as `ls` does it: `qsort` of the names in the order of the folder, with no second
    // key, so that names that are equal in the locale come out in the same order
    extern "C" fn ascending(a: *const libc::c_void, b: *const libc::c_void) -> libc::c_int {
        // each element starts with a pointer to a string that ends with NUL
        unsafe {
            libc::strcoll(
                *(a as *const *const libc::c_char),
                *(b as *const *const libc::c_char),
            )
        }
    }
    #[repr(C)]
    struct Key {
        text: *const libc::c_char,
        at: usize,
    }
    let owned: Vec<std::ffi::CString> = names
        .iter()
        .map(|n| std::ffi::CString::new(n.clone()).unwrap_or_default())
        .collect();
    let mut keys: Vec<Key> = owned
        .iter()
        .enumerate()
        .map(|(at, n)| Key {
            text: n.as_ptr(),
            at,
        })
        .collect();
    unsafe {
        libc::qsort(
            keys.as_mut_ptr() as *mut libc::c_void,
            keys.len(),
            std::mem::size_of::<Key>(),
            Some(ascending),
        );
    }
    let mut taken = std::mem::take(names);
    *names = keys
        .iter()
        .map(|k| std::mem::take(&mut taken[k.at]))
        .collect();
}

fn ls(args: &[String], io: &mut Io) -> Option<i32> {
    if !io.capture && sys::isatty(1) {
        return None;
    }
    let mut all = false;
    let mut almost = false;
    let mut long = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_bytes();
        if a.len() < 2 || a[0] != b'-' {
            break;
        }
        for c in &a[1..] {
            match c {
                b'1' => {}
                b'a' => all = true,
                b'A' => almost = true,
                b'l' => long = true,
                _ => return None,
            }
        }
        i += 1;
    }
    let rest = &args[i..];
    if rest.len() > 1 || rest.iter().any(|f| f.starts_with('-')) {
        return None;
    }
    if std::env::var_os("CLICOLOR_FORCE").is_some() || unsafe { libc::getuid() } == 0 {
        return None;
    }
    let dir = rest.first().map(|s| s.as_str()).unwrap_or(".");
    match stat(dir) {
        Some(st) if is_dir(&st) => {}
        _ => return None,
    }
    let rd = std::fs::read_dir(dir).ok()?;
    let mut names: Vec<Vec<u8>> = Vec::new();
    if all {
        names.push(b".".to_vec());
        names.push(b"..".to_vec());
    }
    for e in rd {
        let e = e.ok()?;
        let name = std::os::unix::ffi::OsStringExt::into_vec(e.file_name());
        names.push(name);
    }
    // the hidden names take part in the sort, as in `ls`: the order of names that are
    // equal in the locale depends on each name of the folder
    sort_names(&mut names);
    if !all && !almost {
        names.retain(|n| n.first() != Some(&b'.'));
    }
    if long {
        let out = long_listing(dir, &names)?;
        io.write(&out);
        return Some(0);
    }
    let mut out = Vec::with_capacity(names.iter().map(|n| n.len() + 1).sum());
    for n in &names {
        out.extend_from_slice(n);
        out.push(b'\n');
    }
    io.write(&out);
    Some(0)
}

#[cfg(target_os = "macos")]
extern "C" {
    fn acl_get_link_np(path: *const libc::c_char, kind: libc::c_int) -> *mut libc::c_void;
    fn acl_get_entry(
        acl: *mut libc::c_void,
        id: libc::c_int,
        entry: *mut *mut libc::c_void,
    ) -> libc::c_int;
    fn acl_free(obj: *mut libc::c_void) -> libc::c_int;
    fn tzset();
}

#[cfg(target_os = "macos")]
const ACL_TYPE_EXTENDED: libc::c_int = 0x100;
#[cfg(target_os = "macos")]
const ACL_FIRST_ENTRY: libc::c_int = 0;

#[cfg(target_os = "macos")]
/// The mode as `ls -l` shows it, or `None` for a device.
fn mode_string(mode: libc::mode_t) -> Option<[u8; 10]> {
    let mut m = *b"----------";
    m[0] = match mode & libc::S_IFMT {
        libc::S_IFDIR => b'd',
        libc::S_IFLNK => b'l',
        libc::S_IFREG => b'-',
        libc::S_IFIFO => b'p',
        libc::S_IFSOCK => b's',
        _ => return None,
    };
    let bit = |b: libc::mode_t| mode & b != 0;
    let exec = |x: bool, special: bool, lower: u8, upper: u8| match (x, special) {
        (true, false) => b'x',
        (false, false) => b'-',
        (true, true) => lower,
        (false, true) => upper,
    };
    if bit(libc::S_IRUSR) {
        m[1] = b'r';
    }
    if bit(libc::S_IWUSR) {
        m[2] = b'w';
    }
    m[3] = exec(bit(libc::S_IXUSR), bit(libc::S_ISUID), b's', b'S');
    if bit(libc::S_IRGRP) {
        m[4] = b'r';
    }
    if bit(libc::S_IWGRP) {
        m[5] = b'w';
    }
    m[6] = exec(bit(libc::S_IXGRP), bit(libc::S_ISGID), b's', b'S');
    if bit(libc::S_IROTH) {
        m[7] = b'r';
    }
    if bit(libc::S_IWOTH) {
        m[8] = b'w';
    }
    m[9] = exec(bit(libc::S_IXOTH), bit(libc::S_ISVTX), b't', b'T');
    Some(m)
}

/// The extended attribute and ACL marks of `ls -l` are read with macOS calls; elsewhere
/// the real program runs.
#[cfg(not(target_os = "macos"))]
fn long_listing(_dir: &str, _names: &[Vec<u8>]) -> Option<Vec<u8>> {
    None
}

/// `ls -l` of a directory. `None` for anything that needs the real program.
#[cfg(target_os = "macos")]
fn long_listing(dir: &str, names: &[Vec<u8>]) -> Option<Vec<u8>> {
    use std::ffi::{CStr, CString};
    // the date is written with English month names, month before day
    match text::locale_name("LC_TIME") {
        None => {}
        Some(v) if v == "C" || v == "POSIX" || v.starts_with("en_") => {}
        Some(_) => return None,
    }
    if std::env::var_os("BLOCKSIZE").is_some() {
        return None;
    }
    struct Row {
        mode: [u8; 10],
        mark: u8,
        links: String,
        user: String,
        group: String,
        size: String,
        date: String,
        name: Vec<u8>,
    }
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    const SIX_MONTHS: libc::time_t = (365 / 2) * 86400;
    let mut rows: Vec<Row> = Vec::with_capacity(names.len());
    let mut blocks: i64 = 0;
    let mut users: Vec<(libc::uid_t, String)> = Vec::new();
    let mut groups: Vec<(libc::gid_t, String)> = Vec::new();
    for n in names {
        let mut path = dir.as_bytes().to_vec();
        path.push(b'/');
        path.extend_from_slice(n);
        let c = CString::new(path).ok()?;
        let st = unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            if libc::lstat(c.as_ptr(), &mut st) != 0 {
                return None;
            }
            st
        };
        let mode = mode_string(st.st_mode)?;
        let mark = unsafe {
            if libc::listxattr(c.as_ptr(), std::ptr::null_mut(), 0, libc::XATTR_NOFOLLOW) > 0 {
                b'@'
            } else {
                let acl = acl_get_link_np(c.as_ptr(), ACL_TYPE_EXTENDED);
                if acl.is_null() {
                    b' '
                } else {
                    let mut entry: *mut libc::c_void = std::ptr::null_mut();
                    let has = acl_get_entry(acl, ACL_FIRST_ENTRY, &mut entry) != -1;
                    acl_free(acl);
                    if has {
                        b'+'
                    } else {
                        b' '
                    }
                }
            }
        };
        let user = match users.iter().find(|u| u.0 == st.st_uid) {
            Some(u) => u.1.clone(),
            None => {
                let name = unsafe {
                    let pw = libc::getpwuid(st.st_uid);
                    if pw.is_null() {
                        st.st_uid.to_string()
                    } else {
                        CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned()
                    }
                };
                users.push((st.st_uid, name.clone()));
                name
            }
        };
        let group = match groups.iter().find(|g| g.0 == st.st_gid) {
            Some(g) => g.1.clone(),
            None => {
                let name = unsafe {
                    let gr = libc::getgrgid(st.st_gid);
                    if gr.is_null() {
                        st.st_gid.to_string()
                    } else {
                        CStr::from_ptr((*gr).gr_name).to_string_lossy().into_owned()
                    }
                };
                groups.push((st.st_gid, name.clone()));
                name
            }
        };
        let date = unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            let t = st.st_mtime;
            tzset();
            if libc::localtime_r(&t, &mut tm).is_null() {
                return None;
            }
            let recent = t + SIX_MONTHS > now && t < now + SIX_MONTHS;
            let fmt: &[u8] = if recent {
                b"%b %e %H:%M\0"
            } else {
                b"%b %e  %Y\0"
            };
            let mut buf = [0u8; 64];
            let len = libc::strftime(
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                fmt.as_ptr() as *const libc::c_char,
                &tm,
            );
            if len == 0 {
                return None;
            }
            String::from_utf8_lossy(&buf[..len]).into_owned()
        };
        let mut name = n.clone();
        if mode[0] == b'l' {
            let mut buf = vec![0u8; 4096];
            let len = unsafe {
                libc::readlink(c.as_ptr(), buf.as_mut_ptr() as *mut libc::c_char, buf.len())
            };
            if len < 0 {
                return None;
            }
            name.extend_from_slice(b" -> ");
            name.extend_from_slice(&buf[..len as usize]);
        }
        blocks += st.st_blocks as i64;
        rows.push(Row {
            mode,
            mark,
            links: st.st_nlink.to_string(),
            user,
            group,
            size: st.st_size.to_string(),
            date,
            name,
        });
    }
    let width = |f: fn(&Row) -> usize| rows.iter().map(f).max().unwrap_or(0);
    let (lw, uw, gw, sw) = (
        width(|r| r.links.len()),
        width(|r| r.user.len()),
        width(|r| r.group.len()),
        width(|r| r.size.len()),
    );
    let mut out = format!("total {blocks}\n").into_bytes();
    for r in &rows {
        out.extend_from_slice(&r.mode);
        out.push(r.mark);
        out.extend_from_slice(
            format!(
                " {:>lw$} {:<uw$}  {:<gw$}  {:>sw$} {} ",
                r.links, r.user, r.group, r.size, r.date
            )
            .as_bytes(),
        );
        out.extend_from_slice(&r.name);
        out.push(b'\n');
    }
    Some(out)
}

// ---------- Issue 004: Small tools group 1 ----------

fn parse_duration_secs(s: &str) -> Option<f64> {
    if s.is_empty() || s.starts_with('-') || s.starts_with('+') {
        return None;
    }
    let num = s.strip_suffix('s').unwrap_or(s);
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let v: f64 = num.parse().ok()?;
    if !v.is_finite() || !(0.0..=86400.0).contains(&v) {
        return None;
    }
    Some(v)
}

fn sleep_tool(args: &[String]) -> Option<i32> {
    if args.len() != 1 {
        return None;
    }
    let secs = parse_duration_secs(&args[0])?;
    if secs == 0.0 {
        return Some(0);
    }
    let whole = secs.trunc() as libc::time_t;
    let nanos = ((secs - secs.trunc()) * 1_000_000_000.0).round() as libc::c_long;
    let mut req = libc::timespec {
        tv_sec: whole + (nanos / 1_000_000_000) as libc::time_t,
        tv_nsec: nanos % 1_000_000_000,
    };
    let mut rem = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    loop {
        let rc = unsafe { libc::nanosleep(&req, &mut rem) };
        if rc == 0 {
            return Some(0);
        }
        if sys::errno() == libc::EINTR {
            crate::signal::leave_if_hung_up();
            req = rem;
            continue;
        }
        return Some(1);
    }
}

fn cp_tool(args: &[String], io: &mut Io) -> Option<i32> {
    if args.len() != 2 || args[0].starts_with('-') || args[1].starts_with('-') {
        return None;
    }
    let src = &args[0];
    let dst = &args[1];
    let src_st = match stat(src) {
        Some(st) => st,
        None => {
            let e = sys::errno();
            msg(io, &format!("cp: {src}: {}", sys::strerror(e)));
            return Some(1);
        }
    };
    if is_dir(&src_st) || !is_reg(&src_st) {
        return None;
    }
    let target = match stat(dst) {
        Some(dst_st) if is_dir(&dst_st) => {
            let base = src.rsplit('/').next().unwrap_or(src);
            format!("{}/{}", dst.trim_end_matches('/'), base)
        }
        Some(dst_st) if dst_st.st_dev == src_st.st_dev && dst_st.st_ino == src_st.st_ino => {
            return None;
        }
        _ => dst.clone(),
    };
    if let Some(t_st) = stat(&target) {
        if t_st.st_dev == src_st.st_dev && t_st.st_ino == src_st.st_ino {
            return None;
        }
    }
    let in_fd = match open_read(src) {
        Ok(fd) => fd,
        Err(e) => {
            msg(io, &format!("cp: {src}: {}", sys::strerror(e)));
            return Some(1);
        }
    };
    let mode = (src_st.st_mode & 0o777) as u32;
    let out_fd = sys::open_plain(
        &target,
        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
        mode,
    );
    if out_fd < 0 {
        let e = sys::errno();
        sys::close(in_fd);
        msg(io, &format!("cp: {target}: {}", sys::strerror(e)));
        return Some(1);
    }
    let mut buf = vec![0u8; 65536];
    let mut st = 0;
    loop {
        let n = sys::read_fd(in_fd, &mut buf);
        if n < 0 {
            msg(io, &format!("cp: {src}: {}", sys::strerror(sys::errno())));
            st = 1;
            break;
        }
        if n == 0 {
            break;
        }
        if !sys::write_all(out_fd, &buf[..n as usize]) {
            msg(
                io,
                &format!("cp: {target}: {}", sys::strerror(sys::errno())),
            );
            st = 1;
            break;
        }
    }
    sys::close(in_fd);
    sys::close(out_fd);
    Some(st)
}

fn date_tool(args: &[String], io: &mut Io) -> Option<i32> {
    if std::env::var_os("TZ").is_some() {
        return None;
    }
    let fmt = match args {
        [] => "%a %b %e %H:%M:%S %Z %Y",
        [f] if f.starts_with('+') && !f.contains('\0') && !f.contains("%N") => &f[1..],
        _ => return None,
    };
    unsafe {
        libc::setlocale(libc::LC_TIME, c"".as_ptr());
    }
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&now, &mut tm) }.is_null() {
        return None;
    }
    if fmt.is_empty() {
        io.write(b"\n");
        return Some(0);
    }
    let cfmt = sys::plain(fmt);
    let mut buf = vec![0u8; 256];
    let n = unsafe {
        libc::strftime(
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            cfmt.as_ptr(),
            &tm,
        )
    };
    if n == 0 {
        return None;
    }
    io.write(&buf[..n]);
    io.write(b"\n");
    Some(0)
}

const B64_ENC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_dec_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub(crate) fn base64_encode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len().div_ceil(3) * 4 + 1);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(B64_ENC[((n >> 18) & 63) as usize]);
        out.push(B64_ENC[((n >> 12) & 63) as usize]);
        out.push(B64_ENC[((n >> 6) & 63) as usize]);
        out.push(B64_ENC[(n & 63) as usize]);
        i += 3;
    }
    match input.len() - i {
        1 => {
            let n = (input[i] as u32) << 16;
            out.push(B64_ENC[((n >> 18) & 63) as usize]);
            out.push(B64_ENC[((n >> 12) & 63) as usize]);
            out.push(b'=');
            out.push(b'=');
        }
        2 => {
            let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
            out.push(B64_ENC[((n >> 18) & 63) as usize]);
            out.push(B64_ENC[((n >> 12) & 63) as usize]);
            out.push(B64_ENC[((n >> 6) & 63) as usize]);
            out.push(b'=');
        }
        _ => {}
    }
    out.push(b'\n');
    out
}

pub(crate) fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut pad = 0usize;
    for &b in input {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            continue;
        }
        if b == b'=' {
            pad += 1;
            quad[qlen] = 0;
            qlen += 1;
        } else {
            if pad > 0 {
                return None;
            }
            quad[qlen] = b64_dec_val(b)?;
            qlen += 1;
        }
        if qlen == 4 {
            let n = ((quad[0] as u32) << 18)
                | ((quad[1] as u32) << 12)
                | ((quad[2] as u32) << 6)
                | (quad[3] as u32);
            out.push((n >> 16) as u8);
            if pad < 2 {
                out.push((n >> 8) as u8);
            }
            if pad == 0 {
                out.push(n as u8);
            }
            qlen = 0;
            pad = 0;
        }
    }
    if qlen != 0 {
        return None;
    }
    Some(out)
}

const MAX_B64: u64 = 16 << 20;

fn base64_args(args: &[String]) -> Option<(bool, Option<&str>)> {
    let mut decode = false;
    let mut input_file: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-d" | "-D" => {
                decode = true;
                i += 1;
            }
            "-i" => {
                let f = args.get(i + 1)?;
                if f.starts_with('-') && f != "-" {
                    return None;
                }
                input_file = Some(f.as_str());
                i += 2;
            }
            _ => return None,
        }
    }
    Some((decode, input_file))
}

fn base64_tool(args: &[String], io: &mut Io) -> Option<i32> {
    let (decode, input_file) = base64_args(args)?;
    let data = match input_file {
        Some(f) if f != "-" => {
            let st = stat(f)?;
            if !is_reg(&st) || (st.st_size as u64) > MAX_B64 {
                return None;
            }
            std::fs::read(f).ok()?
        }
        _ => {
            let mut out = Vec::new();
            let mut chunk = [0u8; 16384];
            loop {
                let n = sys::read_fd(0, &mut chunk);
                if n < 0 {
                    return Some(1);
                }
                if n == 0 {
                    break;
                }
                if out.len() + (n as usize) > (MAX_B64 as usize) {
                    return Some(1);
                }
                out.extend_from_slice(&chunk[..n as usize]);
            }
            out
        }
    };
    Some(base64_data(&data, decode, io))
}

fn base64_data(data: &[u8], decode: bool, io: &mut Io) -> i32 {
    if decode {
        let Some(decoded) = base64_decode(data) else {
            return 1;
        };
        io.write(&decoded);
    } else {
        io.write(&base64_encode(data));
    }
    0
}

fn tee_tool(args: &[String], io: &mut Io) -> Option<i32> {
    let (append, files) = match args {
        [f, rest @ ..] if f == "-a" => (true, rest),
        _ => (false, args),
    };
    if files.iter().any(|f| f.starts_with('-')) {
        return None;
    }
    let flags = libc::O_WRONLY
        | libc::O_CREAT
        | libc::O_CLOEXEC
        | if append {
            libc::O_APPEND
        } else {
            libc::O_TRUNC
        };
    let mut fds: Vec<(i32, &str)> = Vec::with_capacity(files.len());
    let mut st = 0;
    for f in files {
        let fd = sys::open_plain(f, flags, 0o666);
        if fd < 0 {
            msg(io, &format!("tee: {f}: {}", sys::strerror(sys::errno())));
            st = 1;
        } else {
            fds.push((fd, f.as_str()));
        }
    }
    let mut buf = vec![0u8; 65536];
    loop {
        let n = sys::read_fd(0, &mut buf);
        if n < 0 {
            msg(io, &format!("tee: stdin: {}", sys::strerror(sys::errno())));
            st = 1;
            break;
        }
        if n == 0 {
            break;
        }
        let slice = &buf[..n as usize];
        io.write(slice);
        for &(fd, name) in &fds {
            if !sys::write_all(fd, slice) {
                msg(io, &format!("tee: {name}: {}", sys::strerror(sys::errno())));
                st = 1;
            }
        }
    }
    for (fd, _) in fds {
        sys::close(fd);
    }
    Some(st)
}

// Pure Rust SHA-1 (FIPS 180-4)
pub(crate) struct Sha1 {
    h: [u32; 5],
    buf: [u8; 64],
    len: usize,
    total: u64,
}

impl Sha1 {
    pub(crate) fn new() -> Self {
        Sha1 {
            h: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            buf: [0; 64],
            len: 0,
            total: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        self.h[0] = self.h[0].wrapping_add(a);
        self.h[1] = self.h[1].wrapping_add(b);
        self.h[2] = self.h[2].wrapping_add(c);
        self.h[3] = self.h[3].wrapping_add(d);
        self.h[4] = self.h[4].wrapping_add(e);
    }

    pub(crate) fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        if self.len > 0 {
            let take = (64 - self.len).min(data.len());
            self.buf[self.len..self.len + take].copy_from_slice(&data[..take]);
            self.len += take;
            data = &data[take..];
            if self.len == 64 {
                let b = self.buf;
                self.compress(&b);
                self.len = 0;
            }
        }
        while data.len() >= 64 {
            let mut b = [0u8; 64];
            b.copy_from_slice(&data[..64]);
            self.compress(&b);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.len = data.len();
        }
    }

    pub(crate) fn finish_bytes(mut self) -> [u8; 20] {
        let bits = self.total * 8;
        self.buf[self.len] = 0x80;
        self.len += 1;
        if self.len > 56 {
            self.buf[self.len..64].fill(0);
            let b = self.buf;
            self.compress(&b);
            self.len = 0;
        }
        self.buf[self.len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let b = self.buf;
        self.compress(&b);
        let mut out = [0u8; 20];
        for (i, &w) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }

    fn finish(self) -> String {
        let b = self.finish_bytes();
        let mut s = String::with_capacity(40);
        for byte in b {
            use std::fmt::Write;
            let _ = write!(&mut s, "{byte:02x}");
        }
        s
    }
}

// Pure Rust SHA-256 (FIPS 180-4)
struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    len: usize,
    total: u64,
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    fn new() -> Self {
        Sha256 {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            len: 0,
            total: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.h[0] = self.h[0].wrapping_add(a);
        self.h[1] = self.h[1].wrapping_add(b);
        self.h[2] = self.h[2].wrapping_add(c);
        self.h[3] = self.h[3].wrapping_add(d);
        self.h[4] = self.h[4].wrapping_add(e);
        self.h[5] = self.h[5].wrapping_add(f);
        self.h[6] = self.h[6].wrapping_add(g);
        self.h[7] = self.h[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        if self.len > 0 {
            let take = (64 - self.len).min(data.len());
            self.buf[self.len..self.len + take].copy_from_slice(&data[..take]);
            self.len += take;
            data = &data[take..];
            if self.len == 64 {
                let b = self.buf;
                self.compress(&b);
                self.len = 0;
            }
        }
        while data.len() >= 64 {
            let mut b = [0u8; 64];
            b.copy_from_slice(&data[..64]);
            self.compress(&b);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.len = data.len();
        }
    }

    fn finish(mut self) -> String {
        let bits = self.total * 8;
        self.buf[self.len] = 0x80;
        self.len += 1;
        if self.len > 56 {
            self.buf[self.len..64].fill(0);
            let b = self.buf;
            self.compress(&b);
            self.len = 0;
        }
        self.buf[self.len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let b = self.buf;
        self.compress(&b);
        format!(
            "{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
            self.h[0], self.h[1], self.h[2], self.h[3], self.h[4], self.h[5], self.h[6], self.h[7]
        )
    }
}

/// SHA-256 text used by local Kustomize name suffixes.
pub(crate) fn sha256_hex(input: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(input);
    digest.finish()
}

enum Digest {
    Sha1(Sha1),
    Sha256(Sha256),
}

impl Digest {
    fn new(sha256: bool) -> Self {
        if sha256 {
            Self::Sha256(Sha256::new())
        } else {
            Self::Sha1(Sha1::new())
        }
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha1(h) => h.update(data),
            Self::Sha256(h) => h.update(data),
        }
    }

    fn finish(self) -> String {
        match self {
            Self::Sha1(h) => h.finish(),
            Self::Sha256(h) => h.finish(),
        }
    }
}

fn hash_fd(fd: i32, sha256: bool) -> Result<String, i32> {
    let mut h = Digest::new(sha256);
    let mut buf = vec![0u8; 65536];
    loop {
        let n = sys::read_fd(fd, &mut buf);
        if n < 0 {
            return Err(sys::errno());
        }
        if n == 0 {
            return Ok(h.finish());
        }
        h.update(&buf[..n as usize]);
    }
}

fn shasum_args(args: &[String]) -> Option<(bool, &[String])> {
    let mut sha256 = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-a" {
            let alg = args.get(i + 1)?.as_str();
            match alg {
                "1" => sha256 = false,
                "256" => sha256 = true,
                _ => return None,
            }
            i += 2;
        } else if let Some(alg) = a.strip_prefix("-a") {
            match alg {
                "1" => sha256 = false,
                "256" => sha256 = true,
                _ => return None,
            }
            i += 1;
        } else if a.starts_with('-') {
            return None;
        } else {
            break;
        }
    }
    let files = &args[i..];
    if files.iter().any(|f| f.starts_with('-')) {
        return None;
    }
    Some((sha256, files))
}

fn shasum_tool(args: &[String], io: &mut Io) -> Option<i32> {
    let (sha256, files) = shasum_args(args)?;
    if files.is_empty() {
        return match hash_fd(0, sha256) {
            Ok(hex) => {
                io.str(&format!("{hex}  -\n"));
                Some(0)
            }
            Err(e) => {
                msg(io, &format!("shasum: -: {}", sys::strerror(e)));
                Some(1)
            }
        };
    }
    let mut st = 0;
    for f in files {
        match open_read(f) {
            Ok(fd) => {
                let res = hash_fd(fd, sha256);
                sys::close(fd);
                match res {
                    Ok(hex) => io.str(&format!("{hex}  {f}\n")),
                    Err(e) => {
                        msg(io, &format!("shasum: {f}: {}", sys::strerror(e)));
                        st = 1;
                    }
                }
            }
            Err(e) => {
                msg(io, &format!("shasum: {f}: {}", sys::strerror(e)));
                st = 1;
            }
        }
    }
    Some(st)
}

fn timeout_tool(args: &[String], io: &mut Io) -> Option<i32> {
    if args.len() < 2 {
        return None;
    }
    let secs = parse_duration_secs(&args[0])?;
    let cmd = &args[1];
    if cmd.is_empty() || cmd.starts_with('-') {
        return None;
    }
    let resolved = if cmd.contains('/') {
        cmd.clone()
    } else {
        let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
        let mut found = None;
        for dir in path.split(':') {
            let full = if dir.is_empty() {
                cmd.clone()
            } else {
                format!("{dir}/{cmd}")
            };
            let c = sys::plain(&full);
            unsafe {
                let mut st: libc::stat = std::mem::zeroed();
                if libc::stat(c.as_ptr(), &mut st) == 0
                    && (st.st_mode & libc::S_IFMT) == libc::S_IFREG
                    && libc::access(c.as_ptr(), libc::X_OK) == 0
                {
                    found = Some(full);
                    break;
                }
            }
        }
        found?
    };
    io.flush();
    let cpath = sys::plain(&resolved);
    let cargs: Vec<std::ffi::CString> = args[1..].iter().map(|a| sys::plain(a)).collect();
    let mut ptrs: Vec<*const libc::c_char> = cargs.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    let mut pid: libc::pid_t = 0;
    let rc = unsafe {
        libc::posix_spawn(
            &mut pid,
            cpath.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            ptrs.as_ptr() as *const *mut libc::c_char,
            crate::shell::os_environ() as *const *mut libc::c_char,
        )
    };
    if rc != 0 {
        return None;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(secs);
    let mut st: libc::c_int = 0;
    loop {
        let r = unsafe { libc::waitpid(pid, &mut st, libc::WNOHANG) };
        if r == pid {
            return Some(if libc::WIFEXITED(st) {
                libc::WEXITSTATUS(st)
            } else if libc::WIFSIGNALED(st) {
                128 + libc::WTERMSIG(st)
            } else {
                1
            });
        }
        if r < 0 && sys::errno() != libc::EINTR {
            return Some(1);
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
            let grace = std::time::Instant::now() + std::time::Duration::from_millis(50);
            loop {
                let r2 = unsafe { libc::waitpid(pid, &mut st, libc::WNOHANG) };
                if r2 == pid || r2 < 0 {
                    break;
                }
                if std::time::Instant::now() >= grace {
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                        libc::waitpid(pid, &mut st, 0);
                    }
                    break;
                }
                let ts = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 2_000_000,
                };
                unsafe { libc::nanosleep(&ts, std::ptr::null_mut()) };
            }
            return Some(124);
        }
        let left = deadline - now;
        let sleep_ns = left.as_nanos().min(5_000_000) as libc::c_long;
        let ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: sleep_ns.max(200_000),
        };
        unsafe { libc::nanosleep(&ts, std::ptr::null_mut()) };
        // the program goes on, without the limit
        crate::signal::leave_if_hung_up();
    }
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
            std::env::temp_dir().join(format!("rush-unit-tools-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn tools_helpers_and_error_fallback_paths() {
        let dir = temp_dir("main");
        let f1 = dir.join("f1.txt");
        let f2 = dir.join("f2.txt");
        std::fs::write(&f1, "line1\nline2\nline3\n").unwrap();
        let f1_s = f1.to_string_lossy().into_owned();
        let f2_s = f2.to_string_lossy().into_owned();
        let missing_s = dir.join("nope").to_string_lossy().into_owned();

        let mut io = Io::capture();
        assert!(run_tool("unknown_tool", &[], &mut io, false).is_none());
        assert!(fstat(-1).is_none());
        assert!(copy_fd(-1, &mut io).is_err());
        assert!(number_fd(-1, &mut io).is_err());

        // `cat`, `wc`, `head`, `tail`, `basename`, `dirname`, `mkdir` fallbacks & errors
        assert!(cat(&sv(&["-Z"]), &mut io).is_none());
        assert!(wc(&sv(&["-Z"]), &mut io).is_none());
        assert!(line_args(&sv(&["-Z"]), false).is_none());
        assert!(line_args(&sv(&["-n"]), false).is_none());
        assert!(line_args(&sv(&["-n", "abc"]), false).is_none());
        assert!(head(&sv(&["-Z"]), &mut io).is_none());
        assert_eq!(head_fd(-1, Some(&f1_s), 5, &mut io), 1);
        assert!(tail(&sv(&["-Z"]), &mut io).is_none());
        assert_eq!(tail(&sv(&[&missing_s]), &mut io), Some(1));
        assert!(basename(&sv(&[]), &mut io).is_none());
        assert!(dirname(&sv(&[]), &mut io).is_none());
        assert!(mkdir(&sv(&["-Z", "x"]), &mut io).is_none());
        assert!(mkdir(&sv(&[]), &mut io).is_none());
        assert_eq!(dirname_of("/foo"), "/");
        assert_eq!(dirname_of("foo"), ".");

        // `find` / `find_ci`, `grep` fallback & binary
        assert_eq!(find(b"abc", b""), Some(0));
        assert_eq!(find_ci(b"abc", b"xyz"), None);
        assert!(grep(&sv(&[]), &mut io).is_none());
        assert!(grep(&sv(&["-Z", "a"]), &mut io).is_none());

        // `ls` mode_string & long_listing & fallback
        assert!(ls(&sv(&["-Z"]), &mut io).is_none());
        #[cfg(target_os = "macos")]
        {
            assert_eq!(mode_string(libc::S_IFIFO | 0o4777).unwrap()[0], b'p');
            assert_eq!(mode_string(libc::S_IFSOCK | 0o2666).unwrap()[0], b's');
            assert_eq!(mode_string(libc::S_IFREG | 0o1755).unwrap()[9], b't');
            assert_eq!(mode_string(libc::S_IFREG | 0o1644).unwrap()[9], b'T');
            assert!(mode_string(0).is_none());
        }
        let _ = long_listing(&dir.to_string_lossy(), &[b"f1.txt".to_vec()]);
        assert!(long_listing(&dir.to_string_lossy(), &[b"no_such".to_vec()]).is_none());

        // `sleep_tool`, `parse_duration_secs`, `cp_tool`, `date_tool`
        assert!(parse_duration_secs("-1").is_none());
        assert!(parse_duration_secs("abc").is_none());
        assert!(sleep_tool(&sv(&[])).is_none());
        assert!(cp_tool(&sv(&["-Z", &f1_s, &f2_s]), &mut io).is_none());
        assert!(cp_tool(&sv(&[&f1_s, &f1_s]), &mut io).is_none());
        assert_eq!(cp_tool(&sv(&[&missing_s, &f2_s]), &mut io), Some(1));
        assert_eq!(
            cp_tool(
                &sv(&[&f1_s, &dir.join("no_dir/out").to_string_lossy()]),
                &mut io
            ),
            Some(1)
        );
        assert!(date_tool(&sv(&["-Z"]), &mut io).is_none());
        assert_eq!(date_tool(&sv(&["+"]), &mut io), Some(0));

        // `base64`, `tee`, `shasum`, `timeout`
        assert_eq!(b64_dec_val(b'+'), Some(62));
        assert_eq!(b64_dec_val(b'/'), Some(63));
        assert_eq!(b64_dec_val(b'!'), None);
        assert_eq!(base64_encode(b"ab"), b"YWI=\n");
        assert_eq!(base64_decode(b"YWI=").unwrap(), b"ab");
        assert!(base64_decode(b"!!!").is_none());
        assert!(base64_decode(b"A").is_none());
        assert!(base64_tool(&sv(&["-Z"]), &mut io).is_none());
        assert!(base64_tool(&sv(&["-i"]), &mut io).is_none());
        assert_eq!(base64_tool(&sv(&["-i", "-bad"]), &mut io), None);
        assert_eq!(
            base64_tool(&sv(&["-i", &dir.to_string_lossy()]), &mut io),
            None
        );
        assert_eq!(base64_tool(&sv(&["-d", "-i", &f1_s]), &mut io), Some(1));
        assert!(tee_tool(&sv(&["-Z"]), &mut io).is_none());

        // SHA-1 & SHA-256 multi-block update & padding wrap (> 56 bytes mod 64)
        let mut s1 = Sha1::new();
        s1.update(&[b'a'; 10]);
        s1.update(&[b'b'; 120]);
        assert_eq!(s1.finish().len(), 40);
        let mut s1b = Sha1::new();
        s1b.update(&[b'x'; 60]);
        assert_eq!(s1b.finish().len(), 40);
        let mut s256 = Sha256::new();
        s256.update(&[b'a'; 10]);
        s256.update(&[b'b'; 120]);
        assert_eq!(s256.finish().len(), 64);
        let mut s256b = Sha256::new();
        s256b.update(&[b'x'; 60]);
        assert_eq!(s256b.finish().len(), 64);
        assert!(hash_fd(-1, false).is_err());
        assert!(hash_fd(-1, true).is_err());
        assert_eq!(shasum_tool(&sv(&["-a", "1", &f1_s]), &mut io), Some(0));
        assert_eq!(shasum_tool(&sv(&["-a1", &f1_s]), &mut io), Some(0));
        assert_eq!(shasum_tool(&sv(&["-a256", &f1_s]), &mut io), Some(0));
        assert!(shasum_tool(&sv(&["-a512", &f1_s]), &mut io).is_none());
        assert_eq!(shasum_tool(&sv(&["-a", "256", &f1_s]), &mut io), Some(0));
        assert!(shasum_tool(&sv(&["-a", "512", &f1_s]), &mut io).is_none());
        assert!(shasum_tool(&sv(&["-Z"]), &mut io).is_none());
        assert_eq!(shasum_tool(&sv(&[&missing_s]), &mut io), Some(1));

        assert!(cp_tool(&sv(&[&f1_s, &dir.to_string_lossy()]), &mut io).is_none());
        assert!(date_tool(&sv(&["-u", "+%Y"]), &mut io).is_none());
        assert!(date_tool(&sv(&["-r", "0"]), &mut io).is_none());

        assert!(timeout_tool(&sv(&[]), &mut io).is_none());
        assert!(timeout_tool(&sv(&["bad", "true"]), &mut io).is_none());
        assert_eq!(timeout_tool(&sv(&["5", "/usr/bin/true"]), &mut io), Some(0));
        assert_eq!(
            timeout_tool(&sv(&["0.02", "/bin/sleep", "5"]), &mut io),
            Some(124)
        );
        assert_eq!(
            timeout_tool(
                &sv(&["0.02", "/bin/sh", "-c", "trap '' TERM; sleep 5"]),
                &mut io
            ),
            Some(124)
        );

        // Close split gaps in `tools.rs`: happy paths for `cat`, `wc`, `head`, `tail`, `ls`, `cp`, `base64`, `date`, `sleep`
        let f2 = dir.join("f2.txt");
        std::fs::write(&f2, "line1\nline2\nline3\nline4\n").unwrap();
        let f2_s = f2.to_string_lossy().into_owned();
        let cp_dst = dir.join("f2_copy.txt");
        let cp_dst_s = cp_dst.to_string_lossy().into_owned();
        assert_eq!(
            run_tool("cat", &sv(&[&f1_s, &f2_s]), &mut io, false),
            Some(0)
        );
        assert_eq!(
            run_tool("wc", &sv(&["-l", "-w", "-c", &f1_s, &f2_s]), &mut io, false),
            Some(0)
        );
        let _ = run_tool("wc", &sv(&["-m", &f2_s]), &mut io, false);
        assert_eq!(
            run_tool("head", &sv(&["-n", "2", &f1_s, &f2_s]), &mut io, false),
            Some(0)
        );
        let _ = run_tool("head", &sv(&["-c", "4", &f2_s]), &mut io, false);
        assert_eq!(
            run_tool("tail", &sv(&["-n", "2", &f1_s, &f2_s]), &mut io, false),
            Some(0)
        );
        assert_eq!(
            run_tool("tail", &sv(&["-n", "+2", &f2_s]), &mut io, false),
            Some(0)
        );
        let _ = run_tool("tail", &sv(&["-c", "5", &f2_s]), &mut io, false);
        assert_eq!(
            run_tool("ls", &sv(&["-la", &dir.to_string_lossy()]), &mut io, false),
            Some(0)
        );
        let _ = run_tool("ls", &sv(&["-1", &f2_s]), &mut io, false);
        assert_eq!(
            run_tool("ls", &sv(&[&dir.to_string_lossy()]), &mut io, false),
            Some(0)
        );
        assert_eq!(
            run_tool("cp", &sv(&[&f2_s, &cp_dst_s]), &mut io, false),
            Some(0)
        );
        let _ = run_tool(
            "cp",
            &sv(&[
                "-R",
                &dir.to_string_lossy(),
                &dir.join("sub_cp").to_string_lossy(),
            ]),
            &mut io,
            false,
        );
        assert_eq!(
            run_tool("base64", &sv(&["-i", &f2_s]), &mut io, false),
            Some(0)
        );
        let b64f = dir.join("b64.txt");
        std::fs::write(&b64f, "aGVsbG8K\n").unwrap();
        assert_eq!(
            run_tool(
                "base64",
                &sv(&["-D", "-i", &b64f.to_string_lossy()]),
                &mut io,
                false
            ),
            Some(0)
        );
        assert_eq!(
            run_tool("date", &sv(&["+%Y-%m-%d"]), &mut io, false),
            Some(0)
        );
        assert_eq!(run_tool("sleep", &sv(&["0.001"]), &mut io, false), Some(0));

        // Wave I: `base64_encode` padding lengths (0, 1, 2 mod 3) + `shasum_tool` on directory
        for (i, data) in [&b"a"[..], &b"ab"[..], &b"abc"[..], &b"abcd"[..]]
            .iter()
            .enumerate()
        {
            let bf = dir.join(format!("b_{i}.bin"));
            std::fs::write(&bf, data).unwrap();
            assert_eq!(
                run_tool(
                    "base64",
                    &sv(&["-i", &bf.to_string_lossy()]),
                    &mut io,
                    false
                ),
                Some(0)
            );
        }
        assert_eq!(
            shasum_tool(&sv(&[&dir.to_string_lossy()]), &mut io),
            Some(1)
        );

        // Wave P: `cp_tool` edge paths (dir src, same-file dst, unwritable src, dir target, bad dst),
        // `shasum_tool` invalid flag & `sleep_tool` zero duration
        assert_eq!(
            cp_tool(&sv(&[&dir.to_string_lossy(), &cp_dst_s]), &mut io),
            None
        );
        assert_eq!(cp_tool(&sv(&[&f2_s, &f2_s]), &mut io), None);
        let cp_dir = dir.join("cp_into");
        std::fs::create_dir_all(&cp_dir).unwrap();
        let cp_same_target = cp_dir.join("f2.txt");
        let _ = std::fs::hard_link(&f2, &cp_same_target);
        assert_eq!(
            cp_tool(&sv(&[&f2_s, &cp_dir.to_string_lossy()]), &mut io),
            None
        );
        let no_read_f = dir.join("cp_noread.txt");
        std::fs::write(&no_read_f, "secret").unwrap();
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&no_read_f, std::fs::Permissions::from_mode(0o000));
        assert_eq!(
            cp_tool(&sv(&[&no_read_f.to_string_lossy(), &cp_dst_s]), &mut io),
            Some(1)
        );
        let _ = std::fs::set_permissions(&no_read_f, std::fs::Permissions::from_mode(0o644));
        assert_eq!(
            cp_tool(&sv(&[&f2_s, "/dev/null/no_such_cp_dst"]), &mut io),
            Some(1)
        );
        assert_eq!(shasum_tool(&sv(&["-Z"]), &mut io), None);
        assert_eq!(shasum_tool(&sv(&["-a", "512"]), &mut io), None);
        assert_eq!(sleep_tool(&sv(&["0"])), Some(0));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

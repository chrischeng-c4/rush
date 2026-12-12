//! Common external commands that the shell runs inside its own process.
//!
//! Each tool accepts only a narrow set of arguments. For anything else `run` returns
//! `None` before it reads or writes, and the shell starts the real program.

use crate::sys::{self, Io};

const TOOLS: &[&str] = &["basename", "cat", "dirname", "grep", "head", "ls", "mkdir", "tail", "touch", "wc"];

pub fn is_tool(name: &str) -> bool {
    let n = name.len();
    (2..=8).contains(&n) && TOOLS.contains(&name)
}

pub fn run(name: &str, args: &[String], io: &mut Io) -> Option<i32> {
    match name {
        "cat" => cat(args, io),
        "wc" => wc(args, io),
        "head" => head(args, io),
        "tail" => tail(args, io),
        "basename" => basename(args, io),
        "dirname" => dirname(args, io),
        "mkdir" => mkdir(args, io),
        "touch" => touch(args, io),
        "grep" => grep(args, io),
        "ls" => ls(args, io),
        _ => None,
    }
}

fn msg(io: &mut Io, text: &str) {
    io.flush();
    sys::err_raw(text);
}

fn open_read(path: &str) -> Result<i32, i32> {
    let fd = sys::open(path, libc::O_RDONLY | libc::O_CLOEXEC, 0);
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

fn stat(path: &str) -> Option<libc::stat> {
    let c = sys::cstr(path);
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::stat(c.as_ptr(), &mut st) == 0 {
            Some(st)
        } else {
            None
        }
    }
}

fn is_dir(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFDIR
}

fn is_reg(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFREG
}

/// Copy a descriptor to the output. Returns the errno of a failed read.
fn copy_fd(fd: i32, io: &mut Io) -> Result<(), i32> {
    let mut buf = vec![0u8; 65536];
    loop {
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

fn cat(args: &[String], io: &mut Io) -> Option<i32> {
    if args.iter().any(|a| a.starts_with('-') && a != "-") {
        return None;
    }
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

fn wc(args: &[String], io: &mut Io) -> Option<i32> {
    let mut lines = false;
    let mut bytes = false;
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
                _ => return None,
            }
        }
        i += 1;
    }
    if !lines && !bytes {
        return None;
    }
    let files = &args[i..];
    if files.iter().any(|f| f.starts_with('-')) {
        return None;
    }
    let count = |fd: i32| -> Result<(u64, u64), i32> {
        if !lines {
            if let Some(st) = fstat(fd) {
                if is_reg(&st) {
                    return Ok((0, st.st_size as u64));
                }
            }
        }
        let mut buf = vec![0u8; 65536];
        let (mut l, mut c) = (0u64, 0u64);
        loop {
            let n = sys::read_fd(fd, &mut buf);
            if n < 0 {
                return Err(sys::errno());
            }
            if n == 0 {
                return Ok((l, c));
            }
            c += n as u64;
            if lines {
                l += count_lines(&buf[..n as usize]);
            }
        }
    };
    let emit = |io: &mut Io, l: u64, c: u64, name: Option<&str>| {
        let mut s = String::new();
        if lines {
            s.push_str(&format!(" {l:>7}"));
        }
        if bytes {
            s.push_str(&format!(" {c:>7}"));
        }
        if let Some(n) = name {
            s.push(' ');
            s.push_str(n);
        }
        s.push('\n');
        io.str(&s);
    };
    if files.is_empty() {
        return Some(match count(0) {
            Ok((l, c)) => {
                emit(io, l, c, None);
                0
            }
            Err(e) => {
                msg(io, &format!("wc: stdin: read: {}", sys::strerror(e)));
                1
            }
        });
    }
    let mut st = 0;
    let (mut tl, mut tc) = (0u64, 0u64);
    for f in files {
        let r = match open_read(f) {
            Ok(fd) => {
                let r = count(fd).map_err(|e| (e, "read"));
                sys::close(fd);
                r
            }
            Err(e) => Err((e, "open")),
        };
        match r {
            Ok((l, c)) => {
                tl += l;
                tc += c;
                emit(io, l, c, Some(f));
            }
            Err((e, what)) => {
                msg(io, &format!("wc: {f}: {what}: {}", sys::strerror(e)));
                st = 1;
            }
        }
    }
    if files.len() > 1 {
        emit(io, tl, tc, Some("total"));
    }
    Some(st)
}

enum Count {
    /// The first or last N lines.
    N(u64),
    /// From line N to the end (`tail -n +N`).
    From(u64),
}

/// Parse `[-n N | -nN | -N] [file]`.
fn line_args(args: &[String], plus_ok: bool) -> Option<(Count, Option<&String>)> {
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
    if rest.len() > 1 || rest.iter().any(|f| f.starts_with('-')) {
        return None;
    }
    Some((count, rest.first()))
}

fn head(args: &[String], io: &mut Io) -> Option<i32> {
    let (count, file) = line_args(args, false)?;
    let n = match count {
        Count::N(n) if n > 0 => n,
        _ => return None,
    };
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
    let mut buf = vec![0u8; 32768];
    let mut left = n;
    let mut st = 0;
    'outer: loop {
        let got = sys::read_fd(fd, &mut buf);
        if got < 0 {
            let name = file.map(|s| s.as_str()).unwrap_or("stdin");
            msg(io, &format!("head: {name}: {}", sys::strerror(sys::errno())));
            st = 1;
            break;
        }
        if got == 0 {
            break;
        }
        let chunk = &buf[..got as usize];
        let mut start = 0;
        while let Some(p) = chunk[start..].iter().position(|c| *c == b'\n') {
            start += p + 1;
            left -= 1;
            if left == 0 {
                io.write(&chunk[..start]);
                break 'outer;
            }
        }
        io.write(chunk);
    }
    if fd != 0 {
        sys::close(fd);
    }
    Some(st)
}

const TAIL_MAX: i64 = 8 << 20;

fn tail(args: &[String], io: &mut Io) -> Option<i32> {
    let (count, file) = line_args(args, true)?;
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
    let start = match count {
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
    };
    io.write(&data[start..]);
    Some(0)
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
        let c = sys::cstr(p);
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
                let shown = if e == libc::ENOENT || e == libc::ENOTDIR { dirname_of(d) } else { d.clone() };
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
        let c = sys::cstr(a);
        let mut ok = unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), std::ptr::null(), 0) == 0 };
        if !ok && sys::errno() == libc::ENOENT {
            let fd = sys::open(a, libc::O_WRONLY | libc::O_CREAT | libc::O_CLOEXEC, 0o666);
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

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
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
        match hay[i..=last_start].iter().position(|c| *c == first) {
            None => return None,
            Some(p) => {
                i += p;
                if &hay[i + 1..i + n] == &needle[1..] {
                    return Some(i);
                }
                i += 1;
            }
        }
    }
    None
}

fn find_ci(hay: &[u8], needle_lower: &[u8]) -> Option<usize> {
    let n = needle_lower.len();
    if n > hay.len() {
        return None;
    }
    let first = needle_lower[0];
    let upper = first.to_ascii_uppercase();
    let last_start = hay.len() - n;
    let mut i = 0;
    while i <= last_start {
        match hay[i..=last_start].iter().position(|c| *c == first || *c == upper) {
            None => return None,
            Some(p) => {
                i += p;
                if hay[i..i + n].iter().zip(needle_lower).all(|(a, b)| a.to_ascii_lowercase() == *b) {
                    return Some(i);
                }
                i += 1;
            }
        }
    }
    None
}

struct Grep {
    needle: Vec<u8>,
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
        let m = if self.ci { find_ci(line, &self.needle).is_some() } else { find(line, &self.needle).is_some() };
        m != self.invert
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
                let start = data[pos..k].iter().rposition(|c| *c == b'\n').map(|p| pos + p + 1).unwrap_or(pos);
                let end = data[k..].iter().position(|c| *c == b'\n').map(|p| k + p).unwrap_or(data.len());
                if end < k + self.needle.len() {
                    // the match crosses a line end: it is not a match
                    pos = end + 1;
                    continue;
                }
                self.select(&data[start..end], io);
                pos = end + 1;
            }
            return;
        }
        while pos < data.len() && !self.stop {
            let end = data[pos..].iter().position(|c| *c == b'\n').map(|p| pos + p).unwrap_or(data.len());
            self.lineno += 1;
            let line = &data[pos..end];
            if self.hit(line) {
                self.select(line, io);
            }
            pos = end + 1;
        }
    }
}

fn grep(args: &[String], io: &mut Io) -> Option<i32> {
    if std::env::var_os("GREP_OPTIONS").is_some() {
        return None;
    }
    let mut g = Grep {
        needle: Vec::new(),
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
    if rest.len() > 1 || pat.is_empty() || pat.contains('\n') || rest.iter().any(|f| f.starts_with('-')) {
        return None;
    }
    if !fixed && pat.bytes().any(|c| b"\\^$.[]*+?(){}|".contains(&c)) {
        return None;
    }
    if g.ci && !pat.is_ascii() {
        return None;
    }
    g.needle = if g.ci { pat.to_ascii_lowercase().into_bytes() } else { pat.clone().into_bytes() };
    let file = rest.first();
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
            msg(io, &format!("grep: {name}: {}", sys::strerror(sys::errno())));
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
            if got.contains(&0) {
                if fd != 0 {
                    // a binary file: the real grep handles it
                    sys::close(fd);
                    return None;
                }
                g.binary = !g.count && !g.quiet;
            }
        }
        buf.extend_from_slice(got);
        if let Some(last) = buf.iter().rposition(|c| *c == b'\n') {
            g.feed(&buf[..=last], io);
            buf.drain(..=last);
        }
        if g.stop {
            break;
        }
    }
    if !buf.is_empty() && !g.stop {
        g.feed(&buf, io);
    }
    if fd != 0 {
        sys::close(fd);
    }
    if g.binary && g.matched > 0 {
        io.str("Binary file (standard input) matches\n");
    } else if g.count {
        io.str(&format!("{}\n", g.matched));
    }
    Some(if g.matched > 0 { 0 } else { 1 })
}

// ---------- ls ----------

/// `ls` sorts with `strcoll`. In the C locale that is the order of the bytes.
fn byte_order_locale() -> bool {
    let pick = ["LC_ALL", "LC_COLLATE", "LANG"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()));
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
        libc::setlocale(libc::LC_CTYPE, b"\0".as_ptr() as *const libc::c_char);
        libc::setlocale(libc::LC_COLLATE, b"\0".as_ptr() as *const libc::c_char);
    }
    let mut keyed: Vec<(std::ffi::CString, Vec<u8>)> =
        std::mem::take(names).into_iter().map(|n| (std::ffi::CString::new(n.clone()).unwrap_or_default(), n)).collect();
    keyed.sort_by(|a, b| unsafe { libc::strcoll(a.0.as_ptr(), b.0.as_ptr()) }.cmp(&0).then_with(|| a.1.cmp(&b.1)));
    *names = keyed.into_iter().map(|k| k.1).collect();
}

fn ls(args: &[String], io: &mut Io) -> Option<i32> {
    if !io.capture && sys::isatty(1) {
        return None;
    }
    let mut all = false;
    let mut almost = false;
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
        if name.first() == Some(&b'.') && !all && !almost {
            continue;
        }
        names.push(name);
    }
    sort_names(&mut names);
    let mut out = Vec::with_capacity(names.iter().map(|n| n.len() + 1).sum());
    for n in &names {
        out.extend_from_slice(n);
        out.push(b'\n');
    }
    io.write(&out);
    Some(0)
}

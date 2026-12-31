//! A search of several files, or of folders, in place of the `grep` function of Claude
//! Code.
//!
//! The ugrep of the function searches in several threads: the order of the files in its
//! output changes from run to run. rush has a fixed order: the files of the command in
//! the order of the command, and in a folder the names sorted by their bytes, depth
//! first. The lines of one file are those of ugrep.
//!
//! rush lists all the folders first: names and `.gitignore` files, not the files that
//! are searched. Every reason that a folder gives to leave the whole search to zsh is
//! known then, before the first byte of output: after output, zsh must not run the
//! search again. Then the files are read and printed one by one. A file that rush can
//! read in another way than ugrep is given to the function by itself, and its output
//! takes the place of the file.

use crate::agent::{same_file, GrepArgs};
use crate::agent_ignore::{self as ignore, Rules};
use crate::regex::{self, Regex};
use crate::sys;
use crate::text::{self, Locale};
use crate::tools::{find, find_ci};
use std::collections::VecDeque;

/// ugrep takes a file for a binary file if a NUL is in this many bytes at the start.
const BINARY_WINDOW: usize = 256 << 10;
/// A file that is larger is given to the function, which does not read it at once.
const MAX_FILE: u64 = 64 << 20;
/// The output is written in pieces of this size.
const PIECE: usize = 32 << 10;

/// The folders that the function excludes.
const VCS_DIRS: &[&str] = &[".git", ".svn", ".hg", ".bzr", ".jj", ".sl"];

/// The reason why zsh runs the function.
pub type Zsh = &'static str;

/// Runs the function of the snapshot with these arguments, and returns its status and
/// its standard output.
pub type Child<'c> = dyn FnMut(&[String]) -> Option<(i32, Vec<u8>)> + 'c;

/// The parts of a glob of `--include`, `--exclude` or `--exclude-dir` that rush reads as
/// ugrep does: ordinary characters and `*`.
pub fn glob_ok(glob: &str) -> bool {
    !glob.is_empty()
        && !glob.contains("**")
        && glob
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'*'))
}

fn glob_match(glob: &[u8], name: &[u8]) -> bool {
    let (mut g, mut n) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while n < name.len() {
        if g < glob.len() && glob[g] == b'*' {
            back = Some((g, n));
            g += 1;
        } else if g < glob.len() && glob[g] == name[n] {
            g += 1;
            n += 1;
        } else if let Some((bg, bn)) = back {
            back = Some((bg, bn + 1));
            g = bg + 1;
            n = bn + 1;
        } else {
            return false;
        }
    }
    glob[g..].iter().all(|c| *c == b'*')
}

fn any_match(globs: &[&str], name: &str) -> bool {
    globs
        .iter()
        .any(|g| glob_match(g.as_bytes(), name.as_bytes()))
}

enum Item {
    File(String),
    /// A folder of the command with `-l` or `-L` and no `-r`: ugrep only names it.
    Folder(String),
    /// A warning about a folder, at its place in the list.
    Warning(String),
}

/// The number of folders, one in the other, that ugrep reads.
const MAX_LEVEL: usize = 100;

/// The files of a search in their order (depth first, names by their bytes), listed
/// before the first output.
struct Walk<'a> {
    args: &'a GrepArgs<'a>,
    rules: Rules,
    items: Vec<Item>,
    /// The messages for top-level paths that are not there or cannot be read.
    errors: Vec<String>,
    /// A folder cannot be read.
    denied: bool,
    /// The files of the command that are there, and true if a folder is one of the
    /// arguments.
    named: usize,
    folders: bool,
}

impl Walk<'_> {
    fn included(&self, name: &str) -> bool {
        self.args.include.is_empty() || any_match(&self.args.include, name)
    }

    fn expand_dir(&mut self, dir: &str, prefix: &str, level: usize) -> Result<(), Zsh> {
        if level > MAX_LEVEL {
            return Err("a tree deeper than ugrep reads");
        }
        const CANNOT: Zsh = "a folder cannot be read";
        let list = match std::fs::read_dir(dir) {
            Ok(list) => list,
            Err(e) if e.raw_os_error() == Some(libc::EACCES) => {
                self.denied = true;
                let name = prefix.strip_suffix('/').unwrap_or(dir);
                self.items.push(Item::Warning(format!(
                    "ugrep: warning: cannot open directory {name}: Permission denied\n"
                )));
                return Ok(());
            }
            Err(_) => return Err(CANNOT),
        };
        let mut entries = Vec::new();
        for entry in list {
            let entry = entry.map_err(|_| CANNOT)?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "a file name is not UTF-8")?;
            if name.contains('\n') {
                return Err("a file name has a newline");
            }
            entries.push((name, entry.file_type().map_err(|_| CANNOT)?));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let above = self.rules.len();
        if entries.iter().any(|e| e.0 == ".gitignore") {
            self.rules.read(dir, prefix)?;
        }
        for (name, kind) in entries {
            let shown = format!("{prefix}{name}");
            let taken_back = match self.rules.decide(&name, &shown, kind.is_dir()) {
                Some(ignore::Decision::Ignored) => continue,
                Some(ignore::Decision::TakenBack) => true,
                None => false,
            };
            if kind.is_dir() {
                // a `!' line takes a folder back even from the list of the function
                // without `-r` only the files of the folder itself are searched
                if self.args.recursive()
                    && (taken_back
                        || !(VCS_DIRS.contains(&name.as_str())
                            || any_match(&self.args.exclude_dir, &name)))
                {
                    let path = format!("{dir}/{name}");
                    self.expand_dir(&path, &format!("{shown}/"), level + 1)?;
                }
            } else if kind.is_file() {
                if self.included(&name) && (taken_back || !any_match(&self.args.exclude, &name)) {
                    self.items.push(Item::File(shown));
                }
            } else if kind.is_symlink() && self.args.has('R') {
                return Err("a symbolic link in a search with -R");
            }
        }
        self.rules.truncate(above);
        Ok(())
    }

    /// For `-q` after a match: the files from `from` on that cannot be read, and the
    /// warnings about folders.
    fn check_remaining_access(
        &self,
        from: usize,
        silent: bool,
        out: &mut Output,
        failed: &mut bool,
    ) {
        for item in &self.items[from..] {
            match item {
                Item::File(name) => {
                    if unsafe { libc::access(sys::plain(name).as_ptr(), libc::R_OK) } != 0 {
                        let why = sys::strerror(sys::errno());
                        *failed = true;
                        if !silent {
                            out.message(&format!("ugrep: warning: cannot read {name}: {why}\n"));
                        }
                    }
                }
                Item::Warning(msg) if !silent => out.message(msg),
                _ => {}
            }
        }
    }
}

fn walk<'a>(args: &'a GrepArgs<'a>) -> Result<Walk<'a>, Zsh> {
    let recursive = args.recursive();
    // for these the function makes ugrep read the files of the command one by one
    let names_folders = !recursive && (args.has('l') || args.has('L'));
    let home = std::env::var("HOME").unwrap_or_default();
    let parent = home
        .rfind('/')
        .map_or("/", |i| if i == 0 { "/" } else { &home[..i] });
    if home.is_empty() {
        return Err("no home directory");
    }
    let special = [
        home.clone(),
        format!("{home}/Library"),
        parent.to_string(),
        "/".to_string(),
    ];
    // in these directories the function gives more flags to ugrep
    if std::iter::once(&".")
        .chain(&args.operands)
        .any(|p| special.iter().any(|d| same_file(p, d)))
    {
        return Err("the home directory or a directory above it");
    }
    let mut walk = Walk {
        args,
        rules: Rules::default(),
        items: Vec::new(),
        errors: Vec::new(),
        denied: false,
        named: 0,
        folders: false,
    };
    if args.operands.is_empty() {
        if !input_is_null() {
            return Err("no file, and standard input is not /dev/null");
        }
        walk.expand_dir(".", "", 1)?;
        return Ok(walk);
    }
    // ugrep names the missing files before it searches
    let mut there = Vec::new();
    for op in &args.operands {
        if op.is_empty() || op.contains("//") || op.contains('\n') {
            return Err("the form of a path");
        }
        match std::fs::metadata(op) {
            Ok(meta) => there.push((*op, meta)),
            Err(e) => {
                let why = match e.raw_os_error() {
                    Some(libc::ENOENT) => "No such file or directory",
                    Some(libc::ENOTDIR) => "Not a directory",
                    Some(libc::EACCES) => "Permission denied",
                    _ => return Err("a path cannot be read"),
                };
                walk.errors.push(format!("ugrep: warning: {op}: {why}\n"));
            }
        }
    }
    for (op, meta) in there {
        if meta.is_dir() {
            walk.folders = true;
            if names_folders {
                if op.split('/').any(|p| VCS_DIRS.contains(&p)) {
                    return Err("a folder of version control");
                }
                walk.items
                    .push(Item::Folder(op.trim_end_matches('/').to_string()));
                continue;
            }
            if op.split('/').any(|p| VCS_DIRS.contains(&p)) {
                return Err("a folder of version control");
            }
            let dir = op.strip_suffix('/').unwrap_or(op);
            // `--exclude-dir` is about the last name of the path
            let last = dir.rsplit('/').next().unwrap_or(dir);
            if dir != "." && any_match(&args.exclude_dir, last) {
                continue;
            }
            let prefix = if *dir == *"." {
                String::new()
            } else {
                format!("{dir}/")
            };
            walk.expand_dir(dir, &prefix, 1)?;
        } else if meta.is_file() || is_null(&meta) {
            walk.named += 1;
            // the lines of `.gitignore' are not about the files of the command
            let name = op.rsplit('/').next().unwrap_or(op);
            if walk.included(name) && !any_match(&args.exclude, name) {
                walk.items.push(Item::File(op.to_string()));
            }
        } else {
            return Err("not a regular file");
        }
    }
    Ok(walk)
}

/// Strings of which a line with a match has at least one. `None` if rush knows none.
fn required(pattern: &str, fixed: bool, ere: bool) -> Option<Vec<Vec<u8>>> {
    if fixed {
        return Some(vec![pattern.as_bytes().to_vec()]);
    }
    let b = pattern.as_bytes();
    if b.contains(&b'(') {
        return None;
    }
    let mut branches = Vec::new();
    // the longest run of ordinary characters of the branch, and the run that grows
    let (mut best, mut run): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let mut i = 0;
    loop {
        let c = b.get(i).copied();
        let end_of_branch = match c {
            None => true,
            Some(b'|') => ere,
            Some(b'\\') => !ere && b.get(i + 1) == Some(&b'|'),
            _ => false,
        };
        let mut literal = None;
        if !end_of_branch {
            match c.unwrap() {
                b'\\' => {
                    i += 1;
                    if let Some(c @ (b'.' | b'*' | b'|')) = b.get(i) {
                        literal = Some(*c)
                    }
                }
                b'[' => {
                    i += b[i..]
                        .iter()
                        .position(|c| *c == b']')
                        .unwrap_or(b.len() - i)
                }
                // the character before can be absent
                b'*' | b'?' => {
                    run.pop();
                }
                b'.' | b'^' | b'$' | b'+' => {}
                c => literal = Some(c),
            }
        }
        // a run ends before a part that is not one ordinary character
        let next_is_optional = matches!(b.get(i + 1), Some(b'*' | b'?'));
        match literal {
            Some(c) if !next_is_optional => run.push(c),
            _ => {
                if run.len() > best.len() {
                    best = run.clone();
                }
                run.clear();
            }
        }
        if end_of_branch {
            if best.is_empty() {
                return None;
            }
            branches.push(std::mem::take(&mut best));
            match c {
                None => return Some(branches),
                Some(b'\\') => i += 1,
                _ => {}
            }
        }
        i += 1;
    }
}

enum Matcher {
    Fixed(Vec<u8>),
    /// One for each branch of a `\|` of a basic pattern.
    Re(Vec<Regex>),
}

/// rush cannot be sure what ugrep does with this file or line.
struct Unsure(Zsh);

struct Query {
    matcher: Matcher,
    required: Option<Vec<Vec<u8>>>,
    ignore_case: bool,
    /// The pattern is ordinary characters only.
    literal: bool,
    /// `-w`, `-x`, and a `$` at the end of the pattern.
    word: bool,
    line: bool,
    at_end: bool,
}

fn word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// For `-w`: true if the match at `s..e` is a word. Another character than ASCII next
/// to it or at its ends, or an end of the match that is not part of a word: ugrep can
/// see it in another way.
fn whole_word(line: &[u8], s: usize, e: usize) -> Result<bool, Unsure> {
    let before = s.checked_sub(1).map(|i| line[i]);
    let after = line.get(e).copied();
    if before.is_some_and(word_byte) || after.is_some_and(word_byte) {
        return Ok(false);
    }
    if before.is_some_and(|c| c >= 0x80)
        || after.is_some_and(|c| c >= 0x80)
        || e == s
        || !word_byte(line[s])
        || !word_byte(line[e - 1])
    {
        return Err(Unsure("-w next to other characters"));
    }
    Ok(true)
}

impl Query {
    fn new(args: &GrepArgs) -> Result<Query, Zsh> {
        if text::locale("LC_CTYPE") == Locale::Other {
            return Err("the locale");
        }
        let (fixed, ere, ci) = (args.has('F'), args.has('E'), args.has('i'));
        let p = args.pattern;
        let special = p.bytes().any(|c| b"\\^$.[]*+?(){}|".contains(&c));
        let literal = fixed || !special;
        let matcher = if literal {
            Matcher::Fixed(if ci {
                p.to_ascii_lowercase().into_bytes()
            } else {
                p.as_bytes().to_vec()
            })
        } else {
            // `\|` is only between whole branches (`grep_pattern_ok`)
            let branches: Vec<&str> = if ere {
                vec![p]
            } else {
                p.split("\\|").collect()
            };
            // ugrep reads UTF-8 in every locale
            let compiled: Option<Vec<Regex>> = branches
                .iter()
                .map(|b| regex::compile(b, ere, ci, true))
                .collect();
            Matcher::Re(compiled.ok_or("the pattern")?)
        };
        Ok(Query {
            matcher,
            required: required(p, fixed, ere),
            ignore_case: ci,
            literal,
            word: args.has('w'),
            line: args.has('x'),
            at_end: !fixed && p.ends_with('$'),
        })
    }

    /// The matches of a line one after another: the leftmost, and the longest of those.
    fn finder<'a>(&'a self, line: &'a [u8]) -> impl FnMut(usize) -> Option<(usize, usize)> + 'a {
        let mut finders: Vec<regex::Finder> = match &self.matcher {
            Matcher::Fixed(_) => Vec::new(),
            Matcher::Re(all) => all.iter().map(|r| r.finder(line)).collect(),
        };
        move |from| match &self.matcher {
            Matcher::Fixed(_) => self.find(line, from),
            Matcher::Re(_) => finders
                .iter_mut()
                .filter_map(|f| f.find(from))
                .min_by_key(|(s, e)| (*s, usize::MAX - e)),
        }
    }

    /// The next match at or after `from`.
    fn find(&self, line: &[u8], from: usize) -> Option<(usize, usize)> {
        match &self.matcher {
            Matcher::Fixed(n) => {
                let hay = &line[from..];
                let at = if self.ignore_case {
                    find_ci(hay, n)
                } else {
                    find(hay, n)
                };
                at.map(|k| (from + k, from + k + n.len()))
            }
            // the leftmost match, and the longest of those
            Matcher::Re(all) => all
                .iter()
                .filter_map(|r| r.find(line, from))
                .min_by_key(|(s, e)| (*s, usize::MAX - e)),
        }
    }

    fn matches_here(&self, line: &[u8]) -> Result<bool, Unsure> {
        if self.line {
            return Ok(self.find(line, 0) == Some((0, line.len())));
        }
        if !self.word {
            return Ok(match &self.matcher {
                Matcher::Fixed(_) => self.find(line, 0).is_some(),
                Matcher::Re(all) => all.iter().any(|r| r.is_match(line)),
            });
        }
        let all = match &self.matcher {
            Matcher::Fixed(_) => {
                let mut doubt = None;
                let mut from = 0;
                while let Some((s, e)) = self.find(line, from) {
                    match whole_word(line, s, e) {
                        Ok(true) => return Ok(true),
                        Ok(false) => {}
                        Err(why) => doubt = Some(why),
                    }
                    if s >= line.len() {
                        break;
                    }
                    from = s + 1;
                }
                return doubt.map_or(Ok(false), Err);
            }
            Matcher::Re(all) => all,
        };
        // any match of the line that is a word, in one pass for each question:
        // `whole_word` for all matches at once
        let byte = |i: usize| line.get(i).copied();
        let before = |s: usize| s.checked_sub(1).and_then(byte);
        let clean = |c: Option<u8>| c.is_none_or(|c| c < 0x80 && !word_byte(c));
        let starts = |s: usize| clean(before(s)) && byte(s).is_some_and(word_byte);
        let ends = |e: usize| clean(byte(e)) && before(e).is_some_and(word_byte);
        if all.iter().any(|r| r.any_match(line, starts, ends)) {
            return Ok(true);
        }
        // a match that is not a word only because of what rush cannot judge
        let free = |c: Option<u8>| !c.is_some_and(word_byte);
        if all
            .iter()
            .any(|r| r.any_match(line, |s| free(before(s)), |e| free(byte(e))))
        {
            return Err(Unsure("-w next to other characters"));
        }
        Ok(false)
    }

    /// True if the line has a match. `newline`: the line ends with one.
    fn matches(&self, line: &[u8], newline: bool) -> Result<bool, Unsure> {
        if self.matches_here(line)? {
            return Ok(true);
        }
        // for ugrep the end of a line is also before `\r\n`
        match line.strip_suffix(b"\r") {
            Some(short) if newline && (self.at_end || self.line) => self.matches_here(short),
            _ => Ok(false),
        }
    }

    /// Why rush cannot read this text as ugrep does, if it cannot. `invert`: `-v`.
    fn unsure(&self, data: &[u8], invert: bool) -> Option<Zsh> {
        if self.literal && !self.ignore_case {
            return None;
        }
        if data.is_ascii() {
            return None;
        }
        // the long s, the Kelvin sign and the two forms of i match ASCII letters when
        // the case is not used
        if self.ignore_case
            && [&b"\xc5\xbf"[..], b"\xe2\x84\xaa", b"\xc4\xb0", b"\xc4\xb1"]
                .iter()
                .any(|s| find(data, s).is_some())
        {
            return Some("-i and a letter that matches an ASCII letter");
        }
        // only a line that can match, or every line with -v
        if !self.literal
            && std::str::from_utf8(data).is_err()
            && data
                .split(|c| *c == b'\n')
                .any(|l| (invert || self.can_match(l)) && std::str::from_utf8(l).is_err())
        {
            return Some("a pattern and text that is not UTF-8");
        }
        None
    }

    /// False if no line of the data can match.
    fn can_match(&self, data: &[u8]) -> bool {
        match &self.required {
            None => true,
            Some(strings) => strings.iter().any(|s| {
                if self.ignore_case {
                    find_ci(data, &s.to_ascii_lowercase()).is_some()
                } else {
                    find(data, s).is_some()
                }
            }),
        }
    }
}

/// The text of a file with the byte order mark of UTF-16 or UTF-32, as UTF-8, which is
/// what ugrep searches. `None`: the file has no such mark. `Some(Err)`: it is not text.
fn decode(data: &[u8]) -> Option<Result<Vec<u8>, ()>> {
    let (width, big) = if data.starts_with(b"\xff\xfe\0\0") {
        (4, false)
    } else if data.starts_with(b"\0\0\xfe\xff") {
        (4, true)
    } else if data.starts_with(b"\xff\xfe") {
        (2, false)
    } else if data.starts_with(b"\xfe\xff") {
        (2, true)
    } else {
        return None;
    };
    let body = &data[width..];
    if !body.len().is_multiple_of(width) {
        return Some(Err(()));
    }
    let unit = |c: &[u8]| {
        c.iter().enumerate().fold(0u32, |v, (i, b)| {
            v | (*b as u32) << (8 * if big { width - 1 - i } else { i })
        })
    };
    let units = body.chunks(width).map(unit);
    let text: Option<String> = if width == 4 {
        units.map(char::from_u32).collect()
    } else {
        char::decode_utf16(units.map(|u| u as u16))
            .map(Result::ok)
            .collect()
    };
    Some(text.map(String::into_bytes).ok_or(()))
}

/// The text that is searched, or why the file needs the function. `None`: a binary file.
fn text_of<'a>(
    query: &Query,
    data: &'a [u8],
    invert: bool,
) -> Option<Result<std::borrow::Cow<'a, [u8]>, Zsh>> {
    use std::borrow::Cow;
    let text: Cow<[u8]> = match decode(data) {
        Some(Ok(text)) => Cow::Owned(text),
        Some(Err(())) => return Some(Err("a file in UTF-16 or UTF-32 that is not text")),
        None => Cow::Borrowed(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data)),
    };
    // a NUL at the start: a binary file, which `-I` leaves out
    if text[..text.len().min(BINARY_WINDOW)].contains(&0) {
        return None;
    }
    Some(match query.unsure(&text, invert) {
        Some(why) => Err(why),
        None => Ok(text),
    })
}

/// What is printed for a file.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Lines,
    Count,
    List,
    Without,
    Quiet,
}

struct Printer<'a> {
    args: &'a GrepArgs<'a>,
    query: Query,
    mode: Mode,
    show_name: bool,
}

impl Printer<'_> {
    fn emit(&self, out: &mut Vec<u8>, name: &str, n: u64, sep: u8, text: &[u8]) {
        if self.show_name {
            out.extend_from_slice(name.as_bytes());
            out.push(sep);
        }
        if self.args.has('n') {
            out.extend_from_slice(n.to_string().as_bytes());
            out.push(sep);
        }
        out.extend_from_slice(text);
        out.push(b'\n');
    }

    /// The output of one file that is not binary. True if a line is selected.
    fn file(&self, name: &str, data: &[u8], out: &mut Vec<u8>) -> Result<bool, Unsure> {
        let only = self.args.has('o') && !self.args.has('v');
        // With `-v`, `-l` and `-q` select a file in which no line matches, and `-L` one
        // in which a line matches.
        let none_match = self.args.has('v') && !matches!(self.mode, Mode::Lines | Mode::Count);
        let invert = self.args.has('v') && !none_match;
        let (before, after) = (self.args.before, self.args.after);
        let context = before > 0 || after > 0;
        // `-m0` is no limit, and `-m` has no effect on `-vc`
        let max = match self.args.max {
            Some(m) if m > 0 && !(invert && self.mode == Mode::Count) => m,
            _ => u64::MAX,
        };
        // the number of the last line that was written, and the lines that can be the
        // context of the next match
        let (mut selected, mut last, mut after_left) = (0u64, 0u64, 0usize);
        let mut queue: VecDeque<(u64, &[u8])> = VecDeque::new();
        let mut number = 0u64;
        let mut pos = 0;
        // no line matches: nothing to look at
        let data = if !invert && !self.query.can_match(data) {
            &data[..0]
        } else {
            data
        };
        while pos < data.len() {
            let (end, newline) = match data[pos..].iter().position(|c| *c == b'\n') {
                Some(p) => (pos + p, true),
                None => (data.len(), false),
            };
            let line = &data[pos..end];
            pos = end + 1;
            number += 1;
            let hit = selected < max && self.query.matches(line, newline)? != invert;
            if hit {
                selected += 1;
                match self.mode {
                    Mode::Count => continue,
                    Mode::Lines => {}
                    _ => return Ok(!none_match),
                }
                if context {
                    let first = queue.front().map_or(number, |q| q.0);
                    if last > 0 && first > last + 1 {
                        out.extend_from_slice(b"--\n");
                    }
                    while let Some((n, l)) = queue.pop_front() {
                        self.emit(out, name, n, b'-', l);
                    }
                    after_left = after;
                }
                if only {
                    if self.query.at_end && line.ends_with(b"\r") {
                        return Err(Unsure("-o, `$' and a line that ends with a return"));
                    }
                    let mut from = 0;
                    let mut find = self.query.finder(line);
                    while from < line.len() {
                        match find(from) {
                            Some((s, e)) if e > s => {
                                self.emit(out, name, number, b':', &line[s..e]);
                                from = e;
                            }
                            _ => break,
                        }
                    }
                } else {
                    self.emit(out, name, number, b':', line);
                }
                last = number;
            } else if self.mode == Mode::Lines && context {
                if after_left > 0 {
                    after_left -= 1;
                    self.emit(out, name, number, b'-', line);
                    last = number;
                } else if before > 0 {
                    if queue.len() == before {
                        queue.pop_front();
                    }
                    queue.push_back((number, line));
                }
            }
            if selected >= max && after_left == 0 {
                break;
            }
        }
        if self.mode == Mode::Count {
            if self.show_name {
                out.extend_from_slice(name.as_bytes());
                out.push(b':');
            }
            // ugrep: with `-v`, a text with no last newline has one line less
            if invert && data.last().is_some_and(|c| *c != b'\n') {
                selected = selected.saturating_sub(1);
            }
            out.extend_from_slice(format!("{selected}\n").as_bytes());
        }
        Ok(none_match || selected > 0)
    }

    /// The arguments for the function, for a search of one file. For a mode that prints
    /// names only, the function counts.
    fn child_args(&self, name: &str) -> Vec<String> {
        let names_only = matches!(self.mode, Mode::List | Mode::Without | Mode::Quiet);
        let mut call: Vec<String> = Vec::new();
        for arg in &self.args.flag_args {
            if !arg.starts_with('-') {
                call.push(arg.to_string());
                continue;
            }
            // no `-r`: the file is one file
            let kept: String = arg
                .chars()
                .filter(|c| {
                    !(matches!(c, 'r' | 'R') || names_only && matches!(c, 'l' | 'L' | 'q' | 'v'))
                })
                .collect();
            if kept != "-" {
                call.push(kept);
            }
        }
        if names_only {
            call.push("-c".into());
        }
        call.push(if self.show_name { "-H" } else { "-h" }.into());
        call.extend(self.args.pattern_args.iter().map(|a| a.to_string()));
        call.push(name.to_string());
        call
    }
}

/// The identity of the file behind a descriptor, if it is a regular file.
fn output_file(fd: i32) -> Result<Option<(u64, u64)>, Zsh> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err("an output is closed");
    }
    Ok((st.st_mode & libc::S_IFMT == libc::S_IFREG).then_some((st.st_dev as u64, st.st_ino)))
}

/// True if the file is also standard output or standard error.
pub fn own_output(path: &str) -> Result<bool, Zsh> {
    use std::os::unix::fs::MetadataExt;
    let outputs = [output_file(1)?, output_file(2)?];
    Ok(std::fs::metadata(path).is_ok_and(|m| outputs.contains(&Some((m.dev(), m.ino())))))
}

/// True if this is `/dev/null`, which ugrep searches as an empty file.
fn is_null(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    meta.file_type().is_char_device()
        && std::fs::metadata("/dev/null").is_ok_and(|n| n.rdev() == meta.rdev())
}

/// With no file, ugrep also searches standard input if that is a pipe or a file.
fn input_is_null() -> bool {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let mut null: libc::stat = unsafe { std::mem::zeroed() };
    let name = sys::plain("/dev/null");
    unsafe {
        libc::fstat(0, &mut st) == 0
            && libc::stat(name.as_ptr(), &mut null) == 0
            && st.st_mode & libc::S_IFMT == libc::S_IFCHR
            && st.st_rdev == null.st_rdev
    }
}

enum Loaded {
    Data,
    /// Not searched: the output of the search, or not a regular file any more.
    Skip,
    Large,
}

/// Reads a file that is searched into `data`.
fn load(path: &str, output: Option<(u64, u64)>, data: &mut Vec<u8>) -> std::io::Result<Loaded> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    // no wait if the file is a fifo now
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if is_null(&meta) {
        data.clear();
        return Ok(Loaded::Data);
    }
    // ugrep does not search its own output
    if !meta.is_file() || output == Some((meta.dev(), meta.ino())) {
        return Ok(Loaded::Skip);
    }
    if meta.len() > MAX_FILE {
        return Ok(Loaded::Large);
    }
    data.clear();
    file.take(MAX_FILE).read_to_end(data)?;
    Ok(Loaded::Data)
}

/// The output of a search. As ugrep does: a reader that is gone does not stop the
/// program with a signal, and then the status is 1.
struct Output {
    buf: Vec<u8>,
    failed: bool,
    /// Something is on standard output or standard error.
    written: bool,
}

impl Output {
    fn flush(&mut self) {
        if !self.buf.is_empty() && !self.failed {
            self.written = true;
            self.failed = !sys::write_all(1, &self.buf);
        }
        self.buf.clear();
    }

    fn message(&mut self, text: &str) {
        self.flush();
        self.written = true;
        sys::write_all(2, text.as_bytes());
    }
}

/// A name that the function can read as something else than a file.
fn odd_name(name: &str) -> bool {
    name.starts_with('-') || name.contains(['$', '^'])
}

/// Search a single already-loaded file buffer without re-reading the file from disk.
pub fn run_single_buffer(args: &GrepArgs, name: &str, data: &[u8]) -> Result<i32, Zsh> {
    let query = Query::new(args)?;
    let mode = if args.has('q') {
        Mode::Quiet
    } else if args.has('l') {
        Mode::List
    } else if args.has('L') {
        Mode::Without
    } else if args.has('c') {
        Mode::Count
    } else {
        Mode::Lines
    };
    let show_name = !args.has('h') && args.has('H');
    let printer = Printer {
        args,
        query,
        mode,
        show_name,
    };
    let text = match text_of(&printer.query, data, args.has('v')) {
        Some(Ok(t)) => t,
        Some(Err(why)) => return Err(why),
        None => return Ok(1),
    };
    let mut out = Output {
        buf: Vec::with_capacity(PIECE.min(data.len() + 64)),
        failed: false,
        written: false,
    };
    let selected = printer
        .file(name, &text, &mut out.buf)
        .map_err(|Unsure(why)| why)?;
    if (mode == Mode::List && selected) || (mode == Mode::Without && !selected) {
        out.buf.extend_from_slice(name.as_bytes());
        out.buf.push(b'\n');
    }
    let old = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    out.flush();
    unsafe { libc::signal(libc::SIGPIPE, old) };
    let found = match mode {
        Mode::Without => !selected,
        _ => selected,
    };
    Ok(if out.failed { 1 } else { i32::from(!found) })
}

/// Runs the search and returns its status, or the reason why zsh runs it. Nothing is
/// written before a reason is returned.
pub fn run(args: &GrepArgs, opt_guard: bool, child: &mut Child) -> Result<i32, Zsh> {
    let stdout = output_file(1)?;
    output_file(2)?;
    let query = Query::new(args)?;
    let walk = walk(args)?;
    // `Q`: not a flag of grep; the output goes to `/dev/null`
    let mode = if args.has('q') || args.has('Q') {
        Mode::Quiet
    } else if args.has('l') {
        Mode::List
    } else if args.has('L') {
        Mode::Without
    } else if args.has('c') {
        Mode::Count
    } else {
        Mode::Lines
    };
    // ugrep shows no name if only one file of the command is there
    let show_name =
        !args.has('h') && (args.has('H') || args.recursive() || walk.folders || walk.named > 1);
    let printer = Printer {
        args,
        query,
        mode,
        show_name,
    };

    let old = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let mut out = Output {
        buf: Vec::with_capacity(PIECE + 4096),
        failed: false,
        written: false,
    };
    let status = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        search(&printer, &walk, stdout, opt_guard, &mut out, child)
    }));
    let status = status.unwrap_or_else(|panic| {
        if !out.written {
            std::panic::resume_unwind(panic);
        }
        out.buf.clear();
        out.message("rush: grep: internal error, the result is incomplete\n");
        Ok(2)
    });
    unsafe { libc::signal(libc::SIGPIPE, old) };
    status
}

fn search(
    printer: &Printer,
    walk: &Walk,
    stdout: Option<(u64, u64)>,
    opt_guard: bool,
    out: &mut Output,
    child: &mut Child,
) -> Result<i32, Zsh> {
    // Under Claude Code 2.1.358's option guard, verify before writing any output
    // that single-file delegation flags (e.g. added `-H`, `-h`, `-c`) will not
    // collide with files in `.`. If they could, let zsh run the original command.
    if opt_guard {
        let call = printer.child_args("x");
        let refs: Vec<&str> = call[..call.len() - 1].iter().map(String::as_str).collect();
        if crate::agent::grep_opt_guard_collision(&refs).is_some() {
            return Err("a generated flag collides with a file name");
        }
    }
    let args = printer.args;
    let mode = printer.mode;
    // no messages about files with -q and -s
    let silent = args.has('q') || args.has('s');
    let mut failed = !walk.errors.is_empty() || walk.denied;
    if !silent {
        for e in &walk.errors {
            out.message(e);
        }
    }
    let mut found = false;
    // with no file, ugrep also searches standard input, which is `/dev/null` here
    if args.operands.is_empty() {
        let invert = args.has('v');
        match mode {
            Mode::Count => {
                let name = if printer.show_name {
                    "(standard input):"
                } else {
                    ""
                };
                out.buf.extend_from_slice(format!("{name}0\n").as_bytes());
            }
            Mode::List if invert => {
                out.buf.extend_from_slice(b"(standard input)\n");
                found = true;
            }
            Mode::Without if !invert => {
                out.buf.extend_from_slice(b"(standard input)\n");
                found = true;
            }
            Mode::Quiet if invert => {
                walk.check_remaining_access(0, silent, out, &mut failed);
                return Ok(if failed { 2 } else { 0 });
            }
            _ => {}
        }
    }
    let mut data = Vec::new();
    for (at, item) in walk.items.iter().enumerate() {
        let name = match item {
            Item::File(name) => name.as_str(),
            Item::Folder(name) => {
                if !silent {
                    out.message(&format!("ugrep: {name} is a directory\n"));
                }
                continue;
            }
            Item::Warning(msg) => {
                if !silent {
                    out.message(msg);
                }
                continue;
            }
        };
        let loaded = match load(name, stdout, &mut data) {
            Ok(l) => l,
            Err(e) => {
                failed = true;
                if !silent {
                    let why = match e.raw_os_error() {
                        Some(n) => sys::strerror(n),
                        None => e.to_string(),
                    };
                    out.message(&format!("ugrep: warning: cannot read {name}: {why}\n"));
                }
                continue;
            }
        };
        let text = match loaded {
            Loaded::Skip => continue,
            Loaded::Large => Err("a large file"),
            Loaded::Data => match text_of(&printer.query, &data, args.has('v')) {
                Some(text) => text,
                None => continue,
            },
        };
        let start = out.buf.len();
        let selected = match text {
            Err(why) => Err(Unsure(why)),
            Ok(text) => printer.file(name, &text, &mut out.buf).map(Some),
        };
        let selected = match selected {
            Ok(s) => s,
            Err(Unsure(why)) => {
                out.buf.truncate(start);
                // Nothing is written yet: the function runs the whole search, which
                // costs one start of zsh and not one for each such file.
                if !out.written {
                    return Err(if odd_name(name) {
                        "a file with an odd name that rush cannot read"
                    } else {
                        why
                    });
                }
                if odd_name(name) {
                    out.message(&format!("rush: grep: {name}: not searched (odd file name), the result is incomplete\n"));
                    failed = true;
                    None
                } else {
                    // the function searches this one file; its output is the output
                    crate::agent::trace("grep", &format!("part: {why}"));
                    if !silent {
                        out.flush();
                    }
                    match child(&printer.child_args(name)) {
                        Some((status, text)) if status < 2 => match mode {
                            Mode::Lines | Mode::Count => {
                                out.buf.extend_from_slice(&text);
                                Some(status == 0)
                            }
                            // no number: a binary file
                            _ => {
                                let number = text
                                    .rsplit(|c| *c == b':')
                                    .next()
                                    .unwrap_or(b"")
                                    .trim_ascii();
                                (!number.is_empty()).then(|| (number != b"0") != args.has('v'))
                            }
                        },
                        _ => {
                            // said with -s and -q too: a result with a file missing must
                            // not look complete
                            out.message(&format!("rush: grep: {name}: not searched (the function of zsh failed), the result is incomplete\n"));
                            failed = true;
                            None
                        }
                    }
                }
            }
        };
        // `None`: a binary file, or an error
        if let Some(selected) = selected {
            match mode {
                Mode::Lines | Mode::Count => found |= selected,
                Mode::List if selected => found = true,
                Mode::Without if !selected => found = true,
                Mode::Quiet if selected => {
                    // with `-l` or `-L` and no `-r`, ugrep stops here
                    if !((args.has('l') || args.has('L')) && !args.recursive()) {
                        walk.check_remaining_access(at + 1, silent, out, &mut failed);
                    }
                    return Ok(if failed { 2 } else { 0 });
                }
                _ => {}
            }
            if (mode == Mode::List && selected) || (mode == Mode::Without && !selected) {
                out.buf.extend_from_slice(name.as_bytes());
                out.buf.push(b'\n');
            }
        }
        if out.buf.len() >= PIECE {
            out.flush();
        }
        if out.failed {
            return Ok(1);
        }
    }
    out.flush();
    Ok(if out.failed {
        1
    } else if failed {
        2
    } else {
        i32::from(!found)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::PathBuf;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rush-unit-agrep-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_args<'a>(flags: &'a str, pattern: &'a str, operands: Vec<&'a str>) -> GrepArgs<'a> {
        GrepArgs {
            flags: flags.to_string(),
            before: 0,
            after: 0,
            max: None,
            pattern,
            operands,
            include: Vec::new(),
            exclude: Vec::new(),
            exclude_dir: Vec::new(),
            flag_args: Vec::new(),
            pattern_args: vec![pattern],
        }
    }

    #[test]
    fn helpers_glob_required_decode_and_word_boundary() {
        assert!(glob_ok("*.rs"));
        assert!(!glob_ok(""));
        assert!(!glob_ok("**/*.rs"));
        assert!(!glob_ok("a?b"));

        assert!(glob_match(b"a*b*c", b"axxxbyyyc"));
        assert!(glob_match(b"*", b"anything"));
        assert!(!glob_match(b"a*c", b"ab"));
        assert!(any_match(&["*.txt", "*.rs"], "main.rs"));
        assert!(!any_match(&["*.txt"], "main.rs"));

        assert!(odd_name("-dash"));
        assert!(odd_name("a$b"));
        assert!(odd_name("a^b"));
        assert!(!odd_name("plain.txt"));

        assert!(whole_word(b" foo ", 1, 4).ok().unwrap());
        assert!(!whole_word(b"afoo ", 1, 4).ok().unwrap());
        assert!(!whole_word(b" foob", 1, 4).ok().unwrap());
        assert!(whole_word("éfoo ".as_bytes(), 2, 5).is_err());
        assert!(whole_word(" fooé".as_bytes(), 1, 4).is_err());
        assert!(whole_word(b"  ", 1, 1).is_err());
        assert!(whole_word(b" -a- ", 1, 4).is_err());

        assert_eq!(required("abc", true, false), Some(vec![b"abc".to_vec()]));
        assert_eq!(required("(foo)", false, true), None);
        assert_eq!(
            required("foo|bar", false, true),
            Some(vec![b"foo".to_vec(), b"bar".to_vec()])
        );
        assert_eq!(
            required("foo\\|bar", false, false),
            Some(vec![b"foo".to_vec(), b"bar".to_vec()])
        );
        assert_eq!(
            required("a\\.b\\*c[0-9]def+", false, true),
            Some(vec![b"a.b*c".to_vec()])
        );
        assert_eq!(required("a?b*", false, true), None);

        // UTF-16 & UTF-32 BOM decoding
        assert!(decode(b"plain utf8").is_none());
        let mut u16le = vec![0xff, 0xfe];
        for u in "hi\n".encode_utf16() {
            u16le.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode(&u16le).unwrap().unwrap(), b"hi\n");
        let mut u16be = vec![0xfe, 0xff];
        for u in "hi".encode_utf16() {
            u16be.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(decode(&u16be).unwrap().unwrap(), b"hi");
        let mut u32le = vec![0xff, 0xfe, 0x00, 0x00];
        for ch in "ok".chars() {
            u32le.extend_from_slice(&(ch as u32).to_le_bytes());
        }
        assert_eq!(decode(&u32le).unwrap().unwrap(), b"ok");
        let mut u32be = vec![0x00, 0x00, 0xfe, 0xff];
        for ch in "ok".chars() {
            u32be.extend_from_slice(&(ch as u32).to_be_bytes());
        }
        assert_eq!(decode(&u32be).unwrap().unwrap(), b"ok");
        assert!(decode(&[0xff, 0xfe, 0x41]).unwrap().is_err());
        assert!(decode(&[0xff, 0xfe, 0x00, 0xd8]).unwrap().is_err());
    }

    #[test]
    fn query_text_of_and_printer_modes() {
        // Fixed, case-insensitive, BRE `\|`, ERE, `-w`, `-x`, `$` + CRLF
        let a_ci = make_args("i", "Foo", vec![]);
        let q_ci = Query::new(&a_ci).unwrap();
        assert!(q_ci.matches(b"hello FOO", true).ok().unwrap());
        assert!(q_ci.unsure(b"ascii", false).is_none());
        assert!(q_ci.unsure(b"long \xc5\xbf s", false).is_some());

        let a_re = make_args("E", "foo|bar$", vec![]);
        let q_re = Query::new(&a_re).unwrap();
        assert!(q_re.matches(b"my bar\r", true).ok().unwrap());
        assert!(!q_re.matches(b"my bar\r", false).ok().unwrap());
        assert!(q_re.unsure(b"foo \xff bad", false).is_some());
        assert!(q_re.unsure(b"nope \xff bad", true).is_some());

        let a_bre = make_args("", "alpha\\|beta", vec![]);
        let q_bre = Query::new(&a_bre).unwrap();
        let mut f = q_bre.finder(b"x alpha beta y");
        assert_eq!(f(0), Some((2, 7)));
        assert_eq!(f(7), Some((8, 12)));

        // `-w` fixed and regex
        let a_wf = make_args("wF", "cat", vec![]);
        let q_wf = Query::new(&a_wf).unwrap();
        assert!(q_wf.matches(b"a cat!", true).ok().unwrap());
        assert!(!q_wf.matches(b"scatter", true).ok().unwrap());
        assert!(q_wf.matches("écat ".as_bytes(), true).is_err());

        let a_wr = make_args("wE", "c.t", vec![]);
        let q_wr = Query::new(&a_wr).unwrap();
        assert!(q_wr.matches(b"a cat!", true).ok().unwrap());
        assert!(!q_wr.matches(b"scatter", true).ok().unwrap());
        assert!(q_wr.matches("écat ".as_bytes(), true).is_err());

        // `-x` whole line
        let a_x = make_args("x", "exact", vec![]);
        let q_x = Query::new(&a_x).unwrap();
        assert!(q_x.matches(b"exact\r", true).ok().unwrap());
        assert!(!q_x.matches(b"exact2", true).ok().unwrap());

        // `text_of`: BOM, binary NUL, bad UTF-16
        assert!(text_of(&q_ci, b"a\0b", false).is_none());
        assert_eq!(
            text_of(&q_ci, b"\xef\xbb\xbffoo", false)
                .unwrap()
                .ok()
                .unwrap()
                .as_ref(),
            b"foo"
        );
        assert!(text_of(&q_ci, &[0xff, 0xfe, 0x41], false).unwrap().is_err());

        // `Printer::file`: context (`-A`/`-B`), `--` separator, `-n`, `-H`, `-o`, `-m`, `-c`, `-v`, `-l`, `-L`, `-q`
        let mut a_ctx = make_args("nH", "hit", vec![]);
        a_ctx.before = 1;
        a_ctx.after = 1;
        a_ctx.max = Some(2);
        let p_ctx = Printer {
            args: &a_ctx,
            query: Query::new(&a_ctx).unwrap(),
            mode: Mode::Lines,
            show_name: true,
        };
        let mut out = Vec::new();
        let data = b"l1\nhit1\nl3\nl4\nl5\nhit2\nl7\nhit3\n";
        assert!(p_ctx.file("f.txt", data, &mut out).ok().unwrap());
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("f.txt-1-l1\n"));
        assert!(s.contains("f.txt:2:hit1\n"));
        assert!(s.contains("f.txt-3-l3\n"));
        assert!(s.contains("--\n"));
        assert!(s.contains("f.txt:6:hit2\n"));
        assert!(!s.contains("hit3"));

        // `-o` only-matching + `-o` `$` `\r` unsure
        let a_o = make_args("oE", "a+", vec![]);
        let p_o = Printer {
            args: &a_o,
            query: Query::new(&a_o).unwrap(),
            mode: Mode::Lines,
            show_name: false,
        };
        let mut out = Vec::new();
        assert!(p_o.file("f", b"baabaaa\n", &mut out).ok().unwrap());
        assert_eq!(out, b"aa\naaa\n");

        let a_ocr = make_args("oE", "a+$", vec![]);
        let p_ocr = Printer {
            args: &a_ocr,
            query: Query::new(&a_ocr).unwrap(),
            mode: Mode::Lines,
            show_name: false,
        };
        let mut out = Vec::new();
        assert!(p_ocr.file("f", b"aaa\r\n", &mut out).is_err());

        // `-vc` without trailing newline + `Mode::List` / `Without` / `Quiet` with `-v`
        let a_vc = make_args("vcH", "hit", vec![]);
        let p_vc = Printer {
            args: &a_vc,
            query: Query::new(&a_vc).unwrap(),
            mode: Mode::Count,
            show_name: true,
        };
        let mut out = Vec::new();
        assert!(p_vc.file("f", b"a\nhit\nb", &mut out).ok().unwrap());
        assert_eq!(out, b"f:1\n");

        let a_lv = make_args("lv", "hit", vec![]);
        let p_lv = Printer {
            args: &a_lv,
            query: Query::new(&a_lv).unwrap(),
            mode: Mode::List,
            show_name: false,
        };
        assert!(!p_lv.file("f", b"hit\n", &mut Vec::new()).ok().unwrap());
        assert!(p_lv.file("f", b"other\n", &mut Vec::new()).ok().unwrap());

        // `child_args` flag rewriting
        let mut a_ca = make_args("rl", "pat", vec![]);
        a_ca.flag_args = vec!["-rn", "-l", "--include=*.rs", "plain"];
        a_ca.pattern_args = vec!["-e", "pat"];
        let p_ca = Printer {
            args: &a_ca,
            query: Query::new(&a_ca).unwrap(),
            mode: Mode::List,
            show_name: true,
        };
        let ca = p_ca.child_args("a.rs");
        assert!(ca.contains(&"-n".to_string()));
        assert!(ca.contains(&"-c".to_string()));
        assert!(ca.contains(&"-H".to_string()));
        assert_eq!(ca.last().map(String::as_str), Some("a.rs"));

        // `run_single_buffer` across modes
        for flags in ["", "H", "c", "l", "L", "q"] {
            let a = make_args(flags, "hit", vec![]);
            let st = run_single_buffer(&a, "buf.txt", b"no\nhit\n").unwrap();
            assert_eq!(st, if flags == "L" { 1 } else { 0 });
        }
        let a_bin = make_args("", "hit", vec![]);
        assert_eq!(run_single_buffer(&a_bin, "bin", b"a\0hit").unwrap(), 1);
        assert!(run_single_buffer(&a_bin, "u16", &[0xff, 0xfe, 0x41]).is_err());
    }

    #[test]
    fn walk_search_and_partial_child_fallback() {
        let dir = tmp_dir("walk");
        let sub = dir.join("sub");
        let vcs = dir.join(".git");
        let exdir = dir.join("ignored_dir");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&vcs).unwrap();
        std::fs::create_dir_all(&exdir).unwrap();

        std::fs::write(dir.join(".gitignore"), "*.ign\n!kept.ign\n").unwrap();
        std::fs::write(dir.join("a.txt"), "hit one\n").unwrap();
        std::fs::write(dir.join("b.ign"), "hit ignored\n").unwrap();
        std::fs::write(dir.join("kept.ign"), "hit kept\n").unwrap();
        std::fs::write(sub.join("c.txt"), "hit sub\n").unwrap();
        std::fs::write(vcs.join("head"), "hit vcs\n").unwrap();
        std::fs::write(exdir.join("d.txt"), "hit exdir\n").unwrap();
        std::fs::write(dir.join("bin.dat"), b"hit\0bin\n").unwrap();

        let dir_s = dir.to_str().unwrap().to_string();
        let a_s = dir.join("a.txt").to_str().unwrap().to_string();
        let missing_s = dir.join("no_such.txt").to_str().unwrap().to_string();
        let notdir_s = format!("{a_s}/child");
        let vcs_s = vcs.to_str().unwrap().to_string();
        let exdir_s = exdir.to_str().unwrap().to_string();

        // Recursive search across tree with include/exclude/exclude_dir/gitignore/missing/devnull
        let mut args = make_args(
            "rn",
            "hit",
            vec![&missing_s, &notdir_s, &dir_s, &exdir_s, "/dev/null"],
        );
        args.exclude_dir = vec!["ignored_dir"];
        args.exclude = vec!["skip*"];
        let mut child_cb = |_a: &[String]| -> Option<(i32, Vec<u8>)> { None };
        let st = run(&args, false, &mut child_cb).unwrap();
        assert_eq!(st, 2, "missing operands set failed=true -> status 2");

        // Non-recursive `-l` on folder -> Item::Folder warning
        let a_lf = make_args("l", "hit", vec![&dir_s]);
        assert_eq!(run(&a_lf, false, &mut child_cb).unwrap(), 1);

        // `-q` early exit + `check_remaining_access`
        let unreadable = dir.join("no_read.txt");
        std::fs::write(&unreadable, "secret\n").unwrap();
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unread_s = unreadable.to_str().unwrap().to_string();
        let a_q = make_args("q", "hit", vec![&a_s, &unread_s]);
        let _ = run(&a_q, false, &mut child_cb).unwrap();
        let a_q2 = make_args("", "hit", vec![&unread_s]);
        assert_eq!(run(&a_q2, false, &mut child_cb).unwrap(), 2);
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644)).unwrap();

        // Unreadable directory (`EACCES`)
        let locked_dir = dir.join("locked");
        std::fs::create_dir_all(&locked_dir).unwrap();
        std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let locked_s = locked_dir.to_str().unwrap().to_string();
        let a_lock = make_args("r", "hit", vec![&locked_s]);
        assert_eq!(run(&a_lock, false, &mut child_cb).unwrap(), 2);
        std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        // `-R` with symlink -> Err("a symbolic link in a search with -R")
        let sym_dir = dir.join("symtree");
        std::fs::create_dir_all(&sym_dir).unwrap();
        symlink(dir.join("a.txt"), sym_dir.join("link.txt")).unwrap();
        let sym_s = sym_dir.to_str().unwrap().to_string();
        let a_big_r = make_args("R", "hit", vec![&sym_s]);
        assert!(run(&a_big_r, false, &mut child_cb).is_err());

        // Path validation errors: empty, `//`, `\n`, VCS folder
        assert!(run(&make_args("", "hit", vec![""]), false, &mut child_cb).is_err());
        assert!(run(&make_args("", "hit", vec!["a//b"]), false, &mut child_cb).is_err());
        assert!(run(&make_args("", "hit", vec!["a\nb"]), false, &mut child_cb).is_err());
        assert!(run(&make_args("r", "hit", vec![&vcs_s]), false, &mut child_cb).is_err());
        assert!(run(&make_args("l", "hit", vec![&vcs_s]), false, &mut child_cb).is_err());

        // Partial child fallback after `out.written = true` (triggered by a missing operand message first):
        // bad UTF-16 triggers `Unsure`, invoking `child` callback for Lines, List, and failure paths!
        let bad_u16 = dir.join("bad_u16.txt");
        std::fs::write(&bad_u16, [0xffu8, 0xfe, 0x41]).unwrap();
        let bad_u16_s = bad_u16.to_str().unwrap().to_string();

        // Before anything written -> Err(why)
        let a_pre = make_args("", "hit", vec![&bad_u16_s]);
        assert!(run(&a_pre, false, &mut child_cb).is_err());

        // After `missing_s` writes a warning (`out.written == true`) -> invokes `child` callback!
        let mut child_ok =
            |_a: &[String]| -> Option<(i32, Vec<u8>)> { Some((0, b"child:1\n".to_vec())) };
        let a_post_lines = make_args("", "hit", vec![&missing_s, &bad_u16_s]);
        assert_eq!(run(&a_post_lines, false, &mut child_ok).unwrap(), 2);
        let a_post_list = make_args("l", "hit", vec![&missing_s, &bad_u16_s]);
        assert_eq!(run(&a_post_list, false, &mut child_ok).unwrap(), 2);
        let a_post_fail = make_args("", "hit", vec![&missing_s, &bad_u16_s]);
        assert_eq!(run(&a_post_fail, false, &mut child_cb).unwrap(), 2);

        // a panic after output must not reach the caller, which would run zsh again;
        // before output it does
        let mut child_panic = |_a: &[String]| -> Option<(i32, Vec<u8>)> { panic!("child") };
        assert_eq!(run(&a_post_lines, false, &mut child_panic).unwrap(), 2);

        // `own_output` on regular file returns Ok(false)
        assert!(!own_output(&a_s).unwrap());

        // `Matcher::Fixed` finder, `can_match` case-insensitive, `Mode::Without`/`Count`/`List`/`Quiet` with `-v`
        let a_fi = make_args("Fi", "AbC", vec![&a_s]);
        let q_fi = Query::new(&a_fi).unwrap();
        assert!(q_fi.can_match(b"xyz abc 123"));
        let mut ff = q_fi.finder(b"xx abc yy");
        assert_eq!(ff(0), Some((3, 6)));

        let empty = dir.join("empty.txt");
        std::fs::write(&empty, b"").unwrap();
        let empty_s = empty.to_string_lossy().into_owned();
        let a_l = make_args("L", "hit", vec![&empty_s]);
        assert_eq!(run(&a_l, false, &mut child_cb).unwrap(), 0);
        let a_c = make_args("c", "hit", vec![&empty_s]);
        assert_eq!(run(&a_c, false, &mut child_cb).unwrap(), 1);
        let _ = input_is_null();
        assert!(output_file(-1).is_err());

        // Cover remaining `agent_grep.rs` branches:
        // 1. Multi-pattern regex (`-e pat1 -e pat2`) hitting `Matcher::Re`
        let multi_f = dir.join("multi.txt");
        std::fs::write(&multi_f, "alpha one\nbeta two\ngamma three\n").unwrap();
        let multi_s = multi_f.to_string_lossy().into_owned();
        let mut a_multi = make_args("E", "alpha|gamma", vec![&multi_s]);
        a_multi.pattern_args = vec!["alpha", "gamma"];
        assert_eq!(run(&a_multi, false, &mut child_cb).unwrap(), 0);
        // Directly exercise `Query::find` on `Matcher::Re`
        let q_multi = Query::new(&a_multi).unwrap();
        assert!(q_multi.find(b"gamma three", 0).is_some());
        assert!(q_multi.find(b"nothing here", 0).is_none());
        // 2. Inverted `-v` across Normal, Count (`-c`), List (`-l`), Without (`-L`), Quiet (`-q`)
        for fl in ["v", "vc", "vl", "vL", "vq", "vn"] {
            let a_inv = make_args(fl, "beta", vec![&multi_s]);
            let _ = run(&a_inv, false, &mut child_cb);
        }
        // 3. Odd filename starting with `-` (hits odd-file-name warning if fallback needed)
        let odd_f = dir.join("-odd.txt");
        std::fs::write(&odd_f, b"\xff\xfeA\x00\n").unwrap();
        let odd_s = odd_f.to_string_lossy().into_owned();
        let a_odd = make_args("n", "A", vec![&odd_s]);
        let _ = run(&a_odd, false, &mut child_cb);

        // Wave P: `search` empty-operands branches (-c, -Hc, -lv, -L, -qv, default), `odd_name` before & after
        // `out.written == true`, `walk` on FIFO (not regular file), `walk` on $HOME, `walk` with no operands & non-null stdin
        let odd_bad = dir.join("-bad_u16.txt");
        std::fs::write(&odd_bad, [0xffu8, 0xfe, 0x00, 0xd8]).unwrap();
        let odd_bad_s = odd_bad.to_string_lossy().into_owned();
        assert!(run(
            &make_args("", "hit", vec![&odd_bad_s]),
            false,
            &mut child_cb
        )
        .is_err());
        assert_eq!(
            run(
                &make_args("", "hit", vec![&missing_s, &odd_bad_s]),
                false,
                &mut child_cb
            )
            .unwrap(),
            2
        );
        // Empty-operand `search` modes via direct `LazyWalk` (avoids mutating process fd 0)
        for (flags, mode, show_name) in [
            ("c", Mode::Count, false),
            ("Hc", Mode::Count, true),
            ("lv", Mode::List, false),
            ("L", Mode::Without, false),
            ("qv", Mode::Quiet, false),
            ("", Mode::Lines, false),
        ] {
            let a_empty = make_args(flags, "hit", vec![]);
            let pr = Printer {
                args: &a_empty,
                query: Query::new(&a_empty).unwrap(),
                mode,
                show_name,
            };
            let lw = Walk {
                args: &a_empty,
                rules: Rules::default(),
                items: Vec::new(),
                errors: Vec::new(),
                denied: false,
                named: 0,
                folders: false,
            };
            let mut out = Output {
                buf: Vec::new(),
                failed: false,
                written: false,
            };
            let _ = search(&pr, &lw, None, false, &mut out, &mut child_cb);
        }
        // `walk` on FIFO -> Err("not a regular file")
        let fifo_p = dir.join("test.fifo");
        let fifo_c = sys::cstr(&fifo_p.to_string_lossy());
        if unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) } == 0 {
            let fifo_s = fifo_p.to_string_lossy().into_owned();
            assert!(walk(&make_args("", "hit", vec![&fifo_s])).is_err());
        }
        // `walk` on `$HOME` -> Err("the home directory or a directory above it")
        if let Ok(home_s) = std::env::var("HOME") {
            if !home_s.is_empty() {
                assert!(walk(&make_args("r", "hit", vec![&home_s])).is_err());
            }
        }
        // `walk` with empty operands (non-`/dev/null` stdin or `.` handling)
        let _ = walk(&make_args("r", "hit", vec![]));
        // `expand_dir` on a filename containing a newline -> Err("a file name has a newline")
        let nl_dir = dir.join("nl_tree");
        std::fs::create_dir_all(&nl_dir).unwrap();
        let _ = std::fs::write(nl_dir.join("bad\nname.txt"), "hit\n");
        let nl_dir_s = nl_dir.to_string_lossy().into_owned();
        assert!(run(
            &make_args("r", "hit", vec![&nl_dir_s]),
            false,
            &mut child_cb
        )
        .is_err());
        // `walk` on "." prefix branch via relative path after `expand_dir`
        let _ = run(
            &make_args("r", "hit", vec![&dir.to_string_lossy()]),
            false,
            &mut child_cb,
        );
        // `-R` on a clean directory with a file + `.gitignore`
        let clean_r = dir.join("clean_r");
        std::fs::create_dir_all(&clean_r).unwrap();
        std::fs::write(clean_r.join(".gitignore"), "*.skip\n").unwrap();
        std::fs::write(clean_r.join("ok.txt"), "hit deref\n").unwrap();
        let clean_r_s = clean_r.to_string_lossy().into_owned();
        assert_eq!(
            run(
                &make_args("R", "hit", vec![&clean_r_s]),
                false,
                &mut child_cb
            )
            .unwrap(),
            0
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Agent prefix mode: rush runs the commands of a coding agent.
//!
//! Claude Code runs each Bash tool call as `zsh -c '<invocation>'`. With
//! `CLAUDE_CODE_SHELL_PREFIX=<prefix>` it runs `<prefix> '<invocation>'` instead, and
//! hook commands and the status line go the same way. This module is that prefix.
//!
//! The invocation of a Bash tool call (see tests/fixtures/claude_invocations) is
//!
//!   source <snapshot> 2>/dev/null || true && <preamble> && eval '<command>' [< /dev/null] && pwd -P >| <file>
//!
//! The preamble sets shell options and removes two names. With a prefix its first part is
//! `{ \builtin shopt -u ... || \builtin setopt ...; } >/dev/null 2>&1 || true`; without a
//! prefix it is `\builtin setopt ... 2>/dev/null || true`. rush knows both.
//!
//! If rush knows the invocation and the command means the same in rush and in zsh,
//! rush runs the command and zsh does not start: the snapshot is not loaded.
//! In every other case the invocation goes to the shell that ran it before, unchanged:
//!
//! - not the invocation of a Bash tool call (a hook, the status line): `/bin/sh -c`
//! - an invocation of a form that rush does not know: `zsh -c`
//! - a command that rush cannot parse, or that uses an alias or a function of the
//!   snapshot, or that zsh and rush read differently: `zsh -c`
//!
//! `RUSH_AGENT_TRACE=<file>` appends one line for each call: the route and the reason.

use crate::agent_grep;
use crate::ast::*;
use crate::guard::{self, literal, Verdict};
use crate::parser;
use crate::shell::{flow_status, Flow, Shell};
use crate::sys;
use std::cell::Cell;
use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;

struct Invocation {
    snapshot: String,
    command: String,
    stdin_null: bool,
    cwd_file: String,
}

/// One shell word: bare (no quote, no space) or in single quotes.
fn take_word(s: &str) -> Option<(String, &str)> {
    if let Some(rest) = s.strip_prefix('\'') {
        let end = rest.find('\'')?;
        return Some((rest[..end].to_string(), &rest[end + 1..]));
    }
    let end = s.find(' ').unwrap_or(s.len());
    let w = &s[..end];
    if w.is_empty()
        || w.contains(|c| {
            matches!(
                c,
                '\'' | '"' | '\\' | '$' | '`' | ';' | '&' | '|' | '<' | '>' | '(' | ')' | '\n'
            )
        })
    {
        return None;
    }
    Some((w.to_string(), &s[end..]))
}

/// The argument of `eval`: pieces in single quotes, joined by `"'"`.
fn take_eval_arg(s: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut rest = s;
    loop {
        rest = rest.strip_prefix('\'')?;
        let end = rest.find('\'')?;
        out.push_str(&rest[..end]);
        rest = &rest[end + 1..];
        match rest.strip_prefix("\"'\"") {
            Some(r) => {
                out.push('\'');
                rest = r;
            }
            None => return Some((out, rest)),
        }
    }
}

const QUIET_OK: &str = " 2>/dev/null || true && ";

fn parse_invocation(s: &str) -> Option<Invocation> {
    let rest = s.strip_prefix("source ")?;
    let (snapshot, rest) = take_word(rest)?;
    let mut rest = rest.strip_prefix(QUIET_OK)?;
    loop {
        if let Some(r) = rest.strip_prefix("\\builtin setopt ") {
            // options of zsh; rush has its own rules for the same things
            let end = r.find(QUIET_OK)?;
            if !r[..end]
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c == b'_' || c == b' ')
            {
                return None;
            }
            rest = &r[end + QUIET_OK.len()..];
        } else if let Some(r) = rest.strip_prefix("{ \\builtin shopt -u ") {
            // The form with a prefix: Claude Code does not know which shell the prefix
            // starts, so it tries the options of bash and then those of zsh.
            let end = r.find(" || \\builtin setopt ")?;
            if !r[..end]
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c == b'_' || c == b' ')
            {
                return None;
            }
            let r = &r[end + " || \\builtin setopt ".len()..];
            const END: &str = "; } >/dev/null 2>&1 || true && ";
            let end = r.find(END)?;
            if !r[..end]
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c == b'_' || c == b' ')
            {
                return None;
            }
            rest = &r[end + END.len()..];
        } else if let Some(r) = rest.strip_prefix("{ \\builtin unalias -- '") {
            // Claude Code removes a name that the snapshot may define; rush defines none
            let end = r.find('\'')?;
            let name = &r[..end];
            let r = r[end..].strip_prefix("'; \\builtin unset -f -- '")?;
            let r = r.strip_prefix(name)?;
            rest = r.strip_prefix("'; } >/dev/null 2>&1 || true && ")?;
        } else {
            break;
        }
    }
    let rest = rest.strip_prefix("eval ")?;
    let (command, rest) = take_eval_arg(rest)?;
    let (stdin_null, rest) = match rest.strip_prefix(" < /dev/null") {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let rest = rest.strip_prefix(" && pwd -P >| ")?;
    let (cwd_file, rest) = take_word(rest)?;
    if !rest.is_empty() {
        return None;
    }
    Some(Invocation {
        snapshot,
        command,
        stdin_null,
        cwd_file,
    })
}

/// True if the string is the invocation of a Bash tool call, known form or not.
fn is_bash_invocation(s: &str) -> bool {
    (s.starts_with("source ") && s.contains("/shell-snapshots/")) || s.contains(" && pwd -P >| ")
}

// ---------- what the snapshot defines ----------

struct Index {
    /// Names of aliases and functions: "\nname\nname\n".
    names: String,
    /// Names of the aliases that only add flags with no effect while the output is not
    /// a terminal (see `soft_alias`): " name name ". The word `grep()` is in it if `grep`
    /// is the function of Claude Code that rush knows (see `known_grep_function`).
    soft: String,
    path: Option<String>,
    /// The programs that the function of Claude Code runs as ugrep, as `-x` gets them.
    ugrep: [String; 2],
    /// False if the snapshot has a statement that rush cannot apply.
    ok: bool,
}

impl Index {
    fn empty() -> Index {
        Index {
            names: String::from("\n"),
            soft: String::from(" "),
            path: None,
            ugrep: Default::default(),
            ok: true,
        }
    }

    fn has(&self, name: &str) -> bool {
        !name.contains('\n') && self.names.contains(&format!("\n{name}\n"))
    }

    fn soft(&self, name: &str) -> bool {
        self.soft.contains(&format!(" {name} "))
    }

    fn grep_function(&self) -> bool {
        self.soft("grep()")
    }

    /// True if the function has a ugrep to run: `-x` is true for one of its programs.
    /// Without one it runs `command grep`, which prints other results than the grep of
    /// rush. The files can change while the snapshot does not, so this is not cached.
    fn ugrep_there(&self) -> bool {
        self.ugrep.iter().any(|p| {
            // a path from the root: the command can change the directory
            p.starts_with('/') && unsafe { libc::access(sys::cstr(p).as_ptr(), libc::X_OK) } == 0
        })
    }

    /// The alias of `grep` is in force for the calls of the function.
    fn grep_alias(&self) -> bool {
        self.soft("grep-alias")
    }
}

/// An alias of a command to the same command with more flags, where the flags change
/// nothing while the output is not a terminal:
/// `grep` with `--color=auto` and `--exclude-dir=...` (that one has an effect only in a
/// search of directories), `ls` with `-G`. `Check::soft_ok` tests the command itself.
fn soft_alias(name: &str, value: &str) -> bool {
    let mut words = value.split(' ');
    if words.next() != Some(name) {
        return false;
    }
    match name {
        "grep" => words.all(|w| {
            w == "--color=auto"
                || w.strip_prefix("--exclude-dir=").is_some_and(|v| {
                    !v.is_empty()
                        && v.bytes().all(|c| {
                            c.is_ascii_alphanumeric()
                                || matches!(c, b'.' | b'_' | b',' | b'{' | b'}' | b'-')
                        })
                })
        }),
        "ls" => words.all(|w| w == "-G"),
        _ => false,
    }
}

fn unquote_value(v: &str) -> Option<String> {
    if !v.starts_with('\'') {
        return if v
            .contains(|c: char| c.is_whitespace() || matches!(c, '"' | '$' | '`' | '\\' | ';'))
        {
            None
        } else {
            Some(v.to_string())
        };
    }
    let mut out = String::new();
    let mut rest = v;
    loop {
        rest = rest.strip_prefix('\'')?;
        let end = rest.find('\'')?;
        out.push_str(&rest[..end]);
        rest = &rest[end + 1..];
        if rest.is_empty() {
            return Some(out);
        }
        rest = rest.strip_prefix("\\'")?;
        out.push('\'');
    }
}

fn build_index(text: &str, home: &str) -> Index {
    let mut idx = Index::empty();
    let mut soft = Vec::new();
    for line in text.lines() {
        if let Some(r) = line.strip_prefix("alias -- ") {
            if let Some(eq) = r.find('=') {
                let name = &r[..eq];
                idx.names.push_str(name);
                idx.names.push('\n');
                if unquote_value(&r[eq + 1..]).is_some_and(|v| soft_alias(name, &v)) {
                    soft.push(name);
                }
            }
        } else if let Some(name) = line.strip_suffix(" () {") {
            if !name.starts_with(|c: char| c.is_whitespace()) {
                idx.names.push_str(name);
                idx.names.push('\n');
            }
        } else if let Some(r) = line.trim_start().strip_prefix("function ") {
            let name = r
                .split(|c: char| c.is_whitespace() || c == '(' || c == '{')
                .next()
                .unwrap_or("");
            if !name.is_empty() {
                idx.names.push_str(name);
                idx.names.push('\n');
            }
        } else if let Some(r) = line.strip_prefix("export ") {
            match r.strip_prefix("PATH=").and_then(unquote_value) {
                Some(p) => idx.path = Some(p),
                None => idx.ok = false,
            }
        }
    }
    // how many definitions a name has
    let count = |name: &str| idx.names.split('\n').filter(|n| *n == name).count();
    // `grep`: the function that rush knows, and no other definition but one soft alias
    let aliases = soft.iter().filter(|n| **n == "grep").count();
    // rush does not apply `pipefail` from the snapshot, so it must not take `grep` then
    let programs = known_grep_function(text, home)
        .filter(|_| aliases <= 1 && count("grep") == aliases + 1 && !sets_pipefail(text));
    let soft: Vec<&str> = soft.into_iter().filter(|n| count(n) == 1).collect();
    if let Some(programs) = programs {
        idx.ugrep = programs;
        idx.soft.push_str("grep() ");
        // Claude Code removes the alias before it defines the function
        if aliases == 1 && !removes_grep_alias(text) {
            idx.soft.push_str("grep-alias ");
        }
    }
    for name in soft {
        // not if the snapshot has the name a second time (a function, another alias)
        if !idx.soft(name) {
            idx.soft.push_str(name);
            idx.soft.push(' ');
        }
    }
    idx
}

/// `unalias grep` stands between the alias of `grep` and the function.
fn removes_grep_alias(text: &str) -> bool {
    let mut removed = false;
    for line in text.lines() {
        if line.starts_with("alias -- grep=") {
            removed = false;
        } else if line.trim_start().starts_with("unalias grep ") {
            removed = true;
        } else if line == "function grep {" {
            break;
        }
    }
    removed
}

fn cache_dir() -> Option<String> {
    let base = std::env::var("TMPDIR")
        .ok()
        .filter(|d| d.starts_with('/'))
        .unwrap_or_else(|| "/tmp".into());
    let dir = format!("{}/rush-agent-{}", base.trim_end_matches('/'), unsafe {
        libc::getuid()
    });
    let c = sys::cstr(&dir);
    unsafe {
        libc::mkdir(c.as_ptr(), 0o700);
        let mut st: libc::stat = std::mem::zeroed();
        // only a directory of this user that no other user can write
        if libc::lstat(c.as_ptr(), &mut st) != 0
            || st.st_mode & libc::S_IFMT != libc::S_IFDIR
            || st.st_uid != libc::getuid()
            || st.st_mode & 0o022 != 0
        {
            return None;
        }
    }
    Some(dir)
}

fn read_file(path: &str, nofollow: bool) -> Option<(Vec<u8>, libc::stat)> {
    let fd = sys::open(
        path,
        libc::O_RDONLY | libc::O_CLOEXEC | if nofollow { libc::O_NOFOLLOW } else { 0 },
        0,
    );
    if fd < 0 {
        return None;
    }
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::fstat(fd, &mut st) } == 0;
    let data = sys::read_all(fd);
    sys::close(fd);
    if ok {
        Some((data, st))
    } else {
        None
    }
}

/// The index of a snapshot. It is kept in a cache file until the snapshot changes.
fn load_index(snapshot: &str) -> Index {
    let c = sys::cstr(snapshot);
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::stat(c.as_ptr(), &mut st) } != 0 {
        // zsh goes on without the snapshot (`source ... || true`)
        return Index::empty();
    }
    let home = std::env::var("HOME")
        .ok()
        .filter(|h| !h.contains('\n'))
        .unwrap_or_default();
    let stamp = format!(
        "rush-agent-index 6 {} {} {} {home}",
        st.st_mtime, st.st_mtime_nsec, st.st_size
    );
    let base = snapshot.rsplit('/').next().unwrap_or("snapshot");
    let cache = cache_dir().map(|d| format!("{d}/{base}.idx"));
    if let Some(cache) = &cache {
        if let Some((data, cst)) = read_file(cache, true) {
            if cst.st_uid == unsafe { libc::getuid() } {
                if let Ok(text) = String::from_utf8(data) {
                    let mut lines = text.splitn(7, '\n');
                    if let (
                        Some(head),
                        Some(ok),
                        Some(path),
                        Some(soft),
                        Some(first),
                        Some(second),
                        Some(names),
                    ) = (
                        lines.next(),
                        lines.next(),
                        lines.next(),
                        lines.next(),
                        lines.next(),
                        lines.next(),
                        lines.next(),
                    ) {
                        if head == stamp
                            && names.ends_with('\n')
                            && soft.starts_with(' ')
                            && soft.ends_with(' ')
                        {
                            return Index {
                                names: format!("\n{names}"),
                                soft: soft.to_string(),
                                path: path.strip_prefix('P').map(|p| p.to_string()),
                                ugrep: [first.to_string(), second.to_string()],
                                ok: ok == "ok",
                            };
                        }
                    }
                }
            }
        }
    }
    let text = match read_file(snapshot, false) {
        Some((data, _)) => String::from_utf8_lossy(&data).into_owned(),
        None => return Index::empty(),
    };
    let idx = build_index(&text, &home);
    if let Some(cache) = &cache {
        let path_line = match &idx.path {
            Some(p) if !p.contains('\n') => format!("P{p}"),
            _ => "-".to_string(),
        };
        let body = format!(
            "{stamp}\n{}\n{path_line}\n{}\n{}\n{}\n{}",
            if idx.ok { "ok" } else { "no" },
            idx.soft,
            idx.ugrep[0],
            idx.ugrep[1],
            &idx.names[1..]
        );
        let tmp = format!("{cache}.{}", unsafe { libc::getpid() });
        let fd = sys::open(
            &tmp,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o600,
        );
        if fd >= 0 {
            let ok = sys::write_all(fd, body.as_bytes());
            sys::close(fd);
            let (a, b) = (sys::cstr(&tmp), sys::cstr(cache));
            unsafe {
                if !ok || libc::rename(a.as_ptr(), b.as_ptr()) != 0 {
                    libc::unlink(a.as_ptr());
                }
            }
        }
    }
    idx
}

// ---------- the `grep` function of Claude Code ----------
//
// Claude Code writes a `function grep` into the snapshot. For most commands it runs the
// ugrep that is built into the `claude` program; for some it runs `command grep`. rush
// runs its own grep (or the grep of the system) in its place for the forms for which both
// programs print the same: a search of one regular text file, of standard input, and, in
// agent_grep.rs, of several files or folders where the order of the files cannot be seen
// (tests/agent_prefix.rs compares them: `grep_function_of_claude_code`).
//
// The rule holds for the function that rush knows. `known_grep_function` compares a hash
// of its text; a function of another version of Claude Code has another hash, and then
// zsh runs every `grep`, as before.

/// The flags that the function gives to ugrep.
const UGREP_FLAGS: &str = " -G --ignore-files --hidden -I --encoding=UTF-8 --exclude-dir=.git --exclude-dir=.svn --exclude-dir=.hg --exclude-dir=.bzr --exclude-dir=.jj --exclude-dir=.sl ${1+\"$@\"}";

/// FNV-1a of the normal form of the function, as Claude Code 2.1.346 writes it.
const GREP_FUNCTION_HASH: u64 = 0x9e5d_d834_82bf_c69a;

/// The hash of the lines of the function, from `function grep {` to `}`. The path of the
/// `claude` program and the home directory are not part of it.
fn grep_function_hash(body: &[&str], home: &str) -> Option<u64> {
    let cut = home.rfind('/').filter(|i| *i > 0 && *i + 1 < home.len())?;
    let (parent, base) = (&home[..cut], format!("{}/", &home[cut..]));
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for line in body {
        let norm = if (line.starts_with("  if [[ -x ") || line.starts_with("  elif [[ -x "))
            && line.ends_with(" ]]; then")
        {
            "X".to_string()
        } else if let Some(u) = line.find("ugrep ") {
            match line.find(UGREP_FLAGS) {
                Some(f) if f > u => format!("{}@{}", &line[..u + 6], &line[f..]),
                _ => return None,
            }
        } else if line.contains("ugrep") {
            return None;
        } else {
            line.replace(home, "~")
                .replace(&base, "&/")
                .replace(parent, "^")
        };
        for b in norm.bytes().chain(std::iter::once(b'\n')) {
            h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    Some(h)
}

/// The program of a line `if [[ -x program ]]; then` of the function, or an empty string
/// if rush cannot read the word.
fn tested_program(line: &str) -> Option<String> {
    let word = line
        .strip_prefix("  if [[ -x ")
        .or_else(|| line.strip_prefix("  elif [[ -x "))?
        .strip_suffix(" ]]; then")?;
    Some(unquote_value(word).unwrap_or_default())
}

/// The programs that `function grep` tests, if the snapshot has one such function and it
/// is the one that rush knows.
fn known_grep_function(text: &str, home: &str) -> Option<[String; 2]> {
    let lines: Vec<&str> = text.lines().collect();
    let mut starts = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| **l == "function grep {")
        .map(|(i, _)| i);
    let start = match (starts.next(), starts.next()) {
        (Some(s), None) => s,
        _ => return None,
    };
    let len = lines[start..].iter().position(|l| *l == "}")?;
    let body = &lines[start..=start + len];
    if grep_function_hash(body, home) != Some(GREP_FUNCTION_HASH) {
        return None;
    }
    let mut programs = body.iter().filter_map(|l| tested_program(l));
    Some([programs.next()?, programs.next()?])
}

/// Prints the hash of the `function grep` of a snapshot: `rush --agent-grep-hash <snapshot>`.
/// It is the value for `GREP_FUNCTION_HASH` after the function changed and the comparison
/// of tests/agent_prefix.rs was run again.
pub fn print_grep_hash(snapshot: &str) -> i32 {
    let text = match read_file(snapshot, false) {
        Some((data, _)) => String::from_utf8_lossy(&data).into_owned(),
        None => return 1,
    };
    let home = std::env::var("HOME").unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let start = match lines.iter().position(|l| *l == "function grep {") {
        Some(s) => s,
        None => return 1,
    };
    let hash = lines[start..]
        .iter()
        .position(|l| *l == "}")
        .and_then(|len| grep_function_hash(&lines[start..=start + len], &home));
    match hash {
        Some(h) => {
            sys::write_all(
                1,
                format!(
                    "{h:#018x} {}\n",
                    if h == GREP_FUNCTION_HASH {
                        "known"
                    } else {
                        "not known"
                    }
                )
                .as_bytes(),
            );
            0
        }
        None => 1,
    }
}

pub(crate) fn same_file(a: &str, b: &str) -> bool {
    let stat = |p: &str| {
        let c = sys::cstr(p);
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::stat(c.as_ptr(), &mut st) } == 0 {
            Some((st.st_dev, st.st_ino))
        } else {
            None
        }
    };
    match (stat(a), stat(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// A regular file (no link) of text: UTF-8, no control character but tab and newline.
/// The value is true if all of it is ASCII.
fn text_file(path: &str) -> Option<bool> {
    const MAX: i64 = 16 << 20;
    let c = sys::cstr(path);
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::lstat(c.as_ptr(), &mut st) } != 0
        || st.st_mode & libc::S_IFMT != libc::S_IFREG
        || st.st_size as i64 > MAX
    {
        return None;
    }
    let (data, st) = read_file(path, true)?;
    if st.st_mode & libc::S_IFMT != libc::S_IFREG || data.len() as i64 > MAX {
        return None;
    }
    if data.starts_with(b"\xef\xbb\xbf") {
        return None;
    }
    text_bytes(&data)
}

/// Text: UTF-8, no control character but tab and newline. The value is true if all of
/// it is ASCII.
pub(crate) fn text_bytes(data: &[u8]) -> Option<bool> {
    if data
        .iter()
        .any(|b| (*b < 0x20 && *b != b'\t' && *b != b'\n') || *b == 0x7f)
    {
        return None;
    }
    if data.is_ascii() {
        return Some(true);
    }
    std::str::from_utf8(data).ok().map(|_| false)
}

/// A pattern that the grep of rush (or of the system) and ugrep read the same way.
/// `fixed`: the pattern of `-F`. `plain`: only characters with no special meaning.
///
/// The pattern must not match the empty string: for ugrep an empty match is no match.
/// So each branch needs one part that is not optional (`solid`). `ere`: the flag `-E`.
pub(crate) fn grep_pattern_ok(p: &str, fixed: bool, plain: bool, ere: bool) -> bool {
    // ugrep reads this basic pattern as the extended one, with its own results for
    // `-x` and `-v`
    if p == ".+" && !fixed && !ere {
        return false;
    }
    let b = p.as_bytes();
    if b.is_empty() || b[0] == b'-' {
        return false;
    }
    let lit = |c: u8| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                b' ' | b'_'
                    | b'-'
                    | b'/'
                    | b':'
                    | b'='
                    | b','
                    | b'<'
                    | b'>'
                    | b'"'
                    | b'\''
                    | b'#'
                    | b'@'
                    | b'%'
                    | b'&'
                    | b'!'
                    | b'~'
                    | b';'
            )
    };
    if fixed || plain {
        let mut i = 0;
        while i < b.len() {
            if lit(b[i]) || (fixed && b[i] == b'.') {
                i += 1;
            } else if !fixed && b[i] == b'\\' && b.get(i + 1) == Some(&b'.') {
                i += 2;
            } else {
                return false;
            }
        }
        return true;
    }
    // One level for each open group: (every branch before this one is solid, this
    // branch is solid). `atom`: the part before, if a repetition can follow; its value
    // says if that part is solid.
    let mut levels: Vec<(bool, bool)> = vec![(true, false)];
    let mut atom: Option<bool> = None;
    let mut i = 0;
    macro_rules! settle {
        () => {
            if let Some(solid) = atom.take() {
                if solid {
                    levels.last_mut().unwrap().1 = true;
                }
            }
        };
    }
    while i < b.len() {
        let c = b[i];
        if lit(c) || c == b'.' {
            settle!();
            atom = Some(true);
        } else {
            match c {
                b'\\' => {
                    i += 1;
                    match b.get(i) {
                        Some(b'.') | Some(b'*') => {
                            settle!();
                            atom = Some(true);
                        }
                        Some(b'+') if atom.is_some() => settle!(),
                        Some(b'|') if levels.len() == 1 && (atom == Some(true) || levels[0].1) => {
                            settle!();
                            levels[0] = (levels[0].0 && levels[0].1, false);
                        }
                        _ => return false,
                    }
                }
                b'[' => {
                    let end = match b[i..].iter().position(|x| *x == b']') {
                        Some(e) => i + e,
                        None => return false,
                    };
                    let set = &b[i + 1..end];
                    let ok = !set.is_empty()
                        && set.iter().enumerate().all(|(k, x)| {
                            x.is_ascii_alphanumeric()
                                || *x == b'_'
                                || (*x == b'-'
                                    && k > 0
                                    && k + 1 < set.len()
                                    && set[k - 1].is_ascii_alphanumeric()
                                    && set[k + 1].is_ascii_alphanumeric())
                        });
                    if !ok {
                        return false;
                    }
                    i = end;
                    settle!();
                    atom = Some(true);
                }
                b'+' if atom.is_some() => settle!(),
                // the part before is optional
                b'*' | b'?' if atom.is_some() => atom = None,
                b'(' => {
                    settle!();
                    levels.push((true, false));
                }
                b')' if levels.len() > 1 => {
                    settle!();
                    let (all, this) = levels.pop().unwrap();
                    atom = Some(all && this);
                }
                b'|' => {
                    settle!();
                    let l = levels.last_mut().unwrap();
                    *l = (l.0 && l.1, false);
                }
                b'^' if i == 0 => {}
                b'$' if i + 1 == b.len() => {}
                _ => return false,
            }
        }
        i += 1;
    }
    settle!();
    levels.len() == 1 && levels[0].0 && levels[0].1
}

/// `-w` with a pattern that can match in more than one length from one start. ugrep
/// finds a word among all of them; the grep of the system looks at one.
fn word_of_many_lengths(word: bool, fixed: bool, pattern: &str) -> bool {
    word && !fixed && pattern.contains(['*', '+', '?', '|', '{'])
}

/// The arguments of a `grep`, as far as rush reads them.
pub struct GrepArgs<'a> {
    /// The letters of the flags.
    pub flags: String,
    /// The arguments of the flags, as they are written.
    pub flag_args: Vec<&'a str>,
    /// The arguments of the pattern: `pattern`, `-e pattern` or `-epattern`.
    pub pattern_args: Vec<&'a str>,
    pub pattern: &'a str,
    /// Files and folders.
    pub operands: Vec<&'a str>,
    pub include: Vec<&'a str>,
    pub exclude: Vec<&'a str>,
    pub exclude_dir: Vec<&'a str>,
    /// The lines of context of `-A`, `-B` and `-C`, and the number of `-m`.
    pub before: usize,
    pub after: usize,
    pub max: Option<u64>,
}

impl GrepArgs<'_> {
    pub fn has(&self, c: char) -> bool {
        self.flags.contains(c)
    }

    pub fn recursive(&self) -> bool {
        self.has('r') || self.has('R')
    }

    fn filtered(&self) -> bool {
        !(self.include.is_empty() && self.exclude.is_empty() && self.exclude_dir.is_empty())
    }
}

/// `grep [flags] pattern [files]`, with `--include`, `--exclude` and `--exclude-dir` at
/// any place, and flags from a list: no group of flags for which the two programs do not
/// print the same.
fn grep_args<'a>(args: &[&'a str]) -> Option<GrepArgs<'a>> {
    let mut a_ = GrepArgs {
        flags: String::new(),
        flag_args: Vec::new(),
        pattern_args: Vec::new(),
        pattern: "",
        operands: Vec::new(),
        include: Vec::new(),
        exclude: Vec::new(),
        exclude_dir: Vec::new(),
        before: 0,
        after: 0,
        max: None,
    };
    let mut pattern: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        i += 1;
        if let Some(v) = a.strip_prefix("--include=") {
            a_.include.push(v);
        } else if let Some(v) = a.strip_prefix("--exclude=") {
            a_.exclude.push(v);
        } else if let Some(v) = a.strip_prefix("--exclude-dir=") {
            a_.exclude_dir.push(v);
        } else if a.len() > 1 && a.starts_with('-') {
            // short flags come before the pattern
            if pattern.is_some() || a.starts_with("--") {
                return None;
            }
            let b = a.as_bytes();
            let mut k = 1;
            let mut of_pattern = false;
            while k < b.len() {
                let c = b[k] as char;
                k += 1;
                match c {
                    'n' | 'i' | 'c' | 'l' | 'L' | 'o' | 'w' | 'x' | 'q' | 'v' | 'h' | 'H' | 's'
                    | 'E' | 'F' | 'r' | 'R' => a_.flags.push(c),
                    'A' | 'B' | 'C' | 'm' | 'e' => {
                        // the value: the rest of this argument, or the next argument
                        let in_next = k >= b.len();
                        let value = if in_next {
                            let v = *args.get(i)?;
                            i += 1;
                            v
                        } else {
                            &a[k..]
                        };
                        k = b.len();
                        if c == 'e' {
                            // `-ne pattern` is left alone: the flags and the pattern
                            // are kept apart
                            if pattern.is_some() || !a.starts_with("-e") {
                                return None;
                            }
                            pattern = Some(value);
                            of_pattern = true;
                            a_.pattern_args.push(a);
                            if in_next {
                                a_.pattern_args.push(value);
                            }
                        } else if value.is_empty()
                            || value.len() > 4
                            || !value.bytes().all(|d| d.is_ascii_digit())
                            || (c == 'm' && value.bytes().all(|d| d == b'0'))
                        {
                            return None;
                        } else {
                            // a later flag wins over an earlier one
                            let n: usize = value.parse().ok()?;
                            match c {
                                'A' => a_.after = n,
                                'B' => a_.before = n,
                                'C' => (a_.before, a_.after) = (n, n),
                                _ => a_.max = Some(n as u64),
                            }
                            if in_next {
                                a_.flag_args.push(a);
                                a_.flag_args.push(value);
                                of_pattern = true;
                            }
                        }
                        a_.flags.push(c);
                    }
                    _ => return None,
                }
            }
            if !of_pattern {
                a_.flag_args.push(a);
            }
        } else if pattern.is_none() {
            pattern = Some(a);
            a_.pattern_args.push(a);
        } else {
            a_.operands.push(a);
        }
    }
    a_.pattern = pattern?;
    let has = |c: char| a_.has(c);
    let context = has('A') || has('B') || has('C');
    if (has('c') && (has('l') || has('o')))
        || (has('h') && has('H'))
        || (has('o') && (has('w') || has('x') || context))
        || (has('m') && context)
    {
        return None;
    }
    Some(a_)
}

/// The arguments of a `grep` of one file, or of standard input.
struct GrepForm<'a> {
    /// The letters of the flags.
    flags: String,
    pattern: &'a str,
    /// No file: the search reads standard input.
    file: Option<&'a str>,
}

impl GrepForm<'_> {
    fn has(&self, c: char) -> bool {
        self.flags.contains(c)
    }
}

/// `grep [flags] pattern [file]`.
fn grep_form<'a>(args: &[&'a str]) -> Option<GrepForm<'a>> {
    let a = grep_args(args)?;
    if a.operands.len() > 1 || a.filtered() || a.recursive() || a.has('L') {
        return None;
    }
    Some(GrepForm {
        flags: a.flags,
        pattern: a.pattern,
        file: a.operands.first().copied(),
    })
}

/// A search of several files or folders that rush can try (`agent_grep::run`).
fn search_ok(a: &GrepArgs) -> bool {
    let has = |c: char| a.has(c);
    if (has('L') && (has('l') || has('o') || has('q') || has('c'))) || (has('o') && has('c')) {
        return false;
    }
    // the function runs `command grep`, the grep of the system, for these
    if has('v') && (has('l') || has('L') || has('q')) && !a.recursive() {
        return false;
    }
    if !a
        .include
        .iter()
        .chain(&a.exclude)
        .chain(&a.exclude_dir)
        .all(|g| agent_grep::glob_ok(g))
    {
        return false;
    }
    // the function runs `command grep` for some arguments with `$` or `^`
    if a.operands
        .iter()
        .any(|f| f.starts_with('-') || f.contains(['$', '^']))
        || a.pattern_args.iter().any(|p| p.starts_with("-e^"))
    {
        return false;
    }
    grep_pattern_ok(a.pattern, has('F'), false, has('E'))
}

fn literal_args(args: &[Option<String>]) -> Option<Vec<&str>> {
    args.iter().map(|a| a.as_deref()).collect()
}

/// `grep [flags] pattern file`, with a file for which rush can run the search itself.
fn grep_one_file(args: &[&str]) -> bool {
    let form = match grep_form(args) {
        Some(f) => f,
        None => return false,
    };
    let file = match form.file {
        Some(f) => f,
        None => return false,
    };
    // the function reads some names as flags, and gives others to `command grep`
    if file.is_empty() || file.starts_with('-') || file.contains(['$', '^', '\n']) {
        return false;
    }
    // rush's own search (`agent_grep`) looks at all lengths
    if word_of_many_lengths(form.has('w'), form.has('F'), form.pattern) {
        return false;
    }
    // ugrep counts in its own way with `-v` (`agent_grep`)
    if form.has('v') && form.has('c') {
        return false;
    }
    // in these directories the function gives more flags to ugrep
    let home = std::env::var("HOME").unwrap_or_default();
    let parent = home
        .rfind('/')
        .map_or("/", |i| if i == 0 { "/" } else { &home[..i] });
    if home.is_empty()
        || [home.as_str(), &format!("{home}/Library"), parent, "/"]
            .iter()
            .any(|d| same_file(".", d))
    {
        return false;
    }
    let ascii = match text_file(file) {
        Some(a) => a,
        None => return false,
    };
    // other characters than ASCII in the file: the two programs can read a character, a
    // word or a letter in two cases differently
    if !ascii && (form.has('i') || form.has('w') || form.has('x')) {
        return false;
    }
    grep_pattern_ok(form.pattern, form.has('F'), !ascii, form.has('E'))
}

/// `grep [flags] pattern`: a search of standard input. Only the arguments are known
/// here; `grep_stdin` looks at the input when the command runs.
fn grep_stdin_form(args: &[Option<String>]) -> bool {
    match literal_args(args).and_then(|a| grep_form(&a)) {
        // `-c` with `-q`: ugrep prints no number
        Some(f) => {
            f.file.is_none()
                && !(f.has('c') && f.has('q'))
                && !word_of_many_lengths(f.has('w'), f.has('F'), f.pattern)
                && grep_pattern_ok(f.pattern, f.has('F'), false, f.has('E'))
        }
        None => false,
    }
}

/// What the shell does with a `grep` that has no alias and no function in rush.
pub enum GrepRun {
    /// Nothing to do before rush runs the command.
    No,
    /// The search has run; this is its status.
    Ran(i32),
    /// rush runs the search. With a number: that file is the input, in place of
    /// standard input.
    Rush(Option<i32>),
    /// zsh runs the function. With bytes: the start of the input, read from standard
    /// input before, and true if that is all of the input.
    Zsh(Option<(Vec<u8>, bool)>),
}

/// The most input that rush keeps, and the longest time that it waits for the end of
/// the input. After that the function of the snapshot reads the input, as before.
const GREP_STDIN_MAX: usize = 16 << 20;
const GREP_STDIN_WAIT_MS: u64 = 100;

/// A file with no name, for reading and writing.
pub(crate) fn temp_file() -> Option<i32> {
    let name = CString::new(format!("{}/grep-XXXXXX", cache_dir()?)).ok()?;
    let mut raw = name.into_bytes_with_nul();
    let fd = unsafe { libc::mkstemp(raw.as_mut_ptr() as *mut libc::c_char) };
    if fd < 0 {
        return None;
    }
    unsafe {
        libc::unlink(raw.as_ptr() as *const libc::c_char);
    }
    Some(fd)
}

/// A file with these bytes, open to read at its start. It has no name.
fn input_fd(data: &[u8]) -> Option<i32> {
    if data.len() <= 8192 {
        // a pipe holds this much with no reader
        let (r, w) = sys::pipe_cloexec()?;
        let ok = sys::write_all(w, data);
        sys::close(w);
        if ok {
            return Some(r);
        }
        sys::close(r);
        return None;
    }
    let fd = temp_file()?;
    if sys::write_all(fd, data) && unsafe { libc::lseek(fd, 0, libc::SEEK_SET) } == 0 {
        return Some(fd);
    }
    sys::close(fd);
    None
}

/// A `grep` runs, and the snapshot has the function of Claude Code (`Check` let the
/// command through). `alias`: the alias of `grep` is in force too.
pub fn grep_run(args: &[String], alias: bool, child: &mut agent_grep::Child) -> GrepRun {
    let words: Vec<&str> = args.iter().map(|a| a.as_str()).collect();
    let zsh = |why: &str| {
        trace("grep", &format!("zsh: {why}"));
        GrepRun::Zsh(None)
    };
    let mut a = match grep_args(&words) {
        Some(a) => a,
        None => return zsh("the flags"),
    };
    let single = !a.recursive() && !a.filtered() && !a.has('L');
    if single && a.operands.is_empty() {
        return grep_stdin(&words);
    }
    if single && a.operands.len() == 1 && grep_one_file(&words) {
        // ugrep does not search its own output, and a closed output changes its status
        return match agent_grep::own_output(a.operands[0]) {
            Ok(false) => GrepRun::No,
            Ok(true) => zsh("the searched file is the output"),
            Err(why) => zsh(why),
        };
    }
    if null_output() {
        // the function adds `-q` to a `-v`, and then runs `command grep`
        if a.has('v') && !a.recursive() {
            return zsh("-v with no output");
        }
        // ugrep sees where its output goes, and searches as with `-q`, but it still
        // warns about paths (`agent_grep`)
        a.flags.push('Q');
    }
    if !search_ok(&a) {
        return zsh("a form that rush does not take");
    }
    if alias && a.recursive() {
        return zsh("the alias of `grep' excludes folders");
    }
    if std::env::var_os("GREP_OPTIONS").is_some() {
        return zsh("GREP_OPTIONS");
    }
    match agent_grep::run(&a, child) {
        Ok(status) => GrepRun::Ran(status),
        Err(why) => zsh(why),
    }
}

/// True if standard output is `/dev/null`.
fn null_output() -> bool {
    let mut out: libc::stat = unsafe { std::mem::zeroed() };
    let mut null: libc::stat = unsafe { std::mem::zeroed() };
    unsafe {
        libc::fstat(1, &mut out) == 0
            && libc::stat(c"/dev/null".as_ptr(), &mut null) == 0
            && out.st_dev == null.st_dev
            && out.st_ino == null.st_ino
    }
}

/// A search of standard input: rush reads the input first, because the two programs
/// print the same only for text. For other input zsh runs the function.
fn grep_stdin(words: &[&str]) -> GrepRun {
    let form = match grep_form(words) {
        Some(f)
            if f.file.is_none()
                && !(f.has('c') && f.has('q'))
                && !word_of_many_lengths(f.has('w'), f.has('F'), f.pattern)
                && grep_pattern_ok(f.pattern, f.has('F'), false, f.has('E')) =>
        {
            f
        }
        _ => {
            trace("grep", "zsh: a form that rush does not take");
            return GrepRun::Zsh(None);
        }
    };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(0, &mut st) } != 0 || sys::isatty(0) {
        // ugrep with a terminal as input searches the directory
        trace("grep", "zsh: standard input is a terminal or is closed");
        return GrepRun::Zsh(None);
    }
    let regular = st.st_mode & libc::S_IFMT == libc::S_IFREG;
    let start = if regular {
        unsafe { libc::lseek(0, 0, libc::SEEK_CUR) }
    } else {
        -1
    };
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 65536];
    let begin = std::time::Instant::now();
    let end = loop {
        if buf.len() > GREP_STDIN_MAX {
            break false;
        }
        if !regular {
            let left = GREP_STDIN_WAIT_MS.saturating_sub(begin.elapsed().as_millis() as u64);
            let mut pfd = libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            };
            let r = if left == 0 {
                0
            } else {
                unsafe { libc::poll(&mut pfd, 1, left as i32) }
            };
            if r < 0 && sys::errno() == libc::EINTR {
                continue;
            }
            if r <= 0 {
                break false;
            }
        }
        let n = sys::read_fd(0, &mut chunk);
        if n == 0 {
            break true;
        }
        if n < 0 {
            break false;
        }
        buf.extend_from_slice(&chunk[..n as usize]);
    };
    let why = if !end {
        Some("the input is long or slow")
    } else {
        match text_bytes(&buf) {
            None => Some("the input is not UTF-8 text"),
            Some(_) if buf.last().is_some_and(|c| *c != b'\n') => {
                Some("no newline at the end of the input")
            }
            // ugrep removes the mark
            Some(_) if buf.starts_with(b"\xef\xbb\xbf") => {
                Some("the input starts with a byte order mark")
            }
            Some(false)
                if form.has('i')
                    || form.has('w')
                    || form.has('x')
                    || !grep_pattern_ok(form.pattern, form.has('F'), true, form.has('E')) =>
            {
                Some("the input has other characters than ASCII")
            }
            Some(_) => None,
        }
    };
    if let Some(why) = why {
        trace("grep", &format!("zsh: {why}"));
    }
    if regular && start >= 0 && unsafe { libc::lseek(0, start, libc::SEEK_SET) } == start {
        // the file is read again from the same place
        return if why.is_none() {
            GrepRun::Rush(None)
        } else {
            GrepRun::Zsh(None)
        };
    }
    if why.is_none() {
        if let Some(fd) = input_fd(&buf) {
            return GrepRun::Rush(Some(fd));
        }
        trace("grep", "zsh: no file for the input");
    }
    GrepRun::Zsh(Some((buf, end)))
}

/// The call of the function of the snapshot, with the alias, as the invocation of
/// Claude Code does it.
pub fn grep_zsh_argv(zsh: &str, snapshot: &str, args: &[String]) -> Vec<String> {
    let mut v = vec![
        zsh.to_string(),
        "-c".into(),
        "source \"$1\" 2>/dev/null; shift; eval 'grep \"$@\"'".into(),
        "zsh".into(),
        snapshot.to_string(),
    ];
    v.extend(args.iter().cloned());
    v
}

// ---------- does zsh read the command as rush does? ----------

/// Commands that zsh has and rush has not, or that report the state of the shell itself.
const ZSH_COMMANDS: &[&str] = &[
    ".",
    "alias",
    "autoload",
    "bg",
    "bindkey",
    "builtin",
    "bye",
    "caller",
    "chdir",
    "compdef",
    "compgen",
    "complete",
    "coproc",
    "declare",
    "dirs",
    "disable",
    "disown",
    "emulate",
    "enable",
    "eval",
    "fc",
    "fg",
    "float",
    "function",
    "functions",
    "hash",
    "help",
    "history",
    "integer",
    "jobs",
    "let",
    "limit",
    "log",
    "logout",
    "mapfile",
    "nocorrect",
    "noglob",
    "popd",
    "print",
    "pushd",
    "r",
    "readarray",
    "rehash",
    "repeat",
    "sched",
    "select",
    "setopt",
    "shopt",
    "source",
    "suspend",
    "time",
    "times",
    "ttyctl",
    "type",
    "typeset",
    "unalias",
    "unfunction",
    "unhash",
    "unlimit",
    "unsetopt",
    "vared",
    "whence",
    "where",
    "which",
    "zcompile",
    "zformat",
    "zle",
    "zmodload",
    "zparseopts",
    "zstyle",
];

/// Commands that change the state of the shell. In zsh the last command of a pipeline
/// runs in the shell itself; in rush it runs in a child.
const STATE_COMMANDS: &[&str] = &[
    "cd", "exec", "exit", "export", "getopts", "local", "read", "readonly", "return", "set",
    "shift", "trap", "umask", "unset", "wait",
];

/// Parameters that zsh sets and rush does not, or sets to another value.
const ZSH_PARAMS: &[&str] = &[
    "0",
    "-",
    "_",
    "RANDOM",
    "SECONDS",
    "LINENO",
    "EPOCHSECONDS",
    "EPOCHREALTIME",
    "PIPESTATUS",
    "pipestatus",
    "FUNCNAME",
    "funcstack",
    "argv",
    "path",
    "fpath",
    "cdpath",
    "status",
    "SHLVL",
    "COLUMNS",
    "LINES",
    "HISTFILE",
    "TTY",
    "options",
    "aliases",
    "functions",
    "commands",
    "REPLY",
    "reply",
    "MATCH",
    "match",
    "OSTYPE",
    "MACHTYPE",
    "HOSTTYPE",
    "VENDOR",
    "CPUTYPE",
    "UID",
    "EUID",
    "GID",
    "EGID",
    "USERNAME",
    "HOST",
    "HOSTNAME",
    "PPID",
    "TTYIDLE",
    "ARGC",
    "ERRNO",
    "signals",
    "module_path",
    "manpath",
    "mailpath",
    "watch",
    "psvar",
    "zsh_eval_context",
];

/// The name is `pipefail`, in one of the ways in which zsh reads an option name.
fn is_pipefail(name: &str) -> bool {
    name.replace('_', "").eq_ignore_ascii_case("pipefail")
}

/// A statement of the snapshot, not in a function, turns on `pipefail`.
fn sets_pipefail(text: &str) -> bool {
    text.lines()
        .filter(|l| l.starts_with("setopt ") || l.starts_with("set "))
        .any(|l| {
            l.split(|c: char| c.is_whitespace() || c == ';')
                .any(is_pipefail)
        })
}

/// `set` with these arguments can turn on `pipefail`: the name is there, or an argument
/// that is not literal.
fn can_set_pipefail(args: &[Option<String>]) -> bool {
    for a in args {
        match a.as_deref() {
            Some("--") => return false,
            None => return true,
            Some(a) if is_pipefail(a) => return true,
            _ => {}
        }
    }
    false
}

/// The command has its own standard input: `<`, `<<`, `<<<`.
fn own_input(redirs: &[Redirect]) -> bool {
    redirs.iter().any(|r| {
        matches!(r.op, RedirOp::In | RedirOp::HereDoc | RedirOp::HereStr) && r.fd.unwrap_or(0) == 0
    })
}

struct Check<'a> {
    index: &'a Index,
    /// The text of the command.
    text: &'a str,
    /// A `grep` that rush takes is in the command.
    takes_grep: Cell<bool>,
    /// `Index::ugrep_there` was true at the first `grep`.
    ugrep_found: Cell<bool>,
    /// The depth of loops and functions.
    repeated: Cell<u32>,
    /// The command can turn on `pipefail`.
    pipefail: Cell<bool>,
}

type Reason = Result<(), String>;

/// Two redirections of one file descriptor, or one and a pipe: zsh writes to both (or
/// reads the one and then the other), and rush uses only the last one.
fn multios(redirs: &[Redirect], pipe_in: bool, pipe_out: bool) -> bool {
    let mut used: Vec<i32> = Vec::new();
    if pipe_in {
        used.push(0);
    }
    if pipe_out {
        used.push(1);
    }
    for r in redirs {
        let fds: &[i32] = match r.op {
            RedirOp::OutErr | RedirOp::AppendOutErr => &[1, 2],
            RedirOp::Out | RedirOp::Append | RedirOp::DupOut => &[1],
            RedirOp::In
            | RedirOp::DupIn
            | RedirOp::ReadWrite
            | RedirOp::HereDoc
            | RedirOp::HereStr => &[0],
        };
        let one = r.fd.map(|fd| [fd]);
        for fd in one.as_ref().map_or(fds, |f| &f[..]) {
            if used.contains(fd) {
                return true;
            }
            used.push(*fd);
        }
    }
    false
}

impl Check<'_> {
    fn whole(&self, p: &Program) -> Reason {
        self.program(p)?;
        // the status of a command before the `grep`, and of the `grep`, is not the same
        // when rush has read all of the input first
        if self.takes_grep.get() && self.pipefail.get() {
            return Err("`pipefail' and a `grep'".into());
        }
        Ok(())
    }

    fn program(&self, p: &Program) -> Reason {
        for item in &p.items {
            self.pipeline(&item.andor.first)?;
            for (_, pl) in &item.andor.rest {
                self.pipeline(pl)?;
            }
        }
        Ok(())
    }

    fn pipeline(&self, pl: &Pipeline) -> Reason {
        if pl.cmds.len() > 1 {
            let in_shell = match pl.cmds.last() {
                Some(Command::Simple(sc)) => match sc.words.first() {
                    None => true,
                    Some(w) => literal(w).is_none_or(|n| STATE_COMMANDS.contains(&n.as_str())),
                },
                Some(Command::Compound(Compound::Subshell(_), _)) => false,
                _ => true,
            };
            if in_shell {
                return Err(
                    "the last command of a pipeline runs in the shell itself in zsh".into(),
                );
            }
        }
        for (i, c) in pl.cmds.iter().enumerate() {
            let redirs = match c {
                Command::Simple(sc) => &sc.redirs,
                Command::Compound(_, redirs) => redirs,
                Command::FuncDef(..) => continue,
            };
            if multios(redirs, i > 0, i + 1 < pl.cmds.len()) {
                return Err(
                    "zsh uses each of two redirections of one file descriptor (MULTIOS)".into(),
                );
            }
        }
        for (i, c) in pl.cmds.iter().enumerate() {
            match c {
                // the input of this command is the pipe, and no other command reads it
                Command::Simple(sc) if i > 0 => self.simple(sc, true)?,
                _ => self.command(c)?,
            }
        }
        Ok(())
    }

    fn command(&self, c: &Command) -> Reason {
        match c {
            Command::Simple(sc) => self.simple(sc, false),
            Command::FuncDef(_, body) => self.again(|| self.command(body)),
            Command::Compound(comp, redirs) => {
                self.redirs(redirs)?;
                match comp {
                    Compound::Brace(p) | Compound::Subshell(p) => self.program(p),
                    Compound::If { conds, els } => {
                        for (c, b) in conds {
                            self.program(c)?;
                            self.program(b)?;
                        }
                        els.as_ref().map_or(Ok(()), |p| self.program(p))
                    }
                    Compound::While { cond, body, .. } => self.again(|| {
                        self.program(cond)?;
                        self.program(body)
                    }),
                    Compound::For { words, body, .. } => {
                        for w in words.iter().flatten() {
                            self.word(w, false)?;
                        }
                        self.again(|| self.program(body))
                    }
                    Compound::Case { word, arms } => {
                        self.word(word, false)?;
                        for (pats, body) in arms {
                            for p in pats {
                                self.word(p, true)?;
                            }
                            self.program(body)?;
                        }
                        Ok(())
                    }
                }
            }
        }
    }

    /// `piped`: the command is a part of a pipeline after a `|`.
    fn simple(&self, sc: &SimpleCmd, piped: bool) -> Reason {
        for (_, w) in &sc.assigns {
            self.word(w, true)?;
        }
        self.redirs(&sc.redirs)?;
        let first = match sc.words.first() {
            Some(w) => w,
            None => return Ok(()),
        };
        let name = match literal(first) {
            Some(n) => n,
            None => return Err("the name of the command is not literal".into()),
        };
        let args: Vec<Option<String>> = sc.words[1..].iter().map(literal).collect();
        let soft = if self.index.soft(&name) {
            self.soft_ok(&name, &args)
        } else {
            // the `grep` function of Claude Code (`grep_run` looks at the files and the
            // input when the command runs)
            name == "grep" && self.index.grep_function() && self.grep_ok(sc, &args, piped)?
        };
        self.state_of_grep(&name, &args)?;
        if self.index.has(&name) && !soft {
            return Err(format!(
                "`{name}' is an alias or a function of the snapshot"
            ));
        }
        if ZSH_COMMANDS.contains(&name.as_str()) {
            return Err(format!("`{name}' is a command of zsh"));
        }
        let flag = |ok: &dyn Fn(&str) -> bool| {
            args.iter()
                .all(|a| a.as_ref().is_none_or(|a| !a.starts_with('-') || ok(a)))
        };
        let same = match name.as_str() {
            "read" => flag(&|a| a == "-r"),
            "printf" | "export" | "readonly" | "trap" | "umask" | "wait" => {
                !matches!(args.first(), Some(Some(a)) if a.starts_with('-') && a != "--")
            }
            "command" => match args.first() {
                // `command -v name`: zsh also reports aliases, functions and its own commands
                Some(Some(a)) if a == "-v" => args[1..].iter().all(|n| match n {
                    Some(n) => !self.index.has(n) && !ZSH_COMMANDS.contains(&n.as_str()),
                    None => false,
                }),
                Some(Some(a)) => !a.starts_with('-'),
                _ => true,
            },
            "set" => args.iter().all(|a| match a.as_deref() {
                Some(a) if a.starts_with('-') || a.starts_with('+') => {
                    a == "--"
                        || a == "-o"
                        || a == "+o"
                        || a[1..]
                            .bytes()
                            .all(|c| matches!(c, b'e' | b'u' | b'x' | b'f'))
                }
                Some(a) => {
                    matches!(a, "errexit" | "nounset" | "xtrace" | "noglob" | "pipefail")
                        || !args.iter().any(|x| x.as_deref() == Some("-o"))
                }
                None => true,
            }),
            _ => true,
        };
        if !same {
            return Err(format!(
                "`{name}' with these options is not the same in zsh"
            ));
        }
        if !(sc.words.len() > 1 && name == "[") {
            self.word(first, false)?;
        } else {
            // `[` is the command here, not the start of a pattern
        }
        for w in &sc.words[1..] {
            self.word(w, false)?;
        }
        Ok(())
    }

    fn again<T>(&self, f: impl FnOnce() -> T) -> T {
        self.repeated.set(self.repeated.get() + 1);
        let r = f();
        self.repeated.set(self.repeated.get() - 1);
        r
    }

    /// True if rush takes this `grep` in place of the function.
    fn grep_ok(
        &self,
        sc: &SimpleCmd,
        args: &[Option<String>],
        piped: bool,
    ) -> Result<bool, String> {
        // looked at once, at the first `grep` of the command
        if !self.ugrep_found.get() {
            if !self.index.ugrep_there() {
                return Err("no program of the `grep' function of the snapshot can run".into());
            }
            self.ugrep_found.set(true);
        }
        if !sc.assigns.is_empty()
            || !self.plain_output()
            || std::env::var_os("GREP_OPTIONS").is_some()
        {
            return Ok(false);
        }
        // a byte that no flag and no pattern of rush has
        const NOT_LITERAL: &str = "\u{1}";
        let words: Vec<&str> = args
            .iter()
            .map(|a| a.as_deref().unwrap_or(NOT_LITERAL))
            .collect();
        let a = match grep_args(&words) {
            Some(a) => a,
            None => return Ok(false),
        };
        // no word that is sure to be a file: the search can read standard input
        let reads_input = !a.recursive() && a.operands.iter().all(|f| *f == NOT_LITERAL);
        if a.operands.is_empty() && !a.recursive() {
            if !grep_stdin_form(args) {
                return Ok(false);
            }
        } else {
            if !grep_pattern_ok(a.pattern, a.has('F'), false, a.has('E'))
                || (a.recursive() && self.index.grep_alias())
            {
                return Ok(false);
            }
            let single = !a.recursive() && !a.filtered() && !a.has('L') && a.operands.len() == 1;
            if !single && !search_ok(&a) {
                return Ok(false);
            }
            let redirected = |f: &str| {
                sc.redirs
                    .iter()
                    .any(|r| literal(&r.word).is_none_or(|w| w == f))
            };
            // one text file that is there now: rush is sure to run this itself
            let sure =
                single && !reads_input && grep_one_file(&words) && !redirected(a.operands[0]);
            // zsh can get this `grep` when it runs. In a loop that can be many starts of
            // zsh, which cost more than zsh for the whole command
            if !sure && self.repeated.get() > 0 {
                return Ok(false);
            }
        }
        // the line of zsh in the message for a pattern with no file: known for one line
        let glob = |w: &Word| {
            w.iter()
                .any(|p| matches!(p, Part::Lit(s) if s.contains(['*', '?', '['])))
        };
        if self.text.contains('\n') && sc.words[1..].iter().any(glob) {
            return Ok(false);
        }
        self.takes_grep.set(true);
        // how much such a search reads is known to ugrep only
        if reads_input
            && (a.has('q') || a.has('m') || a.has('l'))
            && !piped
            && !own_input(&sc.redirs)
        {
            return Err("`grep' stops early, and a later command can read the same input".into());
        }
        Ok(true)
    }

    /// What `set` and `trap` can do to a `grep` of standard input.
    fn state_of_grep(&self, name: &str, args: &[Option<String>]) -> Reason {
        let (mut name, mut args) = (Some(name), args);
        while name == Some("command") && !args.is_empty() {
            name = args[0].as_deref();
            args = &args[1..];
        }
        match name {
            // `command $c`: the command can be `set`
            None => self.pipefail.set(true),
            Some("set") if can_set_pipefail(args) => self.pipefail.set(true),
            // rush does not look at the commands of a trap
            Some("trap") => match args.first() {
                Some(None) => self.pipefail.set(true),
                Some(Some(a)) => {
                    if self.index.grep_function() && a.contains("grep") {
                        return Err("`grep' in a trap".into());
                    }
                    if a.replace('_', "").to_ascii_lowercase().contains("pipefail") {
                        self.pipefail.set(true);
                    }
                }
                None => {}
            },
            _ => {}
        }
        Ok(())
    }

    /// The command has a name that is a soft alias (`soft_alias`). True if the flags of
    /// the alias change nothing for this command, so rush can run it with no alias.
    fn soft_ok(&self, name: &str, args: &[Option<String>]) -> bool {
        // the flags are about colour
        if !self.plain_output() {
            return false;
        }
        match name {
            // `--exclude-dir` has an effect in a search of directories only. A long
            // option, or a group of flags with `r`, `R` or `d`, can start one; an
            // argument that is not literal can be such a flag.
            "grep" => {
                std::env::var_os("GREP_OPTIONS").is_none()
                    && args.iter().all(|a| match a {
                        Some(a) => {
                            !(a.starts_with("--") && a.len() > 2)
                                && !(a.starts_with('-') && a.contains(['r', 'R', 'd']))
                        }
                        None => false,
                    })
            }
            "ls" => std::env::var_os("CLICOLOR_FORCE").is_none(),
            _ => false,
        }
    }

    /// No terminal on the output, and no terminal or colour variable in the text of the
    /// command.
    fn plain_output(&self) -> bool {
        !(sys::isatty(1)
            || sys::isatty(2)
            || ["/dev/tty", "/dev/std", "/dev/fd", "COLOR"]
                .iter()
                .any(|t| self.text.contains(t)))
    }

    fn redirs(&self, redirs: &[Redirect]) -> Reason {
        for r in redirs {
            self.word(&r.word, r.op == RedirOp::HereDoc)?;
            if let Some(h) = &r.here {
                self.word(&h.borrow(), true)?;
            }
        }
        Ok(())
    }

    /// `no_glob`: the word is not expanded to file names (an assignment, a here-document).
    fn word(&self, w: &Word, no_glob: bool) -> Reason {
        if matches!(w.as_slice(), [Part::Lit(s)] if s == "[" || s == "]") {
            return Ok(());
        }
        self.parts(w, no_glob)
    }

    fn parts(&self, parts: &[Part], quoted: bool) -> Reason {
        for (i, p) in parts.iter().enumerate() {
            match p {
                Part::Lit(s) if !quoted => {
                    if s.contains("**") {
                        return Err("`**' is a recursive pattern in zsh".into());
                    }
                    if let Some(open) = s.find('{') {
                        let rest = &s[open..];
                        if rest.contains('}') && (rest.contains(',') || rest.contains("..")) {
                            return Err("brace expansion".into());
                        }
                    }
                    let b = s.as_bytes();
                    for (k, c) in b.iter().enumerate() {
                        if *c == b'[' && !b[(k + 2).min(b.len())..].contains(&b']') {
                            return Err("`[' with no `]' is a bad pattern in zsh".into());
                        }
                    }
                    if s.contains(['<', '>']) {
                        return Err("`<' or `>' in a word".into());
                    }
                }
                Part::Lit(_) | Part::Quoted(_) | Part::Tilde(_) => {}
                Part::DQ(inner) => self.parts(inner, true)?,
                Part::CmdSub(prog) => self.program(prog)?,
                Part::Arith(inner) => {
                    for q in inner {
                        if let Part::Lit(s) = q {
                            if s.contains('.') {
                                return Err("arithmetic with a fraction".into());
                            }
                        }
                    }
                    self.parts(inner, true)?;
                }
                Part::Param(pe) => {
                    if ZSH_PARAMS.contains(&pe.name.as_str())
                        || pe.name.starts_with("ZSH_")
                        || pe.name.starts_with("BASH")
                    {
                        return Err(format!("`${}' is not the same in zsh", pe.name));
                    }
                    if matches!(parts.get(i + 1), Some(Part::Lit(s)) if s.starts_with('[')) {
                        return Err("a subscript after a parameter".into());
                    }
                    match &pe.op {
                        ParamOp::Plain | ParamOp::Length => {}
                        ParamOp::Default { word, .. }
                        | ParamOp::Assign { word, .. }
                        | ParamOp::Error { word, .. }
                        | ParamOp::Alt { word, .. }
                        | ParamOp::TrimPrefix { word, .. }
                        | ParamOp::TrimSuffix { word, .. } => self.parts(word, true)?,
                        ParamOp::Replace { pat, rep, .. } => {
                            self.parts(pat, true)?;
                            self.parts(rep, true)?;
                        }
                        ParamOp::Substr { off, len } => {
                            self.parts(off, true)?;
                            if let Some(l) = len {
                                self.parts(l, true)?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

// ---------- running ----------

pub(crate) fn trace(route: &str, reason: &str) {
    if let Ok(file) = std::env::var("RUSH_AGENT_TRACE") {
        let fd = sys::open(
            &file,
            libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND | libc::O_CLOEXEC,
            0o600,
        );
        if fd >= 0 {
            sys::write_all(
                fd,
                format!("{route}\t{}\n", reason.replace('\n', " ")).as_bytes(),
            );
            sys::close(fd);
        }
    }
}

/// The guard does not let the command run. Status 126: the command cannot run.
pub fn blocked(reason: &str) -> ! {
    trace("blocked", reason);
    sys::err(&format!("guard: not run: {reason}"));
    unsafe { libc::_exit(126) }
}

/// Give the invocation to another shell, unchanged.
fn hand_over(shell: &str, inv: &OsStr, reason: &str) -> ! {
    trace(shell.rsplit('/').next().unwrap_or(shell), reason);
    let args = [
        sys::cstr(shell),
        sys::cstr("-c"),
        CString::new(inv.as_bytes()).unwrap_or_default(),
    ];
    let argv = [
        args[0].as_ptr(),
        args[1].as_ptr(),
        args[2].as_ptr(),
        std::ptr::null(),
    ];
    unsafe {
        libc::execv(argv[0], argv.as_ptr());
    }
    sys::err(&format!("{shell}: {}", sys::strerror(sys::errno())));
    unsafe { libc::_exit(127) }
}

fn zsh_path(inv: &str) -> String {
    let want = if inv.contains("/shell-snapshots/snapshot-bash-") {
        "bash"
    } else {
        "zsh"
    };
    match std::env::var("SHELL") {
        Ok(s) if s.starts_with('/') && s.rsplit('/').next() == Some(want) => s,
        _ => format!("/bin/{want}"),
    }
}

fn write_cwd(file: &str) -> i32 {
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            sys::err(&format!("pwd: {e}"));
            return 1;
        }
    };
    let fd = sys::open(
        file,
        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
        0o666,
    );
    if fd < 0 {
        sys::err(&format!("{file}: {}", sys::strerror(sys::errno())));
        return 1;
    }
    let mut data = cwd.as_os_str().as_bytes().to_vec();
    data.push(b'\n');
    let ok = sys::write_all(fd, &data);
    sys::close(fd);
    if ok {
        0
    } else {
        1
    }
}

pub fn run(inv: &OsStr) -> ! {
    let text = match inv.to_str() {
        Some(t) => t,
        None => hand_over("/bin/zsh", inv, "the invocation is not UTF-8"),
    };
    if !is_bash_invocation(text) {
        hand_over("/bin/sh", inv, "not the invocation of a Bash tool call");
    }
    let zsh = zsh_path(text);
    let parsed = match parse_invocation(text) {
        Some(p) => p,
        None => hand_over(&zsh, inv, "the form of the invocation is not known"),
    };
    let index = load_index(&parsed.snapshot);
    let prog = match parser::parse(&parsed.command) {
        Ok(p) => p,
        Err(e) => {
            if let Some(reason) = guard::deny_text(&parsed.command) {
                blocked(&reason);
            }
            hand_over(
                &zsh,
                inv,
                &format!("rush cannot parse the command: {}", e.msg),
            )
        }
    };
    let verdict = guard::check(&prog);
    if let Verdict::Deny(reason) = &verdict {
        blocked(reason);
    }
    let to_zsh = if index.ok {
        let check = Check {
            index: &index,
            text: &parsed.command,
            takes_grep: Cell::new(false),
            ugrep_found: Cell::new(false),
            repeated: Cell::new(0),
            pipefail: Cell::new(false),
        };
        check.whole(&prog).err()
    } else {
        Some("the snapshot has a statement that rush cannot apply".to_string())
    };
    if let Some(reason) = to_zsh {
        // zsh runs the command, so this is the last look at it
        match verdict {
            Verdict::Runtime(what) => blocked(&format!(
                "{what}, and zsh runs this command ({reason}), so the guard cannot check it then"
            )),
            Verdict::Opaque => {
                if let Some(r) = guard::deny_text(&parsed.command) {
                    blocked(&r);
                }
            }
            _ => {}
        }
        hand_over(&zsh, inv, &reason);
    }
    trace("rush", "");
    if parsed.stdin_null {
        let fd = sys::open("/dev/null", libc::O_RDONLY, 0);
        if fd < 0 {
            sys::err(&format!("/dev/null: {}", sys::strerror(sys::errno())));
            unsafe { libc::_exit(1) }
        }
        if fd != 0 {
            sys::dup2(fd, 0);
            sys::close(fd);
        }
    }
    let mut sh = Shell::new();
    sh.opts.zsh = true;
    sh.opts.guard = true;
    sh.opts.eval_line = !parsed.command.trim_end().contains('\n');
    if index.grep_function() {
        sh.opts.grep_fn = Some((zsh.clone(), parsed.snapshot.clone(), index.grep_alias()));
    }
    if let Some(path) = index.path {
        // the snapshot sets PATH for every command
        let _ = sh.set_var("PATH", path);
        sh.export_var("PATH");
    }
    let st = match sh.run_program(&prog) {
        // `&& pwd -P >| file`: only after a command that succeeded
        Ok(0) => write_cwd(&parsed.cwd_file),
        Err(Flow::Break(_)) | Err(Flow::Continue(_)) => write_cwd(&parsed.cwd_file),
        r => flow_status(r),
    };
    sh.last_status = st;
    sh.run_exit_trap();
    unsafe { libc::_exit(st & 0xff) }
}

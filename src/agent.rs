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

use crate::ast::*;
use crate::guard::{self, literal, Verdict};
use crate::parser;
use crate::shell::{flow_status, Flow, Shell};
use crate::sys;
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
    if w.is_empty() || w.contains(|c| matches!(c, '\'' | '"' | '\\' | '$' | '`' | ';' | '&' | '|' | '<' | '>' | '(' | ')' | '\n')) {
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
            if !r[..end].bytes().all(|c| c.is_ascii_uppercase() || c == b'_' || c == b' ') {
                return None;
            }
            rest = &r[end + QUIET_OK.len()..];
        } else if let Some(r) = rest.strip_prefix("{ \\builtin shopt -u ") {
            // The form with a prefix: Claude Code does not know which shell the prefix
            // starts, so it tries the options of bash and then those of zsh.
            let end = r.find(" || \\builtin setopt ")?;
            if !r[..end].bytes().all(|c| c.is_ascii_lowercase() || c == b'_' || c == b' ') {
                return None;
            }
            let r = &r[end + " || \\builtin setopt ".len()..];
            const END: &str = "; } >/dev/null 2>&1 || true && ";
            let end = r.find(END)?;
            if !r[..end].bytes().all(|c| c.is_ascii_uppercase() || c == b'_' || c == b' ') {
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
    Some(Invocation { snapshot, command, stdin_null, cwd_file })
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
    /// a terminal (see `soft_alias`): " name name ".
    soft: String,
    path: Option<String>,
    /// False if the snapshot has a statement that rush cannot apply.
    ok: bool,
}

impl Index {
    fn empty() -> Index {
        Index { names: String::from("\n"), soft: String::from(" "), path: None, ok: true }
    }

    fn has(&self, name: &str) -> bool {
        !name.contains('\n') && self.names.contains(&format!("\n{name}\n"))
    }

    fn soft(&self, name: &str) -> bool {
        self.soft.contains(&format!(" {name} "))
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
                || w.strip_prefix("--exclude-dir=").map_or(false, |v| {
                    !v.is_empty() && v.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b',' | b'{' | b'}' | b'-'))
                })
        }),
        "ls" => words.all(|w| w == "-G"),
        _ => false,
    }
}

fn unquote_value(v: &str) -> Option<String> {
    if !v.starts_with('\'') {
        return if v.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '$' | '`' | '\\' | ';')) { None } else { Some(v.to_string()) };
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

fn build_index(text: &str) -> Index {
    let mut idx = Index::empty();
    let mut soft = Vec::new();
    for line in text.lines() {
        if let Some(r) = line.strip_prefix("alias -- ") {
            if let Some(eq) = r.find('=') {
                let name = &r[..eq];
                idx.names.push_str(name);
                idx.names.push('\n');
                if unquote_value(&r[eq + 1..]).map_or(false, |v| soft_alias(name, &v)) {
                    soft.push(name);
                }
            }
        } else if let Some(name) = line.strip_suffix(" () {") {
            if !name.starts_with(|c: char| c.is_whitespace()) {
                idx.names.push_str(name);
                idx.names.push('\n');
            }
        } else if let Some(r) = line.trim_start().strip_prefix("function ") {
            let name = r.split(|c: char| c.is_whitespace() || c == '(' || c == '{').next().unwrap_or("");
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
    for name in soft {
        // not if the snapshot has the name a second time (a function, another alias)
        if idx.names.matches(&format!("\n{name}\n")).count() == 1 && !idx.soft(name) {
            idx.soft.push_str(name);
            idx.soft.push(' ');
        }
    }
    idx
}

fn cache_dir() -> Option<String> {
    let base = std::env::var("TMPDIR").ok().filter(|d| d.starts_with('/')).unwrap_or_else(|| "/tmp".into());
    let dir = format!("{}/rush-agent-{}", base.trim_end_matches('/'), unsafe { libc::getuid() });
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
    let fd = sys::open(path, libc::O_RDONLY | libc::O_CLOEXEC | if nofollow { libc::O_NOFOLLOW } else { 0 }, 0);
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
    let stamp = format!("rush-agent-index 2 {} {} {}", st.st_mtime, st.st_mtime_nsec, st.st_size);
    let base = snapshot.rsplit('/').next().unwrap_or("snapshot");
    let cache = cache_dir().map(|d| format!("{d}/{base}.idx"));
    if let Some(cache) = &cache {
        if let Some((data, cst)) = read_file(cache, true) {
            if cst.st_uid == unsafe { libc::getuid() } {
                if let Ok(text) = String::from_utf8(data) {
                    let mut lines = text.splitn(5, '\n');
                    if let (Some(head), Some(ok), Some(path), Some(soft), Some(names)) =
                        (lines.next(), lines.next(), lines.next(), lines.next(), lines.next())
                    {
                        if head == stamp && names.ends_with('\n') && soft.starts_with(' ') && soft.ends_with(' ') {
                            return Index {
                                names: format!("\n{names}"),
                                soft: soft.to_string(),
                                path: path.strip_prefix('P').map(|p| p.to_string()),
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
    let idx = build_index(&text);
    if let Some(cache) = &cache {
        let path_line = match &idx.path {
            Some(p) if !p.contains('\n') => format!("P{p}"),
            _ => "-".to_string(),
        };
        let body = format!("{stamp}\n{}\n{path_line}\n{}\n{}", if idx.ok { "ok" } else { "no" }, idx.soft, &idx.names[1..]);
        let tmp = format!("{cache}.{}", unsafe { libc::getpid() });
        let fd = sys::open(&tmp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC, 0o600);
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

// ---------- does zsh read the command as rush does? ----------

/// Commands that zsh has and rush has not, or that report the state of the shell itself.
const ZSH_COMMANDS: &[&str] = &[
    ".", "alias", "autoload", "bg", "bindkey", "builtin", "bye", "caller", "chdir", "compdef", "compgen", "complete",
    "coproc", "declare", "dirs", "disable", "disown", "emulate", "enable", "eval", "fc", "fg", "float", "function",
    "functions", "hash", "help", "history", "integer", "jobs", "let", "limit", "log", "logout", "mapfile", "nocorrect",
    "noglob", "popd", "print", "pushd", "r", "readarray", "rehash", "repeat", "sched", "select", "setopt", "shopt",
    "source", "suspend", "time", "times", "ttyctl", "type", "typeset", "unalias", "unfunction", "unhash", "unlimit",
    "unsetopt", "vared", "whence", "where", "which", "zcompile", "zformat", "zle", "zmodload", "zparseopts", "zstyle",
];

/// Commands that change the state of the shell. In zsh the last command of a pipeline
/// runs in the shell itself; in rush it runs in a child.
const STATE_COMMANDS: &[&str] = &[
    "cd", "exec", "exit", "export", "getopts", "local", "read", "readonly", "return", "set", "shift", "trap", "umask",
    "unset", "wait",
];

/// Parameters that zsh sets and rush does not, or sets to another value.
const ZSH_PARAMS: &[&str] = &[
    "0", "-", "_", "RANDOM", "SECONDS", "LINENO", "EPOCHSECONDS", "EPOCHREALTIME", "PIPESTATUS", "pipestatus",
    "FUNCNAME", "funcstack", "argv", "path", "fpath", "cdpath", "status", "SHLVL", "COLUMNS", "LINES", "HISTFILE",
    "TTY", "options", "aliases", "functions", "commands", "REPLY", "reply", "MATCH", "match", "OSTYPE", "MACHTYPE",
    "HOSTTYPE", "VENDOR", "CPUTYPE", "UID", "EUID", "GID", "EGID", "USERNAME", "HOST", "HOSTNAME", "PPID", "TTYIDLE",
    "ARGC", "ERRNO", "signals", "module_path", "manpath", "mailpath", "watch", "psvar", "zsh_eval_context",
];

struct Check<'a> {
    index: &'a Index,
    /// The text of the command.
    text: &'a str,
}

type Reason = Result<(), String>;

impl Check<'_> {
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
                    Some(w) => literal(w).map_or(true, |n| STATE_COMMANDS.contains(&n.as_str())),
                },
                Some(Command::Compound(Compound::Subshell(_), _)) => false,
                _ => true,
            };
            if in_shell {
                return Err("the last command of a pipeline runs in the shell itself in zsh".into());
            }
        }
        for c in &pl.cmds {
            self.command(c)?;
        }
        Ok(())
    }

    fn command(&self, c: &Command) -> Reason {
        match c {
            Command::Simple(sc) => self.simple(sc),
            Command::FuncDef(_, body) => self.command(body),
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
                    Compound::While { cond, body, .. } => {
                        self.program(cond)?;
                        self.program(body)
                    }
                    Compound::For { words, body, .. } => {
                        for w in words.iter().flatten() {
                            self.word(w, false)?;
                        }
                        self.program(body)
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

    fn simple(&self, sc: &SimpleCmd) -> Reason {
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
        if self.index.has(&name) && !(self.index.soft(&name) && self.soft_ok(&name, &args)) {
            return Err(format!("`{name}' is an alias or a function of the snapshot"));
        }
        if ZSH_COMMANDS.contains(&name.as_str()) {
            return Err(format!("`{name}' is a command of zsh"));
        }
        let flag = |ok: &dyn Fn(&str) -> bool| args.iter().all(|a| a.as_ref().map_or(true, |a| !a.starts_with('-') || ok(a)));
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
                    a == "--" || a == "-o" || a == "+o" || a[1..].bytes().all(|c| matches!(c, b'e' | b'u' | b'x' | b'f'))
                }
                Some(a) => matches!(a, "errexit" | "nounset" | "xtrace" | "noglob" | "pipefail") || !args.iter().any(|x| x.as_deref() == Some("-o")),
                None => true,
            }),
            _ => true,
        };
        if !same {
            return Err(format!("`{name}' with these options is not the same in zsh"));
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

    /// The command has a name that is a soft alias (`soft_alias`). True if the flags of
    /// the alias change nothing for this command, so rush can run it with no alias.
    fn soft_ok(&self, name: &str, args: &[Option<String>]) -> bool {
        // the flags are about colour: no terminal on the output, and no terminal or
        // colour variable in the text of the command
        if sys::isatty(1) || sys::isatty(2) || ["/dev/tty", "/dev/std", "/dev/fd", "COLOR"].iter().any(|t| self.text.contains(t)) {
            return false;
        }
        match name {
            // `--exclude-dir` has an effect in a search of directories only. A long
            // option, or a group of flags with `r`, `R` or `d`, can start one; an
            // argument that is not literal can be such a flag.
            "grep" => {
                std::env::var_os("GREP_OPTIONS").is_none()
                    && args.iter().all(|a| match a {
                        Some(a) => !(a.starts_with("--") && a.len() > 2) && !(a.starts_with('-') && a.contains(['r', 'R', 'd'])),
                        None => false,
                    })
            }
            "ls" => std::env::var_os("CLICOLOR_FORCE").is_none(),
            _ => false,
        }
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
                    if s.contains(|c| matches!(c, '<' | '>')) {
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
                    if ZSH_PARAMS.contains(&pe.name.as_str()) || pe.name.starts_with("ZSH_") || pe.name.starts_with("BASH") {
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

fn trace(route: &str, reason: &str) {
    if let Ok(file) = std::env::var("RUSH_AGENT_TRACE") {
        let fd = sys::open(&file, libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND | libc::O_CLOEXEC, 0o600);
        if fd >= 0 {
            sys::write_all(fd, format!("{route}\t{}\n", reason.replace('\n', " ")).as_bytes());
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
    let args = [sys::cstr(shell), sys::cstr("-c"), CString::new(inv.as_bytes()).unwrap_or_default()];
    let argv = [args[0].as_ptr(), args[1].as_ptr(), args[2].as_ptr(), std::ptr::null()];
    unsafe {
        libc::execv(argv[0], argv.as_ptr());
    }
    sys::err(&format!("{shell}: {}", sys::strerror(sys::errno())));
    unsafe { libc::_exit(127) }
}

fn zsh_path(inv: &str) -> String {
    let want = if inv.contains("/shell-snapshots/snapshot-bash-") { "bash" } else { "zsh" };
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
    let fd = sys::open(file, libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC, 0o666);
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
            hand_over(&zsh, inv, &format!("rush cannot parse the command: {}", e.msg))
        }
    };
    let verdict = guard::check(&prog);
    if let Verdict::Deny(reason) = &verdict {
        blocked(reason);
    }
    let to_zsh = if index.ok {
        (Check { index: &index, text: &parsed.command }).program(&prog).err()
    } else {
        Some("the snapshot has a statement that rush cannot apply".to_string())
    };
    if let Some(reason) = to_zsh {
        // zsh runs the command, so this is the last look at it
        match verdict {
            Verdict::Runtime(what) => blocked(&format!("{what}, and zsh runs this command ({reason}), so the guard cannot check it then")),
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

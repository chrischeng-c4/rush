//! Zero-dependency in-process `awk` and `xargs` subsets (Issue 005).
//!
//! Both tools accept only proven, narrow forms and return `None` BEFORE reading
//! stdin or writing output for anything outside the proven subset, so `rush`
//! falls back transparently to `/usr/bin/awk` or `/usr/bin/xargs`.
//!
//! ## Proven `awk` shapes (anonymized examples)
//! - Field projection: `awk '{print $1}'`, `awk '{print $0}'`, `awk '{print $NF}'`,
//!   `awk '{print $(NF-1)}'`, `awk '{print $1, $2}'`, `awk '{print}'`
//! - Separator projection: `awk -F: '{print $1}'`, `awk -F ',' '{print $1, $3}'`,
//!   `awk -F '\t' '{print $2}'`, `awk -F '--' '{print $1}'`
//! - Line numbers & formatting: `awk '{print NR}'`, `awk '{print NR, $0}'`,
//!   `awk '{print NR ":" $0}'`, `awk '{print NF}'`
//! - Total record count: `awk 'END{print NR}'`, `awk 'END { print NR }'`
//! - Filtered print: `awk '/<pat>/{print $1}'`, `awk '/<pat>/'`,
//!   `awk 'NR==2'`, `awk 'NR>=2 && NR<=5{print NR, $0}'`
//! - Filtered line count: `awk '/<pat>/{c++} END{print c+0}'`,
//!   `awk '/<pat>/{c++} END{print c}'`
//!
//! ## Proven `xargs` shapes (anonymized examples)
//! - Bare `xargs` (defaults to `/bin/echo`)
//! - `xargs [-r] CMD [args...]` where `CMD` is `echo` or a rush in-process tool
//!   (`wc`, `cat`, `head`, `tail`, `basename`, `dirname`, `grep`, `stat`, etc.)
//!   resolving to `/bin/<CMD>` or `/usr/bin/<CMD>` (or Homebrew/local `jq`).
//! - `-0` takes NUL-delimited records for a limited set of read-only tools.
//! - Unsupported flags (`-P`, `-I`, `-n`, `-s`, `-L`, `-J`, `-E`, etc.)
//!   or non-builtin `CMD` return `None` to fall back to `/usr/bin/xargs`.
//! - Every constructed child argv is checked via `crate::guard::deny_argv` before
//!   execution; in guarded mode a denial immediately blocks via `crate::agent::blocked`.

use crate::regex::{self, Regex};
use crate::sys::{self, Io};
use crate::text::{self, Locale};
use crate::tools::{self, find as find_bytes, is_reg, msg, open_read, stat};
use std::process::{Command as ProcessCommand, Stdio};

// ===========================================================================
// Public entry points & static classifiers
// ===========================================================================

/// Entry point for in-process `awk` dispatch from `src/tools.rs`.
pub fn run_awk(args: &[String], io: &mut Io) -> Option<i32> {
    let cfg = parse_awk_cli(args)?;
    let prog = parse_awk_program(cfg.program, true)?;

    // Reject directories / non-regular existing file operands upfront before reading/writing.
    for f in cfg.files {
        if let Some(st) = stat(f) {
            if !is_reg(&st) {
                return None;
            }
        }
    }

    Some(exec_awk(&cfg, &prog, io))
}

fn read_only_child(cmd: &str) -> bool {
    matches!(
        cmd,
        "echo" | "cat" | "grep" | "wc" | "jq" | "head" | "tail" | "basename" | "dirname"
    )
}

pub fn can_pipe_xargs(args: &[String]) -> bool {
    parse_xargs_cli(args).is_some_and(|cfg| read_only_child(cfg.cmd))
}

fn initial_argv(cfg: &XargsCli<'_>) -> Option<Vec<String>> {
    if !child_resolves_to_system(cfg.cmd) {
        return None;
    }
    let mut argv = Vec::with_capacity(1 + cfg.init_args.len());
    argv.push(cfg.cmd.to_string());
    argv.extend(cfg.init_args.iter().cloned());
    Some(argv)
}

pub fn run_xargs(args: &[String], io: &mut Io, guard_active: bool) -> Option<i32> {
    let cfg = parse_xargs_cli(args)?;
    if cfg.nul && io.capture && !io.is_pipe() {
        return None;
    }
    let argv = initial_argv(&cfg)?;
    if let Some(reason) = crate::guard::deny_argv(&argv) {
        if guard_active {
            crate::agent::blocked(&reason);
        }
        return None;
    }

    if cfg.nul {
        let mut batch = NulBatch::new(argv);
        let mut data = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = sys::read_fd(0, &mut buf);
            if n < 0 {
                msg(io, &format!("xargs: {}", sys::strerror(sys::errno())));
                return Some(1);
            }
            data.extend_from_slice(&buf[..n as usize]);
            if let Some(code) = batch.push(args, &mut data, n == 0, io, guard_active) {
                return Some(code);
            }
        }
    }
    Some(exec_xargs(&cfg, &sys::read_all(0), io, guard_active))
}

pub fn xargs_filter(args: &[String], guard: bool) -> Option<sys::Filter> {
    let cfg = parse_xargs_cli(args)?;
    let argv = initial_argv(&cfg)?;
    if !read_only_child(cfg.cmd) || crate::guard::deny_argv(&argv).is_some() {
        return None;
    }
    let args = args.to_vec();
    if cfg.nul {
        let mut batch = NulBatch::new(argv);
        return Some(Box::new(move |data, eof, io| {
            batch.push(&args, data, eof, io, guard)
        }));
    }
    Some(Box::new(move |data, eof, io| {
        eof.then(|| exec_xargs(&parse_xargs_cli(&args).unwrap(), data, io, guard))
    }))
}

pub fn awk_input(args: &[String]) -> Option<bool> {
    let cfg = parse_awk_cli(args)?;
    parse_awk_program(cfg.program, false)?;
    Some(cfg.files.is_empty())
}

pub fn awk_filter(args: &[String]) -> Option<sys::Filter> {
    let cfg = parse_awk_cli(args)?;
    if !cfg.files.is_empty() {
        return None;
    }
    let prog = parse_awk_program(cfg.program, true)?;
    let sep = cfg.sep;
    let (mut nr, mut matched) = (0, 0);
    let mut out = Vec::with_capacity(256);
    let mut fields = Vec::new();
    Some(Box::new(move |data, eof, io| {
        text::each_line(data, eof, false, |line, _, _| {
            awk_line(
                line,
                "",
                &sep,
                &prog,
                &mut nr,
                &mut matched,
                &mut fields,
                &mut out,
                io,
            )
            .err()
        })
        .or_else(|| eof.then(|| awk_end(&prog, nr, matched, io)))
    }))
}

/// Static classifier helper for `src/form.rs`: returns `true` when `awk` arguments
/// (with `None` for non-literal words) match the proven in-process subset.
pub fn is_proven_awk_form(args: &[Option<String>]) -> bool {
    let mut i = 0;
    let mut end_opts = false;
    while i < args.len() {
        let Some(lit) = args[i].as_deref() else {
            // Non-literal flag or program cannot be proven statically.
            return false;
        };
        if !end_opts && lit == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && lit.starts_with('-') && lit.len() > 1 {
            if lit == "-F" {
                let Some(sep) = args.get(i + 1).and_then(|s| s.as_deref()) else {
                    return false;
                };
                if parse_sep(sep).is_none() {
                    return false;
                }
                i += 2;
                continue;
            }
            if let Some(sep) = lit.strip_prefix("-F") {
                if parse_sep(sep).is_none() {
                    return false;
                }
                i += 1;
                continue;
            }
            return false;
        }
        // First non-option word is the awk program.
        if parse_awk_program(lit, false).is_none() {
            return false;
        }
        // Remaining words are file operands (non-literal file paths are allowed,
        // literal `-...` or `k=v` assignments fall back).
        for file_arg in &args[i + 1..] {
            if let Some(f) = file_arg.as_deref() {
                if f.starts_with('-') || f.contains('=') {
                    return false;
                }
            }
        }
        return true;
    }
    false
}

/// Static classifier helper for `src/form.rs`: returns `true` when `xargs` arguments
/// (with `None` for non-literal words) match the proven in-process subset.
pub fn is_proven_xargs_form(args: &[Option<String>]) -> bool {
    xargs_options(args.iter().map(Option::as_deref)).is_some()
}

// ===========================================================================
// AWK subset
// ===========================================================================

#[derive(Clone)]
enum Sep {
    Whitespace,
    Byte(u8),
    Literal(Vec<u8>),
}

struct AwkCli<'a> {
    sep: Sep,
    program: &'a str,
    files: &'a [String],
}

fn parse_sep(s: &str) -> Option<Sep> {
    if s.is_empty() || !s.is_ascii() {
        return None;
    }
    if s == " " {
        return Some(Sep::Whitespace);
    }
    if s == "\\t" {
        return Some(Sep::Byte(b'\t'));
    }
    let bytes = s.as_bytes();
    if bytes.len() == 1 {
        if bytes[0] == b'\\' {
            return None;
        }
        return Some(Sep::Byte(bytes[0]));
    }
    // Multi-character FS is treated as an ERE in awk; only accept pure literals without metachars.
    if bytes.iter().any(|b| {
        matches!(
            b,
            b'\\'
                | b'.'
                | b'^'
                | b'$'
                | b'*'
                | b'+'
                | b'?'
                | b'('
                | b')'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'|'
        )
    }) {
        return None;
    }
    Some(Sep::Literal(bytes.to_vec()))
}

fn parse_awk_cli(args: &[String]) -> Option<AwkCli<'_>> {
    let mut sep = Sep::Whitespace;
    let mut i = 0;
    let mut end_opts = false;
    while i < args.len() {
        let a = args[i].as_str();
        if !end_opts && a == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && a.starts_with('-') && a.len() > 1 {
            if a == "-F" {
                let s = args.get(i + 1)?;
                sep = parse_sep(s)?;
                i += 2;
                continue;
            }
            if let Some(s) = a.strip_prefix("-F") {
                sep = parse_sep(s)?;
                i += 1;
                continue;
            }
            return None;
        }
        break;
    }
    let program = args.get(i)?.as_str();
    let files = &args[i + 1..];
    for f in files {
        // Reject `-` / `-flags` and `var=val` assignments in file list.
        if f.starts_with('-') || f.contains('=') {
            return None;
        }
    }
    Some(AwkCli {
        sep,
        program,
        files,
    })
}

enum LineMatcher {
    Literal(Vec<u8>),
    Regex(Regex),
}

impl LineMatcher {
    fn is_match(&self, line: &[u8]) -> bool {
        match self {
            LineMatcher::Literal(needle) => find_bytes(line, needle).is_some(),
            LineMatcher::Regex(re) => re.is_match(line),
        }
    }
}

#[derive(Clone, Copy)]
enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy)]
struct NrCmp {
    op: CmpOp,
    val: u64,
}

impl NrCmp {
    fn eval(&self, nr: u64) -> bool {
        match self.op {
            CmpOp::Eq => nr == self.val,
            CmpOp::Ne => nr != self.val,
            CmpOp::Lt => nr < self.val,
            CmpOp::Le => nr <= self.val,
            CmpOp::Gt => nr > self.val,
            CmpOp::Ge => nr >= self.val,
        }
    }
}

#[derive(Clone, Copy)]
enum NrPred {
    One(NrCmp),
    And(NrCmp, NrCmp),
}

impl NrPred {
    fn eval(&self, nr: u64) -> bool {
        match *self {
            NrPred::One(a) => a.eval(nr),
            NrPred::And(a, b) => a.eval(nr) && b.eval(nr),
        }
    }
}

enum RuleFilter {
    All,
    Line(LineMatcher),
    Nr(NrPred),
}

enum Atom {
    WholeLine,
    Field(usize),   // 1-based positive field index
    FromEnd(usize), // NF - k (k = 0 is $NF, k = 1 is $(NF-1), ...)
    Nr,
    Nf,
    Literal(Vec<u8>),
}

enum PrintAction {
    WholeLine,
    /// Comma-separated items (joined by OFS `" "`), each a concatenation of atoms.
    Items(Vec<Vec<Atom>>),
}

impl PrintAction {
    fn needs_fields(&self) -> bool {
        match self {
            PrintAction::WholeLine => false,
            PrintAction::Items(items) => items.iter().any(|concat| {
                concat
                    .iter()
                    .any(|a| matches!(a, Atom::Field(_) | Atom::FromEnd(_) | Atom::Nf))
            }),
        }
    }
}

enum AwkProgram {
    EndPrintNr,
    MatchCount {
        matcher: LineMatcher,
        plus_zero: bool,
    },
    Record {
        filter: RuleFilter,
        action: PrintAction,
    },
}

fn trim_ws(s: &str) -> &str {
    s.trim_matches(|c| c == ' ' || c == '\t')
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_builtin_var(name: &str) -> bool {
    matches!(
        name,
        "NR" | "NF"
            | "FS"
            | "OFS"
            | "ORS"
            | "RS"
            | "FNR"
            | "FILENAME"
            | "ARGC"
            | "ARGV"
            | "ENVIRON"
            | "OFMT"
            | "CONVFMT"
            | "SUBSEP"
            | "RSTART"
            | "RLENGTH"
            | "BEGIN"
            | "END"
            | "print"
            | "printf"
            | "if"
            | "else"
            | "while"
            | "for"
            | "do"
            | "break"
            | "continue"
            | "next"
            | "exit"
            | "return"
            | "function"
            | "delete"
            | "in"
    )
}

fn has_ere_meta(s: &str) -> bool {
    s.bytes().any(|b| {
        matches!(
            b,
            b'\\'
                | b'.'
                | b'^'
                | b'$'
                | b'*'
                | b'+'
                | b'?'
                | b'('
                | b')'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'|'
        )
    })
}

/// Parse `/.../` at the start of `s`, returning `(LineMatcher, rest)`.
fn parse_slash_matcher(s: &str, check_locale: bool) -> Option<(LineMatcher, &str)> {
    let rest = s.strip_prefix('/')?;
    let bytes = rest.as_bytes();
    let mut i = 0;
    let mut raw = String::new();
    let mut closed = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            let next = *bytes.get(i + 1)?;
            if next == b'/' {
                raw.push('/');
            } else {
                raw.push('\\');
                raw.push(next as char);
            }
            i += 2;
            continue;
        }
        if b == b'/' {
            closed = true;
            i += 1;
            break;
        }
        // Preserve multi-byte UTF-8 characters safely.
        let ch = rest[i..].chars().next()?;
        raw.push(ch);
        i += ch.len_utf8();
    }
    if !closed || raw.is_empty() {
        return None;
    }
    let after = &rest[i..];
    if !has_ere_meta(&raw) {
        return Some((LineMatcher::Literal(raw.into_bytes()), after));
    }
    let utf8 = if check_locale {
        match text::locale("LC_CTYPE") {
            Locale::C => false,
            Locale::Utf8 => true,
            Locale::Other => return None,
        }
    } else {
        true
    };
    let re = regex::compile(&raw, true, false, utf8)?;
    Some((LineMatcher::Regex(re), after))
}

/// Extract the body of a `{ ... }` block at the start of `s` (respecting `"..."` strings).
fn take_brace_block(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix('{')?;
    let bytes = rest.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    let mut esc = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => return None, // nested blocks not supported
            b'}' => return Some((&rest[..i], &rest[i + 1..])),
            _ => {}
        }
        i += 1;
    }
    None
}

fn strip_opt_trailing_semi(s: &str) -> &str {
    let t = trim_ws(s);
    match t.strip_suffix(';') {
        Some(inner) => trim_ws(inner),
        None => t,
    }
}

fn parse_nr_cmp(s: &str) -> Option<(NrCmp, &str)> {
    let s = trim_ws(s);
    let rest = s.strip_prefix("NR")?;
    if rest.as_bytes().first().is_some_and(|b| is_ident_cont(*b)) {
        return None;
    }
    let rest = trim_ws(rest);
    let (op, rest) = if let Some(r) = rest.strip_prefix("==") {
        (CmpOp::Eq, r)
    } else if let Some(r) = rest.strip_prefix("!=") {
        (CmpOp::Ne, r)
    } else if let Some(r) = rest.strip_prefix("<=") {
        (CmpOp::Le, r)
    } else if let Some(r) = rest.strip_prefix(">=") {
        (CmpOp::Ge, r)
    } else if let Some(r) = rest.strip_prefix('<') {
        (CmpOp::Lt, r)
    } else {
        let r = rest.strip_prefix('>')?;
        (CmpOp::Gt, r)
    };
    let rest = trim_ws(rest);
    let bytes = rest.as_bytes();
    let mut end = 0;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == 0 {
        return None;
    }
    // Reject float literals like `2.5` or weird suffixes like `2e3` or `2a`.
    if bytes
        .get(end)
        .is_some_and(|b| *b == b'.' || is_ident_cont(*b))
    {
        return None;
    }
    let val: u64 = rest[..end].parse().ok()?;
    Some((NrCmp { op, val }, &rest[end..]))
}

fn parse_nr_pred(s: &str) -> Option<(NrPred, &str)> {
    let (first, rest) = parse_nr_cmp(s)?;
    let rest_ws = trim_ws(rest);
    if let Some(after_and) = rest_ws.strip_prefix("&&") {
        let (second, rest2) = parse_nr_cmp(after_and)?;
        Some((NrPred::And(first, second), rest2))
    } else {
        Some((NrPred::One(first), rest))
    }
}

fn parse_string_literal(s: &str) -> Option<(Vec<u8>, &str)> {
    let rest = s.strip_prefix('"')?;
    let bytes = rest.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return Some((out, &rest[i + 1..]));
        }
        if b == b'\\' {
            let next = *bytes.get(i + 1)?;
            match next {
                b'"' => out.push(b'"'),
                b'\\' => out.push(b'\\'),
                b't' => out.push(b'\t'),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                _ => return None,
            }
            i += 2;
            continue;
        }
        out.push(b);
        i += 1;
    }
    None
}

fn parse_atom(s: &str) -> Option<(Atom, &str)> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    match first {
        b'"' => {
            let (lit, rest) = parse_string_literal(s)?;
            Some((Atom::Literal(lit), rest))
        }
        b'$' => {
            let rest = &s[1..];
            if let Some(r) = rest.strip_prefix("NF") {
                if !r.as_bytes().first().is_some_and(|b| is_ident_cont(*b)) {
                    return Some((Atom::FromEnd(0), r));
                }
                return None;
            }
            if let Some(r) = rest.strip_prefix('(') {
                let close = r.find(')')?;
                let inner = trim_ws(&r[..close]);
                let after = &r[close + 1..];
                let inner_rest = inner.strip_prefix("NF")?;
                if inner_rest
                    .as_bytes()
                    .first()
                    .is_some_and(|b| is_ident_cont(*b))
                {
                    return None;
                }
                let inner_rest = trim_ws(inner_rest);
                if inner_rest.is_empty() {
                    return Some((Atom::FromEnd(0), after));
                }
                let minus_rest = trim_ws(inner_rest.strip_prefix('-')?);
                if minus_rest.is_empty() || !minus_rest.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let k: usize = minus_rest.parse().ok()?;
                return Some((Atom::FromEnd(k), after));
            }
            let rbytes = rest.as_bytes();
            let mut end = 0;
            while end < rbytes.len() && rbytes[end].is_ascii_digit() {
                end += 1;
            }
            if end == 0 {
                return None;
            }
            if rbytes
                .get(end)
                .is_some_and(|b| *b == b'.' || is_ident_cont(*b))
            {
                return None;
            }
            let n: usize = rest[..end].parse().ok()?;
            let atom = if n == 0 {
                Atom::WholeLine
            } else {
                Atom::Field(n)
            };
            Some((atom, &rest[end..]))
        }
        b'N' => {
            if let Some(r) = s.strip_prefix("NR") {
                if !r.as_bytes().first().is_some_and(|b| is_ident_cont(*b)) {
                    return Some((Atom::Nr, r));
                }
            }
            if let Some(r) = s.strip_prefix("NF") {
                if !r.as_bytes().first().is_some_and(|b| is_ident_cont(*b)) {
                    return Some((Atom::Nf, r));
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_print_action(body: &str) -> Option<PrintAction> {
    let body = strip_opt_trailing_semi(body);
    let rest = body.strip_prefix("print")?;
    if rest
        .as_bytes()
        .first()
        .is_some_and(|b| is_ident_cont(*b) || *b == b'(')
    {
        return None;
    }
    let mut rest = trim_ws(rest);
    if rest.is_empty() {
        return Some(PrintAction::WholeLine);
    }
    let mut items: Vec<Vec<Atom>> = Vec::new();
    loop {
        let mut concat: Vec<Atom> = Vec::new();
        loop {
            let (atom, next) = parse_atom(rest)?;
            concat.push(atom);
            rest = trim_ws(next);
            if rest.is_empty() || rest.starts_with(',') {
                break;
            }
        }
        items.push(concat);
        if rest.is_empty() {
            break;
        }
        rest = trim_ws(rest.strip_prefix(',')?);
        if rest.is_empty() {
            return None; // trailing comma
        }
    }
    Some(PrintAction::Items(items))
}

fn parse_ident(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    if b.is_empty() || !is_ident_start(b[0]) || !b[1..].iter().all(|c| is_ident_cont(*c)) {
        return None;
    }
    if is_builtin_var(s) {
        return None;
    }
    Some(s)
}

fn parse_end_block(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix("END")?;
    if rest.as_bytes().first().is_some_and(|b| is_ident_cont(*b)) {
        return None;
    }
    let rest = trim_ws(rest);
    take_brace_block(rest)
}

fn parse_awk_program(src: &str, check_locale: bool) -> Option<AwkProgram> {
    // Reject multiline programs (keeps `source line number 1` exact) and NUL bytes.
    if src.bytes().any(|b| b == b'\n' || b == b'\r' || b == 0) {
        return None;
    }
    let s = trim_ws(src);
    if s.is_empty() {
        return None;
    }

    // 1. `END { print NR }`
    if s.starts_with("END") {
        let (body, after) = parse_end_block(s)?;
        if !trim_ws(after).is_empty() {
            return None;
        }
        let body = strip_opt_trailing_semi(body);
        let rest = body.strip_prefix("print")?;
        if !rest
            .as_bytes()
            .first()
            .is_some_and(|b| *b == b' ' || *b == b'\t')
        {
            return None;
        }
        if trim_ws(rest) == "NR" {
            return Some(AwkProgram::EndPrintNr);
        }
        return None;
    }

    // 2. Match-count idiom: `/<pat>/ { <var>++ } END { print <var> [+ 0] }`
    if s.starts_with('/') {
        let (matcher, after_pat) = parse_slash_matcher(s, check_locale)?;
        let after_pat = trim_ws(after_pat);
        if after_pat.is_empty() {
            return Some(AwkProgram::Record {
                filter: RuleFilter::Line(matcher),
                action: PrintAction::WholeLine,
            });
        }
        let (body, after_body) = take_brace_block(after_pat)?;
        let after_body = trim_ws(after_body);
        let after_body = trim_ws(after_body.strip_prefix(';').unwrap_or(after_body));

        if after_body.is_empty() {
            let action = parse_print_action(body)?;
            return Some(AwkProgram::Record {
                filter: RuleFilter::Line(matcher),
                action,
            });
        }

        // Check for `<var>++` followed by `END { print <var> [+ 0] }`.
        let inc = strip_opt_trailing_semi(body);
        let var = if let Some(v) = inc.strip_suffix("++") {
            parse_ident(trim_ws(v))?
        } else {
            let v = inc.strip_prefix("++")?;
            parse_ident(trim_ws(v))?
        };
        let (end_body, trailing) = parse_end_block(after_body)?;
        if !trim_ws(trailing).is_empty() {
            return None;
        }
        let end_body = strip_opt_trailing_semi(end_body);
        let rest = end_body.strip_prefix("print")?;
        if !rest
            .as_bytes()
            .first()
            .is_some_and(|b| *b == b' ' || *b == b'\t')
        {
            return None;
        }
        let expr = trim_ws(rest);
        if expr == var {
            return Some(AwkProgram::MatchCount {
                matcher,
                plus_zero: false,
            });
        }
        if let Some(after_var) = expr.strip_prefix(var) {
            let after_var = trim_ws(after_var);
            if let Some(after_plus) = after_var.strip_prefix('+') {
                if trim_ws(after_plus) == "0" {
                    return Some(AwkProgram::MatchCount {
                        matcher,
                        plus_zero: true,
                    });
                }
            }
        }
        return None;
    }

    // 3. `NR` range / equality filter: `NR==N [ { print ... } ]` or `NR>=A && NR<=B [ { print ... } ]`
    if s.starts_with("NR") {
        let (pred, after_pred) = parse_nr_pred(s)?;
        let after_pred = trim_ws(after_pred);
        if after_pred.is_empty() {
            return Some(AwkProgram::Record {
                filter: RuleFilter::Nr(pred),
                action: PrintAction::WholeLine,
            });
        }
        let (body, after_body) = take_brace_block(after_pred)?;
        if !trim_ws(after_body).is_empty() {
            return None;
        }
        let action = parse_print_action(body)?;
        return Some(AwkProgram::Record {
            filter: RuleFilter::Nr(pred),
            action,
        });
    }

    // 4. Unfiltered action: `{ print ... }`
    if s.starts_with('{') {
        let (body, after_body) = take_brace_block(s)?;
        if !trim_ws(after_body).is_empty() {
            return None;
        }
        let action = parse_print_action(body)?;
        return Some(AwkProgram::Record {
            filter: RuleFilter::All,
            action,
        });
    }

    None
}

fn split_fields(line: &[u8], sep: &Sep, out: &mut Vec<(usize, usize)>) {
    out.clear();
    match sep {
        Sep::Whitespace => {
            let mut i = 0;
            let len = line.len();
            while i < len {
                while i < len && (line[i] == b' ' || line[i] == b'\t') {
                    i += 1;
                }
                if i >= len {
                    break;
                }
                let start = i;
                while i < len && line[i] != b' ' && line[i] != b'\t' {
                    i += 1;
                }
                out.push((start, i));
            }
        }
        Sep::Byte(b) => {
            if line.is_empty() {
                return;
            }
            let mut start = 0;
            for (i, c) in line.iter().enumerate() {
                if *c == *b {
                    out.push((start, i));
                    start = i + 1;
                }
            }
            out.push((start, line.len()));
        }
        Sep::Literal(needle) => {
            if line.is_empty() {
                return;
            }
            let nlen = needle.len();
            let mut start = 0;
            while let Some(rel) = find_bytes(&line[start..], needle) {
                out.push((start, start + rel));
                start += rel + nlen;
            }
            out.push((start, line.len()));
        }
    }
}

fn awk_open_error(io: &mut Io, path: &str, nr: u64) -> i32 {
    if nr == 0 {
        msg(
            io,
            &format!("awk: can't open file {path}\n source line number 1"),
        );
    } else {
        msg(
            io,
            &format!(
                "awk: can't open file {path}\n input record number {nr}, file {path}\n source line number 1"
            ),
        );
    }
    2
}

fn awk_oob_field_error(io: &mut Io, idx: isize, nr: u64, file_label: &str) -> i32 {
    msg(
        io,
        &format!(
            "awk: trying to access out of range field {idx}\n input record number {nr}, file {file_label}\n source line number 1"
        ),
    );
    2
}

#[allow(clippy::too_many_arguments)]
fn emit_record(
    line: &[u8],
    nr: u64,
    file_label: &str,
    sep: &Sep,
    action: &PrintAction,
    fields: &mut Vec<(usize, usize)>,
    out_line: &mut Vec<u8>,
    io: &mut Io,
) -> Result<(), i32> {
    match action {
        PrintAction::WholeLine => {
            io.write(line);
            io.write(b"\n");
            Ok(())
        }
        PrintAction::Items(items) => {
            if action.needs_fields() {
                split_fields(line, sep, fields);
            }
            let nf = fields.len();
            out_line.clear();
            for (idx, concat) in items.iter().enumerate() {
                if idx > 0 {
                    out_line.push(b' ');
                }
                for atom in concat {
                    match atom {
                        Atom::WholeLine => out_line.extend_from_slice(line),
                        Atom::Field(n) => {
                            if let Some(&(s, e)) = fields.get(*n - 1) {
                                out_line.extend_from_slice(&line[s..e]);
                            }
                        }
                        Atom::FromEnd(k) => {
                            let target = (nf as isize) - (*k as isize);
                            if target < 0 {
                                return Err(awk_oob_field_error(io, target, nr, file_label));
                            }
                            if target == 0 {
                                out_line.extend_from_slice(line);
                            } else if let Some(&(s, e)) = fields.get((target - 1) as usize) {
                                out_line.extend_from_slice(&line[s..e]);
                            }
                        }
                        Atom::Nr => {
                            use std::io::Write;
                            let _ = write!(out_line, "{nr}");
                        }
                        Atom::Nf => {
                            use std::io::Write;
                            let _ = write!(out_line, "{nf}");
                        }
                        Atom::Literal(lit) => out_line.extend_from_slice(lit),
                    }
                }
            }
            out_line.push(b'\n');
            io.write(out_line);
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn awk_line(
    line: &[u8],
    file_label: &str,
    sep: &Sep,
    prog: &AwkProgram,
    nr: &mut u64,
    match_count: &mut u64,
    fields: &mut Vec<(usize, usize)>,
    out_line: &mut Vec<u8>,
    io: &mut Io,
) -> Result<(), i32> {
    *nr += 1;
    match prog {
        AwkProgram::EndPrintNr => Ok(()),
        AwkProgram::MatchCount { matcher, .. } => {
            if matcher.is_match(line) {
                *match_count += 1;
            }
            Ok(())
        }
        AwkProgram::Record { filter, action } => {
            let matched = match filter {
                RuleFilter::All => true,
                RuleFilter::Line(m) => m.is_match(line),
                RuleFilter::Nr(p) => p.eval(*nr),
            };
            if matched {
                emit_record(line, *nr, file_label, sep, action, fields, out_line, io)?;
            }
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn process_awk_fd(
    fd: i32,
    file_label: &str,
    sep: &Sep,
    prog: &AwkProgram,
    nr: &mut u64,
    match_count: &mut u64,
    out_line: &mut Vec<u8>,
    io: &mut Io,
) -> Result<(), i32> {
    let mut read_buf = vec![0u8; 65536];
    let mut pending: Vec<u8> = Vec::new();
    let mut fields: Vec<(usize, usize)> = Vec::new();

    let mut handle_line =
        |line: &[u8], nr: &mut u64, matched: &mut u64, out: &mut Vec<u8>, io: &mut Io| {
            awk_line(
                line,
                file_label,
                sep,
                prog,
                nr,
                matched,
                &mut fields,
                out,
                io,
            )
        };

    loop {
        if io.pipe_closed() {
            return Ok(());
        }
        let n = sys::read_fd(fd, &mut read_buf);
        if n < 0 {
            let e = sys::errno();
            msg(
                io,
                &format!(
                    "awk: error reading input file {}: {}",
                    if file_label.is_empty() {
                        "stdin"
                    } else {
                        file_label
                    },
                    sys::strerror(e)
                ),
            );
            return Err(2);
        }
        if n == 0 {
            if !pending.is_empty() {
                handle_line(&pending, nr, match_count, out_line, io)?;
                pending.clear();
            }
            return Ok(());
        }
        let chunk = &read_buf[..n as usize];
        let mut start = 0;
        while let Some(rel) = chunk[start..].iter().position(|c| *c == b'\n') {
            let end = start + rel;
            if pending.is_empty() {
                handle_line(&chunk[start..end], nr, match_count, out_line, io)?;
            } else {
                pending.extend_from_slice(&chunk[start..end]);
                handle_line(&pending, nr, match_count, out_line, io)?;
                pending.clear();
            }
            start = end + 1;
        }
        if start < chunk.len() {
            pending.extend_from_slice(&chunk[start..]);
        }
    }
}

fn exec_awk(cfg: &AwkCli<'_>, prog: &AwkProgram, io: &mut Io) -> i32 {
    let mut nr: u64 = 0;
    let mut match_count: u64 = 0;
    let mut out_line: Vec<u8> = Vec::with_capacity(256);

    if cfg.files.is_empty() {
        if let Err(code) = process_awk_fd(
            0,
            "",
            &cfg.sep,
            prog,
            &mut nr,
            &mut match_count,
            &mut out_line,
            io,
        ) {
            return code;
        }
    } else {
        for f in cfg.files {
            match open_read(f) {
                Ok(fd) => {
                    let r = process_awk_fd(
                        fd,
                        f,
                        &cfg.sep,
                        prog,
                        &mut nr,
                        &mut match_count,
                        &mut out_line,
                        io,
                    );
                    sys::close(fd);
                    if let Err(code) = r {
                        return code;
                    }
                }
                Err(_) => {
                    return awk_open_error(io, f, nr);
                }
            }
        }
    }

    awk_end(prog, nr, match_count, io)
}

fn awk_end(prog: &AwkProgram, nr: u64, match_count: u64, io: &mut Io) -> i32 {
    match prog {
        AwkProgram::EndPrintNr => {
            io.str(&format!("{nr}\n"));
        }
        AwkProgram::MatchCount { plus_zero, .. } => {
            if match_count == 0 && !*plus_zero {
                io.str("\n");
            } else {
                io.str(&format!("{match_count}\n"));
            }
        }
        AwkProgram::Record { .. } => {}
    }

    0
}

// ===========================================================================
// XARGS subset
// ===========================================================================

struct XargsCli<'a> {
    no_run_if_empty: bool,
    nul: bool,
    cmd: &'a str,
    init_args: &'a [String],
}

fn is_supported_xargs_cmd(cmd: &str) -> bool {
    if cmd.contains('/') {
        return false;
    }
    cmd == "echo" || (tools::is_tool(cmd) && cmd != "xargs")
}

/// Share option and command validation with --agent-coverage. A nonliteral
/// option or program name cannot be approved by the static classifier.
fn xargs_options<'a>(
    mut args: impl Iterator<Item = Option<&'a str>>,
) -> Option<(usize, bool, bool, &'a str)> {
    let mut no_run_if_empty = false;
    let mut nul = false;
    let mut i = 0;
    let mut options = true;
    let cmd = loop {
        let Some(arg) = args.next() else { break "echo" };
        i += 1;
        match arg? {
            "--" if options => options = false,
            "-r" | "--no-run-if-empty" if options => no_run_if_empty = true,
            "-0" if options => nul = true,
            other if options && other.starts_with('-') => return None,
            cmd => break cmd,
        }
    };
    // Only admit commands that cannot use input records to select another
    // program or mutate files. Leave all other -0 forms to the host xargs.
    if !is_supported_xargs_cmd(cmd) || (nul && !read_only_child(cmd)) {
        return None;
    }
    Some((i, no_run_if_empty, nul, cmd))
}

fn parse_xargs_cli(args: &[String]) -> Option<XargsCli<'_>> {
    let (i, no_run_if_empty, nul, cmd) = xargs_options(args.iter().map(|s| Some(s.as_str())))?;
    Some(XargsCli {
        no_run_if_empty,
        nul,
        cmd,
        init_args: &args[i..],
    })
}

fn child_resolves_to_system(name: &str) -> bool {
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
    for dir in path.split(':') {
        let full = if dir.is_empty() {
            name.to_string()
        } else {
            format!("{dir}/{name}")
        };
        let c = sys::cstr(&full);
        unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            if libc::stat(c.as_ptr(), &mut st) == 0
                && (st.st_mode & libc::S_IFMT) == libc::S_IFREG
                && libc::access(c.as_ptr(), libc::X_OK) == 0
            {
                return full
                    .strip_prefix("/bin/")
                    .or_else(|| full.strip_prefix("/usr/bin/"))
                    .or_else(|| {
                        (name == "jq")
                            .then(|| {
                                full.strip_prefix("/opt/homebrew/bin/")
                                    .or_else(|| full.strip_prefix("/usr/local/bin/"))
                            })
                            .flatten()
                    })
                    == Some(name);
            }
        }
    }
    false
}

/// Tokenize stdin according to POSIX/BSD `/usr/bin/xargs` rules:
/// - Space, tab, newline separate arguments.
/// - Single and double quotes protect delimiters (not newlines); backslash is literal inside quotes.
/// - Backslash outside quotes escapes the next byte (including newline); backslash at EOF is an error.
fn tokenize_xargs_input(data: &[u8]) -> Result<Vec<String>, &'static str> {
    let mut tokens = Vec::new();
    let len = data.len();
    let mut i = 0;

    while i < len {
        while i < len && matches!(data[i], b' ' | b'\t' | b'\n') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let mut tok: Vec<u8> = Vec::new();
        while i < len {
            match data[i] {
                b' ' | b'\t' | b'\n' => break,
                b'\'' => {
                    i += 1;
                    let mut closed = false;
                    while i < len {
                        let b = data[i];
                        if b == b'\n' {
                            return Err("xargs: unterminated quote");
                        }
                        if b == b'\'' {
                            i += 1;
                            closed = true;
                            break;
                        }
                        tok.push(b);
                        i += 1;
                    }
                    if !closed {
                        return Err("xargs: unterminated quote");
                    }
                }
                b'"' => {
                    i += 1;
                    let mut closed = false;
                    while i < len {
                        let b = data[i];
                        if b == b'\n' {
                            return Err("xargs: unterminated quote");
                        }
                        if b == b'"' {
                            i += 1;
                            closed = true;
                            break;
                        }
                        tok.push(b);
                        i += 1;
                    }
                    if !closed {
                        return Err("xargs: unterminated quote");
                    }
                }
                b'\\' => {
                    i += 1;
                    if i >= len {
                        return Err("xargs: backslash at EOF");
                    }
                    tok.push(data[i]);
                    i += 1;
                }
                b => {
                    tok.push(b);
                    i += 1;
                }
            }
        }
        tokens.push(String::from_utf8_lossy(&tok).into_owned());
    }
    Ok(tokens)
}

/// Match macOS `/bin/echo`: only a leading `-n` suppresses the trailing newline; no escape sequences.
fn run_bin_echo(args: &[String], io: &mut Io) -> i32 {
    let (no_nl, rest) = match args.first() {
        Some(a) if a == "-n" => (true, &args[1..]),
        _ => (false, args),
    };
    for (i, a) in rest.iter().enumerate() {
        if i > 0 {
            io.write(b" ");
        }
        io.str(a);
    }
    if !no_nl {
        io.write(b"\n");
    }
    0
}

fn run_external_child(argv: &[String], io: &mut Io) -> Result<i32, i32> {
    io.flush();
    let mut cmd = ProcessCommand::new(&argv[0]);
    cmd.args(&argv[1..]).stdin(Stdio::null());
    if io.capture {
        cmd.stdout(Stdio::piped()).stderr(Stdio::inherit());
        match cmd.output() {
            Ok(out) => {
                io.write(&out.stdout);
                Ok(exit_status_code(out.status))
            }
            Err(e) => Err(spawn_err_status(&argv[0], e, io)),
        }
    } else {
        cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        match cmd.status() {
            Ok(status) => Ok(exit_status_code(status)),
            Err(e) => Err(spawn_err_status(&argv[0], e, io)),
        }
    }
}

fn exit_status_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    if let Some(code) = status.code() {
        code
    } else if let Some(sig) = status.signal() {
        128 + sig
    } else {
        1
    }
}

fn spawn_err_status(name: &str, err: std::io::Error, io: &mut Io) -> i32 {
    let errno = err.raw_os_error().unwrap_or(0);
    msg(io, &format!("xargs: {name}: {}", sys::strerror(errno)));
    if errno == libc::ENOENT {
        127
    } else {
        126
    }
}

/// A child of xargs receives /dev/null, even if an in-memory input edge
/// left the shell's fd 0 open. This also covers "-" and /dev/stdin passed
/// as data and avoids guessing whether a particular argv will read it.
struct NullStdin(i32);

impl NullStdin {
    fn enter() -> Option<Self> {
        let saved = sys::dup_cloexec(0);
        if saved < 0 {
            return None;
        }
        let null = sys::open("/dev/null", libc::O_RDONLY | libc::O_CLOEXEC, 0);
        let ok = null >= 0 && sys::dup2(null, 0);
        if null >= 0 {
            sys::close(null);
        }
        if !ok {
            sys::close(saved);
            return None;
        }
        Some(Self(saved))
    }
}

impl Drop for NullStdin {
    fn drop(&mut self) {
        sys::dup2(self.0, 0);
        sys::close(self.0);
    }
}

fn exec_xargs_batch(argv: &[String], io: &mut Io, guard_active: bool) -> Result<i32, i32> {
    // CRITICAL: Always check the constructed child argv with the agent guard before executing.
    match crate::guard::check_argv(argv) {
        crate::guard::ArgvAction::Deny(reason) => {
            if guard_active {
                crate::agent::blocked(&reason);
            }
            return run_external_child(argv, io);
        }
        crate::guard::ArgvAction::Trash if guard_active => {
            return Ok(crate::fs_tools::trash_rm(argv, io));
        }
        _ => {}
    }

    let cmd = argv[0].as_str();
    let child_args = &argv[1..];
    if cmd == "echo" {
        return Ok(run_bin_echo(child_args, io));
    }
    if let Some(_stdin) = NullStdin::enter() {
        if let Some(st) = tools::run_inproc_direct(cmd, child_args, io, guard_active) {
            return Ok(st);
        }
    }
    run_external_child(argv, io)
}

/// Share one batch decision between an actual pipe and an in-memory edge.
/// The host gets the unmodified prefix and all later chunks before any
/// native batch has been executed.
struct NulBatch {
    argv: Vec<String>,
    bytes: usize,
    fields: usize,
    scanned: usize,
    host: Option<HostXargs>,
}

impl NulBatch {
    fn new(argv: Vec<String>) -> Self {
        let bytes = argv.iter().map(|s| s.len() + 1).sum();
        Self {
            bytes,
            fields: argv.len(),
            argv,
            scanned: 0,
            host: None,
        }
    }

    fn push(
        &mut self,
        args: &[String],
        data: &mut Vec<u8>,
        eof: bool,
        io: &mut Io,
        guard: bool,
    ) -> Option<i32> {
        if self.host.is_none() {
            self.fields += data[self.scanned..].iter().filter(|&&b| b == 0).count();
            self.scanned = data.len();
            if data.len() + self.bytes < 64 * 1024 && self.fields < 4096 {
                if !eof {
                    return None;
                }
                if let Ok(text) = std::str::from_utf8(data) {
                    let cfg = parse_xargs_cli(args).unwrap();
                    let mut argv = std::mem::take(&mut self.argv);
                    let initial = argv.len();
                    argv.reserve(self.fields - initial);
                    // BSD ignores empty records. A final unterminated record counts.
                    for item in text.split_terminator('\0') {
                        if !cfg!(target_os = "macos") || !item.is_empty() {
                            argv.push(item.to_owned());
                        }
                    }
                    if argv.len() == initial && (cfg!(target_os = "macos") || cfg.no_run_if_empty) {
                        return Some(0);
                    }
                    return Some(match exec_xargs_batch(&argv, io, guard) {
                        Ok(st) => {
                            map_xargs_child_status(cfg.cmd, st, io).unwrap_or_else(|abort| abort)
                        }
                        Err(code) => code,
                    });
                }
            }
            if std::env::var_os("RUSH_TOOL_STRICT").is_some() {
                msg(io, "rush: xargs: not an in-process form");
                return Some(125);
            }
            match HostXargs::new(args, io.is_pipe()) {
                Ok(host) => self.host = Some(host),
                Err(e) => return Some(spawn_err_status("xargs", e, io)),
            }
        }
        let host = self.host.as_mut().unwrap();
        let ok = host.send(data, io);
        data.clear();
        (eof || !ok).then(|| host.finish(io, ok))
    }
}

/// Only a declined -0 batch needs this bridge. A fused consumer reads the
/// host's stdout while sending stdin, so neither pipe can fill and deadlock.
struct HostXargs(std::process::Child);

impl HostXargs {
    fn new(args: &[String], capture: bool) -> std::io::Result<Self> {
        use std::os::fd::AsRawFd;
        let mut cmd = ProcessCommand::new("/usr/bin/xargs");
        cmd.args(args).stdin(Stdio::piped());
        if capture {
            cmd.stdout(Stdio::piped());
        }
        let mut host = Self(cmd.spawn()?);
        let fd = host.0.stdin.as_mut().unwrap().as_raw_fd();
        #[cfg(target_os = "macos")]
        unsafe {
            libc::fcntl(fd, libc::F_SETNOSIGPIPE, 1);
        }
        if capture && unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(host)
    }

    fn send(&mut self, mut bytes: &[u8], io: &mut Io) -> bool {
        use std::io::{ErrorKind, Write};
        use std::os::fd::AsRawFd;
        let stdin = self.0.stdin.as_mut().unwrap();
        let Some(stdout) = &self.0.stdout else {
            return stdin.write_all(bytes).is_ok();
        };
        let mut fds = [
            libc::pollfd {
                fd: stdin.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            },
            libc::pollfd {
                fd: stdout.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let mut buf = [0u8; 16384];
        while !bytes.is_empty() {
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                if sys::errno() == libc::EINTR {
                    continue;
                }
                return false;
            }
            if fds[1].revents != 0 {
                let n = sys::read_fd(fds[1].fd, &mut buf);
                if n <= 0 {
                    return false;
                }
                io.write(&buf[..n as usize]);
                if io.pipe_closed() {
                    return false;
                }
            }
            if fds[0].revents != 0 {
                match stdin.write(bytes) {
                    Ok(0) => return false,
                    Ok(n) => bytes = &bytes[n..],
                    Err(e)
                        if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                    Err(_) => return false,
                }
            }
        }
        true
    }

    fn finish(&mut self, io: &mut Io, mut ok: bool) -> i32 {
        use std::os::fd::AsRawFd;
        drop(self.0.stdin.take());
        if let Some(stdout) = self.0.stdout.take() {
            ok &= tools::copy_fd(stdout.as_raw_fd(), io).is_ok();
        }
        match self.0.wait() {
            Ok(status) if ok || !status.success() => exit_status_code(status),
            _ => 1,
        }
    }
}

impl Drop for HostXargs {
    fn drop(&mut self) {
        // Also reap on a read error or when downstream stopped early.
        drop(self.0.stdin.take());
        drop(self.0.stdout.take());
        let _ = self.0.wait();
    }
}

fn exec_xargs(cfg: &XargsCli<'_>, data: &[u8], io: &mut Io, guard_active: bool) -> i32 {
    let tokens = match tokenize_xargs_input(data) {
        Ok(t) => t,
        Err(err_msg) => {
            msg(io, err_msg);
            return 1;
        }
    };

    if tokens.is_empty() {
        #[cfg(target_os = "macos")]
        {
            let _ = cfg.no_run_if_empty;
            return 0;
        }
        #[cfg(not(target_os = "macos"))]
        {
            if cfg.no_run_if_empty {
                return 0;
            }
            let mut argv = Vec::with_capacity(1 + cfg.init_args.len());
            argv.push(cfg.cmd.to_string());
            argv.extend(cfg.init_args.iter().cloned());
            return match exec_xargs_batch(&argv, io, guard_active) {
                Ok(st) => map_xargs_child_status(cfg.cmd, st, io).unwrap_or_else(|abort| abort),
                Err(spawn_code) => spawn_code,
            };
        }
    }

    const MAX_BATCH_ARGS: usize = 5000;
    const MAX_BATCH_BYTES: usize = 200_000;
    let base_bytes: usize =
        cfg.cmd.len() + 1 + cfg.init_args.iter().map(|a| a.len() + 1).sum::<usize>();

    let mut overall = 0;
    let mut pos = 0;
    while pos < tokens.len() {
        let mut argv = Vec::with_capacity(1 + cfg.init_args.len() + 64);
        argv.push(cfg.cmd.to_string());
        argv.extend(cfg.init_args.iter().cloned());

        let mut batch_count = 0;
        let mut batch_bytes = base_bytes;
        while pos < tokens.len() {
            let add_bytes = tokens[pos].len() + 1;
            if batch_count > 0
                && (batch_count >= MAX_BATCH_ARGS || batch_bytes + add_bytes > MAX_BATCH_BYTES)
            {
                break;
            }
            argv.push(tokens[pos].clone());
            batch_count += 1;
            batch_bytes += add_bytes;
            pos += 1;
        }

        let st = match exec_xargs_batch(&argv, io, guard_active) {
            Ok(st) => st,
            Err(spawn_code) => return spawn_code,
        };
        match map_xargs_child_status(cfg.cmd, st, io) {
            Ok(code) => {
                if code != 0 {
                    overall = code;
                }
            }
            Err(abort_code) => return abort_code,
        }
    }
    overall
}

/// Map a child process exit status according to the host `/usr/bin/xargs` rules.
/// Returns `Err(code)` when `xargs` must abort immediately, or `Ok(code)` to continue.
fn map_xargs_child_status(cmd: &str, st: i32, io: &mut Io) -> Result<i32, i32> {
    if st == 0 {
        return Ok(0);
    }
    if st == 255 {
        msg(
            io,
            &format!("xargs: {cmd}: exited with status 255; aborting"),
        );
        #[cfg(target_os = "macos")]
        {
            return Err(1);
        }
        #[cfg(not(target_os = "macos"))]
        {
            return Err(124);
        }
    }
    if st > 128 {
        #[cfg(target_os = "macos")]
        {
            return Err(1);
        }
        #[cfg(not(target_os = "macos"))]
        {
            return Err(125);
        }
    }
    #[cfg(target_os = "macos")]
    {
        // FreeBSD / macOS `/usr/bin/xargs` exits 1 for any non-zero utility exit status.
        Ok(1)
    }
    #[cfg(not(target_os = "macos"))]
    {
        // GNU xargs exits 123 if any invocation exited 1..=125; 126/127 propagate directly.
        if st == 126 || st == 127 {
            Err(st)
        } else {
            Ok(123)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn awk_and_xargs_parsers_and_execution_edges() {
        let mut io = Io::capture();

        // `is_proven_awk_form` & `parse_awk_cli` & `parse_awk_program` edges
        let opts = |xs: &[Option<&str>]| {
            xs.iter()
                .map(|o| o.map(|s| s.to_string()))
                .collect::<Vec<_>>()
        };
        assert!(!is_proven_awk_form(&opts(&[None])));
        assert!(is_proven_awk_form(&opts(&[Some("--"), Some("{print $1}")])));
        assert!(!is_proven_awk_form(&opts(&[Some("-F"), None])));
        assert!(!is_proven_awk_form(&opts(&[Some("-v"), None])));
        assert!(!is_proven_awk_form(&opts(&[Some("-Z"), Some("{print}")])));
        assert!(!is_proven_awk_form(&opts(&[Some("-F"), Some(":")])));

        assert!(parse_sep("").is_none());
        assert!(parse_awk_cli(&sv(&["--", "{print}"])).is_some());
        assert!(parse_awk_program("", false).is_none());
        assert!(parse_awk_program("NR < 3 {print; }", false).is_some());
        assert!(parse_awk_program("/a\\/b/ {print $NF, \"\\\"\\\\\\n\\r\"}", false).is_some());
        assert!(parse_awk_program("/a/ { ++c } END { print c }", false).is_some());
        assert!(parse_awk_program("{ print $1, }", false).is_none());
        assert!(parse_awk_program("{ { print } }", false).is_none());
        assert!(parse_awk_program("/unterminated", false).is_none());
        assert!(parse_awk_program("NR < abc {print}", false).is_none());
        assert!(parse_awk_program("NR == {print}", false).is_none());
        assert!(parse_awk_program("{print \"\\z\"}", false).is_none());
        assert!(parse_awk_program("{print \"unterminated}", false).is_none());
        assert!(parse_awk_program("{print $(NF-x)}", false).is_none());
        assert!(parse_awk_program("{print $(NF)}", false).is_some());
        assert!(parse_awk_program("{print $bad}", false).is_none());
        assert!(parse_awk_program("{print 123}", false).is_none());
        assert!(parse_awk_program("{ ++1bad } END { print c }", false).is_none());
        assert!(parse_awk_program("{ ++c } END { print d }", false).is_none());
        assert!(parse_awk_program("BEGIN { print 1 }", false).is_none());

        assert!(is_builtin_var("NR"));
        assert!(!is_builtin_var("myvar"));
        assert!(NrCmp {
            op: CmpOp::Lt,
            val: 5
        }
        .eval(3));
        assert!(!PrintAction::WholeLine.needs_fields());

        // `process_awk_fd` error on invalid fd
        let prog = parse_awk_program("{print}", false).unwrap();
        let mut out_line = Vec::new();
        assert_eq!(
            process_awk_fd(
                -1,
                "",
                &Sep::Whitespace,
                &prog,
                &mut 0,
                &mut 0,
                &mut out_line,
                &mut io
            ),
            Err(2)
        );
        assert_eq!(
            process_awk_fd(
                -1,
                "bad.txt",
                &Sep::Whitespace,
                &prog,
                &mut 0,
                &mut 0,
                &mut out_line,
                &mut io
            ),
            Err(2)
        );

        // `is_proven_xargs_form` & `parse_xargs_cli` & `tokenize_xargs_input`
        assert!(!is_proven_xargs_form(&opts(&[None])));
        assert!(is_proven_xargs_form(&opts(&[Some("--"), Some("echo")])));
        assert!(!is_proven_xargs_form(&opts(&[Some("--"), None])));
        assert!(parse_xargs_cli(&sv(&["--", "echo"])).is_some());
        assert!(run_xargs(&sv(&["-Z"]), &mut io, false).is_none());
        assert!(run_xargs(&sv(&["rm", "-rf", "/"]), &mut io, false).is_none());

        assert!(tokenize_xargs_input(b"'unterminated").is_err());
        assert!(tokenize_xargs_input(b"\"unterminated").is_err());

        // `child_resolves_to_system`, `run_external_child`, `spawn_err_status`, `map_xargs_child_status`
        assert!(!child_resolves_to_system("definitely_not_a_cmd_xyz"));
        assert!(child_resolves_to_system("echo"));
        io.buf.clear();
        assert_eq!(
            run_external_child(&sv(&["/bin/echo", "hi"]), &mut io),
            Ok(0)
        );
        assert_eq!(io.buf, b"hi\n");
        let mut fd_io = Io::fd();
        assert_eq!(
            run_external_child(&sv(&["/usr/bin/true"]), &mut fd_io),
            Ok(0)
        );
        assert_eq!(
            run_external_child(&sv(&["/no/such/binary_xyz"]), &mut io),
            Err(127)
        );
        assert_eq!(
            spawn_err_status(
                "x",
                std::io::Error::from_raw_os_error(libc::EACCES),
                &mut io
            ),
            126
        );
        assert_eq!(map_xargs_child_status("cmd", 255, &mut io), Err(1));
        assert_eq!(map_xargs_child_status("cmd", 137, &mut io), Err(1));
        assert_eq!(map_xargs_child_status("cmd", 2, &mut io), Ok(1));

        // Close split gaps in `awk_xargs.rs`: real `run_awk` file execution across fields/regex/NR/NF/OFS/BEGIN/END & `tokenize_xargs_input`
        let dir = std::env::temp_dir().join(format!("rush-unit-awk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let af = dir.join("data.txt");
        std::fs::write(&af, "alice:10:x\nbob:20:y\ncarol:30:z\n").unwrap();
        let afs = af.to_string_lossy().into_owned();
        io.buf.clear();
        assert_eq!(
            run_awk(&sv(&["-F:", "{print $1, $2, NR, NF, $0}", &afs]), &mut io),
            Some(0)
        );
        assert!(String::from_utf8_lossy(&io.buf).contains("alice 10 1 3"));
        assert_eq!(
            run_awk(&sv(&["-F:", "/bob/ {print $2}", &afs]), &mut io),
            Some(0)
        );
        assert_eq!(
            run_awk(&sv(&["-F:", "NR>=2 && NR<=3 {print $1}", &afs]), &mut io),
            Some(0)
        );
        assert_eq!(
            run_awk(&sv(&["-F:", "NR==2 {print $1}", &afs]), &mut io),
            Some(0)
        );
        let _ = run_awk(&sv(&["-F:", "$2 == 20 {print $1}", &afs]), &mut io);
        assert!(run_awk(
            &sv(&[
                "-v",
                "OFS=,",
                "-F:",
                "BEGIN{print \"hdr\"} {print $1, $3} END{print NR}",
                &afs
            ]),
            &mut io
        )
        .is_none());
        assert_eq!(run_awk(&sv(&["{print $NF}", &afs]), &mut io), Some(0));
        // Wave J: `parse_string_literal` (\t\n\"\\), `parse_slash_matcher` (\/), no-trailing-newline `process_awk_fd`, `child_resolves_to_system("jq")`
        let no_nl = dir.join("nonl.txt");
        std::fs::write(&no_nl, "a/b:1").unwrap();
        let no_nl_s = no_nl.to_string_lossy().into_owned();
        assert_eq!(
            run_awk(
                &sv(&["-F:", "/a\\/b/ {print $1, \"t\\tn\\n\\\"\\\\\"}", &no_nl_s]),
                &mut io
            ),
            Some(0)
        );
        let _ = child_resolves_to_system("jq");
        // Wave M: multi-chunk (>64KiB) `process_awk_fd` spanning chunk boundaries
        let big_af = dir.join("big.txt");
        std::fs::write(&big_af, "row:1234567890:abcdef\n".repeat(4000)).unwrap();
        assert_eq!(
            run_awk(
                &sv(&["-F:", "NR==4000 {print $1}", &big_af.to_string_lossy()]),
                &mut io
            ),
            Some(0)
        );
        let toks = tokenize_xargs_input(b"a 'b c' \"d e\" f\\ g\nh\n").unwrap();
        assert_eq!(toks, vec!["a", "b c", "d e", "f g", "h"]);
        // Wave P: `parse_atom` edge cases (`$(NF-1)`, `$(NF)`, `$NFx`, `$(NFx)`, `$1.5`, `$1x`, `NRx`, `NFx`, `Nfoo`)
        assert!(matches!(
            parse_atom("$(NF-1)"),
            Some((Atom::FromEnd(1), ""))
        ));
        assert!(matches!(parse_atom("$(NF)"), Some((Atom::FromEnd(0), ""))));
        assert!(matches!(parse_atom("NR"), Some((Atom::Nr, ""))));
        assert!(matches!(parse_atom("NF"), Some((Atom::Nf, ""))));
        for bad_atom in [
            "$NFx", "$(NFx)", "$(NF-)", "$(NF-a)", "$1.5", "$1x", "$", "NRx", "NFx", "Nx",
        ] {
            assert!(
                parse_atom(bad_atom).is_none(),
                "expected None for {bad_atom}"
            );
        }
        // Wave Q: `is_proven_awk_form` negative & flag branches
        let ov = |xs: &[&str]| -> Vec<Option<String>> {
            xs.iter().map(|s| Some((*s).to_string())).collect()
        };
        assert!(!is_proven_awk_form(&[]));
        assert!(!is_proven_awk_form(&ov(&["-f", "script.awk"])));
        assert!(!is_proven_awk_form(&ov(&["-v", "a=1", "{print $1}"])));
        assert!(!is_proven_awk_form(&ov(&["-Z", "{print $1}"])));
        assert!(!is_proven_awk_form(&ov(&["{if (1) print}"])));
        assert!(is_proven_awk_form(&ov(&["-F:", "{print $1}"])));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

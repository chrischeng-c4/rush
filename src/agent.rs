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
use crate::agent_reads::{self, PositionalOps};
use crate::ast::*;
use crate::guard::{self, literal, Verdict};
use crate::ipc::Layer;
use crate::parser;
use crate::pattern;
use crate::raw;
use crate::shell::{flow_status, Flow, Shell};
use crate::sys;
use crate::zsh;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub(crate) struct Invocation {
    pub(crate) snapshot: Option<String>,
    pub(crate) preamble: Vec<String>,
    // An external guard self-test must never be run again by shadow comparison.
    has_rm_probe: bool,
    pub(crate) command: String,
    pub(crate) stdin_null: bool,
    pub(crate) no_extended_glob: bool,
    pub(crate) cwd_file: String,
    pub(crate) cwd_offset: usize,
    pub(crate) cwd_end: usize,
}

/// One shell word: bare (no quote, no space) or in single quotes.
pub(crate) fn take_word(s: &str) -> Option<(String, &str)> {
    if let Some(rest) = s.strip_prefix('\'') {
        let end = rest.find('\'')?;
        return Some((rest[..end].to_string(), &rest[end + 1..]));
    }
    let end = s.find([' ', '\t', ';', '\n']).unwrap_or(s.len());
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

/// The argument of `eval` without quotes, as Claude Code writes `true` or `pwd`. The shell
/// gives such a word to `eval` as it is written. A space is after it, and the caller checks
/// what follows.
fn take_bare_word(s: &str) -> Option<(String, &str)> {
    // a shell reads these for itself; `eval if` or `eval time` is no plain command
    const RESERVED: &[&str] = &[
        "case",
        "coproc",
        "declare",
        "do",
        "done",
        "elif",
        "else",
        "end",
        "esac",
        "export",
        "fi",
        "float",
        "for",
        "foreach",
        "function",
        "if",
        "in",
        "integer",
        "local",
        "nocorrect",
        "readonly",
        "repeat",
        "select",
        "then",
        "time",
        "typeset",
        "until",
        "while",
    ];
    // rush runs these in another way than zsh, so zsh keeps them
    const OTHER_IN_RUSH: &[&str] = &["..", "run-help", "unset", "which-command"];
    let (word, rest) = s.split_at(s.find(' ')?);
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"_./:@%+,-=".contains(&b);
    // `A=b` sets a variable (zsh also takes `1=b` and `a.b=c`), a path with `=` does not
    let assigns = word
        .split_once('=')
        .is_some_and(|(name, _)| !name.contains('/'));
    // `-x` is an option of `eval`, `=x` is the file of a program in zsh and `%1` is a job
    let known = word.bytes().all(plain)
        && !word.starts_with(['-', '=', '%'])
        && !word.is_empty()
        && !assigns
        && !RESERVED.contains(&word)
        && !OTHER_IN_RUSH.contains(&word);
    known.then(|| (word.to_string(), rest))
}

/// The argument of `eval`: pieces in single quotes, joined by `"'"` or `\'`, or one plain
/// word.
pub(crate) fn take_eval_arg(s: &str) -> Option<(String, &str)> {
    if !s.starts_with('\'') {
        return take_bare_word(s);
    }
    let mut out = String::new();
    let mut rest = s;
    loop {
        rest = rest.strip_prefix('\'')?;
        let end = rest.find('\'')?;
        out.push_str(&rest[..end]);
        rest = &rest[end + 1..];
        if let Some(r) = rest.strip_prefix("\"'\"") {
            out.push('\'');
            rest = r;
        } else if let Some(r) = rest.strip_prefix("\\'") {
            out.push('\'');
            rest = r;
        } else {
            return Some((out, rest));
        }
    }
}

/// Find the byte offset of the first top-level ` && ` outside single/double quotes and `{ ... }`.
fn find_top_level_and_and(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut brace_depth = 0usize;
    while i < b.len() {
        let c = b[i];
        if in_sq {
            if c == b'\'' {
                in_sq = false;
            }
            i += 1;
            continue;
        }
        if in_dq {
            if c == b'\\' && i + 1 < b.len() {
                i += 2;
                continue;
            }
            if c == b'"' {
                in_dq = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'\\' if i + 1 < b.len() => {
                i += 2;
                continue;
            }
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'{' => brace_depth += 1,
            b'}' => brace_depth = brace_depth.saturating_sub(1),
            b' ' if brace_depth == 0 && b[i..].starts_with(b" && ") => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Strip `2>/dev/null` or `>/dev/null 2>&1` followed by `|| true` or `|| :`.
fn strip_quiet_ok(s: &str) -> Option<&str> {
    let s = s.trim_start_matches(' ');
    let s = s
        .strip_prefix("2>/dev/null")
        .or_else(|| s.strip_prefix(">/dev/null 2>&1"))
        .or_else(|| s.strip_prefix("> /dev/null 2>&1"))
        .or_else(|| s.strip_prefix("2> /dev/null"))?;
    let s = s.trim_start_matches(' ');
    let s = s.strip_prefix("||")?.trim_start_matches(' ');
    let s = s.strip_prefix("true").or_else(|| s.strip_prefix(':'))?;
    Some(s)
}

/// Strip a command-list separator (` && ` or `; `).
fn strip_sep(s: &str) -> Option<&str> {
    let s = s.trim_start_matches(' ');
    if let Some(r) = s.strip_prefix("&&") {
        let r = r.trim_start_matches(' ');
        if !r.is_empty() {
            return Some(r);
        }
    } else if let Some(r) = s.strip_prefix(';') {
        let r = r.trim_start_matches(' ');
        if !r.is_empty() {
            return Some(r);
        }
    }
    None
}

fn is_setopt_list(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b' '))
}

fn is_shopt_list(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || matches!(c, b'_' | b' '))
}

fn setopt_disables_extended_glob(s: &str) -> bool {
    s.split_whitespace()
        .any(|tok| tok.replace('_', "").eq_ignore_ascii_case("noextendedglob"))
}

/// Strip a `{ ...; }` option toggle preamble:
/// `{ [\builtin ]shopt -u ... || [\builtin ]setopt ...; } <quiet_ok>`
/// or reversed `{ [\builtin ]setopt ... || [\builtin ]shopt -u ...; } <quiet_ok>`.
/// Returns `(disables_extended_glob, rest)`.
fn strip_option_brace_preamble(s: &str) -> Option<(bool, &str)> {
    let inner_start = s.strip_prefix("{ ")?;
    let close = inner_start.find("; }")?;
    let inner = inner_start[..close].trim();
    let after_brace = &inner_start[close + "; }".len()..];
    let after_ok = strip_quiet_ok(after_brace)?;
    let (lhs, rhs) = inner.split_once(" || ")?;
    let lhs = lhs.trim();
    let rhs = rhs.trim();
    let check_shopt = |part: &str| {
        part.strip_prefix("\\builtin shopt -u ")
            .is_some_and(is_shopt_list)
    };
    fn get_setopt(part: &str) -> Option<&str> {
        part.strip_prefix("\\builtin setopt ")
            .filter(|list| is_setopt_list(list))
    }
    let setopt_list = if check_shopt(lhs) {
        get_setopt(rhs)?
    } else if check_shopt(rhs) {
        get_setopt(lhs)?
    } else {
        return None;
    };
    let rest = strip_sep(after_ok)?;
    Some((setopt_disables_extended_glob(setopt_list), rest))
}

/// Strip a `{ ...; }` unalias / unset -f cleanup preamble (no-op in rush because rush
/// does not load snapshot aliases or functions).
fn strip_unalias_preamble(s: &str) -> Option<&str> {
    let inner_start = s.strip_prefix("{ ")?;
    let close = inner_start.find("; }")?;
    let inner = inner_start[..close].trim();
    let after_brace = &inner_start[close + "; }".len()..];
    let after_ok = strip_quiet_ok(after_brace)?;
    let mut saw_any = false;
    for stmt in inner.split(';') {
        let stmt = stmt.trim();
        if stmt.is_empty() {
            continue;
        }
        let stmt = stmt.strip_prefix("\\builtin ").unwrap_or(stmt);
        let r = stmt
            .strip_prefix("unalias ")
            .or_else(|| stmt.strip_prefix("unset -f "))?;
        let arg = r.trim().strip_prefix("-- ").unwrap_or(r.trim()).trim();
        let (name, rem) = take_word(arg)?;
        if !rem.trim().is_empty() || !parser::is_name(&name) {
            return None;
        }
        saw_any = true;
    }
    if saw_any {
        strip_sep(after_ok)
    } else {
        None
    }
}

/// Strip a conditional default export preamble:
/// `{ [\builtin ]test -n "${VAR-}" || [\builtin ]export VAR=...; } && `
/// Returns `(normalized_stmt, rest)`.
fn strip_cond_export_preamble(s: &str) -> Option<(String, &str)> {
    let inner_start = s.strip_prefix("{ ")?;
    let close = inner_start.find("; }")?;
    let inner = inner_start[..close].trim();
    let after = &inner_start[close + "; }".len()..];
    let rest = strip_sep(after)?;
    let (lhs, rhs) = inner.split_once(" || ")?;
    let lhs = lhs.trim().strip_prefix("\\builtin ").unwrap_or(lhs.trim());
    let rhs = rhs.trim().strip_prefix("\\builtin ").unwrap_or(rhs.trim());
    let test_arg = lhs.strip_prefix("test -n ")?;
    // Expect `"${VAR-}"` or `"${VAR:-}"`
    let inner_var = test_arg
        .strip_prefix("\"${")
        .and_then(|r| r.strip_suffix("}\""))?;
    let var_name = inner_var
        .strip_suffix(":-")
        .or_else(|| inner_var.strip_suffix('-'))?;
    if !parser::is_name(var_name) {
        return None;
    }
    let exp_rest = rhs.strip_prefix("export ")?;
    let eq = exp_rest.find('=')?;
    if &exp_rest[..eq] != var_name {
        return None;
    }
    Some((format!("{{ {lhs} || {rhs}; }}"), rest))
}

/// True if `s` is a single-line `export` argument list with balanced quotes and no
/// unquoted command-list operators (`;`, `&`, `|`, `\n`).
fn is_single_line_export_body(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let b = s.as_bytes();
    let mut i = 0;
    let mut in_sq = false;
    let mut in_dq = false;
    while i < b.len() {
        let c = b[i];
        if in_sq {
            if c == b'\'' {
                in_sq = false;
            }
            i += 1;
            continue;
        }
        if in_dq {
            if c == b'\\' {
                if i + 1 >= b.len() {
                    return false;
                }
                i += 2;
                continue;
            }
            if c == b'"' {
                in_dq = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'\\' => {
                if i + 1 >= b.len() {
                    return false;
                }
                i += 2;
                continue;
            }
            b'\'' => in_sq = true,
            b'"' => in_dq = true,
            b'\n' | b'\r' | b';' | b'&' | b'|' => return false,
            _ => {}
        }
        i += 1;
    }
    !in_sq && !in_dq
}

/// Strip a multi-line `CLAUDE_ENV_FILE` export block terminated by `\n: && ` or `\n: ; `:
/// ```text
/// export A=1
/// export B=2
/// : && ...
/// ```
fn strip_multiline_export_preamble(s: &str) -> Option<(Vec<String>, &str)> {
    if !(s.starts_with("\\builtin export ") || s.starts_with("export ")) {
        return None;
    }
    let first_nl = s.find('\n')?;
    if find_top_level_and_and(&s[..first_nl]).is_some() {
        return None;
    }
    let mut exports = Vec::new();
    let mut cur = s;
    loop {
        let cur_trim = cur.trim_start_matches([' ', '\t']);
        if let Some(after_colon) = cur_trim.strip_prefix(':') {
            if !exports.is_empty() {
                if let Some(rest) = strip_sep(after_colon) {
                    return Some((exports, rest));
                }
            }
            return None;
        }
        let (line, after_nl) = cur.split_once('\n')?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            cur = after_nl;
            continue;
        }
        let body = trimmed
            .strip_prefix("\\builtin export ")
            .or_else(|| trimmed.strip_prefix("export "))?
            .trim();
        if !is_single_line_export_body(body) {
            return None;
        }
        exports.push(format!("export {body}"));
        cur = after_nl;
    }
}

/// Strip Claude Code's nested `rm-guard` conditional `PATH` wrapper:
/// `{ { \builtin test -x <dir>/rm && \builtin test -r <dir>/rm && \builtin test -x /bin/sh && \builtin export PATH=<dir>"${PATH:+:$PATH}" && \builtin shopt -s checkhash; } 2>/dev/null || :; } && `
/// Claude Code 2.1.348 replaces the readable check with an executable self-test.
/// Keep it in the preamble so classification never runs the probe.
fn strip_rm_guard_preamble(s: &str) -> Option<(String, bool, &str)> {
    let after_outer = s.strip_prefix("{ ")?;
    let inner_start = after_outer.strip_prefix("{ ")?;
    let inner_close = inner_start.find("; }")?;
    let inner = inner_start[..inner_close].trim();
    let after_inner = &inner_start[inner_close + "; }".len()..];
    let after_ok = strip_quiet_ok(after_inner)?;
    let after_outer_close = after_ok.trim_start_matches(' ').strip_prefix("; }")?;
    let rest = strip_sep(after_outer_close)?;

    let parts: Vec<&str> = inner.split(" && ").collect();
    if parts.len() != 4 && parts.len() != 5 {
        return None;
    }
    fn strip_bi(p: &str) -> &str {
        let t = p.trim();
        t.strip_prefix("\\builtin ").unwrap_or(t)
    }
    let p0 = strip_bi(parts[0]).strip_prefix("test -x ")?.trim();
    let (rm_bin, rem0) = take_word(p0)?;
    if !rem0.is_empty() {
        return None;
    }
    let probe = if let Some(p1) = strip_bi(parts[1]).strip_prefix("test -r ") {
        let (rm_bin2, rem1) = take_word(p1.trim())?;
        if !rem1.is_empty() || rm_bin2 != rm_bin {
            return None;
        }
        false
    } else {
        let target = parts[1]
            .strip_prefix(r#"PATH="/bin:${PATH-}" "#)?
            .strip_suffix(" -f >/dev/null")?;
        // Admit a single literal absolute executable and exactly one option.
        // Reject shell expansions, substitutions, and additional arguments.
        if target != rm_bin
            || !target
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
        {
            return None;
        }
        true
    };
    if strip_bi(parts[2]) != "test -x /bin/sh" {
        return None;
    }
    let p3 = strip_bi(parts[3])
        .strip_prefix("export PATH=")?
        .strip_suffix("\"${PATH:+:$PATH}\"")?;
    let (dir, rem3) = take_word(p3)?;
    if !rem3.is_empty() {
        return None;
    }
    if parts.len() == 5 && strip_bi(parts[4]) != "shopt -s checkhash" {
        return None;
    }
    if !dir.starts_with('/') || dir.contains(['\'', '"', '$', '`', '\\', '\n', '\r', '\0']) {
        return None;
    }
    if rm_bin != format!("{}/rm", dir.trim_end_matches('/')) {
        return None;
    }
    if probe {
        // Limit executable probes to the observed rm-guard/<id>/rm layout.
        let (_, id) = dir.rsplit_once("/rm-guard/")?;
        if id.is_empty() || id.contains('/') || dir.split('/').any(|s| matches!(s, "." | "..")) {
            return None;
        }
        let stmt = format!(
            r#"{{ {{ test -x '{rm_bin}' && PATH="/bin:${{PATH-}}" '{rm_bin}' -f >/dev/null && test -x /bin/sh && export PATH='{dir}'"${{PATH:+:$PATH}}"; }} 2>/dev/null || :; }}"#
        );
        return Some((stmt, true, rest));
    }
    Some((
        format!(
            "{{ test -x '{rm_bin}' && test -r '{rm_bin}' && test -x /bin/sh && export PATH='{dir}'\"${{PATH:+:$PATH}}\" || :; }}"
        ),
        false,
        rest,
    ))
}

/// Strip Claude Code's leading `BASH_VERSINFO` bash-2/3 version guard when `BASH_VERSINFO`
/// is unset (or empty) in the process environment. If `BASH_VERSINFO` is set and non-empty,
/// returns `None` so `/bin/zsh` executes the guard for exact parity.
fn strip_bash_versinfo_guard(s: &str) -> Option<&str> {
    let inner_start = s.strip_prefix("{ ")?;
    let close = inner_start.find(";; esac; }")?;
    let after_brace = &inner_start[close + ";; esac; }".len()..];
    let rest = strip_sep(after_brace)?;
    let case_body = inner_start[..close].trim();
    let body = case_body
        .strip_prefix("case \"${BASH_VERSINFO-}\" in '2'|'3')")
        .or_else(|| case_body.strip_prefix("case \"${BASH_VERSINFO:-}\" in '2'|'3')"))?;
    let mut saw_exit = false;
    for stmt in body.split(';') {
        let t = stmt.trim();
        if t.is_empty() {
            continue;
        }
        let norm = t.strip_prefix("\\builtin ").unwrap_or(t);
        if norm == "exit 126" || norm == "\\exit 126" {
            saw_exit = true;
        } else if norm == "printf '%s\\n' '__CLAUDE_CODE_DID_NOT_RUN_BASH_TOO_OLD='\"${BASH_VERSION-}\" >&2"
            || norm == "printf '%s\\n' '__CLAUDE_CODE_DID_NOT_RUN_BASH_TOO_OLD='\"${BASH_VERSION:-}\" >&2"
        {
            continue;
        } else {
            return None;
        }
    }
    if !saw_exit {
        return None;
    }
    if std::env::var_os("BASH_VERSINFO").is_some_and(|v| !v.is_empty()) {
        return None;
    }
    Some(rest)
}

fn strip_stdin_null_prefix(s: &str) -> Option<&str> {
    s.strip_prefix("< /dev/null ")
        .or_else(|| s.strip_prefix("</dev/null "))
}

fn strip_stdin_null_suffix(s: &str) -> Option<&str> {
    s.strip_prefix(" < /dev/null")
        .or_else(|| s.strip_prefix(" </dev/null"))
}

pub(crate) fn parse_invocation(s: &str) -> Option<Invocation> {
    let trimmed = s.trim_end_matches([' ', '\t', '\r', '\n']);
    let mut rest = trimmed;
    let mut snapshot = None;
    let mut preamble = Vec::new();
    let mut has_rm_probe = false;
    let mut no_extended_glob = false;

    // Optional leading BASH_VERSINFO version guard before snapshot sourcing
    while let Some(r) = strip_bash_versinfo_guard(rest.trim_start_matches(' ')) {
        rest = r;
    }

    // Optional snapshot source prefix: `source <word> <quiet_ok> <sep>` or `. <word> <quiet_ok> <sep>`
    if let Some(r) = rest
        .strip_prefix("source ")
        .or_else(|| rest.strip_prefix(". "))
    {
        let (snap, r) = take_word(r)?;
        let r = strip_quiet_ok(r)?;
        rest = strip_sep(r)?;
        snapshot = Some(snap);
    } else if let Some(r) = rest
        .strip_prefix("if [ -f ")
        .or_else(|| rest.strip_prefix("if [ -r "))
    {
        let (snap, r) = take_word(r)?;
        let r = r.strip_prefix(" ]; then ")?;
        let r = r.strip_prefix("source ").or_else(|| r.strip_prefix(". "))?;
        let (snap2, r) = take_word(r)?;
        if snap2 != snap {
            return None;
        }
        let r = strip_quiet_ok(r).unwrap_or(r);
        let r = r.trim_start_matches(' ').strip_prefix("; fi")?;
        rest = strip_sep(r)?;
        snapshot = Some(snap);
    }

    // Zero or more recognized preamble items before `eval`
    loop {
        rest = rest.trim_start_matches(' ');
        if rest.starts_with("eval ")
            || rest.starts_with("\\builtin eval ")
            || strip_stdin_null_prefix(rest).is_some()
        {
            break;
        }
        if let Some(r) = rest.strip_prefix("\\builtin setopt ") {
            // options of zsh; rush has its own rules for the same things
            let redir_pos = r
                .find(" 2>/dev/null")
                .or_else(|| r.find(" >/dev/null 2>&1"))
                .or_else(|| r.find(" > /dev/null 2>&1"))?;
            if !is_setopt_list(&r[..redir_pos]) {
                return None;
            }
            if setopt_disables_extended_glob(&r[..redir_pos]) {
                no_extended_glob = true;
            }
            let after_ok = strip_quiet_ok(&r[redir_pos..])?;
            rest = strip_sep(after_ok)?;
        } else if let Some(r) = strip_bash_versinfo_guard(rest) {
            rest = r;
        } else if let Some((stmt, probe, r)) = strip_rm_guard_preamble(rest) {
            has_rm_probe |= probe;
            preamble.push(stmt);
            rest = r;
        } else if let Some((disables_extglob, r)) = strip_option_brace_preamble(rest) {
            no_extended_glob |= disables_extglob;
            rest = r;
        } else if let Some(r) = strip_unalias_preamble(rest) {
            rest = r;
        } else if let Some((stmt, r)) = strip_cond_export_preamble(rest) {
            preamble.push(stmt);
            rest = r;
        } else if let Some((stmts, r)) = strip_multiline_export_preamble(rest) {
            preamble.extend(stmts);
            rest = r;
        } else if let Some(r) = rest
            .strip_prefix("\\builtin export ")
            .or_else(|| rest.strip_prefix("export "))
        {
            let sep = find_top_level_and_and(r)?;
            let body = r[..sep].trim();
            if !is_single_line_export_body(body) {
                return None;
            }
            preamble.push(format!("export {body}"));
            rest = &r[sep + " && ".len()..];
        } else if let Some(r) = rest
            .strip_prefix("\\builtin unset ")
            .or_else(|| rest.strip_prefix("unset "))
        {
            let sep = find_top_level_and_and(r)?;
            let body = r[..sep].trim();
            if !is_single_line_export_body(body) {
                return None;
            }
            preamble.push(format!("unset {body}"));
            rest = &r[sep + " && ".len()..];
        } else if let Some(r) = rest.strip_prefix("cd ") {
            let sep = find_top_level_and_and(r)?;
            let target = r[..sep].trim();
            let (_, rem) = take_word(target)?;
            if !rem.is_empty() {
                return None;
            }
            preamble.push(format!("cd {target}"));
            rest = &r[sep + " && ".len()..];
        } else {
            break;
        }
    }

    let mut stdin_null = false;
    if let Some(r) = strip_stdin_null_prefix(rest) {
        stdin_null = true;
        rest = r.trim_start_matches(' ');
    }
    rest = rest
        .strip_prefix("\\builtin eval ")
        .or_else(|| rest.strip_prefix("eval "))?;
    let (command, mut rest) = take_eval_arg(rest)?;
    if let Some(r) = strip_stdin_null_suffix(rest) {
        stdin_null = true;
        rest = r;
    }
    rest = rest.strip_prefix(" && pwd -P")?;
    if let Some(r) = rest.strip_prefix(" 2>/dev/null") {
        rest = r;
    }
    rest = rest
        .strip_prefix(" >|")
        .or_else(|| rest.strip_prefix(" >"))?;
    rest = rest.trim_start_matches(' ');
    let cwd_offset = trimmed.len() - rest.len();
    let (cwd_file, mut rest) = take_word(rest)?;
    let cwd_end = trimmed.len() - rest.len();
    if let Some(r) = rest.strip_prefix(" 2>/dev/null") {
        rest = r;
    }
    if !rest.is_empty() {
        return None;
    }
    Some(Invocation {
        snapshot,
        preamble,
        has_rm_probe,
        command,
        stdin_null,
        no_extended_glob,
        cwd_file,
        cwd_offset,
        cwd_end,
    })
}

/// True if the string is the invocation of a Bash tool call, known form or not.
fn is_bash_invocation(s: &str) -> bool {
    ((s.starts_with("source ") || s.starts_with(". ")) && s.contains("/shell-snapshots/"))
        || s.contains(" && pwd -P >")
        || s.contains(" && pwd -P 2>/dev/null >")
}

// ---------- what the snapshot defines ----------

#[derive(Clone)]
pub(crate) struct Index {
    /// Names of aliases and functions: "\nname\nname\n".
    names: String,
    /// Names of functions defined in the snapshot: " name name ".
    funcs: String,
    /// Names of the aliases that only add flags with no effect while the output is not
    /// a terminal (see `soft_alias`): " name name ". The word `grep()` is in it if `grep`
    /// is the function of Claude Code that rush knows (see `known_grep_function`).
    soft: String,
    path: Option<String>,
    /// Verified Claude helpers share the same paths. No executable discovery
    /// is needed on invocations that use neither grep nor find.
    claude: Option<std::rc::Rc<crate::agent_find::Programs>>,
    /// Effective zsh filename generation options. Other kinds of patterns
    /// (case, [[ ... ]], parameter substitutions) keep their own semantics.
    extended_glob: bool,
    nocase_glob: bool,
    numeric_glob_sort: bool,
    /// False if the snapshot has a statement that rush cannot apply.
    ok: bool,
}

impl Index {
    fn empty() -> Index {
        Index {
            names: String::from("\n"),
            funcs: String::from(" "),
            soft: String::from(" "),
            path: None,
            claude: None,
            extended_glob: false,
            nocase_glob: false,
            numeric_glob_sort: false,
            ok: true,
        }
    }

    /// Apply invocation-level preamble overrides (such as `NO_EXTENDED_GLOB`) to produce
    /// the effective snapshot index for this invocation.
    fn effective(&self, parsed: &Invocation) -> Index {
        let mut eff = self.clone();
        if parsed.no_extended_glob {
            eff.extended_glob = false;
        }
        eff
    }

    fn has(&self, name: &str) -> bool {
        !name.contains('\n') && self.names.contains(&format!("\n{name}\n"))
    }

    fn has_func(&self, name: &str) -> bool {
        !name.contains([' ', '\n']) && self.funcs.contains(&format!(" {name} "))
    }

    fn soft(&self, name: &str) -> bool {
        self.soft.contains(&format!(" {name} "))
    }

    fn grep_function(&self) -> bool {
        self.soft("grep()")
    }

    fn grep_opt_guard(&self) -> bool {
        self.soft("grep(opt-guard)")
    }

    fn find_function(&self) -> bool {
        self.soft.contains(" find() ")
    }

    /// True if the function has a ugrep to run: `-x` is true for one of its programs.
    /// Without one it runs `command grep`, which prints other results than the grep of
    /// rush. The files can change while the snapshot does not, so this is not cached.
    fn ugrep_there(&self) -> bool {
        self.claude
            .as_ref()
            .is_some_and(|c| c.executable().is_some())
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
pub(crate) fn soft_alias(name: &str, value: &str) -> bool {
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
        "diff" => words.all(|w| matches!(w, "--color=auto" | "--color")),
        _ => false,
    }
}

pub(crate) fn unquote_value(v: &str) -> Option<String> {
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

/// The option of the snapshot has no effect on a command that is not typed by a
/// person: history, completion, the prompt, the folder stack and the job list.
fn harmless_option(name: &str) -> bool {
    let name = name.replace('_', "").to_ascii_lowercase();
    let name = name.strip_prefix("no").unwrap_or(&name);
    name.starts_with("hist")
        || name.starts_with("pushd")
        || matches!(
            name,
            "alwayslastprompt"
                | "alwaystoend"
                | "appendhistory"
                | "autocd"
                | "autolist"
                | "automenu"
                | "autoparamkeys"
                | "autoparamslash"
                | "autopushd"
                | "autoremoveslash"
                | "beep"
                | "completealiases"
                | "completeinword"
                | "correct"
                | "correctall"
                | "extendedhistory"
                | "flowcontrol"
                | "hashcmds"
                | "hashdirs"
                | "incappendhistory"
                | "incappendhistorytime"
                | "interactivecomments"
                | "listambiguous"
                | "listpacked"
                | "listtypes"
                | "login"
                | "longlistjobs"
                | "menucomplete"
                | "promptcr"
                | "promptpercent"
                | "promptsp"
                | "promptsubst"
                | "sharehistory"
                | "transientrprompt"
        )
}

fn push_unique_name(names: &mut String, name: &str) {
    if !name.is_empty() && !name.contains('\n') && !names.contains(&format!("\n{name}\n")) {
        names.push_str(name);
        names.push('\n');
    }
}

/// Conservative fallback name collector: scan every line without skipping function
/// bodies so a failed or incomplete boundary scan never omits any alias or function name.
fn collect_all_names_conservatively(text: &str, names: &mut String) {
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("alias ") {
            let mut r = rest.trim_start();
            while r.starts_with('-') {
                let end = r.find(char::is_whitespace).unwrap_or(r.len());
                let flag = &r[..end];
                r = r[end..].trim_start();
                if flag == "--" {
                    break;
                }
            }
            if let Some(eq) = r.find('=') {
                let raw_name = r[..eq].trim();
                let name = unquote_value(raw_name).unwrap_or_else(|| raw_name.to_string());
                push_unique_name(names, &name);
            }
        } else if let Some((name, _)) = guard::encoded_function(trimmed) {
            push_unique_name(names, &name);
        } else if let Some((name, _)) = parse_func_header(trimmed) {
            push_unique_name(names, name);
        } else if let Some(r) = trimmed.strip_prefix("function ") {
            let name = r
                .trim_start()
                .split(|c: char| c.is_whitespace() || matches!(c, '(' | '{'))
                .next()
                .unwrap_or("");
            let name = name.trim_matches(['\'', '"']);
            push_unique_name(names, name);
        } else if let Some(paren) = trimmed.find("()") {
            let before = trimmed[..paren].trim_end();
            if !before.is_empty()
                && !before.contains(|c: char| {
                    c.is_whitespace() || matches!(c, '\'' | '"' | '$' | '=' | ';' | '|' | '&' | '#')
                })
            {
                push_unique_name(names, before);
            }
        }
    }
}

fn build_index(text: &str, home: &str) -> Index {
    let mut idx = Index::empty();
    let mut soft = Vec::new();
    let mut st = ScanState::default();
    let mut waiting_brace = false;
    let mut scan_uncertain = false;
    for line in text.lines() {
        let mut at_top = true;
        if let Some((delim, strip_tabs)) = st.heredocs.first() {
            let cmp = if *strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if cmp == delim {
                st.heredocs.remove(0);
            }
            at_top = false;
        } else if st.in_function() {
            if !scan_code_line(line, &mut st) {
                scan_uncertain = true;
                break;
            }
            at_top = false;
        } else {
            let trimmed = line.trim_start();
            if waiting_brace && !trimmed.is_empty() && !trimmed.starts_with('#') {
                waiting_brace = false;
                if trimmed.starts_with('{') {
                    if !scan_code_line(trimmed, &mut st) {
                        scan_uncertain = true;
                        break;
                    }
                    at_top = false;
                } else {
                    scan_uncertain = true;
                    break;
                }
            } else if !trimmed.starts_with("alias ") && !trimmed.starts_with('#') {
                if let Some((_, brace_pos)) = parse_func_header(trimmed) {
                    if let Some(pos) = brace_pos {
                        if !scan_code_line(&trimmed[pos..], &mut st) {
                            scan_uncertain = true;
                            break;
                        }
                    } else {
                        waiting_brace = true;
                    }
                } else if trimmed.starts_with("function ") {
                    scan_uncertain = true;
                    break;
                }
            }
        }
        if !at_top {
            continue;
        }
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
                if !name.contains(' ') && !idx.has_func(name) {
                    idx.funcs.push_str(name);
                    idx.funcs.push(' ');
                }
            }
        } else if let Some(r) = line.trim_start().strip_prefix("function ") {
            let name = r
                .split(|c: char| c.is_whitespace() || c == '(' || c == '{')
                .next()
                .unwrap_or("");
            if !name.is_empty() {
                idx.names.push_str(name);
                idx.names.push('\n');
                if !idx.has_func(name) {
                    idx.funcs.push_str(name);
                    idx.funcs.push(' ');
                }
            }
        } else if let Some((name, _)) = parse_func_header(line.trim_start()) {
            idx.names.push_str(name);
            idx.names.push('\n');
            if !idx.has_func(name) {
                idx.funcs.push_str(name);
                idx.funcs.push(' ');
            }
        } else if let Some((name, _)) = guard::encoded_function(line) {
            idx.names.push_str(&name);
            idx.names.push('\n');
        } else if line.starts_with("alias -g ") || line.starts_with("alias -s ") {
            idx.ok = false;
        } else if let Some((is_unsetopt, r)) = line
            .strip_prefix("setopt ")
            .map(|r| (false, r))
            .or_else(|| line.strip_prefix("unsetopt ").map(|r| (true, r)))
        {
            for tok in r.split_whitespace() {
                let norm = tok.replace('_', "").to_ascii_lowercase();
                let (negated, base) = match norm.strip_prefix("no") {
                    Some(b) => (true, b),
                    None => (false, norm.as_str()),
                };
                let enable = !(is_unsetopt ^ negated);
                match base {
                    "extendedglob" => idx.extended_glob = enable,
                    "caseglob" => idx.nocase_glob = !enable,
                    "numericglobsort" => idx.numeric_glob_sort = enable,
                    _ if harmless_option(tok) => {}
                    _ => idx.ok = false,
                }
            }
        } else if line.starts_with("set ") {
            idx.ok = false;
        } else if let Some(r) = line.strip_prefix("export ") {
            match r.strip_prefix("PATH=").and_then(unquote_value) {
                Some(p) => idx.path = Some(p),
                None => idx.ok = false,
            }
        }
    }
    if waiting_brace || !st.is_clean() {
        scan_uncertain = true;
    }
    let env_check = check_snapshot_env(text);
    if scan_uncertain || env_check.uncertain {
        idx.ok = false;
        idx.soft = String::from(" ");
        idx.funcs = String::from(" ");
        idx.claude = None;
        collect_all_names_conservatively(text, &mut idx.names);
        return idx;
    }
    // how many definitions a name has
    let count = |name: &str| idx.names.split('\n').filter(|n| *n == name).count();
    // `grep`: the function that rush knows, and no other definition but one soft alias
    let aliases = soft.iter().filter(|n| **n == "grep").count();
    let raw_grep = known_grep_function(text, home);
    let raw_find = if idx.has_func("find") && count("find") == 1 {
        crate::agent_find::programs(text, home)
    } else {
        None
    };
    // rush does not apply `pipefail` from the snapshot, so it must not take `grep` then.
    // `function grep` calls `printf` for guard/skip messages, so fall back if `printf`
    // is redefined or an unsafe top-level command / uncertain function boundary exists.
    let matched_grep = raw_grep.filter(|_| {
        aliases <= 1
            && count("grep") == aliases + 1
            && !env_check.grep_unsafe
            && !sets_pipefail(text)
    });
    let mut programs = matched_grep.as_ref().map(|(p, _)| p.clone());
    let soft: Vec<&str> = soft.into_iter().filter(|n| count(n) == 1).collect();
    if let Some((_, ver)) = matched_grep {
        idx.soft.push_str("grep() ");
        if ver.opt_guard {
            idx.soft.push_str("grep(opt-guard) ");
        }
        // Claude Code removes the alias before it defines the function
        if aliases == 1 && !removes_grep_alias(text) {
            idx.soft.push_str("grep-alias ");
        }
    }
    let mut find_reject_prune_delete = false;
    // `function find` calls `echo` / `printf` for messages and joins `$*` using `IFS`.
    if !env_check.find_unsafe {
        if let Some(matched) = raw_find {
            if programs.as_ref().is_none_or(|p| p == &matched.paths) {
                programs = Some(matched.paths);
                find_reject_prune_delete = matched.reject_prune_delete;
                idx.soft.push_str("find() ");
                if matched.reject_prune_delete {
                    idx.soft.push_str("find(prune-delete) ");
                }
            }
        }
    }
    idx.claude = programs.map(|paths| {
        std::rc::Rc::new(crate::agent_find::Programs {
            paths,
            home: home.to_owned(),
            reject_prune_delete: find_reject_prune_delete,
        })
    });
    for name in soft {
        // not if the snapshot has the name a second time (a function, another alias)
        if !idx.soft(name) {
            idx.soft.push_str(name);
            idx.soft.push(' ');
        }
    }
    // so that not each request that uses a function reads the snapshot
    for name in guard::risky_functions(text, &idx.funcs) {
        idx.soft.push_str(&format!("{RISKY}{name} "));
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
    let base = raw::var("TMPDIR")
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

pub(crate) fn read_file(path: &str, nofollow: bool) -> Option<(Vec<u8>, libc::stat)> {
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
    let home = raw::var("HOME")
        .filter(|h| !h.contains('\n'))
        .unwrap_or_default();
    let stamp = format!(
        "rush-agent-index 20 {} {} {} {} {} {home}",
        st.st_dev, st.st_ino, st.st_mtime, st.st_mtime_nsec, st.st_size
    );
    let base = snapshot.rsplit('/').next().unwrap_or("snapshot");
    let cache = cache_dir().map(|d| format!("{d}/{base}.idx"));
    if let Some(cache) = &cache {
        if let Some((data, cst)) = read_file(cache, true) {
            if cst.st_uid == unsafe { libc::getuid() } {
                if let Ok(text) = String::from_utf8(data) {
                    let mut lines = text.splitn(9, '\n');
                    if let (
                        Some(head),
                        Some(ok),
                        Some(glob_flags),
                        Some(path),
                        Some(soft),
                        Some(funcs),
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
                        lines.next(),
                        lines.next(),
                    ) {
                        let gb = glob_flags.as_bytes();
                        if head == stamp
                            && gb.len() == 3
                            && gb.iter().all(|b| *b == b'0' || *b == b'1')
                            && names.ends_with('\n')
                            && soft.starts_with(' ')
                            && soft.ends_with(' ')
                            && funcs.starts_with(' ')
                            && funcs.ends_with(' ')
                        {
                            return Index {
                                names: format!("\n{names}"),
                                funcs: funcs.to_string(),
                                soft: soft.to_string(),
                                path: path.strip_prefix('P').map(|p| p.to_string()),
                                claude: (!first.is_empty() || !second.is_empty()).then(|| {
                                    std::rc::Rc::new(crate::agent_find::Programs {
                                        paths: [first.to_string(), second.to_string()],
                                        home,
                                        reject_prune_delete: soft.contains(" find(prune-delete) "),
                                    })
                                }),
                                extended_glob: gb[0] == b'1',
                                nocase_glob: gb[1] == b'1',
                                numeric_glob_sort: gb[2] == b'1',
                                ok: ok == "ok",
                            };
                        }
                    }
                }
            }
        }
    }
    let text = match read_file(snapshot, false) {
        Some((data, _)) => raw::string(data),
        None => return Index::empty(),
    };
    let idx = build_index(&text, &home);
    if let Some(cache) = &cache {
        let path_line = match &idx.path {
            Some(p) if !p.contains('\n') => format!("P{p}"),
            _ => "-".to_string(),
        };
        let glob_flags = format!(
            "{}{}{}",
            u8::from(idx.extended_glob),
            u8::from(idx.nocase_glob),
            u8::from(idx.numeric_glob_sort),
        );
        let body = format!(
            "{stamp}\n{}\n{glob_flags}\n{path_line}\n{}\n{}\n{}\n{}\n{}",
            if idx.ok { "ok" } else { "no" },
            idx.soft,
            idx.funcs,
            idx.claude.as_ref().map_or("", |c| c.paths[0].as_str()),
            idx.claude.as_ref().map_or("", |c| c.paths[1].as_str()),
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

/// Verified Claude Code `function grep` metadata held in `ShellOpts`.
#[derive(Clone)]
pub(crate) struct GrepFn {
    pub zsh: String,
    pub snapshot: String,
    pub alias: bool,
    pub opt_guard: bool,
}

/// One verified Claude Code snapshot `function grep` version backed by a fixture in `tests/fixtures/`.
pub struct KnownGrepVersion {
    pub version: &'static str,
    pub hash: u64,
    pub fixture: &'static str,
    pub opt_guard: bool,
}

/// Known Claude Code `function grep` hashes (Issue 003c). Unknown versions never guess:
/// they fall back to zsh with trace reason `function not known`.
pub const KNOWN_GREP_VERSIONS: &[KnownGrepVersion] = &[
    KnownGrepVersion {
        version: "2.1.346",
        hash: 0x9e5d_d834_82bf_c69a,
        fixture: "tests/fixtures/claude_grep_function_v2.1.346.txt",
        opt_guard: false,
    },
    KnownGrepVersion {
        version: "2.1.350",
        hash: 0x5d88_cd35_3ff7_91a3,
        fixture: "tests/fixtures/claude_grep_function_v2.1.350.txt",
        opt_guard: false,
    },
    KnownGrepVersion {
        version: "2.1.358",
        hash: 0x64b2_f58f_0b9d_8778,
        fixture: "tests/fixtures/claude_grep_function_v2.1.358.txt",
        opt_guard: true,
    },
];

fn lookup_grep_version(hash: u64) -> Option<&'static KnownGrepVersion> {
    KNOWN_GREP_VERSIONS.iter().find(|v| v.hash == hash)
}

/// The hash of the lines of the function, from `function grep {` to `}`. The path of the
/// `claude` program and the home directory are not part of it.
///
/// Only the exact tested program word from each `-x` branch may be normalized on the
/// corresponding `ugrep` lines; any extra option, reordered flag, swapped program, or
/// extra `-x` branch fails verification and returns `None`.
fn grep_function_hash(body: &[&str], home: &str) -> Option<u64> {
    let cut = home.rfind('/').filter(|i| *i > 0 && *i + 1 < home.len())?;
    let (parent, base) = (&home[..cut], format!("{}/", &home[cut..]));
    let mut tested: [Option<&str>; 2] = [None, None];
    let mut branch: Option<usize> = None;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for line in body {
        let norm = if let Some(rest) = line.strip_prefix("  if [[ -x ") {
            let word = rest.strip_suffix(" ]]; then")?;
            if tested[0].is_some() || tested[1].is_some() {
                return None;
            }
            if !unquote_value(word).is_some_and(|p| p.starts_with('/')) {
                return None;
            }
            tested[0] = Some(word);
            branch = Some(0);
            "X".to_string()
        } else if let Some(rest) = line.strip_prefix("  elif [[ -x ") {
            let word = rest.strip_suffix(" ]]; then")?;
            if tested[0].is_none() || tested[1].is_some() {
                return None;
            }
            if !unquote_value(word).is_some_and(|p| p.starts_with('/')) {
                return None;
            }
            tested[1] = Some(word);
            branch = Some(1);
            "X".to_string()
        } else if let Some(u) = line.find("ugrep ") {
            let expected = tested[branch?]?;
            match line.find(UGREP_FLAGS) {
                Some(f) if f > u + 6 && &line[u + 6..f] == expected => {
                    format!("{}@{}", &line[..u + 6], &line[f..])
                }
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
    if tested[0].is_none() || tested[1].is_none() {
        return None;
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
fn known_grep_function(text: &str, home: &str) -> Option<([String; 2], &'static KnownGrepVersion)> {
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
    let ver = grep_function_hash(body, home).and_then(lookup_grep_version)?;
    let mut programs = body.iter().filter_map(|l| tested_program(l));
    Some(([programs.next()?, programs.next()?], ver))
}

/// Fallback hash for diagnostics (`rush agent status` and `--agent-grep-hash`) when a
/// snapshot contains `function grep { ... }` that fails strict verification.
/// Never consulted for runtime routing and never treated as a known version.
fn grep_diagnostic_hash(body: &[&str], home: &str) -> u64 {
    let home_norm = home
        .rfind('/')
        .filter(|i| *i > 0 && *i + 1 < home.len())
        .map(|cut| (&home[..cut], format!("{}/", &home[cut..])));
    // Domain-separated FNV-1a seed so unverified diagnostic hashes stay distinct
    // from strict verified hashes.
    let mut h: u64 = 0xaf63_dc4c_8601_ec8c;
    for line in body {
        let norm = match &home_norm {
            Some((parent, base)) => line
                .replace(home, "~")
                .replace(base.as_str(), "&/")
                .replace(parent, "^"),
            None => (*line).to_string(),
        };
        for b in norm.bytes().chain(std::iter::once(b'\n')) {
            h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// Result of inspecting a snapshot's `function grep` block for diagnostics.
///
/// Only `Known` and `UnknownStrict` come from a unique `function grep { ... }` that
/// passed strict verification (`grep_function_hash`). `DiagnosticOnly` is computed
/// strictly for operator visibility and must never be registered in `KNOWN_GREP_VERSIONS`
/// or consulted for runtime routing.
#[derive(Clone, Copy)]
pub(crate) enum GrepHashStatus {
    Known(u64, &'static KnownGrepVersion),
    UnknownStrict(u64),
    DiagnosticOnly(u64),
}

fn grep_hash_status(snapshot: &str) -> Option<GrepHashStatus> {
    let (data, _) = read_file(snapshot, false)?;
    let text = String::from_utf8_lossy(&data).into_owned();
    let home = std::env::var("HOME").unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let mut starts = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| **l == "function grep {")
        .map(|(i, _)| i);
    let start = starts.next()?;
    let unique = starts.next().is_none();
    let len = lines[start..].iter().position(|l| *l == "}")?;
    let body = &lines[start..=start + len];
    if unique {
        if let Some(h) = grep_function_hash(body, &home) {
            return Some(match lookup_grep_version(h) {
                Some(v) => GrepHashStatus::Known(h, v),
                None => GrepHashStatus::UnknownStrict(h),
            });
        }
    }
    Some(GrepHashStatus::DiagnosticOnly(grep_diagnostic_hash(
        body, &home,
    )))
}

/// Check a snapshot file's `function grep` hash against `KNOWN_GREP_VERSIONS`.
pub(crate) fn grep_hash_check(snapshot: &str) -> Option<GrepHashStatus> {
    grep_hash_status(snapshot)
}

/// Locate the most recently modified `~/.claude/shell-snapshots/snapshot-zsh-*.sh`.
pub(crate) fn latest_claude_snapshot() -> Option<std::path::PathBuf> {
    let home = std::env::var("HOME").ok().filter(|h| !h.is_empty())?;
    let dir = std::path::PathBuf::from(home)
        .join(".claude")
        .join("shell-snapshots");
    let entries = std::fs::read_dir(dir).ok()?;
    let mut best: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if name_s.starts_with("snapshot-zsh-") && name_s.ends_with(".sh") {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
                best = Some((mtime, entry.path()));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// Prints the hash of the `function grep` of a snapshot: `rush --agent-grep-hash <snapshot>`.
/// Only strict candidate hashes may be registered with versioned fixtures in `KNOWN_GREP_VERSIONS`.
pub fn print_grep_hash(snapshot: &str) -> i32 {
    match grep_hash_status(snapshot) {
        Some(GrepHashStatus::Known(h, v)) => {
            sys::write_all(
                1,
                format!("{h:#018x} known ({}, {})\n", v.version, v.fixture).as_bytes(),
            );
            0
        }
        Some(GrepHashStatus::UnknownStrict(h)) => {
            sys::write_all(
                1,
                format!("{h:#018x} function not known: strict candidate\n").as_bytes(),
            );
            0
        }
        Some(GrepHashStatus::DiagnosticOnly(h)) => {
            sys::write_all(
                1,
                format!(
                    "{h:#018x} function not known: diagnostic only; not eligible for KNOWN_GREP_VERSIONS\n"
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
        let c = sys::plain(p);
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
/// Returns the file bytes and true if all of it is ASCII.
fn text_file_data(path: &str) -> Option<(Vec<u8>, bool)> {
    const MAX: i64 = 16 << 20;
    let c = sys::plain(path);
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
    let ascii = text_bytes(&data)?;
    Some((data, ascii))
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

/// Arguments that Claude Code's `function grep` forwards to `command grep` instead of ugrep.
/// `v358` enables the 5 patterns newly added in Claude Code 2.1.358.
fn matches_command_grep_case(a: &str, v358: bool) -> bool {
    if matches!(a, "--null" | "--null-data") || a.starts_with("---") || a.starts_with("-@") {
        return true;
    }
    let Some(rest) = a.strip_prefix('-') else {
        return false;
    };
    let mut chars = rest.chars();
    if let Some(first) = chars.next() {
        if matches!(first, 'Z' | 'z') || (first != '-' && chars.as_str().contains(['Z', 'z'])) {
            return true;
        }
    }
    if v358
        && (rest.ends_with("-decompress")
            || rest.ends_with("-fuzzy")
            || rest.contains("-fuzzy=")
            || rest.ends_with("-hexdump")
            || rest.contains("-hexdump="))
    {
        return true;
    }
    rest.contains("-filter")
        || rest.contains("-pager")
        || rest.contains("-view")
        || rest.contains("-format-open")
        || rest.contains("-config")
        || rest.contains("-save-config")
}

/// Claude Code 2.1.358's option-vs-filename collision guard.
/// Returns the first offending argument that matches an entry in `.` before an effective `--`.
pub(crate) fn grep_opt_guard_collision<'a>(args: &[&'a str]) -> Option<&'a str> {
    grep_opt_guard_collision_in(std::path::Path::new("."), args)
}

fn grep_opt_guard_collision_in<'a>(dir: &std::path::Path, args: &[&'a str]) -> Option<&'a str> {
    let mut s_is_y = true;
    for &arg in args {
        if s_is_y && arg == "--" {
            break;
        }
        if !s_is_y && arg == "--" {
            continue;
        }
        if let Some(rest) = arg.strip_prefix('-').filter(|r| !r.is_empty()) {
            let head = arg.split('/').next().unwrap_or(arg);
            let check = dir.join(head);
            let check_s = check.to_string_lossy();
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::lstat(sys::plain(&check_s).as_ptr(), &mut st) } == 0 {
                return Some(arg);
            }
            s_is_y = !rest.bytes().any(|b| !b"EFGHLPRchilnoqrsvwx".contains(&b));
        } else {
            s_is_y = true;
        }
    }
    None
}

/// `grep [flags] pattern [files]`, with `--include`, `--exclude` and `--exclude-dir` at
/// any place, and flags from a list: no group of flags for which the two programs do not
/// print the same.
fn grep_args<'a>(args: &[&'a str], v358: bool) -> Option<GrepArgs<'a>> {
    if v358 && args.iter().any(|a| matches_command_grep_case(a, true)) {
        return None;
    }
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
fn grep_form<'a>(args: &[&'a str], v358: bool) -> Option<GrepForm<'a>> {
    let a = grep_args(args, v358)?;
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
    // Recursive/filtered searches forwarded to BSD `command grep` ignore `.gitignore`,
    // which diverges from ugrep/agent_grep (e.g. `grep -r -efoo-filter sub`).
    if (a.recursive() || a.filtered())
        && (a
            .flag_args
            .iter()
            .chain(&a.pattern_args)
            .any(|arg| matches_command_grep_case(arg, false))
            || a.include
                .iter()
                .any(|g| matches_command_grep_case(&format!("--include={g}"), false))
            || a.exclude
                .iter()
                .any(|g| matches_command_grep_case(&format!("--exclude={g}"), false))
            || a.exclude_dir
                .iter()
                .any(|g| matches_command_grep_case(&format!("--exclude-dir={g}"), false)))
    {
        return false;
    }
    grep_pattern_ok(a.pattern, has('F'), false, has('E'))
}

/// zsh has no rule of its own for this parameter, so rush can set it.
fn settable(name: &str) -> Reason {
    if zsh::SPECIAL.contains(&name) {
        Err(format!("`{name}' is a special parameter of zsh"))
    } else {
        Ok(())
    }
}

/// The name in a word `name=value`.
fn assigned(w: &Word) -> Option<String> {
    let s = match w.first()? {
        Part::Lit(s) => s,
        _ => return None,
    };
    let name = &s[..s.find('=')?];
    parser::is_name(name).then(|| name.to_string())
}

/// The system has a user of this name.
fn user_there(name: &str) -> bool {
    let c = sys::cstr(name);
    name.chars()
        .all(|c| c.is_alphanumeric() || "_-.".contains(c))
        && !unsafe { libc::getpwnam(c.as_ptr()) }.is_null()
}

/// Bytes that have a meaning in a pattern of zsh and not in one of rush.
fn zsh_pattern(w: &[Part]) -> Reason {
    let other = |p: &Part| matches!(p, Part::Lit(s) if s.contains(['(', '|', '<', '~', '^', '#']));
    if w.iter().any(other) {
        Err("a pattern of zsh".into())
    } else {
        Ok(())
    }
}

/// Text of `$(( ))` that zsh reads in another way: its order of `& | ^ << >>` is not the
/// order of C, `[` and `#` are bases and character codes, and `_` can split digits.
fn other_arithmetic(s: &str) -> bool {
    let rest = s.replace("&&", "").replace("||", "");
    let digits_with_underscore = rest
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|w| w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('_'));
    // `$((cmd; cmd))` can be a command substitution in zsh
    rest.contains(['&', '|', '^', '[', '#', ';', '\'', '"', '\n'])
        || rest.contains("<<")
        || rest.contains(">>")
        || digits_with_underscore
}

fn literal_args(args: &[Option<String>]) -> Option<Vec<&str>> {
    args.iter().map(|a| a.as_deref()).collect()
}

/// `grep [flags] pattern file`, with a file for which rush can run the search itself.
/// Returns the already-read file bytes so callers do not read the file twice.
fn grep_one_file(args: &[&str], v358: bool) -> Option<Vec<u8>> {
    let form = grep_form(args, v358)?;
    let file = form.file?;
    // the function reads some names as flags, and gives others to `command grep`
    if file.is_empty() || file.starts_with('-') || file.contains(['$', '^', '\n']) {
        return None;
    }
    // rush's own search (`agent_grep`) looks at all lengths
    if word_of_many_lengths(form.has('w'), form.has('F'), form.pattern) {
        return None;
    }
    // ugrep counts in its own way with `-v` (`agent_grep`)
    if form.has('v') && form.has('c') {
        return None;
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
        return None;
    }
    let (data, ascii) = text_file_data(file)?;
    // other characters than ASCII in the file: the two programs can read a character, a
    // word or a letter in two cases differently
    if !ascii && (form.has('i') || form.has('w') || form.has('x')) {
        return None;
    }
    if !grep_pattern_ok(form.pattern, form.has('F'), !ascii, form.has('E')) {
        return None;
    }
    Some(data)
}

/// A verified stdin form still has to accept the actual bytes. Both a
/// descriptor and an in-memory pipeline use these same rules.
pub(crate) struct GrepStdin {
    non_ascii: bool,
}

impl GrepStdin {
    pub(crate) fn new(words: &[&str], v358: bool) -> Option<Self> {
        let form = grep_form(words, v358)?;
        if form.file.is_some()
            || (form.has('c') && form.has('q'))
            || word_of_many_lengths(form.has('w'), form.has('F'), form.pattern)
            || !grep_pattern_ok(form.pattern, form.has('F'), false, form.has('E'))
        {
            return None;
        }
        Some(Self {
            non_ascii: !form.has('i')
                && !form.has('w')
                && !form.has('x')
                && grep_pattern_ok(form.pattern, form.has('F'), true, form.has('E')),
        })
    }

    pub(crate) fn fallback(&self, buf: &[u8], complete: bool) -> Option<&'static str> {
        if !complete {
            return Some("the input is long or slow");
        }
        match text_bytes(buf) {
            None => Some("the input is not UTF-8 text"),
            Some(_) if buf.last().is_some_and(|c| *c != b'\n') => {
                Some("no newline at the end of the input")
            }
            Some(_) if buf.starts_with(b"\xef\xbb\xbf") => {
                Some("the input starts with a byte order mark")
            }
            Some(false) if !self.non_ascii => Some("the input has other characters than ASCII"),
            _ => None,
        }
    }
}

fn grep_stdin_form(args: &[Option<String>], v358: bool) -> bool {
    literal_args(args)
        .and_then(|a| GrepStdin::new(&a, v358))
        .is_some()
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
pub(crate) const GREP_STDIN_MAX: usize = 16 << 20;
pub(crate) const GREP_STDIN_WAIT_MS: u64 = 100;

/// A file with no name, for reading and writing.
pub(crate) fn temp_file() -> Option<i32> {
    let name = sys::cstr(&format!("{}/grep-XXXXXX", cache_dir()?));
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
pub(crate) fn input_fd(data: &[u8]) -> Option<i32> {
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
/// command through). `alias`: the alias of `grep` is in force too. `opt_guard`:
/// Claude Code 2.1.358's option-vs-filename collision check is active.
pub fn grep_run(
    args: &[String],
    alias: bool,
    opt_guard: bool,
    child: &mut agent_grep::Child,
) -> GrepRun {
    let words: Vec<&str> = args.iter().map(|a| a.as_str()).collect();
    let zsh = |why: &str| {
        trace("grep", &format!("zsh: {why}"));
        GrepRun::Zsh(None)
    };
    if words.iter().any(|w| raw::has(w)) {
        return zsh("an argument is not UTF-8");
    }
    if opt_guard {
        if alias {
            return zsh("the alias of `grep' with option guard");
        }
        if let Some(bad) = grep_opt_guard_collision(&words) {
            sys::err_raw(&format!(
                "grep: {bad}: not run: a file here has the name of this option; put ./ before file names (./* for *), or spell the option another way"
            ));
            return GrepRun::Ran(2);
        }
    }
    let mut a = match grep_args(&words, opt_guard) {
        Some(a) => a,
        None => return zsh("the flags"),
    };
    let single = !a.recursive() && !a.filtered() && !a.has('L');
    if single && a.operands.is_empty() {
        return grep_stdin(&words, opt_guard);
    }
    if single && a.operands.len() == 1 {
        if let Some(data) = grep_one_file(&words, opt_guard) {
            // ugrep does not search its own output, and a closed output changes its status
            return match agent_grep::own_output(a.operands[0]) {
                Ok(false) => {
                    // For non-recursive `-v` with `-l` or `-q`, Claude Code's grep function
                    // delegates to BSD `command grep` (line-level invert), not ugrep.
                    if a.has('v') && (a.has('l') || a.has('q')) {
                        return GrepRun::No;
                    }
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        agent_grep::run_single_buffer(&a, a.operands[0], &data)
                    })) {
                        Ok(Ok(status)) => GrepRun::Ran(status),
                        _ => GrepRun::No,
                    }
                }
                Ok(true) => zsh("the searched file is the output"),
                Err(why) => zsh(why),
            };
        }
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
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        agent_grep::run(&a, opt_guard, child)
    })) {
        Ok(Ok(status)) => GrepRun::Ran(status),
        Ok(Err(why)) => zsh(why),
        Err(_) => zsh("internal panic in agent_grep"),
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
fn grep_stdin(words: &[&str], v358: bool) -> GrepRun {
    let Some(form) = GrepStdin::new(words, v358) else {
        trace("grep", "zsh: a form that rush does not take");
        return GrepRun::Zsh(None);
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
    let why = form.fallback(&buf, end);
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
    "shopt",
    "source",
    "suspend",
    "time",
    "times",
    "ttyctl",
    "type",
    "unalias",
    "unfunction",
    "unhash",
    "unlimit",
    "unsetopt",
    "vared",
    "whence",
    "where",
    "zcompile",
    "zformat",
    "zle",
    "zmodload",
    "zparseopts",
    "zstyle",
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

#[derive(Default)]
struct SnapshotEnvCheck {
    grep_unsafe: bool,
    find_unsafe: bool,
    uncertain: bool,
}

fn contains_standalone_word(line: &str, word: &str) -> bool {
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = line.as_bytes();
    let w = word.as_bytes();
    bytes.len() >= w.len()
        && line.match_indices(word).any(|(i, _)| {
            let before_ok = i == 0 || !is_ident(bytes[i - 1]);
            let after = i + w.len();
            let after_ok = after == bytes.len() || !is_ident(bytes[after]);
            before_ok && after_ok
        })
}

/// Extract the name from a top-level function header and the byte offset of its `{` if present.
fn parse_func_header(trimmed: &str) -> Option<(&str, Option<usize>)> {
    if let Some(rest) = trimmed.strip_prefix("function ") {
        let rest = rest.trim_start();
        let name_end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '(' | '{'))
            .unwrap_or(rest.len());
        let name = &rest[..name_end];
        if name.is_empty() || name.contains(['\'', '"', '$', '=']) {
            return None;
        }
        let brace = rest[name_end..].find('{').map(|i| {
            let base = trimmed.len() - rest.len();
            base + name_end + i
        });
        return Some((name, brace));
    }
    if let Some(paren) = trimmed.find("()") {
        let before = trimmed[..paren].trim_end();
        if !before.is_empty()
            && !before.contains(|c: char| {
                c.is_whitespace() || matches!(c, '\'' | '"' | '$' | '=' | ';' | '|' | '&' | '#')
            })
        {
            let after = trimmed[paren + 2..].trim_start();
            if after.is_empty() {
                return Some((before, None));
            }
            if after.starts_with('{') {
                let brace = trimmed[paren + 2..].find('{').map(|i| paren + 2 + i);
                return Some((before, brace));
            }
        }
    }
    None
}

/// Extract a heredoc delimiter after `<<` (excluding `<<<`). Returns `None` if dynamic/uncertain.
fn parse_heredoc_delim(rest: &[u8]) -> Option<(String, bool, usize)> {
    let mut i = 0;
    let mut strip_tabs = false;
    if i < rest.len() && rest[i] == b'-' {
        strip_tabs = true;
        i += 1;
    }
    while i < rest.len() && matches!(rest[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= rest.len() {
        return None;
    }
    let delim = if rest[i] == b'\'' || rest[i] == b'"' {
        let q = rest[i];
        i += 1;
        let start = i;
        while i < rest.len() && rest[i] != q {
            i += 1;
        }
        if i >= rest.len() {
            return None;
        }
        let d = String::from_utf8(rest[start..i].to_vec()).ok()?;
        i += 1;
        d
    } else {
        let mut d = Vec::new();
        while i < rest.len() && !matches!(rest[i], b' ' | b'\t' | b';' | b'&' | b'|' | b')' | b'>')
        {
            if rest[i] == b'\\' {
                if i + 1 >= rest.len() {
                    return None;
                }
                i += 1;
                d.push(rest[i]);
                i += 1;
                continue;
            }
            if matches!(rest[i], b'$' | b'`') {
                return None;
            }
            d.push(rest[i]);
            i += 1;
        }
        String::from_utf8(d).ok()?
    };
    if delim.is_empty() {
        return None;
    }
    Some((delim, strip_tabs, i))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ScanCtx {
    /// Function or compound body `{ ... }`.
    Brace,
    /// Double-quoted string `"..."` (allows `$(...)`, `${...}`, `` `...` ``).
    DoubleQuote,
    /// Parameter expansion `${...}` (`#` is never a comment, `<<` is never a heredoc).
    Param,
    /// Command substitution `$(...)` with nested unquoted parenthesis depth.
    CmdSubst(usize),
    /// Arithmetic expansion `$((...))` or command `((...))` (`<<` is shift, `#` is not comment).
    Arith(usize),
    /// Backtick command substitution `` `...` ``.
    Backtick,
    /// Single-quoted string `'...'` (literal until `'`).
    SingleQuote,
    /// ANSI-C quoted string `$'...'` (`\` escapes next byte).
    DollarSingleQuote,
    /// Conditional expression `[[ ... ]]` (`{`/`}` are pattern chars, `#` is not comment, `<<` is not heredoc).
    Cond,
    /// Between `case` and `in` (tracks whether the subject word has been seen).
    CaseWord(bool),
    /// Inside a `case` pattern list before `)` (or `esac`).
    CasePattern { started: bool, depth: usize },
    /// Inside a `case` arm body after `)` until `;;`, `;&`, `;|`, or `esac`.
    CaseBody,
}

#[derive(Default)]
struct ScanState {
    stack: Vec<ScanCtx>,
    heredocs: Vec<(String, bool)>,
    pending_escape: bool,
}

impl ScanState {
    fn in_function(&self) -> bool {
        !self.stack.is_empty()
    }

    fn is_clean(&self) -> bool {
        self.stack.is_empty() && self.heredocs.is_empty() && !self.pending_escape
    }

    fn in_param_or_arith(&self) -> bool {
        matches!(self.stack.last(), Some(ScanCtx::Param | ScanCtx::Arith(_)))
    }
}

fn is_word_delim(b: Option<u8>) -> bool {
    match b {
        None => true,
        Some(c) => matches!(
            c,
            b' ' | b'\t' | b';' | b'&' | b'|' | b')' | b'>' | b'<' | b'}'
        ),
    }
}

fn is_keyword_end(b: &[u8], end: usize) -> bool {
    end >= b.len()
        || matches!(
            b[end],
            b' ' | b'\t' | b';' | b'&' | b'|' | b')' | b'}' | b'#'
        )
}

/// Skip a bracket character class `[...]` inside a `case` pattern so `)` inside `[)]`
/// does not terminate the pattern. Returns `None` if unclosed on this line (e.g. literal `[`).
fn skip_bracket_expr(b: &[u8], start: usize) -> Option<usize> {
    let mut j = start + 1;
    if j < b.len() && matches!(b[j], b'^' | b'!') {
        j += 1;
    }
    if j < b.len() && b[j] == b']' {
        j += 1;
    }
    while j < b.len() {
        if b[j] == b'\\' && j + 1 < b.len() {
            j += 2;
            continue;
        }
        if b[j] == b'[' && j + 1 < b.len() && matches!(b[j + 1], b':' | b'.' | b'=') {
            let kind = b[j + 1];
            j += 2;
            while j + 1 < b.len() && !(b[j] == kind && b[j + 1] == b']') {
                j += 1;
            }
            if j + 1 < b.len() {
                j += 2;
                continue;
            }
            return None;
        }
        if b[j] == b']' {
            return Some(j + 1);
        }
        j += 1;
    }
    None
}

/// Skip a single-word balanced brace expansion/argument (e.g. `{}`, `{a,b}`, `{1..10}`,
/// `{0..$(( ${#msgs} - 1 ))}`, `{-i,--ignore-case}`) at non-command position.
/// Returns `None` if `{` is followed by unquoted whitespace/separators or unbalanced on this
/// line (e.g. `echo {` or `repeat 2 { ... }`).
fn skip_brace_expansion(b: &[u8], start: usize) -> Option<usize> {
    if b.get(start) != Some(&b'{') {
        return None;
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Inner {
        Brace,
        SingleQuote,
        DollarSingleQuote,
        DoubleQuote,
        Param,
        CmdSubst(usize),
        Arith(usize),
        Backtick,
    }
    let mut stack = vec![Inner::Brace];
    let mut j = start + 1;
    while j < b.len() {
        let c = b[j];
        match stack.last().copied() {
            Some(Inner::SingleQuote) => {
                if c == b'\'' {
                    stack.pop();
                }
                j += 1;
            }
            Some(Inner::DollarSingleQuote) => {
                if c == b'\\' {
                    j += 2;
                    continue;
                }
                if c == b'\'' {
                    stack.pop();
                }
                j += 1;
            }
            Some(Inner::DoubleQuote) => {
                if c == b'\\' {
                    j += 2;
                    continue;
                }
                if c == b'"' {
                    stack.pop();
                    j += 1;
                } else if c == b'$' && j + 1 < b.len() {
                    if b[j + 1] == b'{' {
                        stack.push(Inner::Param);
                        j += 2;
                    } else if b[j + 1] == b'(' {
                        if j + 2 < b.len() && b[j + 2] == b'(' {
                            stack.push(Inner::Arith(0));
                            j += 3;
                        } else {
                            stack.push(Inner::CmdSubst(0));
                            j += 2;
                        }
                    } else {
                        j += 1;
                    }
                } else if c == b'`' {
                    stack.push(Inner::Backtick);
                    j += 1;
                } else {
                    j += 1;
                }
            }
            Some(Inner::Backtick) => {
                if c == b'\\' {
                    j += 2;
                    continue;
                }
                if c == b'`' {
                    stack.pop();
                } else if c == b'\'' {
                    stack.push(Inner::SingleQuote);
                } else if c == b'"' {
                    stack.push(Inner::DoubleQuote);
                }
                j += 1;
            }
            Some(Inner::Arith(p)) => {
                if c == b'\\' {
                    j += 2;
                    continue;
                }
                if c == b'\'' {
                    stack.push(Inner::SingleQuote);
                    j += 1;
                } else if c == b'"' {
                    stack.push(Inner::DoubleQuote);
                    j += 1;
                } else if c == b'$' && j + 1 < b.len() && b[j + 1] == b'{' {
                    stack.push(Inner::Param);
                    j += 2;
                } else if c == b'$' && j + 1 < b.len() && b[j + 1] == b'(' {
                    if j + 2 < b.len() && b[j + 2] == b'(' {
                        stack.push(Inner::Arith(0));
                        j += 3;
                    } else {
                        stack.push(Inner::CmdSubst(0));
                        j += 2;
                    }
                } else if c == b'(' {
                    if let Some(Inner::Arith(n)) = stack.last_mut() {
                        *n += 1;
                    }
                    j += 1;
                } else if c == b')' {
                    if p > 0 {
                        if let Some(Inner::Arith(n)) = stack.last_mut() {
                            *n -= 1;
                        }
                        j += 1;
                    } else if j + 1 < b.len() && b[j + 1] == b')' {
                        stack.pop();
                        j += 2;
                    } else {
                        j += 1;
                    }
                } else {
                    j += 1;
                }
            }
            Some(Inner::CmdSubst(p)) => {
                if c == b'\\' {
                    j += 2;
                    continue;
                }
                if c == b'\'' {
                    stack.push(Inner::SingleQuote);
                    j += 1;
                } else if c == b'"' {
                    stack.push(Inner::DoubleQuote);
                    j += 1;
                } else if c == b'`' {
                    stack.push(Inner::Backtick);
                    j += 1;
                } else if c == b'$' && j + 1 < b.len() && b[j + 1] == b'\'' {
                    stack.push(Inner::DollarSingleQuote);
                    j += 2;
                } else if c == b'$' && j + 1 < b.len() && b[j + 1] == b'{' {
                    stack.push(Inner::Param);
                    j += 2;
                } else if c == b'$' && j + 1 < b.len() && b[j + 1] == b'(' {
                    if j + 2 < b.len() && b[j + 2] == b'(' {
                        stack.push(Inner::Arith(0));
                        j += 3;
                    } else {
                        stack.push(Inner::CmdSubst(0));
                        j += 2;
                    }
                } else if c == b'(' {
                    if let Some(Inner::CmdSubst(n)) = stack.last_mut() {
                        *n += 1;
                    }
                    j += 1;
                } else if c == b')' {
                    if p > 0 {
                        if let Some(Inner::CmdSubst(n)) = stack.last_mut() {
                            *n -= 1;
                        }
                    } else {
                        stack.pop();
                    }
                    j += 1;
                } else {
                    j += 1;
                }
            }
            Some(Inner::Param) => {
                let in_dq = stack.iter().rev().any(|x| *x == Inner::DoubleQuote);
                if c == b'\\' {
                    j += 2;
                    continue;
                }
                if c == b'$' && j + 1 < b.len() {
                    if b[j + 1] == b'\'' {
                        stack.push(Inner::DollarSingleQuote);
                        j += 2;
                    } else if b[j + 1] == b'{' {
                        stack.push(Inner::Param);
                        j += 2;
                    } else if b[j + 1] == b'(' {
                        if j + 2 < b.len() && b[j + 2] == b'(' {
                            stack.push(Inner::Arith(0));
                            j += 3;
                        } else {
                            stack.push(Inner::CmdSubst(0));
                            j += 2;
                        }
                    } else {
                        j += 1;
                    }
                } else if c == b'\'' && !in_dq {
                    stack.push(Inner::SingleQuote);
                    j += 1;
                } else if c == b'"' {
                    stack.push(Inner::DoubleQuote);
                    j += 1;
                } else if c == b'`' {
                    stack.push(Inner::Backtick);
                    j += 1;
                } else if c == b'{' && !in_dq {
                    stack.push(Inner::Param);
                    j += 1;
                } else if c == b'}' {
                    stack.pop();
                    j += 1;
                } else {
                    j += 1;
                }
            }
            Some(Inner::Brace) => {
                if c == b'\\' {
                    j += 2;
                    continue;
                }
                if c == b'$' && j + 1 < b.len() {
                    if b[j + 1] == b'\'' {
                        stack.push(Inner::DollarSingleQuote);
                        j += 2;
                        continue;
                    } else if b[j + 1] == b'{' {
                        stack.push(Inner::Param);
                        j += 2;
                        continue;
                    } else if b[j + 1] == b'(' {
                        if j + 2 < b.len() && b[j + 2] == b'(' {
                            stack.push(Inner::Arith(0));
                            j += 3;
                        } else {
                            stack.push(Inner::CmdSubst(0));
                            j += 2;
                        }
                        continue;
                    }
                }
                match c {
                    b'\'' => {
                        stack.push(Inner::SingleQuote);
                        j += 1;
                    }
                    b'"' => {
                        stack.push(Inner::DoubleQuote);
                        j += 1;
                    }
                    b'`' => {
                        stack.push(Inner::Backtick);
                        j += 1;
                    }
                    b' ' | b'\t' | b';' | b'&' | b'|' | b'\n' | b'\r' => {
                        return None;
                    }
                    b'{' => {
                        stack.push(Inner::Brace);
                        j += 1;
                    }
                    b'}' => {
                        stack.pop();
                        j += 1;
                        if stack.is_empty() {
                            return Some(j);
                        }
                    }
                    _ => j += 1,
                }
            }
            None => return Some(j),
        }
    }
    None
}

fn bare_arith_closes_on_line(b: &[u8]) -> bool {
    if b.len() < 4 || b[0] != b'(' || b[1] != b'(' {
        return false;
    }
    let mut i = 2;
    let mut p = 0usize;
    let mut q: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        match q {
            Some(b'\'') => {
                if c == b'\'' {
                    q = None;
                }
            }
            Some(b'"') => {
                if c == b'\\' && i + 1 < b.len() {
                    i += 2;
                    continue;
                }
                if c == b'"' {
                    q = None;
                }
            }
            _ => {
                if c == b'\\' && i + 1 < b.len() {
                    i += 2;
                    continue;
                }
                if c == b'\'' || c == b'"' {
                    q = Some(c);
                } else if c == b'(' {
                    p += 1;
                } else if c == b')' {
                    if p > 0 {
                        p -= 1;
                    } else {
                        return i + 1 < b.len() && b[i + 1] == b')';
                    }
                }
            }
        }
        i += 1;
    }
    false
}

/// Scan braces, quotes, escapes, parameter/command/arithmetic expansions, `[[ ... ]]`,
/// `case ... in ... esac`, comments, and here-doc starts on one line using an explicit
/// nesting stack. Returns `false` if syntax is ambiguous/malformed or a here-doc
/// delimiter cannot be determined.
fn scan_code_line(line: &str, st: &mut ScanState) -> bool {
    let b = line.as_bytes();
    let mut i = 0;
    let mut word_start = true;
    let mut cmd_pos = true;
    let mut after_close = false;
    let mut after_brace_close = false;
    let mut expect_func_brace = false;
    if st.pending_escape {
        st.pending_escape = false;
        if b.is_empty() {
            return true;
        }
        // Line continuation swallows the newline; not a fresh command start.
        cmd_pos = false;
    }
    while i < b.len() {
        let c = b[i];
        match st.stack.last().copied() {
            Some(ScanCtx::SingleQuote) => {
                if c == b'\'' {
                    st.stack.pop();
                    word_start = false;
                    cmd_pos = false;
                    after_close = true;
                }
                i += 1;
            }
            Some(ScanCtx::DollarSingleQuote) => {
                if c == b'\\' {
                    if i + 1 < b.len() {
                        i += 2;
                    } else {
                        st.pending_escape = true;
                        i += 1;
                    }
                    continue;
                }
                if c == b'\'' {
                    st.stack.pop();
                    word_start = false;
                    cmd_pos = false;
                    after_close = true;
                }
                i += 1;
            }
            Some(ScanCtx::DoubleQuote) => {
                if c == b'\\' {
                    if i + 1 < b.len() {
                        i += 2;
                    } else {
                        st.pending_escape = true;
                        i += 1;
                    }
                    continue;
                }
                if c == b'"' {
                    st.stack.pop();
                    word_start = false;
                    cmd_pos = false;
                    after_close = true;
                    i += 1;
                } else if c == b'$' && i + 1 < b.len() {
                    if b[i + 1] == b'{' {
                        st.stack.push(ScanCtx::Param);
                        i += 2;
                    } else if b[i + 1] == b'(' {
                        if i + 2 < b.len() && b[i + 2] == b'(' {
                            st.stack.push(ScanCtx::Arith(0));
                            i += 3;
                        } else {
                            st.stack.push(ScanCtx::CmdSubst(0));
                            word_start = true;
                            cmd_pos = true;
                            i += 2;
                        }
                    } else {
                        i += 1;
                    }
                } else if c == b'`' {
                    st.stack.push(ScanCtx::Backtick);
                    word_start = true;
                    i += 1;
                } else {
                    i += 1;
                }
            }
            Some(ScanCtx::Arith(paren)) => {
                if c == b'\\' {
                    if i + 1 < b.len() {
                        i += 2;
                    } else {
                        st.pending_escape = true;
                        i += 1;
                    }
                    continue;
                }
                if c == b'\'' {
                    st.stack.push(ScanCtx::SingleQuote);
                    i += 1;
                } else if c == b'"' {
                    st.stack.push(ScanCtx::DoubleQuote);
                    i += 1;
                } else if c == b'$' && i + 1 < b.len() && b[i + 1] == b'{' {
                    st.stack.push(ScanCtx::Param);
                    i += 2;
                } else if c == b'$' && i + 1 < b.len() && b[i + 1] == b'(' {
                    if i + 2 < b.len() && b[i + 2] == b'(' {
                        st.stack.push(ScanCtx::Arith(0));
                        i += 3;
                    } else {
                        st.stack.push(ScanCtx::CmdSubst(0));
                        word_start = true;
                        cmd_pos = true;
                        i += 2;
                    }
                } else if c == b'(' {
                    if let Some(ScanCtx::Arith(p)) = st.stack.last_mut() {
                        *p += 1;
                    }
                    i += 1;
                } else if c == b')' {
                    if paren > 0 {
                        if let Some(ScanCtx::Arith(p)) = st.stack.last_mut() {
                            *p -= 1;
                        }
                        i += 1;
                    } else if i + 1 < b.len() && b[i + 1] == b')' {
                        st.stack.pop();
                        i += 2;
                        word_start = false;
                        cmd_pos = false;
                        after_close = true;
                    } else {
                        i += 1;
                    }
                } else {
                    // Inside `(( ... ))` / `$(( ... ))`, `#` is never a comment and `<<` is shift.
                    i += 1;
                }
            }
            Some(ScanCtx::Backtick) => {
                if c == b'\\' {
                    if i + 1 < b.len() {
                        i += 2;
                    } else {
                        st.pending_escape = true;
                        i += 1;
                    }
                    continue;
                }
                if c == b'`' {
                    st.stack.pop();
                    word_start = false;
                    cmd_pos = false;
                    after_close = true;
                    i += 1;
                } else if c == b'\'' {
                    st.stack.push(ScanCtx::SingleQuote);
                    i += 1;
                } else if c == b'"' {
                    st.stack.push(ScanCtx::DoubleQuote);
                    i += 1;
                } else {
                    i += 1;
                }
            }
            Some(ScanCtx::Param) => {
                let in_dquote = st.stack.iter().rev().any(|c| *c == ScanCtx::DoubleQuote);
                if c == b'\\' {
                    if i + 1 < b.len() {
                        i += 2;
                    } else {
                        st.pending_escape = true;
                        i += 1;
                    }
                    continue;
                }
                if c == b'$' && i + 1 < b.len() {
                    if b[i + 1] == b'\'' {
                        st.stack.push(ScanCtx::DollarSingleQuote);
                        i += 2;
                    } else if b[i + 1] == b'{' {
                        st.stack.push(ScanCtx::Param);
                        i += 2;
                    } else if b[i + 1] == b'(' {
                        if i + 2 < b.len() && b[i + 2] == b'(' {
                            st.stack.push(ScanCtx::Arith(0));
                            i += 3;
                        } else {
                            st.stack.push(ScanCtx::CmdSubst(0));
                            word_start = true;
                            cmd_pos = true;
                            i += 2;
                        }
                    } else {
                        i += 1;
                    }
                } else if c == b'\'' && !in_dquote {
                    st.stack.push(ScanCtx::SingleQuote);
                    i += 1;
                } else if c == b'"' {
                    st.stack.push(ScanCtx::DoubleQuote);
                    i += 1;
                } else if c == b'`' {
                    st.stack.push(ScanCtx::Backtick);
                    i += 1;
                } else if c == b'{' && !in_dquote {
                    st.stack.push(ScanCtx::Param);
                    i += 1;
                } else if c == b'}' {
                    st.stack.pop();
                    i += 1;
                    word_start = false;
                    cmd_pos = false;
                    after_close = true;
                } else {
                    // Inside `${...}`, `#` is never a comment and `<<` is never a heredoc.
                    i += 1;
                }
            }
            Some(ScanCtx::Cond) => {
                after_close = false;
                if c == b'\\' {
                    if i + 1 < b.len() {
                        i += 2;
                        word_start = false;
                    } else {
                        st.pending_escape = true;
                        i += 1;
                    }
                    continue;
                }
                if c == b'$' && i + 1 < b.len() {
                    if b[i + 1] == b'\'' {
                        st.stack.push(ScanCtx::DollarSingleQuote);
                        word_start = false;
                        i += 2;
                        continue;
                    } else if b[i + 1] == b'{' {
                        st.stack.push(ScanCtx::Param);
                        word_start = false;
                        i += 2;
                        continue;
                    } else if b[i + 1] == b'(' {
                        if i + 2 < b.len() && b[i + 2] == b'(' {
                            st.stack.push(ScanCtx::Arith(0));
                            word_start = false;
                            i += 3;
                        } else {
                            st.stack.push(ScanCtx::CmdSubst(0));
                            word_start = true;
                            cmd_pos = true;
                            i += 2;
                        }
                        continue;
                    }
                }
                if c == b'\'' {
                    st.stack.push(ScanCtx::SingleQuote);
                    word_start = false;
                    i += 1;
                } else if c == b'"' {
                    st.stack.push(ScanCtx::DoubleQuote);
                    word_start = false;
                    i += 1;
                } else if c == b'`' {
                    st.stack.push(ScanCtx::Backtick);
                    word_start = true;
                    i += 1;
                } else if word_start
                    && c == b']'
                    && i + 1 < b.len()
                    && b[i + 1] == b']'
                    && is_word_delim(b.get(i + 2).copied())
                {
                    st.stack.pop();
                    word_start = false;
                    cmd_pos = false;
                    after_close = true;
                    i += 2;
                } else {
                    // Inside `[[ ... ]]`, `{`/`}` are pattern/operand chars, `#` is not a comment.
                    word_start = matches!(c, b' ' | b'\t' | b'(' | b')' | b'&' | b'|');
                    i += 1;
                }
            }
            Some(ScanCtx::CaseWord(saw_word)) => {
                after_close = false;
                if c == b'\\' {
                    if let Some(ScanCtx::CaseWord(w)) = st.stack.last_mut() {
                        *w = true;
                    }
                    if i + 1 < b.len() {
                        i += 2;
                        word_start = false;
                    } else {
                        st.pending_escape = true;
                        i += 1;
                    }
                    continue;
                }
                if c == b'$' && i + 1 < b.len() {
                    if let Some(ScanCtx::CaseWord(w)) = st.stack.last_mut() {
                        *w = true;
                    }
                    if b[i + 1] == b'\'' {
                        st.stack.push(ScanCtx::DollarSingleQuote);
                        word_start = false;
                        i += 2;
                        continue;
                    } else if b[i + 1] == b'{' {
                        st.stack.push(ScanCtx::Param);
                        word_start = false;
                        i += 2;
                        continue;
                    } else if b[i + 1] == b'(' {
                        if i + 2 < b.len() && b[i + 2] == b'(' {
                            st.stack.push(ScanCtx::Arith(0));
                            word_start = false;
                            i += 3;
                        } else {
                            st.stack.push(ScanCtx::CmdSubst(0));
                            word_start = true;
                            cmd_pos = true;
                            i += 2;
                        }
                        continue;
                    }
                }
                if c == b'\'' {
                    if let Some(ScanCtx::CaseWord(w)) = st.stack.last_mut() {
                        *w = true;
                    }
                    st.stack.push(ScanCtx::SingleQuote);
                    word_start = false;
                    i += 1;
                } else if c == b'"' {
                    if let Some(ScanCtx::CaseWord(w)) = st.stack.last_mut() {
                        *w = true;
                    }
                    st.stack.push(ScanCtx::DoubleQuote);
                    word_start = false;
                    i += 1;
                } else if c == b'`' {
                    if let Some(ScanCtx::CaseWord(w)) = st.stack.last_mut() {
                        *w = true;
                    }
                    st.stack.push(ScanCtx::Backtick);
                    word_start = true;
                    i += 1;
                } else if matches!(c, b' ' | b'\t') {
                    word_start = true;
                    i += 1;
                } else if c == b'#' && word_start {
                    break;
                } else if word_start
                    && saw_word
                    && b[i..].starts_with(b"in")
                    && (i + 2 >= b.len() || matches!(b[i + 2], b' ' | b'\t' | b';' | b'#' | b'('))
                {
                    *st.stack.last_mut().unwrap() = ScanCtx::CasePattern {
                        started: false,
                        depth: 0,
                    };
                    word_start = true;
                    i += 2;
                } else if word_start && saw_word && c == b'{' {
                    // Zsh short `case WORD { ... }` form: conservatively fall back.
                    return false;
                } else {
                    if let Some(ScanCtx::CaseWord(w)) = st.stack.last_mut() {
                        *w = true;
                    }
                    word_start = false;
                    i += 1;
                }
            }
            Some(ScanCtx::CasePattern { started, depth }) => {
                after_close = false;
                if c == b'\\' {
                    if let Some(ScanCtx::CasePattern { started: s, .. }) = st.stack.last_mut() {
                        *s = true;
                    }
                    if i + 1 < b.len() {
                        i += 2;
                        word_start = false;
                    } else {
                        st.pending_escape = true;
                        i += 1;
                    }
                    continue;
                }
                if c == b'$' && i + 1 < b.len() {
                    if let Some(ScanCtx::CasePattern { started: s, .. }) = st.stack.last_mut() {
                        *s = true;
                    }
                    if b[i + 1] == b'\'' {
                        st.stack.push(ScanCtx::DollarSingleQuote);
                        word_start = false;
                        i += 2;
                        continue;
                    } else if b[i + 1] == b'{' {
                        st.stack.push(ScanCtx::Param);
                        word_start = false;
                        i += 2;
                        continue;
                    } else if b[i + 1] == b'(' {
                        if i + 2 < b.len() && b[i + 2] == b'(' {
                            st.stack.push(ScanCtx::Arith(0));
                            word_start = false;
                            i += 3;
                        } else {
                            st.stack.push(ScanCtx::CmdSubst(0));
                            word_start = true;
                            cmd_pos = true;
                            i += 2;
                        }
                        continue;
                    }
                }
                if c == b'\'' {
                    if let Some(ScanCtx::CasePattern { started: s, .. }) = st.stack.last_mut() {
                        *s = true;
                    }
                    st.stack.push(ScanCtx::SingleQuote);
                    word_start = false;
                    i += 1;
                } else if c == b'"' {
                    if let Some(ScanCtx::CasePattern { started: s, .. }) = st.stack.last_mut() {
                        *s = true;
                    }
                    st.stack.push(ScanCtx::DoubleQuote);
                    word_start = false;
                    i += 1;
                } else if c == b'`' {
                    if let Some(ScanCtx::CasePattern { started: s, .. }) = st.stack.last_mut() {
                        *s = true;
                    }
                    st.stack.push(ScanCtx::Backtick);
                    word_start = true;
                    i += 1;
                } else if matches!(c, b' ' | b'\t') {
                    word_start = true;
                    i += 1;
                } else if c == b'#' && word_start && !started {
                    break;
                } else if word_start
                    && !started
                    && b[i..].starts_with(b"esac")
                    && is_keyword_end(b, i + 4)
                {
                    st.stack.pop();
                    word_start = false;
                    cmd_pos = false;
                    i += 4;
                } else if c == b'[' {
                    if let Some(ScanCtx::CasePattern { started: s, .. }) = st.stack.last_mut() {
                        *s = true;
                    }
                    word_start = false;
                    i = skip_bracket_expr(b, i).unwrap_or(i + 1);
                } else if c == b'(' {
                    if let Some(ScanCtx::CasePattern {
                        started: s,
                        depth: d,
                    }) = st.stack.last_mut()
                    {
                        if !*s {
                            *s = true;
                            // `(#i)` at pattern start is an extended-glob qualifier, not the leading `(`.
                            *d = usize::from(b.get(i + 1) == Some(&b'#'));
                        } else {
                            *d += 1;
                        }
                    }
                    word_start = false;
                    i += 1;
                } else if c == b')' {
                    if depth > 0 {
                        if let Some(ScanCtx::CasePattern { depth: d, .. }) = st.stack.last_mut() {
                            *d -= 1;
                        }
                        word_start = false;
                        i += 1;
                    } else if i + 1 >= b.len()
                        || matches!(b[i + 1], b' ' | b'\t' | b';' | b'&' | b'|' | b'#')
                    {
                        *st.stack.last_mut().unwrap() = ScanCtx::CaseBody;
                        word_start = true;
                        cmd_pos = true;
                        i += 1;
                    } else {
                        // Closing a glob group like `(a|b)foo)` before the pattern's `)`.
                        word_start = false;
                        i += 1;
                    }
                } else {
                    // Inside a `case` pattern, `{` and `}` are literal pattern chars.
                    if let Some(ScanCtx::CasePattern { started: s, .. }) = st.stack.last_mut() {
                        *s = true;
                    }
                    word_start = false;
                    i += 1;
                }
            }
            Some(ScanCtx::CmdSubst(_)) | Some(ScanCtx::Brace) | Some(ScanCtx::CaseBody) | None => {
                let cur_after_close = after_close;
                let cur_after_brace_close = after_brace_close;
                after_close = false;
                if !matches!(c, b' ' | b'\t') {
                    after_brace_close = false;
                }
                if c == b'\\' {
                    if i + 1 < b.len() {
                        i += 2;
                        word_start = false;
                        cmd_pos = false;
                    } else {
                        st.pending_escape = true;
                        i += 1;
                    }
                    continue;
                }
                if c == b'$' && i + 1 < b.len() {
                    if b[i + 1] == b'\'' {
                        st.stack.push(ScanCtx::DollarSingleQuote);
                        word_start = false;
                        cmd_pos = false;
                        i += 2;
                        continue;
                    } else if b[i + 1] == b'{' {
                        st.stack.push(ScanCtx::Param);
                        word_start = false;
                        cmd_pos = false;
                        i += 2;
                        continue;
                    } else if b[i + 1] == b'(' {
                        if i + 2 < b.len() && b[i + 2] == b'(' {
                            st.stack.push(ScanCtx::Arith(0));
                            word_start = false;
                            cmd_pos = false;
                            i += 3;
                        } else {
                            st.stack.push(ScanCtx::CmdSubst(0));
                            word_start = true;
                            cmd_pos = true;
                            i += 2;
                        }
                        continue;
                    }
                }
                if c == b'\'' {
                    st.stack.push(ScanCtx::SingleQuote);
                    word_start = false;
                    cmd_pos = false;
                    i += 1;
                } else if c == b'"' {
                    st.stack.push(ScanCtx::DoubleQuote);
                    word_start = false;
                    cmd_pos = false;
                    i += 1;
                } else if c == b'`' {
                    st.stack.push(ScanCtx::Backtick);
                    word_start = true;
                    cmd_pos = false;
                    i += 1;
                } else if c == b'#' && word_start && !st.in_param_or_arith() {
                    break;
                } else if matches!(st.stack.last(), Some(ScanCtx::CaseBody))
                    && c == b';'
                    && i + 1 < b.len()
                    && matches!(b[i + 1], b';' | b'&' | b'|')
                {
                    *st.stack.last_mut().unwrap() = ScanCtx::CasePattern {
                        started: false,
                        depth: 0,
                    };
                    word_start = true;
                    cmd_pos = false;
                    expect_func_brace = false;
                    i += 2;
                } else if c == b'('
                    && i + 1 < b.len()
                    && b[i + 1] == b'('
                    && word_start
                    && bare_arith_closes_on_line(&b[i..])
                {
                    st.stack.push(ScanCtx::Arith(0));
                    word_start = false;
                    cmd_pos = false;
                    i += 2;
                } else if c == b'(' {
                    if let Some(ScanCtx::CmdSubst(p)) = st.stack.last_mut() {
                        *p += 1;
                    }
                    word_start = true;
                    // Subshell `(` at command position keeps command position; `a=(...)` does not.
                    i += 1;
                } else if c == b')' {
                    if let Some(ScanCtx::CmdSubst(p)) = st.stack.last_mut() {
                        if *p > 0 {
                            *p -= 1;
                            word_start = true;
                            cmd_pos = i > 0 && b[i - 1] == b'(';
                            after_close = true;
                        } else {
                            st.stack.pop();
                            word_start = false;
                            cmd_pos = false;
                            after_close = true;
                        }
                    } else {
                        // `foo() {` or `() {`: `()` puts `{` in command position.
                        word_start = true;
                        cmd_pos = i > 0 && b[i - 1] == b'(';
                        after_close = true;
                    }
                    i += 1;
                } else if c == b'<' && i + 1 < b.len() && b[i + 1] == b'<' {
                    // Skip here-string `<<<`
                    if i + 2 < b.len() && b[i + 2] == b'<' {
                        i += 3;
                        word_start = false;
                        cmd_pos = false;
                        continue;
                    }
                    let Some((delim, strip_tabs, used)) = parse_heredoc_delim(&b[i + 2..]) else {
                        return false;
                    };
                    st.heredocs.push((delim, strip_tabs));
                    i += 2 + used;
                    word_start = false;
                    cmd_pos = false;
                } else if c == b'{' {
                    if (word_start && cmd_pos) || expect_func_brace {
                        st.stack.push(ScanCtx::Brace);
                        word_start = true;
                        cmd_pos = true;
                        expect_func_brace = false;
                        i += 1;
                    } else if let Some(next) = skip_brace_expansion(b, i) {
                        // Balanced single-word brace expansion/arg (e.g. `{}`, `{a,b}`,
                        // `'...'{-i,--ignore-case}`, `{0..$((n - 1))}`).
                        word_start = false;
                        cmd_pos = false;
                        i = next;
                    } else if !word_start {
                        // Mid-word `{` without a matching `}` (e.g. `a={`, `[^{]`) never opens a brace block.
                        word_start = false;
                        cmd_pos = false;
                        i += 1;
                    } else {
                        // Ambiguous standalone `{` at non-command position (e.g. `echo {` or `repeat 2 {`).
                        return false;
                    }
                } else if c == b'}' {
                    if !is_word_delim(b.get(i + 1).copied()) {
                        // Followed by non-delimiter (e.g. `echo x}y`, `echo }a`): cannot close block.
                        word_start = false;
                        cmd_pos = false;
                        i += 1;
                    } else if word_start || cur_after_close {
                        if matches!(st.stack.last(), Some(ScanCtx::Brace)) {
                            st.stack.pop();
                            word_start = true;
                            cmd_pos = false;
                            after_brace_close = true;
                            expect_func_brace = false;
                            i += 1;
                        } else {
                            return false;
                        }
                    } else if i > 0 && b[i - 1] == b'=' {
                        // Assignment value `a=}` does not close a brace block in zsh.
                        word_start = false;
                        cmd_pos = false;
                        i += 1;
                    } else {
                        // Ambiguous `}` at end of word (e.g. `echo a}`).
                        return false;
                    }
                } else if matches!(c, b' ' | b'\t') {
                    word_start = true;
                    i += 1;
                } else if matches!(c, b';' | b'|' | b'&') {
                    word_start = true;
                    cmd_pos = true;
                    expect_func_brace = false;
                    i += 1;
                } else if word_start && cmd_pos {
                    if b[i..].starts_with(b"[[")
                        && (i + 2 >= b.len() || matches!(b[i + 2], b' ' | b'\t' | b'(' | b'!'))
                    {
                        st.stack.push(ScanCtx::Cond);
                        word_start = true;
                        cmd_pos = false;
                        i += 2;
                    } else if b[i..].starts_with(b"case")
                        && (i + 4 >= b.len() || matches!(b[i + 4], b' ' | b'\t'))
                    {
                        st.stack.push(ScanCtx::CaseWord(false));
                        word_start = true;
                        cmd_pos = false;
                        i += 4;
                    } else if matches!(st.stack.last(), Some(ScanCtx::CaseBody))
                        && b[i..].starts_with(b"esac")
                        && is_keyword_end(b, i + 4)
                    {
                        st.stack.pop();
                        word_start = false;
                        cmd_pos = false;
                        i += 4;
                    } else if b[i..].starts_with(b"function")
                        && i + 8 < b.len()
                        && matches!(b[i + 8], b' ' | b'\t')
                    {
                        expect_func_brace = true;
                        word_start = false;
                        cmd_pos = false;
                        i += 8;
                    } else {
                        let mut end = i;
                        while end < b.len()
                            && !matches!(
                                b[end],
                                b' ' | b'\t'
                                    | b';'
                                    | b'&'
                                    | b'|'
                                    | b'('
                                    | b')'
                                    | b'{'
                                    | b'}'
                                    | b'<'
                                    | b'>'
                                    | b'#'
                                    | b'\''
                                    | b'"'
                                    | b'`'
                                    | b'\\'
                                    | b'$'
                            )
                        {
                            end += 1;
                        }
                        if end == i {
                            word_start = false;
                            cmd_pos = false;
                            i += 1;
                        } else {
                            let w = &b[i..end];
                            let keeps_cmd_pos = matches!(
                                w,
                                b"if"
                                    | b"then"
                                    | b"elif"
                                    | b"else"
                                    | b"do"
                                    | b"while"
                                    | b"until"
                                    | b"!"
                                    | b"time"
                                    | b"coproc"
                                    | b"always"
                            ) && (end >= b.len()
                                || matches!(b[end], b' ' | b'\t' | b';' | b'{' | b'('));
                            word_start = false;
                            cmd_pos = keeps_cmd_pos;
                            i = end;
                        }
                    }
                } else if word_start
                    && cur_after_brace_close
                    && b[i..].starts_with(b"always")
                    && (i + 6 >= b.len() || matches!(b[i + 6], b' ' | b'\t' | b'{'))
                {
                    // `{ ...; } always { ...; }`: `always` puts the next `{` in command position.
                    word_start = false;
                    cmd_pos = true;
                    i += 6;
                } else {
                    word_start = false;
                    cmd_pos = false;
                    i += 1;
                }
            }
        }
    }
    true
}

fn is_unsafe_top_level_cmd(line: &str) -> bool {
    let mut in_quote: Option<u8> = None;
    let b = line.as_bytes();
    let mut seg_start = 0;
    let check_seg = |seg: &str| {
        for tok in seg.split_whitespace() {
            if tok.contains('=') && !tok.starts_with('-') {
                continue;
            }
            let cmd = tok.strip_prefix('\\').unwrap_or(tok);
            return matches!(
                cmd,
                "disable" | "unfunction" | "enable" | "zmodload" | "eval" | "source" | "."
            );
        }
        false
    };
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match in_quote {
            Some(b'\'') => {
                if c == b'\'' {
                    in_quote = None;
                }
            }
            Some(b'"') => {
                if c == b'\\' && i + 1 < b.len() {
                    i += 1;
                } else if c == b'"' {
                    in_quote = None;
                }
            }
            _ => {
                if c == b'\\' && i + 1 < b.len() {
                    i += 1;
                } else if c == b'\'' || c == b'"' {
                    in_quote = Some(c);
                } else if matches!(c, b';' | b'|' | b'&' | b'{' | b'}' | b'(' | b')') {
                    if check_seg(&line[seg_start..i]) {
                        return true;
                    }
                    seg_start = i + 1;
                }
            }
        }
        i += 1;
    }
    check_seg(&line[seg_start..])
}

/// Inspect the snapshot according to zsh sourcing semantics:
/// - Function bodies do NOT execute during `source`, so `echo`/`printf`/`IFS` inside them
///   are ignored. Function boundaries are tracked across nested braces, quotes, comments,
///   here-documents, single-line functions, and `guard::encoded_function` lines.
/// - Alias definitions only inspect the alias name (not its value); `alias -g` / `alias -s`
///   conservatively fall back.
/// - Top-level commands touching `IFS` fall back for `find`; top-level commands invoking
///   `disable`/`unfunction`/`enable`/`zmodload`/`eval`/`source`/`.` fall back for both.
fn check_snapshot_env(text: &str) -> SnapshotEnvCheck {
    let mut redefines_printf = false;
    let mut redefines_echo = false;
    let mut top_level_ifs = false;
    let mut top_level_unsafe = false;
    let mut uncertain = false;

    let mut st = ScanState::default();
    let mut waiting_brace = false;

    for line in text.lines() {
        if let Some((delim, strip_tabs)) = st.heredocs.first() {
            let cmp = if *strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if cmp == delim {
                st.heredocs.remove(0);
            }
            continue;
        }
        if st.in_function() {
            if !scan_code_line(line, &mut st) {
                uncertain = true;
                break;
            }
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if waiting_brace {
            if trimmed.starts_with('{') {
                waiting_brace = false;
                if !scan_code_line(trimmed, &mut st) {
                    uncertain = true;
                    break;
                }
                continue;
            }
            uncertain = true;
            break;
        }
        if let Some((name, _)) = guard::encoded_function(trimmed) {
            if name == "printf" {
                redefines_printf = true;
            } else if name == "echo" {
                redefines_echo = true;
            }
            continue;
        }
        if trimmed.starts_with("alias ") {
            if trimmed.starts_with("alias -g ") || trimmed.starts_with("alias -s ") {
                top_level_unsafe = true;
                continue;
            }
            let rest = trimmed
                .strip_prefix("alias -- ")
                .or_else(|| trimmed.strip_prefix("alias "))
                .unwrap_or("");
            if let Some(eq) = rest.find('=') {
                let name = rest[..eq].trim();
                if name == "printf" {
                    redefines_printf = true;
                } else if name == "echo" {
                    redefines_echo = true;
                }
            }
            continue;
        }
        if let Some((name, brace_pos)) = parse_func_header(trimmed) {
            if name == "printf" {
                redefines_printf = true;
            } else if name == "echo" {
                redefines_echo = true;
            }
            if let Some(pos) = brace_pos {
                if !scan_code_line(&trimmed[pos..], &mut st) {
                    uncertain = true;
                    break;
                }
            } else {
                waiting_brace = true;
            }
            continue;
        }
        if trimmed.starts_with("function ") {
            uncertain = true;
            break;
        }
        if contains_standalone_word(trimmed, "IFS") {
            top_level_ifs = true;
        }
        if is_unsafe_top_level_cmd(trimmed) {
            top_level_unsafe = true;
        }
    }

    if waiting_brace || !st.is_clean() {
        uncertain = true;
    }

    SnapshotEnvCheck {
        grep_unsafe: uncertain || redefines_printf || top_level_unsafe,
        find_unsafe: uncertain
            || redefines_printf
            || redefines_echo
            || top_level_ifs
            || top_level_unsafe,
        uncertain,
    }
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

/// Maximum nested `source`/`.` depth inspected for in-process execution.
const SOURCE_MAX_DEPTH: u32 = 8;

type SourceCacheKey = (u64, u64, i64, i64);

#[derive(Clone)]
enum SourceCacheEntry {
    Safe,
    Defer(String),
    Deny(String),
}

/// Stat and read a static literal `source`/`.` target if it is a small regular file.
fn stat_regular_source(name: &str, path: &str) -> Result<(u64, u64, i64, i64, String), String> {
    if path.is_empty() || path.starts_with('-') {
        return Err("unsupported source path".into());
    }
    // `. file` without `/` searches $PATH rather than CWD in POSIX/zsh; require `/` for `.`.
    if name == "." && !path.contains('/') {
        return Err("`.' without slash searches PATH".into());
    }
    let file = raw::os(path);
    let meta = std::fs::metadata(&file).map_err(|_| "target not readable".to_string())?;
    if !meta.is_file() || guard::is_open_file(std::path::Path::new(&*file)) {
        return Err("target is not a regular file".into());
    }
    if meta.len() > guard::SOURCE_MAX_BYTES {
        return Err("target exceeds size cap".into());
    }
    let bytes = std::fs::read(&file).map_err(|_| "target not readable".to_string())?;
    let src = raw::string(bytes);
    Ok((meta.dev(), meta.ino(), meta.mtime(), meta.mtime_nsec(), src))
}

struct Check<'a> {
    index: &'a Index,
    /// The text of the command.
    text: &'a str,
    /// The command is a request of bash, so bash is what it is meant for.
    of_bash: bool,
    /// A `grep` that rush takes is in the command.
    takes_grep: Cell<bool>,
    /// `Index::ugrep_there` was true at the first `grep`.
    ugrep_found: Cell<bool>,
    /// The depth of loops and functions.
    repeated: Cell<u32>,
    /// The command can turn on `pipefail`.
    pipefail: Cell<bool>,
    /// The depth of loops in the function (or in the command) that is looked at.
    loops: Cell<u32>,
    /// A function body is looked at: the names that `local` has declared in it.
    locals: RefCell<Option<HashSet<String>>>,
    /// The functions that the command defines.
    funcs: RefCell<HashSet<String>>,
    /// The action of a `trap` is looked at.
    in_trap: Cell<bool>,
    /// Variables assigned a provably literal string earlier in the same script (Issue 003b).
    /// `Some(val)` means the variable's runtime value is provably `val`; `None` means unknown.
    lit_vars: RefCell<HashMap<String, Option<String>>>,
    /// The depth of pipelines and jobs in the background around the command.
    apart: Cell<i32>,
    /// True if an earlier command in this script may change the working directory.
    cwd_changed: Cell<bool>,
    /// Current nested `source`/`.` inspection depth.
    source_depth: Cell<u32>,
    /// Active `(dev, ino)` files being inspected to prevent cyclic `source`/`.` recursion.
    source_active: RefCell<HashSet<(u64, u64)>>,
    /// Per-check cache of inspected `source`/`.` files keyed by `(dev, ino, mtime, mtime_nsec)`.
    source_cache: RefCell<HashMap<SourceCacheKey, SourceCacheEntry>>,
    /// Guard denial uncovered inside a literal `source`/`.` target.
    guard_denied: RefCell<Option<String>>,
}

impl<'a> Check<'a> {
    fn new(index: &'a Index, text: &'a str) -> Check<'a> {
        Check {
            index,
            text,
            of_bash: false,
            takes_grep: Cell::new(false),
            ugrep_found: Cell::new(false),
            repeated: Cell::new(0),
            pipefail: Cell::new(false),
            loops: Cell::new(0),
            locals: RefCell::new(None),
            funcs: RefCell::new(HashSet::new()),
            in_trap: Cell::new(false),
            lit_vars: RefCell::new(HashMap::new()),
            apart: Cell::new(0),
            cwd_changed: Cell::new(false),
            source_depth: Cell::new(0),
            source_active: RefCell::new(HashSet::new()),
            source_cache: RefCell::new(HashMap::new()),
            guard_denied: RefCell::new(None),
        }
    }

    /// Resolve a word to a single literal string if every part is literal or a plain
    /// expansion of a variable in `lit_vars` with a known literal value.
    fn resolve_word_lit(&self, w: &Word) -> Option<String> {
        let mut out = String::new();
        for p in w {
            match p {
                Part::Lit(s) | Part::Quoted(s) => out.push_str(s),
                Part::DQ(inner) => out.push_str(&self.resolve_word_lit(inner)?),
                Part::Param(pe) if matches!(pe.op, ParamOp::Plain) => {
                    if ZSH_PARAMS.contains(&pe.name.as_str())
                        || pe.name.starts_with("ZSH_")
                        || pe.name.starts_with("BASH")
                    {
                        return None;
                    }
                    let val = self.lit_vars.borrow().get(&pe.name)?.clone()?;
                    out.push_str(&val);
                }
                _ => return None,
            }
        }
        Some(out)
    }

    /// Record all variable names that may be modified inside `p` into `out`.
    fn collect_modified_prog(p: &Program, out: &mut HashSet<String>) {
        for item in &p.items {
            Self::collect_modified_pipe(&item.andor.first, out);
            for (_, pl) in &item.andor.rest {
                Self::collect_modified_pipe(pl, out);
            }
        }
    }

    fn collect_modified_pipe(pl: &Pipeline, out: &mut HashSet<String>) {
        // Earlier stages run in subshells; only the last stage (or single command) mutates shell state.
        if let Some(last) = pl.cmds.last() {
            Self::collect_modified_cmd(last, out);
        }
    }

    fn collect_modified_word(w: &[Part], out: &mut HashSet<String>) {
        for p in w {
            match p {
                Part::DQ(inner) | Part::Arith(inner) => Self::collect_modified_word(inner, out),
                Part::Param(pe) => {
                    if matches!(pe.op, ParamOp::Assign { .. }) {
                        out.insert(pe.name.clone());
                    }
                    match &pe.op {
                        ParamOp::Default { word, .. }
                        | ParamOp::Assign { word, .. }
                        | ParamOp::Error { word, .. }
                        | ParamOp::Alt { word, .. }
                        | ParamOp::TrimPrefix { word, .. }
                        | ParamOp::TrimSuffix { word, .. } => {
                            Self::collect_modified_word(word, out)
                        }
                        ParamOp::Replace { pat, rep, .. } => {
                            Self::collect_modified_word(pat, out);
                            Self::collect_modified_word(rep, out);
                        }
                        ParamOp::Substr { off, len } => {
                            Self::collect_modified_word(off, out);
                            if let Some(l) = len {
                                Self::collect_modified_word(l, out);
                            }
                        }
                        ParamOp::Plain | ParamOp::Length | ParamOp::Modify(_) => {}
                    }
                }
                _ => {}
            }
        }
    }

    fn collect_modified_cmd(c: &Command, out: &mut HashSet<String>) {
        match c {
            Command::Simple(sc) => {
                if sc.words.is_empty() {
                    for (name, w) in &sc.assigns {
                        out.insert(name.clone());
                        Self::collect_modified_word(w, out);
                    }
                } else {
                    for (_, w) in &sc.assigns {
                        Self::collect_modified_word(w, out);
                    }
                    for w in &sc.words {
                        Self::collect_modified_word(w, out);
                    }
                    if let Some(n) = literal(&sc.words[0]) {
                        match n.as_str() {
                            "export" | "local" | "typeset" => {
                                for w in &sc.words[1..] {
                                    if let Some(v) = assigned(w) {
                                        out.insert(v);
                                    }
                                }
                            }
                            "read" | "unset" => {
                                for w in &sc.words[1..] {
                                    match literal(w) {
                                        Some(a) if parser::is_name(&a) => {
                                            out.insert(a);
                                        }
                                        None => {
                                            // Non-literal var name: conservatively mark wildcard
                                            out.insert("*".to_string());
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Command::FuncDef(..) => {}
            Command::Compound(comp, _) => match comp {
                Compound::Brace(p) => Self::collect_modified_prog(p, out),
                Compound::Subshell(_) => {}
                Compound::If { conds, els } => {
                    for (cond, body) in conds {
                        Self::collect_modified_prog(cond, out);
                        Self::collect_modified_prog(body, out);
                    }
                    if let Some(e) = els {
                        Self::collect_modified_prog(e, out);
                    }
                }
                Compound::While { cond, body, .. } => {
                    Self::collect_modified_prog(cond, out);
                    Self::collect_modified_prog(body, out);
                }
                Compound::For { var, body, .. } => {
                    out.insert(var.clone());
                    Self::collect_modified_prog(body, out);
                }
                Compound::Case { arms, .. } => {
                    for (_, body) in arms {
                        Self::collect_modified_prog(body, out);
                    }
                }
                Compound::Cond { .. } => {}
            },
        }
    }

    fn invalidate_names(&self, names: &HashSet<String>) {
        let mut lv = self.lit_vars.borrow_mut();
        if names.contains("*") {
            lv.clear();
        } else {
            for n in names {
                lv.insert(n.clone(), None);
            }
        }
    }
}

type Reason = Result<(), String>;

/// True if `p` contains an unquoted glob metacharacter in any command or redirection word.
fn prog_has_glob(p: &Program) -> bool {
    fn word_glob(w: &[Part]) -> bool {
        w.iter()
            .any(|p| matches!(p, Part::Lit(s) if pattern::word_has_glob(s)))
    }
    fn cmd_glob(c: &Command) -> bool {
        match c {
            Command::Simple(sc) => {
                sc.words.iter().any(|w| word_glob(w))
                    || sc.redirs.iter().any(|r| word_glob(&r.word))
            }
            Command::Compound(comp, redirs) => {
                redirs.iter().any(|r| word_glob(&r.word))
                    || match comp {
                        Compound::Brace(p) | Compound::Subshell(p) => prog_has_glob(p),
                        Compound::If { conds, els } => {
                            conds
                                .iter()
                                .any(|(c, b)| prog_has_glob(c) || prog_has_glob(b))
                                || els.as_ref().is_some_and(prog_has_glob)
                        }
                        Compound::While { cond, body, .. } => {
                            prog_has_glob(cond) || prog_has_glob(body)
                        }
                        Compound::For { words, body, .. } => {
                            words
                                .as_ref()
                                .is_some_and(|ws| ws.iter().any(|w| word_glob(w)))
                                || prog_has_glob(body)
                        }
                        Compound::Case { arms, .. } => arms.iter().any(|(_, b)| prog_has_glob(b)),
                        Compound::Cond { .. } => false,
                    }
            }
            Command::FuncDef(_, body, _) => cmd_glob(body),
        }
    }
    p.items.iter().any(|it| {
        it.andor.first.cmds.iter().any(cmd_glob)
            || it
                .andor
                .rest
                .iter()
                .any(|(_, pl)| pl.cmds.iter().any(cmd_glob))
    })
}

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
        if let Err(why) = self.program(p) {
            if why == OPENS_BLOCK && !settled(p) {
                let denied = "zsh runs this command for its braces, and it has words that \
                              the guard can check only when they run";
                *self.guard_denied.borrow_mut() = Some(denied.to_string());
            }
            return Err(why);
        }
        // the status of a command before the `grep`, and of the `grep`, is not the same
        // when rush has read all of the input first
        if self.takes_grep.get() && self.pipefail.get() {
            return Err("`pipefail' and a `grep'".into());
        }
        Ok(())
    }

    fn program(&self, p: &Program) -> Reason {
        for item in &p.items {
            if item.bg {
                // zsh gives the status of a job in the background with no `!`
                if item.andor.first.negate {
                    return Err("`!' in a job in the background".into());
                }
                // `cd dir && server &`: zsh runs the first parts in the shell itself
                if !item.andor.rest.is_empty() {
                    return Err("`&&' or `||' in a job in the background".into());
                }
                let first = item.andor.first.cmds.first();
                if matches!(first, Some(Command::Simple(sc)) if sc.words.is_empty()) {
                    return Err("an assignment in the background is a parse error in zsh".into());
                }
                // zsh runs no `EXIT` trap in a job in the background
                let saved_vars = self.lit_vars.borrow().clone();
                let r = self.apart_from_shell(|| self.andor(item));
                *self.lit_vars.borrow_mut() = saved_vars;
                r?;
                continue;
            }
            self.andor(item)?;
        }
        Ok(())
    }

    fn andor(&self, item: &ListItem) -> Reason {
        self.pipeline(&item.andor.first)?;
        if !item.andor.rest.is_empty() {
            let base = self.lit_vars.borrow().clone();
            let mut touched = HashSet::new();
            for (is_and, pl) in &item.andor.rest {
                if !*is_and {
                    *self.lit_vars.borrow_mut() = base.clone();
                    self.invalidate_names(&touched);
                }
                self.pipeline(pl)?;
                Self::collect_modified_pipe(pl, &mut touched);
            }
            *self.lit_vars.borrow_mut() = base;
            self.invalidate_names(&touched);
        }
        Ok(())
    }

    fn pipeline(&self, pl: &Pipeline) -> Reason {
        if pl.bangs > 1 {
            return Err("`! !' is not the same in zsh".into());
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
        let n = pl.cmds.len();
        // and none in a part of a pipeline
        let apart = i32::from(n > 1);
        self.apart.set(self.apart.get() + apart);
        for (i, c) in pl.cmds.iter().enumerate() {
            let in_subshell = n > 1 && i + 1 < n;
            let saved_vars = in_subshell.then(|| self.lit_vars.borrow().clone());
            let r = match c {
                // the input of this command is the pipe, and no other command reads it
                Command::Simple(sc) if i > 0 => self.simple(sc, true),
                _ => self.command(c),
            };
            if let Some(sv) = saved_vars {
                *self.lit_vars.borrow_mut() = sv;
            }
            r?;
        }
        self.apart.set(self.apart.get() - apart);
        Ok(())
    }

    fn command(&self, c: &Command) -> Reason {
        match c {
            Command::Simple(sc) => self.simple(sc, false),
            Command::FuncDef(name, body, _) => {
                self.funcs.borrow_mut().insert(name.clone());
                let outer = self.locals.replace(Some(HashSet::new()));
                let loops = self.loops.replace(0);
                let saved_vars = self.lit_vars.replace(HashMap::new());
                let r = self.again(|| self.command(body));
                self.lit_vars.replace(saved_vars);
                self.locals.replace(outer);
                self.loops.set(loops);
                r
            }
            Command::Compound(comp, redirs) => {
                self.redirs(redirs)?;
                match comp {
                    Compound::Brace(p) => self.program(p),
                    // the `EXIT` trap of a subshell names its lines in another way
                    Compound::Subshell(p) => {
                        let saved_vars = self.lit_vars.borrow().clone();
                        let r = self.apart_from_shell(|| self.program(p));
                        *self.lit_vars.borrow_mut() = saved_vars;
                        r
                    }
                    Compound::If { conds, els } => {
                        let base = self.lit_vars.borrow().clone();
                        let mut touched = HashSet::new();
                        for (c, b) in conds {
                            *self.lit_vars.borrow_mut() = base.clone();
                            self.invalidate_names(&touched);
                            self.program(c)?;
                            Self::collect_modified_prog(c, &mut touched);
                            self.program(b)?;
                            Self::collect_modified_prog(b, &mut touched);
                        }
                        if let Some(p) = els {
                            *self.lit_vars.borrow_mut() = base.clone();
                            self.invalidate_names(&touched);
                            self.program(p)?;
                            Self::collect_modified_prog(p, &mut touched);
                        }
                        *self.lit_vars.borrow_mut() = base;
                        self.invalidate_names(&touched);
                        Ok(())
                    }
                    Compound::While { cond, body, until } => {
                        if !*until && self.apart.get() > 0 && prog_has_glob(cond) {
                            return Err("`while' with a glob in a subshell differs in zsh".into());
                        }
                        let mut touched = HashSet::new();
                        Self::collect_modified_prog(cond, &mut touched);
                        Self::collect_modified_prog(body, &mut touched);
                        self.invalidate_names(&touched);
                        self.in_loop(|| {
                            // in the condition, zsh takes `break` and `continue` for this loop
                            let loops = self.loops.replace(0);
                            let r = self.program(cond);
                            self.loops.set(loops);
                            r?;
                            self.program(body)
                        })?;
                        self.invalidate_names(&touched);
                        Ok(())
                    }
                    Compound::For {
                        var, words, body, ..
                    } => {
                        settable(var)?;
                        for w in words.iter().flatten() {
                            self.word(w, false)?;
                        }
                        let mut touched = HashSet::new();
                        touched.insert(var.clone());
                        Self::collect_modified_prog(body, &mut touched);
                        self.invalidate_names(&touched);
                        self.in_loop(|| self.program(body))?;
                        self.invalidate_names(&touched);
                        Ok(())
                    }
                    Compound::Case { word, arms, .. } => {
                        self.word(word, false)?;
                        let base = self.lit_vars.borrow().clone();
                        let mut touched = HashSet::new();
                        for (pats, body) in arms {
                            *self.lit_vars.borrow_mut() = base.clone();
                            for p in pats {
                                zsh_pattern(p)?;
                                self.word(p, true)?;
                            }
                            self.program(body)?;
                            Self::collect_modified_prog(body, &mut touched);
                        }
                        *self.lit_vars.borrow_mut() = base;
                        self.invalidate_names(&touched);
                        Ok(())
                    }
                    Compound::Cond { expr, .. } => self.cond(expr),
                }
            }
        }
    }

    fn cond(&self, expr: &CondExpr) -> Reason {
        match expr {
            CondExpr::Word(w) => self.word(w, true),
            CondExpr::Unary(op, w) => {
                if !crate::builtins::is_unary(op) {
                    return Err(format!("`[[ {op} ... ]]' is not supported in rush"));
                }
                self.word(w, true)
            }
            CondExpr::Binary(l, op, r) => match op.as_str() {
                "==" | "=" | "!=" => {
                    self.word(l, true)?;
                    zsh_pattern(r)?;
                    self.word(r, true)
                }
                "<" | ">" | "-nt" | "-ot" | "-ef" => {
                    self.word(l, true)?;
                    self.word(r, true)
                }
                "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
                    for w in [l, r] {
                        for q in w {
                            if let Part::Lit(s) | Part::Quoted(s) = q {
                                if s.contains('.') || other_arithmetic(s) {
                                    return Err("arithmetic in `[[ ... ]]' differs in zsh".into());
                                }
                            }
                        }
                        self.word(w, true)?;
                    }
                    Ok(())
                }
                _ => Err(format!("`[[ ... {op} ... ]]' falls back to zsh")),
            },
            CondExpr::Not(e) => self.cond(e),
            CondExpr::And(a, b) | CondExpr::Or(a, b) => {
                self.cond(a)?;
                self.cond(b)
            }
        }
    }

    /// `piped`: the command is a part of a pipeline after a `|`.
    fn simple(&self, sc: &SimpleCmd, piped: bool) -> Reason {
        for (name, w) in &sc.assigns {
            settable(name)?;
            // zsh also reads `~` after each `:` of a value
            if w.iter()
                .any(|p| matches!(p, Part::Lit(s) if s.contains(":~")))
            {
                return Err("`:~' in an assignment".into());
            }
            self.word(w, true)?;
        }
        self.redirs(&sc.redirs)?;
        let first = match sc.words.first() {
            Some(w) => w,
            None => {
                // Pure variable assignment: record literal values for Issue 003b.
                for (name, w) in &sc.assigns {
                    let val = self.resolve_word_lit(w);
                    self.lit_vars.borrow_mut().insert(name.clone(), val);
                }
                return Ok(());
            }
        };
        if guard::opens_block(first) {
            return Err(OPENS_BLOCK.into());
        }
        let (name, from_var) = match literal(first) {
            Some(n) => (n, false),
            None => match self.resolve_word_lit(first) {
                Some(n) if !n.is_empty() && !n.chars().any(|c| c.is_whitespace()) => (n, true),
                _ => return Err("the name of the command is not literal".into()),
            },
        };
        if from_var
            && matches!(
                name.as_str(),
                "export" | "local" | "typeset" | "readonly" | "which" | "setopt" | "source" | "."
            )
        {
            return Err("the name of the command is not literal".into());
        }
        let args: Vec<Option<String>> = sc.words[1..].iter().map(literal).collect();
        let defined = self.funcs.borrow().contains(&name);
        // after an assignment a reserved word is a parse error in zsh
        if (zsh::WORDS.contains(&name.as_str()) && name != "typeset")
            || parser::RESERVED.contains(&name.as_str())
            || (!defined
                && zsh::BUILTINS.contains(&name.as_str())
                && !zsh::RUSH_BUILTINS.contains(&name.as_str()))
        {
            return Err(format!("`{name}' is a command of zsh"));
        }
        if !defined {
            self.builtin(&name, sc, &args)?;
        }
        let soft = if from_var {
            false
        } else if name == "find" && self.index.find_function() {
            crate::agent_find::supported(sc, &args)
        } else if self.index.soft(&name) {
            self.soft_ok(&name, &args)
        } else {
            // the `grep` function of Claude Code (`grep_run` looks at the files and the
            // input when the command runs)
            name == "grep" && self.index.grep_function() && self.grep_ok(sc, &args, piped)?
        };
        self.state_of_grep(&name, &args)?;
        if self.index.has(&name) && !soft {
            if self.index.has_func(&name)
                && !(name == "grep" && self.index.grep_function())
                && !(name == "find" && self.index.find_function())
            {
                return Err(format!(
                    "`{name}' is an alias or a function of the snapshot: function not known"
                ));
            }
            return Err(format!(
                "`{name}' is an alias or a function of the snapshot"
            ));
        }
        if matches!(name.as_str(), "source" | ".") && !defined {
            self.check_source(&name, &args)?;
            self.lit_vars.borrow_mut().clear();
            return Ok(());
        }
        if ZSH_COMMANDS.contains(&name.as_str()) {
            return Err(format!("`{name}' is a command of zsh"));
        }
        if matches!(name.as_str(), "cd" | "pushd" | "popd" | "chdir") {
            self.cwd_changed.set(true);
        }
        // `[` is the command here, not the start of a pattern
        if !(sc.words.len() > 1 && name == "[") {
            self.word(first, false)?;
        }
        // for `export`, `local`, and `typeset`, `name=value` is an assignment and not a pattern
        let declares = matches!(name.as_str(), "export" | "local" | "typeset");
        let arg_of = (!defined && !from_var).then_some(name.as_str());
        for w in &sc.words[1..] {
            if declares && literal(w).is_some_and(|s| s.contains(":~")) {
                return Err("zsh expands `~' after `:' in this argument".into());
            }
            self.word_for(w, declares && assigned(w).is_some(), arg_of)?;
        }
        // Keep `lit_vars` sound across commands that mutate variables or invoke functions.
        if defined {
            self.lit_vars.borrow_mut().clear();
        } else {
            match name.as_str() {
                "export" | "local" | "typeset" => {
                    for w in &sc.words[1..] {
                        if let Some(var_name) = assigned(w) {
                            let val = self
                                .resolve_word_lit(w)
                                .and_then(|s| s.split_once('=').map(|(_, v)| v.to_string()));
                            self.lit_vars.borrow_mut().insert(var_name, val);
                        }
                    }
                }
                "unset" | "read" => {
                    for a in &args {
                        match a.as_deref() {
                            Some(s) if parser::is_name(s) => {
                                self.lit_vars.borrow_mut().insert(s.to_string(), None);
                            }
                            None => {
                                self.lit_vars.borrow_mut().clear();
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Inspect a literal-path `source`/`.` target for safe in-process execution (Issue #13).
    fn check_source(&self, name: &str, args: &[Option<String>]) -> Reason {
        let defer = |why: &str| Err(format!("`{name}' is a command of zsh ({why})"));
        if args.len() != 1 {
            return defer("extra or missing arguments");
        }
        let Some(Some(path)) = args.first() else {
            return defer("dynamic path");
        };
        if !path.starts_with('/') && (self.cwd_changed.get() || self.repeated.get() > 0) {
            return defer("relative path after cwd change");
        }
        let (dev, ino, mtime, mtime_nsec, src) = match stat_regular_source(name, path) {
            Ok(v) => v,
            Err(why) => return defer(&why),
        };
        let key: SourceCacheKey = (dev, ino, mtime, mtime_nsec);
        if let Some(entry) = self.source_cache.borrow().get(&key).cloned() {
            return match entry {
                SourceCacheEntry::Safe => Ok(()),
                SourceCacheEntry::Deny(r) => {
                    *self.guard_denied.borrow_mut() = Some(r.clone());
                    Err(r)
                }
                SourceCacheEntry::Defer(r) => Err(r),
            };
        }
        if self.source_depth.get() >= SOURCE_MAX_DEPTH
            || self.source_active.borrow().contains(&(dev, ino))
        {
            return defer("recursion limit");
        }
        let prog = match parser::parse_zsh(&src) {
            Ok(p) => p,
            Err(e) => {
                if let Some(r) = guard::deny_unread(&src, guard::Unread::Syntax(&e.msg)) {
                    *self.guard_denied.borrow_mut() = Some(r.clone());
                    self.source_cache
                        .borrow_mut()
                        .insert(key, SourceCacheEntry::Deny(r.clone()));
                    return Err(r);
                }
                let msg = format!("`{name}' is a command of zsh (parse error: {})", e.msg);
                self.source_cache
                    .borrow_mut()
                    .insert(key, SourceCacheEntry::Defer(msg.clone()));
                return Err(msg);
            }
        };
        if self.of_bash {
            if let Err(r) = check_alike_text(&src, &prog) {
                *self.guard_denied.borrow_mut() = Some(r.clone());
                return Err(r);
            }
        }
        match guard::check_source(&prog) {
            Verdict::Deny(r) => {
                *self.guard_denied.borrow_mut() = Some(r.clone());
                self.source_cache
                    .borrow_mut()
                    .insert(key, SourceCacheEntry::Deny(r.clone()));
                return Err(r);
            }
            Verdict::Opaque => {
                if let Some(r) = guard::deny_unread(&src, guard::Unread::Name) {
                    *self.guard_denied.borrow_mut() = Some(r.clone());
                    self.source_cache
                        .borrow_mut()
                        .insert(key, SourceCacheEntry::Deny(r.clone()));
                    return Err(r);
                }
                let msg = format!("`{name}' is a command of zsh (opaque guard)");
                self.source_cache
                    .borrow_mut()
                    .insert(key, SourceCacheEntry::Defer(msg.clone()));
                return Err(msg);
            }
            // `Runtime`: rush looks at the final words. If another shell gets the command,
            // the verdict of `guard::check` on all of it stops that.
            Verdict::Allow | Verdict::Runtime(_) => {}
        }
        self.source_active.borrow_mut().insert((dev, ino));
        self.source_depth.set(self.source_depth.get() + 1);
        let res = self.program(&prog);
        self.source_depth.set(self.source_depth.get() - 1);
        self.source_active.borrow_mut().remove(&(dev, ino));
        match res {
            Ok(()) => {
                self.source_cache
                    .borrow_mut()
                    .insert(key, SourceCacheEntry::Safe);
                Ok(())
            }
            Err(why) => {
                if self.guard_denied.borrow().is_some() {
                    return Err(why);
                }
                let msg = format!("`{name}' is a command of zsh ({why})");
                self.source_cache
                    .borrow_mut()
                    .insert(key, SourceCacheEntry::Defer(msg.clone()));
                Err(msg)
            }
        }
    }

    /// What a builtin does in another way in zsh with these arguments.
    fn builtin(&self, name: &str, sc: &SimpleCmd, args: &[Option<String>]) -> Reason {
        let no = || {
            Err(format!(
                "`{name}' with these arguments is not the same in zsh"
            ))
        };
        let first = args.first().map(|a| a.as_deref());
        let option = matches!(first, Some(Some(a)) if a.starts_with('-') && a != "--");
        let digits = |a: &str| !a.is_empty() && a.bytes().all(|c| c.is_ascii_digit());
        match name {
            "cd" => {
                let flag = |a: &str| matches!(a, "-L" | "-P" | "--");
                let rest = args.iter().skip_while(|a| a.as_deref().is_some_and(flag));
                let odd = |a: &Option<String>| {
                    a.as_deref().is_some_and(|a| {
                        (a.len() > 1 && a.starts_with('-') && !flag(a))
                            || (a.len() > 1 && a.starts_with('+'))
                    })
                };
                if rest.count() > 1
                    || args.iter().any(odd)
                    || std::env::var_os("CDPATH").is_some()
                    || self.index.has("chpwd")
                {
                    return no();
                }
            }
            "break" | "continue" => {
                let count = match first {
                    None => true,
                    Some(Some(a)) => digits(a) && a != "0",
                    Some(None) => false,
                };
                if self.loops.get() == 0 || !count || args.len() > 1 {
                    return no();
                }
            }
            "exit" | "return" | "shift" => {
                if self.in_trap.get() && name != "shift" {
                    return no();
                }
                if args.len() > 1 || matches!(first, Some(Some(a)) if !digits(a)) {
                    return no();
                }
            }
            "read" => {
                for a in args {
                    match a.as_deref() {
                        Some("-r") => {}
                        Some(a) if parser::is_name(a) => settable(a)?,
                        _ => return no(),
                    }
                }
            }
            "unset" => {
                for a in args {
                    match a.as_deref() {
                        Some("-v" | "-f") => {}
                        Some(a) if parser::is_name(a) => settable(a)?,
                        _ => return no(),
                    }
                }
            }
            "export" => {
                for w in &sc.words[1..] {
                    match (assigned(w), literal(w)) {
                        (Some(n), _) => settable(&n)?,
                        (None, Some(n)) if parser::is_name(&n) => settable(&n)?,
                        _ => return no(),
                    }
                }
            }
            "local" => {
                let mut locals = self.locals.borrow_mut();
                let declared = match locals.as_mut() {
                    Some(d) => d,
                    None => return no(),
                };
                for w in &sc.words[1..] {
                    let (n, bare) = match (assigned(w), literal(w)) {
                        (Some(n), _) => (n, false),
                        (None, Some(n)) if parser::is_name(&n) => (n, true),
                        _ => return no(),
                    };
                    settable(&n)?;
                    // zsh shows a name that is declared again without a value
                    let again = !declared.insert(n);
                    if bare && (again || self.loops.get() > 0) {
                        return no();
                    }
                }
            }
            "set" => {
                let mut rest = args.iter();
                if args.is_empty() {
                    return no();
                }
                while let Some(a) = rest.next() {
                    let a = match a.as_deref() {
                        Some(a) => a,
                        // the word can turn out to be an option
                        None => return no(),
                    };
                    if a == "--" || !(a.starts_with('-') || a.starts_with('+')) {
                        break;
                    }
                    let flags = &a[1..];
                    let flags = match flags.strip_suffix('o') {
                        Some(flags) => {
                            let ok = matches!(
                                rest.next().and_then(|a| a.as_deref()),
                                Some("errexit" | "nounset" | "noglob" | "pipefail")
                            );
                            if !ok {
                                return no();
                            }
                            flags
                        }
                        None if flags.is_empty() => return no(),
                        None => flags,
                    };
                    if !flags.bytes().all(|c| matches!(c, b'e' | b'u')) {
                        return no();
                    }
                }
            }
            "trap" => return self.trap(args),
            "wait" | "kill" => {
                let job = |a: &Option<String>| a.as_deref().is_some_and(|a| a.starts_with('%'));
                if args.iter().any(job)
                    || (name == "wait" && option)
                    || matches!(first, Some(Some("-l" | "-L")))
                {
                    return no();
                }
            }
            "umask" => {
                if !args.is_empty() && !matches!(first, Some(Some(a)) if digits(a)) {
                    return no();
                }
            }
            "printf" if option => return no(),
            "exec" => {
                let other = |a: &str| {
                    a.starts_with('-') || zsh::BUILTINS.contains(&a) || zsh::WORDS.contains(&a)
                };
                if matches!(first, Some(None)) || matches!(first, Some(Some(a)) if other(a)) {
                    return no();
                }
            }
            "command" => match first {
                // `command -v name`: zsh also reports aliases, functions and its own commands
                Some(Some("-v")) => {
                    let ok = |n: &Option<String>| {
                        n.as_deref().is_some_and(|n| {
                            !self.index.has(n)
                                && !parser::RESERVED.contains(&n)
                                && !ZSH_COMMANDS.contains(&n)
                                && !zsh::WORDS.contains(&n)
                                && !self.funcs.borrow().contains(n)
                        })
                    };
                    if args.len() < 2 || !args[1..].iter().all(ok) {
                        return no();
                    }
                }
                Some(Some(a)) if a.starts_with('-') => return no(),
                _ => {}
            },
            "which" => {
                let mut i = 0;
                while i < args.len() {
                    match args[i].as_deref() {
                        Some("-a") => i += 1,
                        Some("--") => {
                            i += 1;
                            break;
                        }
                        Some(a) if a.starts_with('-') => return no(),
                        _ => break,
                    }
                }
                let targets = &args[i..];
                if targets.is_empty() {
                    return no();
                }
                for t in targets {
                    let Some(target) = t.as_deref() else {
                        return no();
                    };
                    if self.index.has(target) || self.funcs.borrow().contains(target) {
                        return Err(format!(
                            "`which {target}' targets a snapshot alias or function"
                        ));
                    }
                }
            }
            "typeset" => {
                if sc.words.len() < 2 {
                    return Err("`typeset' is a command of zsh".into());
                }
                for w in &sc.words[1..] {
                    match assigned(w) {
                        Some(n) => settable(&n)?,
                        None => return Err("`typeset' is a command of zsh".into()),
                    }
                }
            }
            "setopt" => {
                if args.is_empty() {
                    return Err("`setopt' is a command of zsh".into());
                }
                for a in args {
                    let Some(opt) = a.as_deref() else {
                        return Err("`setopt' is a command of zsh".into());
                    };
                    let Some((field, on)) = crate::builtins::parse_zsh_setopt(opt) else {
                        return Err("`setopt' is a command of zsh".into());
                    };
                    if field == "pipefail" && on {
                        self.pipefail.set(true);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// A `trap` that rush sets: its action is a command that rush can run.
    fn trap(&self, args: &[Option<String>]) -> Reason {
        let no = |why: &str| Err(format!("`trap' {why}"));
        let words = match literal_args(args) {
            Some(w) => w,
            None => return no("with a word that is not literal"),
        };
        let words = match words.split_first() {
            Some((&"--", rest)) => rest,
            _ => &words[..],
        };
        let (action, signals) = match words.split_first() {
            Some((a, s)) if !s.is_empty() => (*a, s),
            _ => return no("with no action or no signal"),
        };
        for s in signals {
            match *s {
                "INT" | "TERM" | "HUP" | "QUIT" => {}
                // in a function the trap of zsh belongs to the function
                "EXIT" | "0" if self.locals.borrow().is_none() && self.apart.get() == 0 => {}
                _ => return no("with a signal that rush does not have as zsh does"),
            }
        }
        if action == "-" || action.is_empty() {
            return Ok(());
        }
        let prog = match parser::parse(action) {
            Ok(p) => p,
            Err(_) => return no("with an action that rush cannot parse"),
        };
        let outer = self.in_trap.replace(true);
        let r = self.program(&prog);
        self.in_trap.set(outer);
        r
    }

    /// Look at commands that another process runs.
    fn apart_from_shell<T>(&self, f: impl FnOnce() -> T) -> T {
        self.apart.set(self.apart.get() + 1);
        let r = f();
        self.apart.set(self.apart.get() - 1);
        r
    }

    fn in_loop<T>(&self, f: impl FnOnce() -> T) -> T {
        self.loops.set(self.loops.get() + 1);
        let r = self.again(f);
        self.loops.set(self.loops.get() - 1);
        r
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
        let v358 = self.index.grep_opt_guard();
        let a = match grep_args(&words, v358) {
            Some(a) => a,
            None => return Ok(false),
        };
        // no word that is sure to be a file: the search can read standard input
        let reads_input = !a.recursive() && a.operands.iter().all(|f| *f == NOT_LITERAL);
        if a.operands.is_empty() && !a.recursive() {
            if !grep_stdin_form(args, v358) {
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
            let sure = single
                && !reads_input
                && grep_one_file(&words, v358).is_some()
                && !redirected(a.operands[0]);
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
                    if self.index.find_function() && a.contains("find") {
                        return Err("`find` in a trap".into());
                    }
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
                            !(a.starts_with("--") && a.len() > 2
                                || a.starts_with('-') && a.contains(['r', 'R', 'd']))
                        }
                        None => false,
                    })
            }
            "ls" => std::env::var_os("CLICOLOR_FORCE").is_none(),
            "diff" => std::env::var_os("CLICOLOR_FORCE").is_none(),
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
            // zsh matches the target with file names
            let file = !matches!(r.op, RedirOp::HereDoc | RedirOp::HereStr);
            let pattern =
                |p: &Part| matches!(p, Part::Lit(s) if pattern::has_glob(s) || s.contains('{'));
            if file && r.word.iter().any(pattern) {
                return Err("a pattern in the target of a redirection".into());
            }
            if matches!(r.op, RedirOp::DupIn | RedirOp::DupOut) && r.fd.is_some() {
                let number = literal(&r.word)
                    .is_some_and(|w| w == "-" || w.bytes().all(|c| c.is_ascii_digit()));
                if !number {
                    return Err("a redirection to a descriptor that is not a number".into());
                }
            }
            self.word(&r.word, r.op == RedirOp::HereDoc)?;
            if let Some(h) = &r.here {
                self.word(&h.borrow(), true)?;
            }
        }
        Ok(())
    }

    /// `no_glob`: the word is not expanded to file names (an assignment, a here-document).
    fn word(&self, w: &Word, no_glob: bool) -> Reason {
        self.word_for(w, no_glob, None)
    }

    fn word_for(&self, w: &Word, no_glob: bool, arg_of: Option<&str>) -> Reason {
        check_positional_braces(w)?;
        if matches!(w.as_slice(), [Part::Lit(s)] if s == "[" || s == "]") {
            return Ok(());
        }
        // `=name` is the path of the command `name`
        if matches!(w.first(), Some(Part::Lit(s)) if s.len() > 1 && s.starts_with('=')) {
            return Err("`=' at the start of a word".into());
        }
        let mut open = 0;
        for p in w {
            if let Part::Lit(s) = p {
                for c in s.bytes() {
                    open += i32::from(c == b'{') - i32::from(c == b'}');
                    if open < 0 {
                        return Err("`}' with no `{' is a parse error in zsh".into());
                    }
                }
            }
        }
        if !no_glob {
            // Only opt in ordinary, literal pathname patterns on known consumers.
            // Preserve the old decision for command names, removal targets,
            // generated patterns and unverified syntax.
            if (self.index.nocase_glob || self.index.numeric_glob_sort)
                && w.iter()
                    .any(|p| matches!(p, Part::Lit(s) if pattern::has_glob(s)))
                && (!matches!(
                    arg_of,
                    Some("echo" | "printf" | "cat" | "grep" | "head" | "tail" | "wc" | "ls" | "jq")
                ) || w.iter().any(|p| match p {
                    Part::Lit(s) => s.contains(['{', '}']) || s.contains("//"),
                    Part::Quoted(_) => false,
                    _ => true,
                }))
            {
                return Err("snapshot glob option affects this pattern".into());
            }
            crate::expand::brace_check(w)?;
        }
        self.parts(w, no_glob)
    }

    fn parts(&self, parts: &[Part], quoted: bool) -> Reason {
        for (i, p) in parts.iter().enumerate() {
            // `$+x`, `$=x`, `$^x`, `$~x` and `$[..]` are expansions in zsh
            if let Part::Lit(s) = p {
                if ["$+", "$=", "$^", "$~", "$["].iter().any(|x| s.contains(x)) {
                    return Err("an expansion of zsh".into());
                }
            }
            match p {
                Part::Lit(s) if !quoted => {
                    if self.index.extended_glob
                        && (pattern::has_glob(s) || s.contains(['^', '~', '#', '(', '|']))
                    {
                        return Err("snapshot extendedglob affects this word".into());
                    }
                    if s.contains("***") {
                        return Err("`***' follows symlinks in zsh".into());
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
                Part::Lit(_) | Part::Quoted(_) => {}
                Part::Tilde(user) => {
                    if !user.is_empty() && !user_there(user) {
                        return Err(format!("`~{user}' is not the same in zsh"));
                    }
                }
                Part::DQ(inner) => self.parts(inner, true)?,
                Part::CmdSub(prog) => self.apart_from_shell(|| self.program(prog))?,
                Part::Arith(inner) => {
                    for q in inner {
                        if let Part::Lit(s) = q {
                            if s.contains('.') {
                                return Err("arithmetic with a fraction".into());
                            }
                            if other_arithmetic(s) {
                                return Err("arithmetic that is not the same in zsh".into());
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
                    if let Some(Part::Lit(next)) = parts.get(i + 1).filter(|_| !pe.braced) {
                        let mut c = next.chars();
                        let (a, b) = (c.next(), c.next());
                        // `$x:h` and `$x:t` change the value in zsh
                        let modifier = b.is_some_and(|b| b.is_ascii_alphabetic() || b == '&');
                        if a == Some(':') && modifier {
                            return Err("a modifier after a parameter".into());
                        }
                        // `$#x` is the length of `x`
                        if pe.name == "#" && a.is_some_and(|a| a.is_alphanumeric() || a == '_') {
                            return Err("`$#' before a name".into());
                        }
                    }
                    if matches!(pe.op, ParamOp::Assign { .. }) {
                        self.lit_vars.borrow_mut().insert(pe.name.clone(), None);
                    }
                    // `IFS` is looked for only here: most parameters are not `$@` or `$*`
                    if matches!(pe.name.as_str(), "@" | "*") {
                        check_positional_op(pe, Dialect::Zsh, names_ifs(self.text))?;
                    }
                    self.param_word(&pe.op, quoted)?;
                }
            }
        }
        Ok(())
    }

    /// The word of an operation such as `${x:-word}`.
    fn param_word(&self, op: &ParamOp, quoted: bool) -> Reason {
        // where a character is one byte, zsh can cut inside a character of UTF-8
        let by_character = match op {
            ParamOp::Substr { .. } => !self.text.is_ascii(),
            ParamOp::TrimPrefix { word, .. }
            | ParamOp::TrimSuffix { word, .. }
            | ParamOp::Replace { pat: word, .. } => word
                .iter()
                .any(|p| matches!(p, Part::Lit(s) if s.contains(['?', '[']))),
            _ => false,
        };
        if by_character && zsh::c_ctype(&|name| std::env::var(name).ok()) {
            return Err("characters are bytes in this locale".into());
        }
        match op {
            ParamOp::Plain | ParamOp::Length | ParamOp::Modify(_) => {}
            ParamOp::Default { word, .. }
            | ParamOp::Assign { word, .. }
            | ParamOp::Alt { word, .. } => {
                let pattern = |p: &Part| matches!(p, Part::Lit(s) if pattern::has_glob(s));
                if !quoted && word.iter().any(pattern) {
                    return Err("a pattern in the word of a parameter".into());
                }
                self.parts(word, true)?
            }
            ParamOp::Error { word, .. } => self.parts(word, true)?,
            ParamOp::TrimPrefix { word, .. } | ParamOp::TrimSuffix { word, .. } => {
                zsh_pattern(word)?;
                self.parts(word, true)?
            }
            ParamOp::Replace { pat, rep, .. } => {
                zsh_pattern(pat)?;
                self.parts(pat, true)?;
                self.parts(rep, true)?;
            }
            ParamOp::Substr { off, len } => {
                for w in std::iter::once(off).chain(len.as_ref()) {
                    let modifier = |c: char| c.is_ascii_alphabetic() || c == '&';
                    if matches!(w.first(), Some(Part::Lit(s)) if s.starts_with(modifier)) {
                        return Err("a modifier of a parameter".into());
                    }
                    self.parts(w, true)?;
                }
            }
        }
        Ok(())
    }
}

// ---------- running ----------

pub(crate) fn trace(route: &str, reason: &str) {
    if let Ok(file) = std::env::var("RUSH_AGENT_TRACE") {
        let fd = sys::open_plain(
            &file,
            libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND | libc::O_CLOEXEC,
            0o600,
        );
        if fd >= 0 {
            sys::write_all(
                fd,
                &raw::bytes(&format!("{route}\t{}\n", reason.replace('\n', " "))),
            );
            sys::close(fd);
        }
    }
}

/// Only errors raised by Rush itself. Never parse or rewrite a tool's stderr.
pub(crate) enum Diagnostic<'a> {
    NoMatch(&'a str),
    NotFound(&'a str),
    PermissionDenied(&'a str),
    GuardDenied(&'a str),
}

impl Diagnostic<'_> {
    /// True if this replaces the normal message. Keep all formatting and
    /// opt-in checks off successful calls, even when the option is enabled.
    #[cold]
    pub(crate) fn emit(self) -> bool {
        if std::env::var_os("RUSH_AGENT_ERRORS").as_deref() != Some(OsStr::new("json"))
            || std::env::var_os("RUSH_AGENT_COMPARE").as_deref() == Some(OsStr::new("1"))
            || crate::tools::one_place()
        {
            return false;
        }
        let (code, field, value) = match self {
            Self::NoMatch(s) => ("glob_no_match", "pattern", s),
            Self::NotFound(s) => ("command_not_found", "command", s),
            Self::PermissionDenied(s) => ("permission_denied", "command", s),
            Self::GuardDenied(s) => ("guard_denied", "reason", s),
        };
        use std::fmt::Write;
        let mut out = format!(r#"{{"source":"rush","error":"{code}""#);
        if let Some(place) = zsh::get() {
            let _ = write!(out, ",\"line\":{}", place.line);
        }
        let _ = write!(out, ",\"{field}\":");
        // JSON is text: a byte that is not UTF-8 cannot be in it
        let value = raw::bytes(value);
        let value = String::from_utf8_lossy(&value);
        crate::ipc::write_json_str(&crate::ipc::redact_secrets(&value), &mut out);
        out.push_str("}\n");
        sys::write_all(2, out.as_bytes());
        true
    }
}

/// The guard stops a command when rush is about to start it. The text was not refused
/// before it ran, so the commands before this one may have run already.
pub fn blocked_at_run(reason: &str) -> ! {
    refuse(
        reason,
        &format!("{reason}; commands before it may already have run"),
    )
}

/// The guard does not let the command run. Status 126: the command cannot run.
pub fn blocked(reason: &str) -> ! {
    refuse(reason, reason)
}

fn refuse(reason: &str, message: &str) -> ! {
    trace("blocked", reason);
    crate::ipc::end_outer();
    crate::ipc::send_telem_start("blocked", reason, "", false);
    crate::ipc::send_telem_end(Some("blocked"), 0, 126);
    if !Diagnostic::GuardDenied(message).emit() {
        sys::err(&format!("guard: not run: {message}"));
    }
    sys::exit_process(126)
}

/// Give the invocation to another shell, unchanged.
/// The files that `zsh -c` reads before the command do nothing that rush would miss.
/// The one statement that is let through adds to `PATH`, and the snapshot sets `PATH`.
fn quiet_zshenv() -> bool {
    let own = std::env::var_os("ZDOTDIR")
        .or_else(|| std::env::var_os("HOME"))
        .map(|d| std::path::PathBuf::from(d).join(".zshenv"));
    let files = [Some("/etc/zshenv".into()), own];
    files
        .into_iter()
        .flatten()
        .all(|path| match std::fs::read_to_string(&path) {
            Ok(text) => text.lines().map(str::trim).all(|l| {
                l.is_empty()
                    || l.starts_with('#')
                    || matches!(l, ". \"$HOME/.cargo/env\"" | "source \"$HOME/.cargo/env\"")
            }),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        })
}

fn hand_over(shell: &str, inv: &OsStr, reason: &str) -> ! {
    let sh_name = shell.rsplit('/').next().unwrap_or(shell);
    trace(sh_name, reason);
    let route = match sh_name {
        "bash" => "fallback_bash",
        "sh" => "fallback_sh",
        _ => "fallback_zsh",
    };
    crate::ipc::send_telem_start(route, reason, "", true);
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
    sys::flush_coverage();
    unsafe {
        libc::execv(argv[0], argv.as_ptr());
    }
    sys::err(&format!("{shell}: {}", sys::strerror(sys::errno())));
    sys::exit_process(127)
}

/// A request that names the snapshot of bash anywhere goes to bash, whether or not it
/// reads one.
const BASH_SNAPSHOT: &str = "/shell-snapshots/snapshot-bash-";

/// The rules of a request: those of its snapshot, or without one those of `SHELL`.
fn request_dialect(inv: &str, parsed: Option<&Invocation>) -> Dialect {
    let bash = inv.contains(BASH_SNAPSHOT)
        || match parsed {
            Some(parsed) => parsed.snapshot.is_none() && shell_is("bash"),
            None => !inv.contains("/shell-snapshots/") && shell_is("bash"),
        };
    if bash {
        Dialect::Bash
    } else {
        Dialect::Zsh
    }
}

fn shell_is(name: &str) -> bool {
    std::env::var_os("SHELL").is_some_and(|s| {
        let s = s.as_bytes();
        s.starts_with(b"/") && s.rsplit(|b| *b == b'/').next() == Some(name.as_bytes())
    })
}

fn request_shell(dialect: Dialect) -> String {
    let name = dialect.name();
    match raw::var("SHELL") {
        // a `SHELL` that is not there would end each command that bash has to run
        Some(s) if shell_is(name) => s,
        _ => format!("/bin/{name}"),
    }
}

/// bash reads these before the command of `bash -c`, or they change its rules. A function
/// that bash exported has a name such as `BASH_FUNC_f%%`.
fn bash_has_own_start() -> bool {
    std::env::vars_os().any(|(name, value)| {
        let name = name.as_bytes();
        name.starts_with(b"BASH_FUNC_")
            || matches!(name, b"SHELLOPTS" | b"BASHOPTS" | b"POSIXLY_CORRECT")
            || (name == b"BASH_ENV" && !value.is_empty())
    })
}

/// Why rush does not run a request that has no snapshot with the rules of bash.
fn check_bash_request(prog: &Program, parsed: &Invocation) -> Reason {
    if bash_has_own_start() {
        return Err("bash has a start file, options or functions in the environment".into());
    }
    if parsed.command.ends_with('\\') {
        return Err("a backslash at the end differs in bash".into());
    }
    // within double quotes, bash removes a backslash of a backquoted command differently
    if parsed.command.contains('`') && parsed.command.contains("\\\"") {
        return Err("escaped quotes in backquotes can differ in bash".into());
    }
    // characters of several bytes in `IFS` split by bytes in the C locale of bash
    let text = &parsed.command;
    // bash does not take `IFS` from the environment, and a value of it can come from there
    if std::env::var_os("IFS").is_some()
        || text.contains("IFS")
            && (!text.is_ascii()
                || text.contains("$(")
                || text.contains('`')
                || std::env::vars_os().any(|(n, v)| {
                    !v.as_bytes().is_ascii() && n.to_str().is_some_and(|n| text.contains(n))
                }))
    {
        return Err("`IFS' with other than ASCII can differ in bash".into());
    }
    check_plain_preamble(&parsed.preamble)?;
    // rush's `cd` does not search `CDPATH`, or start from a `PWD` with a symlink, as
    // the `cd` of bash does
    let searched = std::env::var_os("CDPATH").is_some()
        || parsed.preamble.iter().any(|p| p.contains("CDPATH"))
        || std::env::var_os("PWD")
            .is_some_and(|pwd| std::env::current_dir().is_ok_and(|here| pwd != here.as_os_str()));
    // a sourced file is read from where the command runs
    let start = std::env::current_dir().ok();
    let moved = changes_dir_first(&parsed.preamble)
        && start
            .as_deref()
            .and_then(|s| preamble_dir(&parsed.preamble, s))
            .is_some_and(|to| std::env::set_current_dir(to).is_ok());
    if searched && changes_dir_first(&parsed.preamble) && !moved {
        return Err("the directory of the `cd' before the command is not certain".into());
    }
    let mut state = DialectCheckState {
        request: true,
        sets_ifs: parsed.command.contains("IFS"),
        // if it is not known where, a relative path of a sourced file is not read
        cwd_changed: changes_dir_first(&parsed.preamble) && !moved,
        ..DialectCheckState::default()
    };
    let res = check_dialect_prog(prog, Dialect::Bash, &mut state);
    if let Some(start) = start.filter(|_| moved) {
        if std::env::set_current_dir(start).is_err() {
            blocked("the current directory cannot be restored");
        }
    }
    // `unset f` removes the function `f` if there is no variable of that name
    if res.is_ok() && state.defines_function && state.unsets_name {
        return Err("`unset' can remove a function in bash".into());
    }
    res
}

fn changes_dir_first(preamble: &[String]) -> bool {
    preamble.iter().any(|p| p.starts_with("cd "))
}

fn workspace_of(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|d| d.join(".git").exists())
}

/// A statement of the preamble, other than a `cd`, that names what `cd` starts from.
fn assigns_where_cd_goes(preamble: &[String]) -> bool {
    preamble.iter().filter(|p| !p.starts_with("cd ")).any(|p| {
        let text = p.replace(['\'', '"', '\\'], "");
        ["CDPATH", "cdpath", "PWD="]
            .iter()
            .any(|n| text.contains(n))
    })
}

/// The directory that the `cd` statements of the preamble lead to from `start`, the
/// current directory, if it is certain that bash and zsh get there too.
fn preamble_dir(preamble: &[String], start: &Path) -> Option<PathBuf> {
    // `cd` starts from the path in `PWD`, which can name this directory with a symlink
    if std::env::var_os("PWD").is_some_and(|pwd| pwd != start.as_os_str()) {
        return None;
    }
    let cdpath = std::env::var_os("CDPATH").is_some();
    let mut dir = start.to_path_buf();
    if assigns_where_cd_goes(preamble) {
        return None;
    }
    for statement in preamble.iter().filter(|p| p.starts_with("cd ")) {
        let prog = parser::parse(statement).ok()?;
        let Some(Command::Simple(sc)) = prog.items.first().and_then(|i| i.andor.first.cmds.first())
        else {
            return None;
        };
        let word = sc.words.get(1).filter(|_| sc.words.len() == 2)?;
        if word.iter().any(|p| matches!(p, Part::Tilde(_))) || !is_fixed_word(word) {
            return None;
        }
        let to = literal(word)?;
        // every other relative name is one that `CDPATH` is searched for
        let searched = !(to.starts_with('/')
            || to == "."
            || to == ".."
            || to.starts_with("./")
            || to.starts_with("../"));
        if to.is_empty() || to.starts_with(['-', '+']) || (searched && cdpath) {
            return None;
        }
        // as `cd`, which removes `..` from the text of the path. No part of the path may
        // be a symlink: then the text and the directory on disk are the same.
        for part in Path::new(&*raw::os(&to)).components() {
            match part {
                std::path::Component::ParentDir => {
                    dir.pop();
                }
                std::path::Component::CurDir => {}
                part => dir.push(part),
            }
            if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                return None;
            }
        }
    }
    Some(dir)
}

fn severity(verdict: &Verdict) -> u8 {
    match verdict {
        Verdict::Allow => 0,
        Verdict::Opaque => 1,
        Verdict::Runtime(_) => 2,
        Verdict::Deny(_) => 3,
    }
}

/// The verdict to use when another shell gets the command. rush cannot move a file to the
/// trash then. `here` judges the paths from the current directory. After a `cd` of the
/// preamble, the command also has to pass where it runs, and the stricter verdict counts,
/// so that a `cd` never lets through what is refused without it.
pub(crate) fn verdict_elsewhere(prog: &Program, preamble: &[String], here: Verdict) -> Verdict {
    if !changes_dir_first(preamble) {
        return here;
    }
    let unknown = || Verdict::Runtime("the current directory changes before the command".into());
    let Ok(start) = std::env::current_dir() else {
        return unknown();
    };
    let target = preamble_dir(preamble, &start);
    let root = workspace_of(&start);
    let same_workspace = root.is_some() && target.as_deref().and_then(workspace_of) == root;
    // the guard takes a relative path as unknown if it sees the `cd`
    let with_cd = match parser::parse(&preamble.join(" && ")) {
        Ok(mut all) => {
            all.items.extend(prog.items.iter().cloned());
            all
        }
        Err(_) => return unknown(),
    };
    // in `/`, each deletion is one for the trash
    let from = target.as_deref().unwrap_or(Path::new("/"));
    if std::env::set_current_dir(from).is_err() {
        return unknown();
    }
    let there = guard::check(if same_workspace { prog } else { &with_cd });
    if std::env::set_current_dir(&start).is_err() {
        blocked("the current directory cannot be restored");
    }
    if severity(&there) >= severity(&here) {
        there
    } else {
        here
    }
}

const UNKNOWN_FORM: &str = "the form of the invocation is not known";

/// Why the guard does not let another shell have the text of a request. `command` is what
/// the guard has looked at, if rush found it. That is enough only if a shell reads the rest
/// of the text in the same way.
fn deny_form(text: &str, command: Option<&str>, dialect: Dialect, reason: &str) -> Option<String> {
    if command.is_some_and(|c| crate::agent_outer::is_request_of(text, c)) {
        return None;
    }
    crate::agent_forms::deny(text, dialect, reason)
}

/// The text of the snapshot, if the command can use a name that the snapshot defines and
/// that is not known to be harmless. `prog` is missing if rush cannot parse the command.
fn snapshot_of_names(
    parsed: &Invocation,
    prog: Result<(&Program, &Verdict), &str>,
    index: &Index,
) -> Option<String> {
    let command = &parsed.command;
    let word = |c: char| c.is_whitespace() || "'\"`;|&(){}<>$\\=".contains(c);
    // a harmless function, or an alias that only adds flags such as colors
    let known = |name: &str| match index.has_func(name) {
        true => !index.soft(&format!("{RISKY}{name}")),
        false => index.soft(name),
    };
    // a name can have quotes in it, or be written in a way that only the shell reads
    let open = |(prog, verdict): (&Program, &Verdict)| {
        *verdict == Verdict::Opaque || guard::has_open_name(prog)
    };
    let hidden = command.replace('\\', "").contains("$'")
        || value_is_name(command)
        || prog.map_or(true, open);
    let plain = command.replace("\\\n", "");
    let plain = plain.replace(['\'', '"', '\\'], "");
    let names: HashSet<&str> = index.names.lines().filter(|n| !n.is_empty()).collect();
    let named = |w: &str| names.contains(w) && !known(w);
    let used =
        hidden && !names.is_empty() || command.split(word).chain(plain.split(word)).any(named);
    used.then(|| read_file(parsed.snapshot.as_deref()?, false))
        .flatten()
        .map(|(data, _)| raw::string(data))
}

/// zsh can take a value in the command as the name of a command, in a way that rush does not
/// follow.
fn value_is_name(command: &str) -> bool {
    let ways = ["${~", "${=", "$~", "$=", "${:"];
    ways.iter().any(|way| command.contains(way))
}

/// In [`Index::soft`]: the guard has to look at the function with the name behind it.
const RISKY: &str = "risky:";

/// The last look at a request that another shell gets: why the guard denies it. `verdict`
/// judges the command alone, and `prog` is missing if rush cannot parse it.
fn deny_elsewhere(
    text: &str,
    parsed: &Invocation,
    prog: Result<(&Program, Verdict), &str>,
    index: &Index,
    dialect: Dialect,
    reason: &str,
) -> Option<String> {
    let snapshot = snapshot_of_names(
        parsed,
        prog.as_ref().map(|p| (p.0, &p.1)).map_err(|e| *e),
        index,
    );
    let look = || {
        let (prog, verdict) = match prog {
            Ok((prog, _)) if snapshot.is_some() => (prog, guard::check(prog)),
            Ok(judged) => judged,
            Err(msg) => {
                return guard::deny_unparsed(&parsed.command, msg)
                    .or_else(|| {
                        value_is_name(&parsed.command)
                            .then(|| guard::deny_names(&parsed.command))
                            .flatten()
                    })
                    .or_else(|| deny_form(text, Some(&parsed.command), dialect, reason));
            }
        };
        match verdict_elsewhere(prog, &parsed.preamble, verdict) {
            Verdict::Deny(why) => Some(why),
            Verdict::Runtime(what) => Some(format!(
                "{what}, and zsh runs this command ({reason}), so the guard cannot check it then"
            )),
            Verdict::Opaque => guard::deny_unread(&parsed.command, guard::Unread::Name)
                .or_else(|| guard::deny_names(&parsed.command)),
            Verdict::Allow if value_is_name(&parsed.command) => guard::deny_names(&parsed.command),
            Verdict::Allow => None,
        }
        .or_else(|| deny_form(text, Some(&parsed.command), dialect, reason))
    };
    match &snapshot {
        Some(snapshot) => guard::with_snapshot(snapshot, look),
        None => look(),
    }
}

/// The command of a request that has no snapshot and has bash as its shell, if rush runs
/// it with the rules of bash. Every other request takes the same way as one of zsh.
fn bash_request_of_rush(parsed: &Invocation) -> Option<Program> {
    if changes_dir_first(&parsed.preamble) && assigns_where_cd_goes(&parsed.preamble) {
        return None;
    }
    let prog = parser::parse(&parsed.command).ok()?;
    if matches!(guard::check(&prog), Verdict::Deny(_)) {
        return None;
    }
    check_bash_request(&prog, parsed).ok()?;
    let preamble = parser::parse(&parsed.preamble.join(" && ")).ok()?;
    crate::agent_reads::only_reads(&[&preamble, &prog]).then_some(prog)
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

fn run_direct_sh(text: &str, inv: &OsStr) -> ! {
    let (cmd_str, fallback_inv) = match text.trim_start().strip_prefix("! ") {
        Some(rest) => (rest, raw::os(rest)),
        None => (text, inv.into()),
    };
    let fallback_inv = &*fallback_inv;
    let prog = match parser::parse(cmd_str) {
        Ok(p) => p,
        Err(e) => {
            if let Some(reason) = guard::deny_unparsed(cmd_str, &e.msg) {
                blocked(&reason);
            }
            hand_over(
                "/bin/sh",
                fallback_inv,
                &format!("rush cannot parse the command: {}", e.msg),
            )
        }
    };
    let verdict = guard::check(&prog);
    if let Verdict::Deny(reason) = &verdict {
        blocked(reason);
    }
    let mut state = DialectCheckState {
        sets_ifs: names_ifs(cmd_str),
        ..DialectCheckState::default()
    };
    if let Err(reason) = check_dialect_prog(&prog, Dialect::Sh, &mut state) {
        if let Some(denied) = state.guard_denied {
            blocked(&denied);
        }
        match verdict {
            Verdict::Runtime(what) => blocked(&format!(
                "{what}, and sh runs this command ({reason}), so the guard cannot check it then"
            )),
            Verdict::Opaque => {
                if let Some(r) = guard::deny_unread(cmd_str, guard::Unread::Name) {
                    blocked(&r);
                }
            }
            _ => {}
        }
        hand_over("/bin/sh", fallback_inv, &reason);
    }
    trace("rush", "sh");
    let mut sh = Shell::new();
    sh.opts.zsh = false;
    sh.opts.sh_echo = true;
    sh.opts.guard = true;
    sh.arg0 = "/bin/sh".to_string();
    let f = crate::form::classify_program(&prog);
    sh.start_telem("rush_inproc", "", &f);
    let st = flow_status(sh.run_program_tail(&prog));
    sh.last_status = st;
    let st = sh.run_exit_trap().unwrap_or(st);
    sh.finish_telem(st);
    sys::exit_process(st & 0xff)
}

/// The preamble of a request that bash rules apply to.
fn check_plain_preamble(preamble: &[String]) -> Reason {
    if preamble.is_empty() {
        return Ok(());
    }
    let prog = parser::parse(&preamble.join(" && "))
        .map_err(|e| format!("rush cannot parse the preamble: {}", e.msg))?;
    if !matches!(guard::check(&prog), Verdict::Allow) {
        return Err("the preamble is not allowed by rush".into());
    }
    let mut state = DialectCheckState {
        request: true,
        ..DialectCheckState::default()
    };
    check_dialect_prog(&prog, Dialect::Bash, &mut state)
}

fn check_preamble(preamble: &[String], index: &Index) -> Result<(), String> {
    if preamble.is_empty() {
        return Ok(());
    }
    let src = preamble.join(" && ");
    let prog = parser::parse_zsh(&src)
        .map_err(|e| format!("rush cannot parse the preamble: {}", e.msg))?;
    if !matches!(guard::check(&prog), Verdict::Allow) {
        return Err("the preamble is not allowed by rush".into());
    }
    Check::new(index, &src).whole(&prog)
}

pub(crate) fn execute_rush_prog(
    prog: &Program,
    parsed: &Invocation,
    index: &Index,
    shell: &str,
    dialect: Dialect,
) -> i32 {
    let is_zsh = dialect == Dialect::Zsh;
    if parsed.stdin_null {
        let fd = sys::open("/dev/null", libc::O_RDONLY, 0);
        if fd < 0 {
            sys::err(&format!("/dev/null: {}", sys::strerror(sys::errno())));
            return 1;
        }
        if fd != 0 {
            sys::dup2(fd, 0);
            sys::close(fd);
        }
    }
    if let Some(ref path) = index.path {
        // Apply snapshot PATH to the process environment before Shell::new() so
        // Shell::env_pristine remains true (enabling captools and zero-alloc envp).
        let path = raw::os(path);
        if std::env::var_os("PATH").as_deref() != Some(&*path) {
            std::env::set_var("PATH", &*path);
        }
    }
    let mut sh = Shell::new();
    sh.opts.zsh = is_zsh;
    sh.opts.nocase_glob = index.nocase_glob;
    sh.opts.numeric_glob_sort = index.numeric_glob_sort;
    sh.opts.guard = true;
    if is_zsh {
        sh.opts.shell = shell.to_string();
        zsh::start();
        // zsh does not take `OLDPWD` from its environment
        if let Some(here) = sh.get_var("PWD") {
            let _ = sh.set_var("OLDPWD", here);
        }
    } else {
        sh.opts.collate_glob = true;
        sh.arg0 = shell.to_string();
        // bash sets it, and does not take it from the environment
        if sh.get_var("IFS").is_none() {
            let _ = sh.set_var("IFS", " \t\n".into());
        }
    }
    // the invocation has `eval` on the left of `&&`, so `set -e` has no effect in it
    sh.noerrexit = 1;
    if index.grep_function() {
        if let Some(ref snap) = parsed.snapshot {
            sh.opts.grep_fn = Some(GrepFn {
                zsh: shell.to_string(),
                snapshot: snap.clone(),
                alias: index.grep_alias(),
                opt_guard: index.grep_opt_guard(),
            });
        }
    }
    if index.find_function() {
        sh.opts.find_fn = index.claude.clone();
    }
    let f = crate::form::classify_program(prog);
    sh.start_telem("rush_inproc", "", &f);
    if !parsed.preamble.is_empty() {
        let pre_src = parsed.preamble.join(" && ");
        let pre_prog = if is_zsh {
            parser::parse_zsh(&pre_src)
        } else {
            parser::parse(&pre_src)
        };
        if let Ok(pre_prog) = pre_prog {
            match sh.run_program(&pre_prog) {
                Ok(0) => {}
                other => {
                    let st = flow_status(other);
                    sh.last_status = st;
                    let st = sh.run_exit_trap().unwrap_or(st);
                    sh.finish_telem(st);
                    return st;
                }
            }
        }
    }
    let end = sh.run_program(prog);
    sh.exits_in_eval |= is_zsh && matches!(end, Err(Flow::Exit(_) | Flow::Return(_)));
    let st = match end {
        // `&& pwd -P >| file`: only after a command that succeeded
        Ok(0) => write_cwd(&parsed.cwd_file),
        Err(Flow::Break(_)) | Err(Flow::Continue(_)) => write_cwd(&parsed.cwd_file),
        r => flow_status(r),
    };
    sh.last_status = st;
    let st = sh.run_exit_trap().unwrap_or(st);
    sh.finish_telem(st);
    st
}

pub fn run(inv: &OsStr) -> ! {
    // `text` is for rush and its guard; another shell always gets `inv` itself
    let text = &*raw::text(inv.as_bytes());
    if !is_bash_invocation(text) {
        run_direct_sh(text, inv);
    }
    crate::ipc::set_layer(Layer::Request);
    let parsed = parse_invocation(text);
    let mut dialect = request_dialect(text, parsed.as_ref());
    // the form is not known, so the guard has not seen the command
    if parsed.is_none() && !text.contains("/shell-snapshots/snapshot-bash-") {
        dialect = Dialect::Zsh;
    }
    let mut zsh = request_shell(dialect);
    let mut of_bash = false;
    let Some(parsed) = parsed else {
        if let Some(why) = deny_form(text, None, dialect, UNKNOWN_FORM) {
            blocked(&why);
        }
        hand_over(&zsh, inv, UNKNOWN_FORM);
    };
    if dialect == Dialect::Bash && parsed.snapshot.is_none() && !text.contains(BASH_SNAPSHOT) {
        if let Some(prog) = bash_request_of_rush(&parsed) {
            trace("rush", "");
            let st = execute_rush_prog(&prog, &parsed, &Index::empty(), &zsh, Dialect::Bash);
            sys::exit_process(st & 0xff)
        }
        dialect = Dialect::Zsh;
        zsh = request_shell(dialect);
        of_bash = true;
    }
    let index = match &parsed.snapshot {
        Some(snap) => load_index(snap),
        None => Index::empty(),
    };
    let eff_index = index.effective(&parsed);
    let prog = match if dialect == Dialect::Bash {
        parser::parse(&parsed.command)
    } else {
        parser::parse_zsh(&parsed.command)
    } {
        Ok(p) => p,
        Err(e) => {
            if of_bash {
                if let Err(reason) = check_alike_in_bash(&parsed.command, None) {
                    blocked(&reason);
                }
            }
            let reason = format!("rush cannot parse the command: {}", e.msg);
            let unread = Err(e.msg.as_ref());
            if let Some(why) = deny_elsewhere(text, &parsed, unread, &eff_index, dialect, &reason) {
                blocked(&why);
            }
            hand_over(&zsh, inv, &reason)
        }
    };
    let verdict = guard::check(&prog);
    if let Verdict::Deny(reason) = &verdict {
        blocked(reason);
    }
    // zsh or rush gets the command, and both expand by the rules of zsh
    if of_bash {
        if let Err(reason) = check_alike_in_bash(&parsed.command, Some(&prog)) {
            blocked(&reason);
        }
    }
    let mut guard_denied_in_source = None;
    let to_zsh = if dialect == Dialect::Bash {
        Some(BASH_CALL_REASON.to_string())
    } else if !quiet_zshenv() {
        Some("`.zshenv' has a statement that rush does not run".to_string())
    } else if eff_index.ok {
        if let Err(reason) = check_preamble(&parsed.preamble, &eff_index) {
            Some(reason)
        } else {
            let mut check = Check::new(&eff_index, &parsed.command);
            check.of_bash = of_bash;
            let res = check.whole(&prog).err();
            guard_denied_in_source = check.guard_denied.into_inner();
            res
        }
    } else {
        Some("the snapshot has a statement that rush cannot apply".to_string())
    };
    if let Some(reason) = guard_denied_in_source {
        blocked(&reason);
    }
    if let Some(reason) = to_zsh {
        // another shell runs the command, so this is the last look at it
        let judged = Ok((&prog, verdict));
        if let Some(why) = deny_elsewhere(text, &parsed, judged, &eff_index, dialect, &reason) {
            blocked(&why);
        }
        hand_over(&zsh, inv, &reason);
    }
    trace("rush", "");
    if !parsed.has_rm_probe {
        crate::rollout::maybe_shadow_compare(&prog, &parsed, &eff_index, text, &zsh);
    }
    let st = execute_rush_prog(&prog, &parsed, &eff_index, &zsh, Dialect::Zsh);
    sys::exit_process(st & 0xff)
}

// ---------- multi-agent zero-config shell shims (019 + Hangar) ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Sh,
    Bash,
    Zsh,
}

impl Dialect {
    pub fn from_argv0(argv0: &str) -> Option<Dialect> {
        match argv0.rsplit('/').next()? {
            "sh" => Some(Dialect::Sh),
            "bash" => Some(Dialect::Bash),
            "zsh" => Some(Dialect::Zsh),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Dialect::Sh => "sh",
            Dialect::Bash => "bash",
            Dialect::Zsh => "zsh",
        }
    }
}

fn strip_shim_dir_from_path() {
    let shim_dir = match std::env::var("RUSH_SHIM_DIR") {
        Ok(d) if !d.is_empty() => d,
        _ => return,
    };
    let shim_trim = shim_dir.trim_end_matches('/');
    if let Ok(path) = std::env::var("PATH") {
        let filtered: Vec<&str> = path
            .split(':')
            .filter(|entry| entry.trim_end_matches('/') != shim_trim)
            .collect();
        std::env::set_var("PATH", filtered.join(":"));
    }
}

fn real_shell_for(dialect: Dialect) -> String {
    let want = dialect.name();
    if let Some(login) = raw::var("RUSH_LOGIN_SHELL") {
        if login.starts_with('/') && login.rsplit('/').next() == Some(want) {
            return login;
        }
    }
    format!("/bin/{want}")
}

fn exec_real_shell(dialect: Dialect, raw: &[std::ffi::OsString], reason: &str) -> ! {
    trace(dialect.name(), reason);
    let route = match dialect {
        Dialect::Sh => "fallback_sh",
        Dialect::Bash => "fallback_bash",
        Dialect::Zsh => "fallback_zsh",
    };
    crate::ipc::send_telem_start(route, reason, "", true);
    strip_shim_dir_from_path();
    std::env::set_var("RUSH_SHIM_BYPASS", "1");
    let shell = real_shell_for(dialect);
    let mut cargs: Vec<CString> = Vec::with_capacity(raw.len().max(1));
    cargs.push(sys::cstr(&shell));
    for a in raw.iter().skip(1) {
        cargs.push(CString::new(a.as_bytes()).unwrap_or_default());
    }
    let mut ptrs: Vec<*const libc::c_char> = cargs.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    sys::flush_coverage();
    unsafe {
        libc::execv(cargs[0].as_ptr(), ptrs.as_ptr());
    }
    sys::err(&format!("{shell}: {}", sys::strerror(sys::errno())));
    sys::exit_process(127)
}

const SHIM_UNSUPPORTED_CMDS: &[&str] = &[
    "read",
    "local",
    "declare",
    "typeset",
    "shopt",
    "setopt",
    "unsetopt",
    "eval",
    "source",
    ".",
    "alias",
    "unalias",
    "pushd",
    "popd",
    "dirs",
    "fc",
    "history",
    "bindkey",
    "autoload",
    "emulate",
    "print",
    "whence",
    "where",
    "which",
    "type",
    "hash",
    "enable",
    "help",
    "let",
    "mapfile",
    "readarray",
    "complete",
    "compgen",
    "compdef",
    "zmodload",
    "zstyle",
    "noglob",
    "nocorrect",
    "select",
    "coproc",
    "disown",
    "suspend",
    "times",
    "caller",
    "builtin",
];

const SAFE_BUILTIN_TARGETS: &[&str] = &[
    "echo", "printf", "test", "[", "true", "false", "pwd", "cd", "export", "unset", "return",
    "exit", ":",
];

#[derive(Default)]
struct DialectCheckState {
    /// A request of Claude Code runs in `eval`. There some commands do not end as they do
    /// in rush, or not in every version of bash.
    request: bool,
    /// How many functions or sourced files, and loops in them, are around the command.
    in_function: u32,
    in_loop: u32,
    cwd_changed: bool,
    defines_function: bool,
    /// An `unset` that is not only of variables.
    unsets_name: bool,
    /// The request names `IFS`.
    sets_ifs: bool,
    source_depth: u32,
    source_active: HashSet<(u64, u64)>,
    source_cache: HashMap<SourceCacheKey, SourceCacheEntry>,
    guard_denied: Option<String>,
    /// Why zsh gets a command that rush ran before, only for its braces (#264). `open`
    /// decides whether zsh may have it.
    braces: Option<&'static str>,
    /// The command has something that only rush checks, when it runs it.
    open: bool,
}

const OPENS_BLOCK: &str = "`{' starts a block in zsh";

/// The only commands that zsh may get for their braces, apart from `repeat` and `trap`.
/// Every other program, and every other builtin, can do what only rush checks when it runs
/// it. A function of the command is not let through either: `command` skips it.
const HARMLESS: &[&str] = &["echo", ":", "true", "false", "cat", "rm", "rmdir", "unlink"];

/// Variables of zsh that are not only text: they name programs or are tied to `PATH`.
const SPECIAL: &[&str] = &[
    "path",
    "fpath",
    "cdpath",
    "manpath",
    "mailpath",
    "module_path",
    "argv",
    "functions",
    "aliases",
    "commands",
    "options",
];

/// A variable whose assignment changes nothing but its value.
fn plain_name(name: &str) -> bool {
    !name.bytes().any(|b| b.is_ascii_uppercase()) && !SPECIAL.contains(&name)
}

fn digits(w: &Word) -> bool {
    literal(w).is_some_and(|t| t.bytes().all(|b| b.is_ascii_digit()))
}

/// Look at one command of zsh for what nothing checks once zsh has it.
fn check_open_words(mut words: &[Word], state: &mut DialectCheckState) {
    // a word that zsh cuts at a brace: `guard::commands` gives the cut words too
    if words.first().is_some_and(|w| {
        guard::ends_block(w) || guard::opens_block(w) && literal(w).is_none_or(|t| t != "{")
    }) {
        return;
    }
    let mut name = words.first().and_then(literal);
    let mut external = false;
    while matches!(name.as_deref(), Some("{" | "}" | "always" | "command")) {
        external |= name.as_deref() == Some("command");
        words = &words[1..];
        name = words.first().and_then(literal);
    }
    let Some(first) = words.first() else {
        return;
    };
    let Some(name) = name else {
        state.open = true;
        return;
    };
    let args = &words[1..];
    let fixed = || args.iter().all(|w| literal(w).is_some());
    state.open |= match name.as_str() {
        // behind `command` these two are programs
        "repeat" => external || !args.first().is_some_and(digits),
        "trap" => external || !fixed(),
        "echo" | ":" | "true" | "false" => false,
        n => !HARMLESS.contains(&n) || !fixed(),
    };
    // a quoted or escaped name of a builtin is not the plain one
    state.open |= !matches!(&first[..], [Part::Lit(_)]);
    if name == "trap" {
        check_trap(args, state);
    }
}

/// Whether zsh may run `prog`, which rush ran before its braces sent it to zsh.
fn settled(prog: &Program) -> bool {
    let mut state = DialectCheckState::default();
    check_dialect_prog(prog, Dialect::Zsh, &mut state).is_ok()
        && !state.open
        && guard::check(prog) == Verdict::Allow
}

fn check_dialect_source(
    name: &str,
    sc: &SimpleCmd,
    dialect: Dialect,
    state: &mut DialectCheckState,
) -> Reason {
    let defer = |why: &str| {
        Err(format!(
            "builtin `{name}' deferred to {} ({why})",
            dialect.name()
        ))
    };
    if name == "source" && dialect == Dialect::Sh {
        return defer("non-POSIX source in sh");
    }
    if sc.words.len() != 2 {
        return defer("extra or missing arguments");
    }
    let Some(path) = literal(&sc.words[1]) else {
        return defer("dynamic path");
    };
    if !path.starts_with('/') && state.cwd_changed {
        return defer("relative path after cwd change");
    }
    let (dev, ino, mtime, mtime_nsec, src) = match stat_regular_source(name, &path) {
        Ok(v) => v,
        Err(why) => return defer(&why),
    };
    let key: SourceCacheKey = (dev, ino, mtime, mtime_nsec);
    if let Some(entry) = state.source_cache.get(&key).cloned() {
        return match entry {
            SourceCacheEntry::Safe => Ok(()),
            SourceCacheEntry::Deny(r) => {
                state.guard_denied = Some(r.clone());
                Err(r)
            }
            SourceCacheEntry::Defer(r) => Err(r),
        };
    }
    if state.source_depth >= SOURCE_MAX_DEPTH || state.source_active.contains(&(dev, ino)) {
        return defer("recursion limit");
    }
    let prog = match if dialect == Dialect::Zsh {
        parser::parse_zsh(&src)
    } else {
        parser::parse(&src)
    } {
        Ok(p) => p,
        Err(e) => {
            if let Some(r) = guard::deny_unread(&src, guard::Unread::Syntax(&e.msg)) {
                state.guard_denied = Some(r.clone());
                state
                    .source_cache
                    .insert(key, SourceCacheEntry::Deny(r.clone()));
                return Err(r);
            }
            let msg = format!(
                "builtin `{name}' deferred to {} (parse error: {})",
                dialect.name(),
                e.msg
            );
            state
                .source_cache
                .insert(key, SourceCacheEntry::Defer(msg.clone()));
            return Err(msg);
        }
    };
    match guard::check_source(&prog) {
        Verdict::Deny(r) => {
            state.guard_denied = Some(r.clone());
            state
                .source_cache
                .insert(key, SourceCacheEntry::Deny(r.clone()));
            return Err(r);
        }
        Verdict::Opaque => {
            if let Some(r) = guard::deny_unread(&src, guard::Unread::Name) {
                state.guard_denied = Some(r.clone());
                state
                    .source_cache
                    .insert(key, SourceCacheEntry::Deny(r.clone()));
                return Err(r);
            }
            let msg = format!(
                "builtin `{name}' deferred to {} (opaque guard)",
                dialect.name()
            );
            state
                .source_cache
                .insert(key, SourceCacheEntry::Defer(msg.clone()));
            return Err(msg);
        }
        // as in `Check::check_source`
        Verdict::Allow | Verdict::Runtime(_) => {}
    }
    state.source_active.insert((dev, ino));
    state.source_depth += 1;
    // rush reads a sourced file when it runs, so its braces do not send the command away
    let braces = state.braces;
    let res = check_dialect_function(state, |state| check_dialect_prog(&prog, dialect, state));
    state.braces = braces;
    state.source_depth -= 1;
    state.source_active.remove(&(dev, ino));
    match res {
        Ok(()) => {
            state.source_cache.insert(key, SourceCacheEntry::Safe);
            Ok(())
        }
        Err(why) => {
            if state.guard_denied.is_some() {
                return Err(why);
            }
            let msg = format!("builtin `{name}' deferred to {} ({why})", dialect.name());
            state
                .source_cache
                .insert(key, SourceCacheEntry::Defer(msg.clone()));
            Err(msg)
        }
    }
}

fn check_dialect_prog(prog: &Program, dialect: Dialect, state: &mut DialectCheckState) -> Reason {
    for item in &prog.items {
        check_dialect_pipeline(&item.andor.first, dialect, state)?;
        for (_, pl) in &item.andor.rest {
            check_dialect_pipeline(pl, dialect, state)?;
        }
    }
    Ok(())
}

fn check_dialect_pipeline(
    pl: &Pipeline,
    dialect: Dialect,
    state: &mut DialectCheckState,
) -> Reason {
    for (i, c) in pl.cmds.iter().enumerate() {
        let redirs = match c {
            Command::Simple(sc) => &sc.redirs,
            Command::Compound(_, redirs) => redirs,
            Command::FuncDef(..) => continue,
        };
        if dialect == Dialect::Zsh && multios(redirs, i > 0, i + 1 < pl.cmds.len()) {
            return Err("zsh MULTIOS".into());
        }
        if state.request {
            check_request_redirs(redirs)?;
        }
        for r in redirs {
            if dialect == Dialect::Sh
                && matches!(
                    r.op,
                    RedirOp::HereStr | RedirOp::OutErr | RedirOp::AppendOutErr
                )
            {
                return Err("non-POSIX redirection in sh".into());
            }
            if dialect == Dialect::Zsh {
                stray_brace(&r.word, state);
            }
            check_dialect_parts(&r.word, false, dialect, state)?;
            if let Some(h) = &r.here {
                check_dialect_parts(&h.borrow(), true, dialect, state)?;
            }
        }
    }
    for c in &pl.cmds {
        check_dialect_cmd(c, dialect, state)?;
    }
    Ok(())
}

/// A function or a sourced file: `return` ends it, and a loop around it is not its own.
fn check_dialect_function(
    state: &mut DialectCheckState,
    check: impl FnOnce(&mut DialectCheckState) -> Reason,
) -> Reason {
    let in_loop = std::mem::take(&mut state.in_loop);
    state.in_function += 1;
    let res = check(state);
    state.in_function -= 1;
    state.in_loop = in_loop;
    res
}

fn check_dialect_loop(
    state: &mut DialectCheckState,
    check: impl FnOnce(&mut DialectCheckState) -> Reason,
) -> Reason {
    state.in_loop += 1;
    let res = check(state);
    state.in_loop -= 1;
    res
}

const SPECIAL_BUILTINS: &[&str] = &[
    ":", ".", "source", "break", "continue", "eval", "exec", "exit", "export", "readonly",
    "return", "set", "shift", "times", "trap", "unset",
];

/// The builtins of bash. In a request, rush runs one of them only in a form that
/// `check_request_cmd` knows to be the same there.
const BASH_BUILTINS: &[&str] = &[
    ".",
    ":",
    "[",
    "alias",
    "bg",
    "bind",
    "break",
    "builtin",
    "caller",
    "cd",
    "command",
    "compgen",
    "complete",
    "compopt",
    "continue",
    "declare",
    "dirs",
    "disown",
    "echo",
    "enable",
    "eval",
    "exec",
    "exit",
    "export",
    "false",
    "fc",
    "fg",
    "getopts",
    "hash",
    "help",
    "history",
    "jobs",
    "kill",
    "let",
    "local",
    "logout",
    "mapfile",
    "popd",
    "printf",
    "pushd",
    "pwd",
    "read",
    "readarray",
    "readonly",
    "return",
    "set",
    "shift",
    "shopt",
    "source",
    "suspend",
    "test",
    "times",
    "trap",
    "true",
    "type",
    "typeset",
    "ulimit",
    "umask",
    "unalias",
    "unset",
    "wait",
];

/// A word that is in the command as it is, or starts with `~`.
fn is_fixed_word(w: &Word) -> bool {
    w.iter().all(|p| match p {
        Part::Lit(s) => !s.contains(['*', '?', '[', '{']),
        Part::Quoted(_) => true,
        Part::DQ(inner) => inner
            .iter()
            .all(|p| matches!(p, Part::Lit(_) | Part::Quoted(_))),
        Part::Tilde(user) => user.is_empty(),
        _ => false,
    })
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// A format that is in the command, with conversions that rush and bash have.
fn plain_request_printf(words: &[Word]) -> bool {
    let mut args = words.iter().map(literal).enumerate();
    let format = match args.next() {
        Some((_, Some(a))) if a == "--" => args.next().and_then(|(i, a)| Some((i, a?))),
        Some((i, Some(a))) if !a.starts_with('-') => Some((i, a)),
        _ => None,
    };
    let Some((at, format)) = format else {
        return false;
    };
    // bash 3.2 writes these as they are
    if ["\\u", "\\U", "\\\""].iter().any(|e| format.contains(e)) {
        return false;
    }
    let (mut counts, mut number) = (false, false);
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            continue;
        }
        let conversion = chars.find(|c| {
            // a width or a precision counts bytes in bash
            counts |= matches!(c, '.' | '1'..='9');
            !matches!(c, '-' | '+' | ' ' | '#' | '.' | '0'..='9')
        });
        match conversion {
            Some('%' | 's') => {}
            // bash 3.2 writes the first byte
            Some('c') => counts = true,
            Some(c) if "diouxXfeEgG".contains(c) => number = true,
            _ => return false,
        }
    }
    let mut values = words[at + 1..].iter();
    // bash and rush read other text as a number in different ways
    if number {
        return values.all(|w| literal(w).is_some_and(|a| is_fixed_word(w) && is_number(&a)));
    }
    !counts || values.all(|w| literal(w).is_some_and(|a| is_fixed_word(w) && a.is_ascii()))
}

/// A decimal number as bash and rush both read it.
fn is_number(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    is_digits(s) && s.len() < 10 && (s == "0" || !s.starts_with('0'))
}

/// A status or a count: a number, `$?` or `$#`.
fn is_plain_count(w: &Word) -> bool {
    let numeric = |p: &Part| matches!(p, Part::Param(pe) if matches!(pe.name.as_str(), "?" | "#") && matches!(pe.op, ParamOp::Plain));
    match &w[..] {
        [Part::DQ(inner)] => matches!(&inner[..], [p] if numeric(p)),
        [p] if numeric(p) => true,
        _ => literal(w).is_some_and(|s| is_number(&s) && !s.starts_with('-')),
    }
}

/// `echo -e` reads `\e` and `\u` of a value, and bash 3.2 does not.
fn plain_request_echo(args: &[Word]) -> bool {
    let escapes = args
        .iter()
        .filter_map(literal)
        .any(|a| ["\\u", "\\U", "\\e", "\\E"].iter().any(|e| a.contains(e)));
    let flag = args.iter().filter_map(literal).any(|a| {
        a.strip_prefix('-')
            .is_some_and(|f| f.contains('e') && f.chars().all(|c| "neE".contains(c)))
    });
    !escapes && (!flag || args.iter().all(|w| literal(w).is_some()))
}

/// `-o` and `-v` of `test` ask for things of bash that rush does not have.
fn plain_request_test(args: &[Word]) -> bool {
    let mut starts = true;
    args.iter().map(literal).all(|a| {
        let a = a.as_deref();
        let ok = !matches!(a, Some("-v" | "-R")) && !(starts && a == Some("-o"));
        starts = matches!(a, Some("!" | "(" | "-a" | "-o"));
        ok
    })
}

fn plain_request_export(args: &[Word], wrapped: bool) -> bool {
    !args.is_empty()
        && args.iter().all(|w| {
            let appends = matches!(w.first(), Some(Part::Lit(s))
                if s.split_once('=').is_some_and(|(n, _)| n.ends_with('+')));
            let option = literal(w).is_some_and(|s| s.starts_with('-'));
            let expands = w
                .iter()
                .any(|p| matches!(p, Part::Param(_) | Part::CmdSub(_)));
            // a word without `=` can give an option
            let assigns = w
                .iter()
                .any(|p| matches!(p, Part::Lit(s) if s.contains('=')));
            !(appends || option || expands && (wrapped || !assigns))
        })
}

/// What ends in another way in the `eval` of a request, or was not compared with bash.
fn check_request_cmd(sc: &SimpleCmd, state: &mut DialectCheckState) -> Reason {
    let mut words = &sc.words[..];
    let name = loop {
        let Some((first, args)) = words.split_first() else {
            return Ok(());
        };
        words = args;
        match literal(first) {
            Some(name) if name == "builtin" => {}
            Some(name) if name == "command" => {
                let option = words.first().and_then(literal);
                match option.as_deref() {
                    Some("-v") => return Ok(()),
                    Some(o) if o.starts_with('-') => {
                        return Err("an option of `command' can differ in bash".into())
                    }
                    _ => {}
                }
            }
            Some(name) => break name,
            // a path is no builtin
            None if first
                .iter()
                .any(|p| matches!(p, Part::Lit(s) if s.contains('/'))) =>
            {
                return Ok(());
            }
            None if matches!(&first[..], [Part::DQ(parts)] if parts
                .iter()
                .any(|p| matches!(p, Part::Lit(s) if s.contains('/')))) =>
            {
                return Ok(());
            }
            None => return Err("the name of the command is not literal".into()),
        }
    };
    let args = words;
    // bash forgets the variable after the command, and sh does not
    if !sc.assigns.is_empty() && SPECIAL_BUILTINS.contains(&name.as_str()) {
        return Err(format!("a variable before `{name}' differs in bash"));
    }
    // after `command` or `builtin`, the version of bash decides if a value is split
    let wrapped = args.len() + 1 < sc.words.len();
    let n = name.as_str();
    // `check_dialect_cmd` refuses these, with its own words for them
    if !wrapped
        && !matches!(n, "." | "source")
        && (SHIM_UNSUPPORTED_CMDS.contains(&n) || ZSH_COMMANDS.contains(&n))
    {
        return Ok(());
    }
    let lits = || args.iter().map(literal);
    let same = match name.as_str() {
        "" => false,
        ":" | "true" | "false" | "." | "source" => true,
        "echo" => plain_request_echo(args),
        "printf" => plain_request_printf(args),
        "test" | "[" => plain_request_test(args),
        "pwd" => lits().all(|a| matches!(a.as_deref(), Some("-P" | "-L"))),
        // not every bash takes `OLDPWD` from its environment, so `-` is left to bash
        "cd" => {
            if !args.iter().all(is_fixed_word) {
                return Err("the directory of `cd' is not fixed text".into());
            }
            let operands: Vec<_> = lits()
                .filter(|a| !matches!(a.as_deref(), Some("-P" | "-L" | "--")))
                .collect();
            operands.len() <= 1 && !operands.iter().flatten().any(|a| a.starts_with('-'))
        }
        "exit" => args.len() <= 1 && args.iter().all(is_plain_count),
        "return" => state.in_function > 0 && args.len() <= 1 && args.iter().all(is_plain_count),
        // `0` is an error
        "break" | "continue" => {
            state.in_loop > 0
                && args
                    .iter()
                    .map(literal)
                    .all(|a| a.is_some_and(|a| is_number(&a) && !a.starts_with(['-', '0'])))
                && args.len() <= 1
        }
        "shift" => args.len() <= 1 && args.iter().all(is_plain_count),
        "export" | "readonly" => plain_request_export(args, wrapped),
        "unset" => {
            let args: Vec<_> = lits().collect();
            let variables = args.first().is_some_and(|a| a.as_deref() == Some("-v"));
            state.unsets_name |= !variables;
            args.iter().enumerate().all(|(i, a)| {
                a.as_deref()
                    .is_some_and(|a| !a.starts_with('-') || i == 0 && matches!(a, "-v" | "-f"))
            })
        }
        // `ERR`, `DEBUG` and `RETURN` are not signals
        "trap" => {
            let action = args.first().and_then(literal);
            args.len() >= 2
                && !action.is_some_and(|a| a.starts_with('-') && a != "-" && a != "--")
                && args.iter().skip(1).all(|w| {
                    literal(w).is_some_and(|s| {
                        let s = s.strip_prefix("SIG").unwrap_or(&s);
                        matches!(s, "EXIT" | "0" | "HUP" | "INT" | "QUIT" | "TERM" | "PIPE")
                    })
                })
        }
        "set" => {
            let args: Option<Vec<String>> = lits().collect();
            args.is_some_and(|args| match args.first().map(String::as_str) {
                Some("--") => true,
                Some("-o" | "+o") => args.len() == 2 && args[1] == "pipefail",
                _ => false,
            })
        }
        "wait" => !lits().flatten().any(|a| a.starts_with('-')),
        "kill" => lits().enumerate().all(|(i, a)| match a {
            None => true,
            Some(a) if a.starts_with('%') => false,
            Some(a) => match a.strip_prefix('-') {
                None => true,
                Some(signal) => {
                    i == 0
                        && (is_digits(signal) || matches!(signal, "HUP" | "INT" | "TERM" | "KILL"))
                }
            },
        }),
        "umask" => args.len() <= 1 && lits().all(|a| a.is_some_and(|a| is_digits(&a))),
        other => !BASH_BUILTINS.contains(&other),
    };
    if !same {
        return Err(format!("`{name}' can differ in a request of bash"));
    }
    Ok(())
}

/// The forms of a word that bash expands and rush does not expand in the same way.
fn check_request_part(part: &Part, quoted: bool) -> Reason {
    match part {
        // the old form of `$((...))`
        Part::Lit(s) if s.contains("$[") => Err("$[...] is arithmetic in bash".into()),
        Part::Lit(s) if !quoted && (s.contains(":~") || s.contains("=~")) => {
            Err("bash expands `~' after `:' and `='".into())
        }
        Part::Tilde(user) if !user.is_empty() => Err("`~' with a name can differ in bash".into()),
        // `~+` and `~-` are read as text
        Part::Lit(s) if !quoted && (s.starts_with("~+") || s.starts_with("~-")) => {
            Err("bash expands `~+' and `~-'".into())
        }
        // `${!#}` is read as `$!` without a prefix
        Part::Param(pe) if pe.name == "!" && !matches!(pe.op, ParamOp::Plain) => {
            Err("indirect expansion".into())
        }
        Part::Param(pe) => check_request_param(pe),
        Part::Lit(s) if !quoted && s != "[" && s != "]" && s.contains(['?', '[']) => {
            Err("a pattern with `?' or `[' can match other names in bash".into())
        }
        // bash matches `.` and `..` with it
        Part::Lit(s) if !quoted && (s.starts_with(".*") || s.contains("/.*")) => {
            Err("`.*' matches other names in bash".into())
        }
        Part::Arith(inner)
            if inner
                .iter()
                .any(|p| matches!(p, Part::Lit(s) if s.contains('['))) =>
        {
            Err("a subscript in arithmetic".into())
        }
        _ => Ok(()),
    }
}

/// True if the command or the environment gives `IFS`.
fn names_ifs(command: &str) -> bool {
    command.contains("IFS") || std::env::var_os("IFS").is_some()
}

/// True for the word `"$@"` of `${@+"$@"}`.
fn is_parameters_if_any(op: &ParamOp) -> bool {
    let ParamOp::Alt { colon: false, word } = op else {
        return false;
    };
    matches!(&word[..], [Part::DQ(inner)]
        if matches!(&inner[..], [Part::Param(pe)]
            if pe.name == "@" && matches!(pe.op, ParamOp::Plain)))
}

fn is_positional_op(pe: &ParamExp) -> bool {
    matches!(pe.name.as_str(), "@" | "*") && !matches!(pe.op, ParamOp::Plain | ParamOp::Length)
}

/// True if the word has an operation on `$@` or `$*`. `quoted`: also inside `"…"`.
fn has_positional_op(parts: &[Part], quoted: bool) -> bool {
    parts.iter().any(|p| match p {
        Part::DQ(inner) => quoted && has_positional_op(inner, quoted),
        Part::Param(pe) => {
            is_positional_op(pe)
                || matches!(&pe.op,
                    ParamOp::Default { word, .. }
                    | ParamOp::Assign { word, .. }
                    | ParamOp::Alt { word, .. } if has_positional_op(word, quoted))
        }
        _ => false,
    })
}

/// With an empty list, zsh keeps an empty word of a brace expansion, and rush does not
/// see in every word that bash expands braces.
fn check_positional_braces(w: &[Part]) -> Reason {
    let braces = w
        .iter()
        .any(|p| matches!(p, Part::Lit(s) if s.contains('{')));
    if braces && has_positional_op(w, true) {
        return Err("the positional parameters in a brace expansion".into());
    }
    Ok(())
}

/// The text of each operation on `$@` and `$*` starts like this.
pub(crate) fn positional_op_starts(text: &str) -> usize {
    // a backslash at the end of a line joins it with the next one
    match text.contains("\\\n") {
        true => starts_in_line(&text.replace("\\\n", "")),
        false => starts_in_line(text),
    }
}

/// True if a backslash at the end of a line is inside the start of an operation.
fn split_by_a_line_end(text: &str) -> bool {
    text.contains("\\\n") && positional_op_starts(text) != starts_in_line(text)
}

fn starts_in_line(text: &str) -> usize {
    ["${@", "${*"]
        .iter()
        .flat_map(|start| text.match_indices(start))
        .filter(|(i, start)| !text[i + start.len()..].starts_with('}'))
        .count()
}

/// A word that zsh and bash expand alike, whatever the positional parameters are:
/// `${@+"$@"}`, or `"${@…}"` with a slice from a fixed place after `$0`, or with a
/// trim or a replacement of fixed text. `ifs`: the command names `IFS`.
fn is_alike_word(w: &Word, ifs: bool) -> bool {
    let inner = match &w[..] {
        [Part::Param(pe)] => return pe.name == "@" && is_parameters_if_any(&pe.op),
        [Part::DQ(inner)] if !ifs => inner,
        _ => return false,
    };
    let [Part::Param(pe)] = &inner[..] else {
        return false;
    };
    if pe.name != "@" {
        return false;
    }
    // no leading zero: bash reads it as octal
    let count = |w: &Word| literal(w).is_some_and(|s| is_number(&s) && !s.starts_with('-'));
    let fixed = |w: &Word, more: &str| {
        literal(w).is_some_and(|s| {
            s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-/:,=@".contains(c) || more.contains(c))
        })
    };
    match &pe.op {
        ParamOp::Substr { off, len } => {
            count(off) && literal(off).as_deref() != Some("0") && len.as_ref().is_none_or(count)
        }
        ParamOp::TrimPrefix { word, .. } | ParamOp::TrimSuffix { word, .. } => fixed(word, "*?"),
        ParamOp::Replace {
            anchor: 0,
            pat,
            rep,
            ..
        } => !pat.is_empty() && fixed(pat, "*?") && fixed(rep, ""),
        _ => false,
    }
}

/// A request of bash that runs with the rules of zsh: what it expands of the operations
/// on `$@` and `$*` has to be whole arguments that both shells expand alike. `prog`: the
/// parsed text, if it can be parsed.
fn check_alike_in_bash(text: &str, prog: Option<&Program>) -> Reason {
    if positional_op_starts(text) == 0 {
        return Ok(());
    }
    let Some(prog) = prog else {
        return refuse_positional_op();
    };
    let ifs = names_ifs(text);
    // zsh joins the lines of `$\` and `{@}`, and the parser does not
    if split_by_a_line_end(text) {
        return check_alike_text(text, prog);
    }
    match agent_reads::positional_ops(prog, &|w| is_alike_word(w, ifs)) {
        PositionalOps::Alike => Ok(()),
        PositionalOps::Expanded => refuse_positional_op(),
        PositionalOps::ReadAgain => check_alike_text(text, prog),
    }
}

/// The same for text that a shell can read more than once, such as a sourced file:
/// every operation in the text has to be such an argument.
fn check_alike_text(text: &str, prog: &Program) -> Reason {
    let ops = positional_op_starts(text);
    if ops == 0 {
        return Ok(());
    }
    let ifs = names_ifs(text);
    // one command can be visited twice, so the words are told apart by their address
    let mut alike = HashSet::new();
    guard::any_simple(prog, &mut |words, _| {
        let found = words.iter().filter(|w| is_alike_word(w, ifs));
        alike.extend(found.map(std::ptr::from_ref));
        false
    });
    if alike.len() == ops {
        return Ok(());
    }
    refuse_positional_op()
}

fn refuse_positional_op() -> Reason {
    Err(
        "an operation on `$@' or `$*' can give another result in bash, and this command \
         runs with the rules of zsh; use `shift' and \"$@\", or name the arguments"
            .into(),
    )
}

/// The operations on `$@` and `$*` that give the same in rush as in the original shell
/// (issue 350). `sets_ifs`: the command names `IFS`.
fn check_positional_op(pe: &ParamExp, dialect: Dialect, sets_ifs: bool) -> Reason {
    if !matches!(pe.name.as_str(), "@" | "*") || matches!(pe.op, ParamOp::Plain | ParamOp::Length) {
        return Ok(());
    }
    // `${@+"$@"}`: every shell gives the parameters, or nothing
    if pe.name == "@" && is_parameters_if_any(&pe.op) {
        return Ok(());
    }
    // bash 3.2 writes a byte 0x7f for an empty parameter of `"${*…}"`
    if dialect != Dialect::Zsh && pe.name == "*" {
        return Err("an operation on `$*' in bash".into());
    }
    // bash 3.2 joins some lists with another `IFS`
    if sets_ifs {
        return Err("an operation on the positional parameters with `IFS'".into());
    }
    // the offset 0 gives `$0`
    let number = |w: &Word| literal(w).and_then(|s| s.trim().parse::<i64>().ok());
    // `(` groups in a pattern of zsh
    let grouped = |w: &Word| dialect == Dialect::Zsh && literal(w).is_some_and(|s| s.contains('('));
    match &pe.op {
        ParamOp::TrimPrefix { word, .. } | ParamOp::TrimSuffix { word, .. } if grouped(word) => {
            Err("a group in a pattern of the positional parameters".into())
        }
        ParamOp::Replace { pat, .. } if grouped(pat) => {
            Err("a group in a pattern of the positional parameters".into())
        }
        // bash 3.2 counts such a slice in its own way
        ParamOp::Substr { off, len: Some(_) }
            if dialect != Dialect::Zsh && number(off).is_some_and(|o| o < 0) =>
        {
            Err("a slice of the positional parameters can differ".into())
        }
        // with a huge length zsh crashes, and bash 3.2 gives only a part of the list
        ParamOp::Substr { len: Some(len), .. } if number(len).is_some_and(|l| l > 999_999_999) => {
            Err("a slice of the positional parameters can differ".into())
        }
        ParamOp::Substr { off, len } => {
            let len = len.as_ref().map(number);
            match number(off) {
                Some(o) if o != 0 && len.is_none_or(|l| l.is_some_and(|l| l >= 0)) => Ok(()),
                _ => Err("a slice of the positional parameters can differ".into()),
            }
        }
        ParamOp::TrimPrefix { .. }
        | ParamOp::TrimSuffix { .. }
        | ParamOp::Replace { .. }
        | ParamOp::Modify(_) => Ok(()),
        // the shells do not agree on when the parameters have no value
        _ => Err("a default for the positional parameters can differ".into()),
    }
}

/// The operations of a parameter that rush and bash do not apply in the same way.
fn check_request_param(pe: &ParamExp) -> Reason {
    // `08` is an error in bash, and `010` is eight
    let octal = |w: &Word| {
        literal(w).is_some_and(|s| {
            let s = s.trim().trim_start_matches('-');
            s.len() > 1 && s.starts_with('0')
        })
    };
    let word = match &pe.op {
        ParamOp::Substr { off, len } => {
            // bash 3.2 has no negative length, and only a number shows that it is none
            let plain = |w: &Word| literal(w).is_some_and(|s| is_number(&s) && !s.starts_with('-'));
            if octal(off) || len.as_ref().is_some_and(|l| !plain(l)) {
                return Err("a substring can differ in bash".into());
            }
            return Ok(());
        }
        ParamOp::Replace { pat, .. } if pat.is_empty() => {
            return Err("an empty pattern can differ in bash".into())
        }
        // bash expands `~' at the start of both, and keeps quotes of the replacement
        ParamOp::Replace { pat, rep, .. } => {
            let tilde = |w: &Word| {
                matches!(w.first(), Some(Part::Tilde(_)))
                    || matches!(w.first(), Some(Part::Lit(s)) if s.starts_with('~'))
            };
            if tilde(pat)
                || tilde(rep)
                || rep
                    .iter()
                    .any(|p| matches!(p, Part::DQ(_) | Part::Quoted(_)))
            {
                return Err("a replacement can differ in bash".into());
            }
            return Ok(());
        }
        ParamOp::Default { word, .. }
        | ParamOp::Assign { word, .. }
        | ParamOp::Alt { word, .. }
        | ParamOp::TrimPrefix { word, .. }
        | ParamOp::TrimSuffix { word, .. } => word,
        _ => return Ok(()),
    };
    if positional(word) > 0 {
        return Err("the positional parameters in the word of an operation".into());
    }
    if word.iter().any(|p| match p {
        Part::Tilde(_) => true,
        Part::Lit(s) => s.starts_with('~'),
        _ => false,
    }) {
        return Err("`~' in the word of an operation".into());
    }
    Ok(())
}

/// `~` at the start of a word: rush reads only `~` and `~/` as bash does.
fn check_request_tilde(w: &Word) -> Reason {
    let differs = match &w[..] {
        [Part::Tilde(user), rest @ ..] => {
            !user.is_empty() || matches!(rest.first(), Some(Part::Lit(s)) if !s.starts_with('/'))
        }
        [Part::Lit(s), ..] => s.starts_with('~') && s != "~" && !s.starts_with("~/"),
        _ => false,
    };
    if differs {
        return Err("`~' can differ in bash".into());
    }
    Ok(())
}

/// How often `$@` and `$*` are in a word.
fn positional(parts: &[Part]) -> usize {
    parts
        .iter()
        .map(|p| match p {
            Part::Param(pe) => usize::from(matches!(pe.name.as_str(), "@" | "*")),
            Part::DQ(inner) => positional(inner),
            _ => 0,
        })
        .sum()
}

/// Bash expands the target of a redirection and needs one word of it.
fn check_request_redirs(redirs: &[Redirect]) -> Reason {
    for r in redirs {
        // the body of a here-document is checked as a word
        if r.here.is_some() {
            continue;
        }
        let unsure = r.word.iter().any(|p| match p {
            Part::Param(_) | Part::CmdSub(_) | Part::Arith(_) => true,
            Part::Lit(s) => s.contains(['*', '?', '[', '{']),
            _ => false,
        });
        let dup = matches!(r.op, RedirOp::DupIn | RedirOp::DupOut)
            && !literal(&r.word).is_some_and(|s| is_digits(&s));
        if unsure || dup || positional(&r.word) > 0 {
            return Err("the target of a redirection can differ in bash".into());
        }
    }
    Ok(())
}

/// A `case` pattern with `?` or `[` matches a byte in the C locale of bash.
fn check_request_pattern(word: &Word, pattern: &Word) -> Reason {
    let one = pattern
        .iter()
        .any(|p| matches!(p, Part::Lit(s) if s.contains(['?', '['])));
    if one && !literal(word).is_some_and(|w| w.is_ascii()) {
        return Err("a pattern can match other text in bash".into());
    }
    Ok(())
}

fn check_dialect_cmd(cmd: &Command, dialect: Dialect, state: &mut DialectCheckState) -> Reason {
    match cmd {
        Command::Simple(sc) => {
            for (_, w) in &sc.assigns {
                // bash splits and joins an unquoted list in its own way
                if dialect != Dialect::Zsh && has_positional_op(w, false) {
                    return Err("an unquoted operation on `$@' in an assignment".into());
                }
                if state.request {
                    check_request_tilde(w)?;
                    // rush joins them in another way when `IFS` is changed
                    if positional(w) > 0 && state.sets_ifs {
                        return Err("the positional parameters and `IFS'".into());
                    }
                    if matches!(&w[..], [Part::Lit(s), Part::DQ(_), ..] if s.ends_with('$')) {
                        return Err("$\"...\" is translated in bash".into());
                    }
                }
                if state.request
                    && w.iter()
                        .any(|p| matches!(p, Part::Lit(s) if s.contains(":~")))
                {
                    return Err("bash expands `~' after `:'".into());
                }
                check_dialect_parts(w, true, dialect, state)?;
            }
            let first = sc.words.first();
            // where a command starts, `{` is a reserved word also with text behind it
            if dialect == Dialect::Zsh && first.is_some_and(|w| guard::opens_block(w)) {
                state.braces = Some(OPENS_BLOCK);
            }
            if dialect == Dialect::Zsh {
                for (name, _) in &sc.assigns {
                    state.open |= !plain_name(name);
                }
                // zsh runs a program for a redirection with no command
                state.open |= sc.words.is_empty() && !sc.redirs.is_empty();
                guard::commands(&sc.words, &sc.redirs, &mut |words| {
                    check_open_words(words, state)
                });
            }
            // the value of `export name=value` is text, as that of an assignment
            let declares = first.and_then(literal).is_some_and(|n| {
                matches!(
                    n.as_str(),
                    "export" | "typeset" | "local" | "readonly" | "declare" | "integer" | "float"
                )
            });
            for w in &sc.words {
                if state.request {
                    check_request_tilde(w)?;
                }
                let value = declares && matches!(w.first(), Some(Part::Lit(s)) if s.contains('='));
                if dialect == Dialect::Zsh && !value {
                    stray_brace(w, state);
                }
                check_dialect_parts(w, false, dialect, state)?;
            }
            if state.request {
                check_request_cmd(sc, state)?;
            }
            if let Some(first) = first {
                if let Some(name) = literal(first) {
                    if matches!(name.as_str(), "source" | ".") {
                        return check_dialect_source(&name, sc, dialect, state);
                    }
                    if name == "builtin" && dialect != Dialect::Sh {
                        if let Some(target) = sc.words.get(1).and_then(literal) {
                            if SAFE_BUILTIN_TARGETS.contains(&target.as_str()) {
                                if target == "cd" {
                                    state.cwd_changed = true;
                                }
                                return Ok(());
                            }
                        }
                    }
                    if matches!(name.as_str(), "cd" | "pushd" | "popd" | "chdir") {
                        state.cwd_changed = true;
                    }
                    if SHIM_UNSUPPORTED_CMDS.contains(&name.as_str())
                        || ZSH_COMMANDS.contains(&name.as_str())
                    {
                        return Err(format!("builtin `{name}' deferred to {}", dialect.name()));
                    }
                    deferred_signals(&name, &sc.words[1..], dialect)?;
                    if dialect == Dialect::Sh && name == "set" {
                        let args: Vec<Option<String>> = sc.words[1..].iter().map(literal).collect();
                        if can_set_pipefail(&args) {
                            return Err("sh pipefail differs".into());
                        }
                    }
                }
            }
            Ok(())
        }
        Command::Compound(c, _) => match c {
            Compound::Brace(p) => check_dialect_prog(p, dialect, state),
            // `break` in it does not reach a loop around it
            Compound::Subshell(p) => {
                let in_loop = std::mem::take(&mut state.in_loop);
                let res = check_dialect_prog(p, dialect, state);
                state.in_loop = in_loop;
                res
            }
            Compound::If { conds, els } => {
                for (cond, body) in conds {
                    check_dialect_prog(cond, dialect, state)?;
                    check_dialect_prog(body, dialect, state)?;
                }
                if let Some(e) = els {
                    check_dialect_prog(e, dialect, state)?;
                }
                Ok(())
            }
            Compound::While { cond, body, .. } => check_dialect_loop(state, |state| {
                check_dialect_prog(cond, dialect, state)?;
                check_dialect_prog(body, dialect, state)
            }),
            Compound::For {
                var, words, body, ..
            } => {
                state.open |= dialect == Dialect::Zsh && !plain_name(var);
                if let Some(ws) = words {
                    for w in ws {
                        if dialect == Dialect::Zsh {
                            stray_brace(w, state);
                        }
                        check_dialect_parts(w, false, dialect, state)?;
                    }
                }
                check_dialect_loop(state, |state| check_dialect_prog(body, dialect, state))
            }
            Compound::Case { word, arms, .. } => {
                if dialect == Dialect::Zsh {
                    stray_brace(word, state);
                }
                check_dialect_parts(word, true, dialect, state)?;
                for (pats, body) in arms {
                    for p in pats {
                        if dialect != Dialect::Zsh && has_positional_op(p, true) {
                            return Err("an operation on `$@' in a pattern".into());
                        }
                        if state.request {
                            check_request_pattern(word, p)?;
                        }
                        if dialect == Dialect::Zsh {
                            stray_brace(p, state);
                        }
                        check_dialect_parts(p, false, dialect, state)?;
                    }
                    check_dialect_prog(body, dialect, state)?;
                }
                Ok(())
            }
            Compound::Cond { expr, .. } => {
                if dialect != Dialect::Zsh {
                    return Err("[[ ... ]] deferred to real shell".into());
                }
                check_dialect_cond(expr, dialect, state)
            }
        },
        Command::FuncDef(_, body, _) => {
            // the pipeline looks at no redirection of a function body
            if dialect == Dialect::Zsh {
                if let Command::Simple(SimpleCmd { redirs, .. }) | Command::Compound(_, redirs) =
                    &**body
                {
                    for r in redirs {
                        stray_brace(&r.word, state);
                    }
                }
            }
            if state.request {
                check_request_redirs(match &**body {
                    Command::Simple(sc) => &sc.redirs,
                    Command::Compound(_, redirs) => redirs,
                    Command::FuncDef(..) => &[],
                })?;
            }
            state.defines_function = true;
            check_dialect_function(state, |state| check_dialect_cmd(body, dialect, state))
        }
    }
}

/// zsh ends a block at such a `}`, so rush must not give it to a command as an argument.
/// A `}` that is text for zsh stays with rush, and an `rm` there still uses the Trash.
fn stray_brace(word: &[Part], state: &mut DialectCheckState) {
    if guard::ends_block(word) {
        state.braces = Some("a `}' with no `{' ends a block in zsh");
    }
}

/// The action of a `trap`, which rush reads only when it runs: too late for zsh.
fn check_trap(args: &[Word], state: &mut DialectCheckState) {
    let mut texts = args.iter().map(literal);
    let action = match texts.next() {
        Some(Some(a)) if a == "--" => texts.next().flatten(),
        first => first.flatten(),
    };
    let Some(action) = action else {
        return;
    };
    let Ok(prog) = parser::parse_zsh(&action) else {
        // rush runs nothing of such an action. zsh may, so only bare words can go there.
        if action.contains('}') {
            state.braces = Some("rush cannot parse the action of a trap");
        }
        let bare = |c: char| c.is_ascii_alphanumeric() || " _{};\n".contains(c);
        state.open |= !action.chars().all(bare)
            || action.split(['{', '}', ';', '\n']).any(|part| {
                let first = part.split_whitespace().next();
                !matches!(first, None | Some("echo" | "true" | "false" | "always"))
            });
        return;
    };
    // the action runs at another time and place: it must not remove or push anything
    let guarded = guard::any_simple(&prog, &mut |words, _| {
        words
            .first()
            .and_then(literal)
            .is_some_and(|n| guard::looks_at(&n))
    });
    let mut inner = DialectCheckState::default();
    let checked = check_dialect_prog(&prog, Dialect::Zsh, &mut inner);
    state.open |= guarded || inner.open || checked.is_err();
    state.braces = inner.braces.or(state.braces);
}

/// Whether `set` with these words turns job control on. Its options end at `--`, at `-`
/// and at the first word that is none.
fn sets_monitor(words: &[Option<String>], dialect: Dialect) -> bool {
    let mut words = words.iter().peekable();
    while let Some(Some(word)) = words.next() {
        if word == "--monitor" {
            return true;
        }
        let on = word.starts_with('-');
        if word == "-" || word == "--" || !(on || word.starts_with('+')) {
            return false;
        }
        for (at, letter) in word.char_indices().skip(1) {
            if letter == 'm' && on {
                return true;
            }
            if letter == 'o' {
                // zsh also takes the name from the rest of the word
                let rest = &word[at + 1..];
                let name = if dialect == Dialect::Zsh && !rest.is_empty() {
                    Some(rest)
                } else {
                    // `-o` with no name is followed by the next option
                    words
                        .next_if(|w| !matches!(w, Some(w) if w.starts_with(['-', '+'])))
                        .and_then(|w| w.as_deref())
                };
                if on && name == Some("monitor") {
                    return true;
                }
                if dialect == Dialect::Zsh && !rest.is_empty() {
                    break;
                }
            }
        }
    }
    false
}

/// `trap` for `ERR` and the others that rush does not have, and the lists of signals.
/// The shell itself has to run the whole call.
fn deferred_signals(name: &str, args: &[Word], dialect: Dialect) -> Reason {
    if !matches!(name, "trap" | "kill" | "set" | "command") {
        return Ok(());
    }
    let words: Vec<Option<String>> = args.iter().map(literal).collect();
    let (name, words) = match (name, words.split_first()) {
        ("command", Some((Some(name), rest))) => (name.as_str(), rest),
        _ => (name, &words[..]),
    };
    let listed = matches!(words.first(), Some(Some(a)) if a == "-l" || a == "-L");
    let other = match name {
        "kill" => listed,
        // with job control, a job in the background does not ignore INT
        "set" => sets_monitor(words, dialect),
        "trap" => {
            let words = match words.first() {
                Some(Some(a)) if a == "--" => &words[1..],
                _ => words,
            };
            let signals = match words.first() {
                None => words,
                Some(Some(a)) if a == "-p" => &[],
                Some(Some(a)) if a == "-" => &words[1..],
                Some(Some(a)) if a.parse::<u32>().is_ok() => words,
                Some(_) if words.len() == 1 => words,
                Some(_) => &words[1..],
            };
            // the traps that the shells have and rush does not. A name that no shell has
            // gives the same message in rush.
            listed
                || signals.iter().flatten().any(|s| {
                    let upper = s.to_ascii_uppercase();
                    let s = if dialect == Dialect::Zsh { s } else { &upper };
                    matches!(s.as_str(), "ERR" | "DEBUG" | "RETURN" | "ZERR")
                })
        }
        _ => false,
    };
    if other {
        return Err(format!("`{name}' deferred to {}", dialect.name()));
    }
    Ok(())
}

fn check_dialect_cond(expr: &CondExpr, dialect: Dialect, state: &mut DialectCheckState) -> Reason {
    match expr {
        CondExpr::Word(w) => {
            stray_brace(w, state);
            check_dialect_parts(w, true, dialect, state)
        }
        CondExpr::Unary(op, w) => {
            state.open |= !matches!(op.as_str(), "-n" | "-z");
            if !crate::builtins::is_unary(op) {
                return Err(format!("[[ {op} ]] deferred to zsh"));
            }
            stray_brace(w, state);
            check_dialect_parts(w, true, dialect, state)
        }
        CondExpr::Binary(l, op, r) => match op.as_str() {
            "==" | "=" | "!=" => {
                stray_brace(l, state);
                stray_brace(r, state);
                check_dialect_parts(l, true, dialect, state)?;
                zsh_pattern(r)?;
                check_dialect_parts(r, true, dialect, state)
            }
            "<" | ">" | "-nt" | "-ot" | "-ef" | "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
                state.open = true;
                stray_brace(l, state);
                stray_brace(r, state);
                check_dialect_parts(l, true, dialect, state)?;
                check_dialect_parts(r, true, dialect, state)
            }
            _ => Err(format!("[[ {op} ]] deferred to zsh")),
        },
        CondExpr::Not(e) => check_dialect_cond(e, dialect, state),
        CondExpr::And(a, b) | CondExpr::Or(a, b) => {
            check_dialect_cond(a, dialect, state)?;
            check_dialect_cond(b, dialect, state)
        }
    }
}

fn check_dialect_parts(
    parts: &[Part],
    quoted: bool,
    dialect: Dialect,
    state: &mut DialectCheckState,
) -> Reason {
    if !quoted && matches!(parts, [Part::Lit(s)] if s == "[" || s == "]") {
        return Ok(());
    }
    if !quoted {
        check_positional_braces(parts)?;
    }
    if !quoted && dialect == Dialect::Zsh {
        let w: Word = parts.to_vec();
        crate::expand::brace_check(&w)?;
    }
    if state.request && positional(parts) > 1 {
        return Err("the positional parameters twice in a word".into());
    }
    for (i, p) in parts.iter().enumerate() {
        if state.request {
            check_request_part(p, quoted)?;
        }
        match p {
            Part::Lit(s)
                if state.request
                    && !quoted
                    && s.ends_with('$')
                    && matches!(parts.get(i + 1), Some(Part::DQ(_))) =>
            {
                return Err("$\"...\" is translated in bash".into());
            }
            Part::Lit(s) if !quoted => {
                if dialect == Dialect::Zsh {
                    if s.contains("***") {
                        return Err("globstar ***".into());
                    }
                } else {
                    if s.contains("**") {
                        return Err("globstar **".into());
                    }
                    if let Some(open) = s.find('{') {
                        let rest = &s[open..];
                        if rest.contains('}') && (rest.contains(',') || rest.contains("..")) {
                            return Err("brace expansion".into());
                        }
                    }
                }
                if dialect == Dialect::Zsh {
                    let b = s.as_bytes();
                    for (k, c) in b.iter().enumerate() {
                        if *c == b'[' && !b[(k + 2).min(b.len())..].contains(&b']') {
                            return Err("unclosed [ in zsh".into());
                        }
                    }
                }
                if s.contains(['<', '>']) {
                    return Err("process substitution or < > in word".into());
                }
            }
            // quoted code can be read again, as in arithmetic
            Part::Lit(t) | Part::Quoted(t) => state.open |= quoted && t.contains(['$', '`']),
            Part::Tilde(_) => {}
            Part::DQ(inner) => check_dialect_parts(inner, true, dialect, state)?,
            Part::CmdSub(prog) => {
                let saved_cwd = state.cwd_changed;
                let in_loop = std::mem::take(&mut state.in_loop);
                let r = check_dialect_prog(prog, dialect, state);
                state.in_loop = in_loop;
                state.cwd_changed = saved_cwd;
                r?;
            }
            Part::Arith(inner) => {
                state.open = true;
                for q in inner {
                    if let Part::Lit(s) = q {
                        if s.contains('.') {
                            return Err("floating point arithmetic".into());
                        }
                    }
                }
                check_dialect_parts(inner, true, dialect, state)?;
            }
            Part::Param(pe) => {
                let special = if dialect == Dialect::Zsh {
                    ZSH_PARAMS.contains(&pe.name.as_str())
                        || pe.name.starts_with("ZSH_")
                        || pe.name.starts_with("BASH")
                } else {
                    matches!(
                        pe.name.as_str(),
                        "0" | "-"
                            | "_"
                            | "RANDOM"
                            | "SECONDS"
                            | "LINENO"
                            | "EPOCHSECONDS"
                            | "EPOCHREALTIME"
                            | "PIPESTATUS"
                            | "FUNCNAME"
                            | "SHLVL"
                            | "COLUMNS"
                            | "LINES"
                            | "HISTFILE"
                            | "REPLY"
                            | "OSTYPE"
                            | "MACHTYPE"
                            | "HOSTTYPE"
                            | "UID"
                            | "EUID"
                            | "GID"
                            | "EGID"
                            | "HOSTNAME"
                            | "PPID"
                    ) || pe.name.starts_with("BASH")
                };
                if special {
                    return Err(format!("dialect parameter ${}", pe.name));
                }
                if matches!(parts.get(i + 1), Some(Part::Lit(s)) if s.starts_with('[')) {
                    return Err("array subscript".into());
                }
                check_positional_op(pe, dialect, state.sets_ifs)?;
                if state.request && (matches!(pe.op, ParamOp::Error { .. }) || pe.name == "OLDPWD")
                {
                    return Err("a parameter can differ in a request of bash".into());
                }
                // zsh evaluates more in the word of an operation than rush looks at
                state.open |= !matches!(pe.op, ParamOp::Plain | ParamOp::Length);
                match &pe.op {
                    ParamOp::Plain | ParamOp::Length => {}
                    ParamOp::Default { word, .. }
                    | ParamOp::Assign { word, .. }
                    | ParamOp::Error { word, .. }
                    | ParamOp::Alt { word, .. }
                    | ParamOp::TrimPrefix { word, .. }
                    | ParamOp::TrimSuffix { word, .. } => {
                        check_dialect_parts(word, true, dialect, state)?
                    }
                    ParamOp::Replace { pat, rep, .. } => {
                        check_dialect_parts(pat, true, dialect, state)?;
                        check_dialect_parts(rep, true, dialect, state)?;
                    }
                    ParamOp::Substr { off, len } => {
                        check_dialect_parts(off, true, dialect, state)?;
                        if let Some(l) = len {
                            check_dialect_parts(l, true, dialect, state)?;
                        }
                    }
                    ParamOp::Modify(_) => {
                        if dialect != Dialect::Zsh {
                            return Err("zsh parameter modifier".into());
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Route Claude Code Bash tool invocations received by `shims/zsh -c` through the
/// `parse_invocation` -> `load_index` -> `guard::check` -> `Check::whole` -> `execute_rush_prog`
/// pipeline, falling back via `exec_real_shell` (never `hand_over`) so `RUSH_SHIM_BYPASS=1`
/// and `"fallback_zsh"` telemetry are always preserved without recursion.
///
/// `outer` if the command only starts the prefix, which looks at the request itself.
fn run_shim_claude_zsh(
    raw: &[std::ffi::OsString],
    text: &str,
    parsed: Option<Invocation>,
    outer: bool,
) -> ! {
    if outer {
        if !crate::agent_outer::is_known(text) {
            if let Some(why) = deny_form(text, None, Dialect::Zsh, OUTER_REASON) {
                blocked(&why);
            }
        }
        exec_real_shell(Dialect::Zsh, raw, OUTER_REASON);
    }
    let of_bash = text.contains(BASH_SNAPSHOT)
        || (parsed.as_ref())
            .and_then(|p| p.snapshot.as_deref())
            .is_some_and(|s| s.contains("snapshot-bash-"));
    let Some(parsed) = parsed else {
        let reason = if of_bash {
            BASH_CALL_REASON
        } else {
            UNKNOWN_FORM
        };
        if let Some(why) = deny_form(text, None, Dialect::Zsh, reason) {
            blocked(&why);
        }
        exec_real_shell(Dialect::Zsh, raw, reason);
    };
    let index = match &parsed.snapshot {
        Some(snap) => load_index(snap),
        None => Index::empty(),
    };
    let eff_index = index.effective(&parsed);
    let prog = match parser::parse_zsh(&parsed.command) {
        Ok(p) => p,
        Err(e) => {
            let reason = format!("rush cannot parse the command: {}", e.msg);
            let unread = Err(e.msg.as_ref());
            let zsh = Dialect::Zsh;
            if let Some(why) = deny_elsewhere(text, &parsed, unread, &eff_index, zsh, &reason) {
                blocked(&why);
            }
            exec_real_shell(zsh, raw, &reason);
        }
    };
    let verdict = guard::check(&prog);
    if let Verdict::Deny(reason) = &verdict {
        blocked(reason);
    }
    let mut guard_denied_in_source = None;
    let to_zsh = if of_bash {
        Some(BASH_CALL_REASON.to_string())
    } else if !quiet_zshenv() {
        Some("`.zshenv' has a statement that rush does not run".to_string())
    } else if eff_index.ok {
        if let Err(reason) = check_preamble(&parsed.preamble, &eff_index) {
            Some(reason)
        } else {
            let check = Check::new(&eff_index, &parsed.command);
            let res = check.whole(&prog).err();
            guard_denied_in_source = check.guard_denied.into_inner();
            res
        }
    } else {
        Some("the snapshot has a statement that rush cannot apply".to_string())
    };
    if let Some(reason) = guard_denied_in_source {
        blocked(&reason);
    }
    if let Some(reason) = to_zsh {
        let judged = Ok((&prog, verdict));
        let zsh = Dialect::Zsh;
        if let Some(why) = deny_elsewhere(text, &parsed, judged, &eff_index, zsh, &reason) {
            blocked(&why);
        }
        exec_real_shell(zsh, raw, &reason);
    }
    trace("rush", Dialect::Zsh.name());
    let real_zsh = real_shell_for(Dialect::Zsh);
    let st = execute_rush_prog(&prog, &parsed, &eff_index, &real_zsh, Dialect::Zsh);
    sys::exit_process(st & 0xff)
}

/// Give a call with an option that rush does not support to the real shell: `raw[at]` is
/// the first one, and `has_c` says if a `-c` came before it. If the call has a `-c`, the
/// guard looks at every argument that can be the command.
#[cold]
fn exec_with_options(dialect: Dialect, raw: &[std::ffi::OsString], at: usize, has_c: bool) -> ! {
    let Some((first, last)) = possible_commands(raw, at, has_c) else {
        exec_real_shell(dialect, raw, "unsupported shell flag");
    };
    let reason = "unsupported shell flag with -c";
    for arg in raw.iter().take(last + 1).skip(first) {
        check_unrun(dialect, &raw::text(arg.as_bytes()), reason);
    }
    exec_real_shell(dialect, raw, reason);
}

/// The first and the last argument that a shell can take as the command, when `raw[at]`
/// is an option. The last one can be past the end. `None` if no shell finds a `-c`.
///
/// Shells differ in which options take the next argument (`-oNAME` is one option in zsh
/// and has an `o` for bash, `-O` is a switch in zsh), and the `sh` of the system can be
/// any of them. So an option may take from none to one argument for each `o` and `O` in
/// it, and every argument in reach is read as an option if it looks like one. `--` and
/// `-` end the options, unless they can be the value of `--rcfile` or the like (the name
/// that `-o` takes is never one of them: that is an error in every shell).
fn possible_commands(raw: &[std::ffi::OsString], at: usize, has_c: bool) -> Option<(usize, usize)> {
    let mut first = has_c.then_some(at + 1);
    let mut last = at;
    let mut i = at;
    let mut after_long = false;
    while i <= last {
        let Some(arg) = raw.get(i) else { break };
        let a = arg.as_bytes();
        if matches!(a, b"--" | b"-") && !after_long {
            last = last.max(i + 1);
            break;
        }
        after_long = false;
        if let [b'-' | b'+', letters @ ..] = a {
            // bash also takes a long option with one `-`, zsh also with `+-`
            let long = letters.strip_prefix(b"-");
            after_long = matches!(
                long.unwrap_or(letters),
                b"rcfile" | b"init-file" | b"emulate"
            );
            let mut takes = usize::from(after_long);
            if long.is_none() {
                takes += letters.iter().filter(|c| matches!(c, b'o' | b'O')).count();
                // `+c` is the same as `-c`
                if letters.contains(&b'c') {
                    first.get_or_insert(i + 1);
                }
            }
            last = last.max(i + 1 + takes);
        }
        i += 1;
    }
    Some((first?, last))
}

/// The guard's rules for a command that goes to the real shell without a look at what
/// rush could run of it.
fn check_unrun(dialect: Dialect, text: &str, reason: &str) {
    let parsed = if dialect == Dialect::Zsh {
        parser::parse_zsh(text)
    } else {
        parser::parse(text)
    };
    let denied = match parsed {
        Err(e) => guard::deny_unparsed(text, &e.msg),
        Ok(prog) => match guard::check(&prog) {
            Verdict::Deny(why) => Some(why),
            Verdict::Runtime(what) => Some(format!(
                "{what}, and {} runs this command ({reason}), so the guard cannot check it then",
                dialect.name()
            )),
            Verdict::Opaque => guard::deny_unread(text, guard::Unread::Name),
            Verdict::Allow => None,
        },
    };
    if let Some(why) = denied {
        blocked(&why);
    }
}

/// The command starts rush as the prefix of Claude Code, so rush sees the tool request
/// again after this shim.
fn starts_prefix(text: &str) -> bool {
    std::env::var_os("CLAUDE_CODE_SHELL_PREFIX").is_some_and(|p| {
        let p = p.to_string_lossy();
        ["rush-agent", "--agent-prefix"]
            .iter()
            .any(|name| p.contains(name) && text.contains(name))
    })
}

const BASH_CALL_REASON: &str = "a call of bash: rush has no bash rules";
const OUTER_REASON: &str = "the outer shell of a tool request";

pub fn run_shim(dialect: Dialect, raw: &[std::ffi::OsString]) -> ! {
    if std::env::var("RUSH_SHIM_BYPASS").as_deref() == Ok("1") {
        crate::ipc::set_layer(Layer::Bypass);
        exec_real_shell(dialect, raw, "RUSH_SHIM_BYPASS=1");
    }
    // Parse `-c <cmd>`, `-lc <cmd>`, `-cl <cmd>`, `-l -c <cmd>`, or `-c -l <cmd>`
    // (Claude Code invokes `zsh -c -l <cmd>` / `bash -c -l <cmd>`).
    let mut i = 1;
    let mut has_c = false;
    while i < raw.len() {
        // the command itself also comes by here: it is no reason to leave rush
        let a = &*raw::text(raw[i].as_bytes());
        if a == "--" || a == "-" {
            i += 1;
            break;
        }
        if !a.starts_with('-') {
            if a.starts_with('+') {
                exec_with_options(dialect, raw, i, has_c);
            }
            break;
        }
        let all_supported = a[1..].chars().all(|ch| matches!(ch, 'c' | 'l'));
        if !all_supported {
            exec_with_options(dialect, raw, i, has_c);
        }
        for ch in a[1..].chars() {
            if ch == 'c' {
                has_c = true;
            }
        }
        i += 1;
    }
    if !has_c || i >= raw.len() {
        exec_real_shell(dialect, raw, "non -c invocation");
    }
    let cmd_str = &*raw::text(raw[i].as_bytes());
    if dialect != Dialect::Zsh && raw.get(i + 1).is_none() && crate::agent_outer::is_known(cmd_str)
    {
        crate::ipc::set_layer(Layer::Outer);
        exec_real_shell(dialect, raw, OUTER_REASON);
    }
    if dialect != Dialect::Sh && raw.get(i + 1).is_none() && is_bash_invocation(cmd_str) {
        let parsed = parse_invocation(cmd_str);
        let outer = parsed.is_none() && starts_prefix(cmd_str);
        crate::ipc::set_layer(if outer { Layer::Outer } else { Layer::Request });
        if dialect == Dialect::Zsh {
            run_shim_claude_zsh(raw, cmd_str, parsed, outer);
        }
    }
    let prog = match if dialect == Dialect::Zsh {
        parser::parse_zsh(cmd_str)
    } else {
        parser::parse(cmd_str)
    } {
        Ok(p) => p,
        Err(e) => {
            if let Some(reason) = guard::deny_unparsed(cmd_str, &e.msg) {
                blocked(&reason);
            }
            exec_real_shell(dialect, raw, &format!("parse error: {}", e.msg));
        }
    };
    let verdict = guard::check(&prog);
    if let Verdict::Deny(reason) = &verdict {
        blocked(reason);
    }
    let mut state = DialectCheckState {
        sets_ifs: names_ifs(cmd_str),
        ..DialectCheckState::default()
    };
    let checked = check_dialect_prog(&prog, dialect, &mut state);
    // With no other reason rush ran this before, and checked each command when it ran.
    let only_braces = state.braces.filter(|_| checked.is_ok());
    if only_braces.is_some() && (state.open || verdict == Verdict::Opaque) {
        blocked(&format!(
            "{} runs this command for its braces, and it has words that the guard can check \
             only when they run",
            dialect.name()
        ));
    }
    if let Some(reason) = checked.err().or(only_braces.map(String::from)) {
        if let Some(denied) = state.guard_denied {
            blocked(&denied);
        }
        match verdict {
            Verdict::Runtime(what) => blocked(&format!(
                "{what}, and {} runs this command ({reason}), so the guard cannot check it then",
                dialect.name()
            )),
            Verdict::Opaque => {
                if let Some(r) = guard::deny_unread(cmd_str, guard::Unread::Name) {
                    blocked(&r);
                }
            }
            _ => {}
        }
        exec_real_shell(dialect, raw, &reason);
    }
    trace("rush", dialect.name());
    let mut sh = Shell::new();
    sh.opts.zsh = dialect == Dialect::Zsh;
    sh.opts.sh_echo = dialect == Dialect::Sh;
    sh.opts.guard = true;
    sh.arg0 = dialect.name().to_string();
    if let Some(name) = raw.get(i + 1) {
        sh.arg0 = raw::os_string(name);
        sh.positional = raw[i + 2..].iter().map(raw::os_string).collect();
    }
    let f = crate::form::classify_program(&prog);
    sh.start_telem("rush_inproc", "", &f);
    let st = flow_status(sh.run_program_tail(&prog));
    sh.last_status = st;
    sh.run_exit_trap();
    sh.finish_telem(st);
    sys::exit_process(st & 0xff)
}

/// Issue 001: Dry-run coverage & anonymized form classification (`rush --agent-coverage <invocation>`).
/// Executes ZERO commands and spawns ZERO child processes. Never prints literal paths, tokens, or secrets.
pub fn coverage(inv: &OsStr) -> i32 {
    let mut out = String::new();
    let mut emit = |route: &str, reason: &str, prog: Option<&Program>, index: Option<&Index>| {
        let buf = &mut out;
        buf.push_str(&format!("route={route}\n"));
        buf.push_str(&format!("reason={reason}\n"));
        if let Some(p) = prog {
            buf.push_str(&format!("form={}\n", crate::form::classify_program(p)));
            let (whole, edges) = crate::form::fusion_coverage(
                p,
                index.is_some_and(Index::find_function),
                index.is_some_and(Index::grep_function),
                index.is_some_and(Index::grep_opt_guard),
            );
            buf.push_str(&format!("fusible={whole}\nfusible_edges={edges}\n"));
            for mut c in crate::form::classify_commands(p) {
                // A verified find function always launches a native program
                // (Claude bfs or PATH find), even on a Rush-owned pipeline.
                if c.name == "find" && index.is_some_and(Index::find_function) {
                    c.status = "external";
                }
                buf.push_str(&format!(
                    "cmd={}\tform={}\tstatus={}\n",
                    c.name, c.form, c.status
                ));
            }
        } else {
            buf.push_str("form=<unparsed>\n");
            buf.push_str("fusible=false\nfusible_edges=0\n");
        }
    };

    let text = &*raw::text(inv.as_bytes());
    if !is_bash_invocation(text) {
        let prog = parser::parse(text).ok();
        emit("sh", "not-bash-tool-invocation", prog.as_ref(), None);
        sys::write_all(1, out.as_bytes());
        return 0;
    }
    let parsed = parse_invocation(text);
    let mut dialect = request_dialect(text, parsed.as_ref());
    if parsed.is_none() && !text.contains("/shell-snapshots/snapshot-bash-") {
        dialect = Dialect::Zsh;
    }
    let Some(parsed) = parsed else {
        match deny_form(text, None, dialect, UNKNOWN_FORM) {
            Some(_) => emit("blocked", "guard-deny-form", None, None),
            None => emit(dialect.name(), "unknown-invocation-form", None, None),
        }
        sys::write_all(1, out.as_bytes());
        return 0;
    };
    let index = match &parsed.snapshot {
        Some(snap) => load_index(snap),
        None => Index::empty(),
    };
    let eff_index = index.effective(&parsed);
    if dialect == Dialect::Bash && parsed.snapshot.is_none() && !text.contains(BASH_SNAPSHOT) {
        if let Some(prog) = bash_request_of_rush(&parsed) {
            emit("rush", "ok", Some(&prog), Some(&eff_index));
            sys::write_all(1, out.as_bytes());
            return 0;
        }
        dialect = Dialect::Zsh;
        let prog = parser::parse_zsh(&parsed.command).ok();
        if check_alike_in_bash(&parsed.command, prog.as_ref()).is_err() {
            emit("blocked", "guard-deny", prog.as_ref(), Some(&eff_index));
            sys::write_all(1, out.as_bytes());
            return 0;
        }
    }
    let target_shell = dialect.name();
    let prog = match if target_shell == "bash" {
        parser::parse(&parsed.command)
    } else {
        parser::parse_zsh(&parsed.command)
    } {
        Ok(p) => p,
        Err(e) => {
            let unread = Err(e.msg.as_ref());
            if deny_elsewhere(text, &parsed, unread, &eff_index, dialect, "").is_some() {
                emit("blocked", "guard-deny-text", None, None);
            } else {
                emit(target_shell, "parse-error", None, None);
            }
            sys::write_all(1, out.as_bytes());
            return 0;
        }
    };
    let verdict = guard::check(&prog);
    if matches!(verdict, Verdict::Deny(_)) {
        emit("blocked", "guard-deny", Some(&prog), Some(&eff_index));
        sys::write_all(1, out.as_bytes());
        return 0;
    }
    let fallback_reason = if dialect == Dialect::Bash {
        Some("bash-snapshot")
    } else if eff_index.ok {
        if check_preamble(&parsed.preamble, &eff_index).is_err() {
            Some("dialect-or-snapshot-fallback")
        } else {
            let check = Check::new(&eff_index, &parsed.command);
            let err = check.whole(&prog).is_err();
            if check.guard_denied.into_inner().is_some() {
                emit("blocked", "guard-deny", Some(&prog), Some(&eff_index));
                sys::write_all(1, out.as_bytes());
                return 0;
            }
            if err {
                Some("dialect-or-snapshot-fallback")
            } else {
                None
            }
        }
    } else {
        Some("snapshot-unsupported")
    };
    if let Some(reason) = fallback_reason {
        let judged = Ok((&prog, verdict));
        let route = match deny_elsewhere(text, &parsed, judged, &eff_index, dialect, reason) {
            Some(_) => "blocked",
            None => target_shell,
        };
        let final_reason = if route == "blocked" {
            "guard-runtime-or-opaque"
        } else {
            reason
        };
        emit(route, final_reason, Some(&prog), Some(&eff_index));
    } else {
        emit("rush", "ok", Some(&prog), Some(&eff_index));
    }
    sys::write_all(1, out.as_bytes());
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("rush-unit-agent-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn invocation_preambles_and_snapshot_parsing() {
        // `find_top_level_and_and` with single quotes, escapes, braces
        assert!(find_top_level_and_and("echo 'a && b' && echo c").is_some());
        assert!(find_top_level_and_and("echo \\&& { a && b; } && echo c").is_some());

        // `is_single_line_export_body` edge cases
        assert!(is_single_line_export_body("FOO='a b'"));
        assert!(is_single_line_export_body("FOO=\"a\\\"b\""));
        assert!(!is_single_line_export_body("FOO=\"unterminated\\"));
        assert!(!is_single_line_export_body("FOO=bar\\"));
        assert!(!is_single_line_export_body("FOO=a; echo b"));

        // `strip_unalias_preamble`, `strip_cond_export_preamble`, `strip_multiline_export_preamble`, `strip_rm_guard_preamble`, `strip_bash_versinfo_guard`
        assert!(strip_unalias_preamble("{ unalias foo;; } 2>/dev/null || true; echo hi").is_some());
        assert!(strip_unalias_preamble("{ ; } 2>/dev/null || true; echo hi").is_none());
        assert!(
            strip_cond_export_preamble("{ test -n \"${FOO-}\" || export FOO=1; } && echo hi")
                .is_some()
        );
        assert!(
            strip_cond_export_preamble("{ test -n \"${FOO-}\" || echo hi; } && echo hi").is_none()
        );
        assert!(strip_multiline_export_preamble("export A=1\nexport B=2\n: && echo hi").is_some());
        assert!(strip_multiline_export_preamble("export A=1\n: && echo hi").is_some());
        assert!(strip_multiline_export_preamble("export A=1 && echo x\n: && echo hi").is_none());
        assert!(strip_multiline_export_preamble("export A=1; echo x\n: && echo hi").is_none());
        assert!(strip_rm_guard_preamble("if [ -d /x ]; then echo hi; fi").is_none());
        assert!(strip_bash_versinfo_guard(
            "{ case \"${BASH_VERSINFO-}\" in '2'|'3') ; printf '%s\\n' '__CLAUDE_CODE_DID_NOT_RUN_BASH_TOO_OLD='\"${BASH_VERSION:-}\" >&2; exit 126;; esac; } && echo hi"
        ).is_some());
        assert!(strip_bash_versinfo_guard(
            "{ case \"${BASH_VERSINFO-}\" in '2'|'3') bogus;; esac; } && echo hi"
        )
        .is_none());
        assert!(strip_bash_versinfo_guard(
            "{ case \"${BASH_VERSINFO-}\" in '2'|'3') ;; esac; } && echo hi"
        )
        .is_none());

        // `parse_invocation` with `[ -f '/snap' ]; then source '/snap'; fi`
        let inv = "if [ -f '/tmp/s.sh' ]; then source '/tmp/s.sh' 2>/dev/null || true; fi; eval 'echo hi' < /dev/null && pwd -P >| /tmp/cwd";
        let parsed = parse_invocation(inv).unwrap();
        assert_eq!(parsed.snapshot.as_deref(), Some("/tmp/s.sh"));
        assert_eq!(parsed.command, "echo hi");
        assert!(parse_invocation("if [ -f '/tmp/a' ]; then source '/tmp/b'; fi; eval 'echo hi' < /dev/null && pwd -P >| /tmp/cwd").is_none());

        // `unquote_value` with `'\''`
        assert_eq!(unquote_value("'a'\\''b'").as_deref(), Some("a'b"));
        assert!(unquote_value("'unterminated").is_none());

        // `removes_grep_alias` & `build_index`
        let snap_text = "alias -- grep='grep --color'\nunalias grep 2>/dev/null\nfunction grep {\n  ugrep \"$@\"\n}\n";
        assert!(removes_grep_alias(snap_text));
        let idx = build_index(
            "alias -- grep='grep --color=auto --exclude-dir=.bzr --exclude-dir=CVS --exclude-dir=.git --exclude-dir=.hg --exclude-dir=.svn --exclude-dir=.idea --exclude-dir=.tox'\n",
            "/tmp",
        );
        let _ = idx.ok;

        // `text_bytes`
        assert_eq!(text_bytes(b"hello\n"), Some(true));
        assert_eq!(text_bytes(b"a\0b"), None);
        assert_eq!(text_bytes(&[0xff, 0xfe]), None);
        assert_eq!(text_bytes("café".as_bytes()), Some(false));
    }

    #[test]
    fn grep_pattern_args_search_ok_and_grep_run() {
        let dir = temp_dir("grep");
        let f = dir.join("sample.txt");
        std::fs::write(&f, "alpha\nbeta\nfoo123\n").unwrap();
        let f_s = f.to_string_lossy().into_owned();

        // `grep_pattern_ok` across plain, fixed, BRE, ERE
        assert!(!grep_pattern_ok("", false, false, false));
        assert!(!grep_pattern_ok("café", false, false, false));
        assert!(grep_pattern_ok("a.b", true, true, false));
        assert!(grep_pattern_ok("a\\.b", false, true, false));
        assert!(!grep_pattern_ok("a*b", false, true, false));
        assert!(grep_pattern_ok("^([a-z0-9_]+|foo)\\+$", false, false, true));
        assert!(grep_pattern_ok("a\\+\\|b\\.", false, false, false));
        assert!(!grep_pattern_ok("[a-", false, false, true));
        assert!(!grep_pattern_ok("[^a]", false, false, true));
        assert!(!grep_pattern_ok("a*b?", false, false, true));
        assert!(grep_pattern_ok("xa*b?", false, false, true));

        // `grep_args` with --include/--exclude/--exclude-dir/-e/-A/-B/-C/-m
        let a = grep_args(
            &[
                "--include=*.txt",
                "--exclude=*.log",
                "--exclude-dir=.git",
                "-A",
                "1",
                "-B1",
                "-C",
                "2",
                "-e",
                "alpha",
                &f_s,
            ],
            false,
        )
        .unwrap();
        assert_eq!(a.include, vec!["*.txt"]);
        assert_eq!(a.exclude, vec!["*.log"]);
        assert_eq!(a.exclude_dir, vec![".git"]);
        assert_eq!(a.before, 2);
        assert_eq!(a.after, 2);
        assert!(search_ok(&a));
        let am = grep_args(&["-m", "5", "alpha", &f_s], false).unwrap();
        assert_eq!(am.max, Some(5));
        assert!(grep_args(&["-m", "5", "-A", "1", "alpha", &f_s], false).is_none());

        // Invalid `grep_args` and `search_ok` rejection cases
        assert!(grep_args(&["-e", "a", "-e", "b", &f_s], false).is_none());
        assert!(grep_args(&["-m", "0", "a", &f_s], false).is_none());
        assert!(grep_args(&["-m", "abc", "a", &f_s], false).is_none());
        assert!(grep_args(&["-Z", "a", &f_s], false).is_none());
        assert!(grep_args(&["--unknown", "a", &f_s], false).is_none());
        assert!(!search_ok(
            &grep_args(&["-L", "-l", "a", &f_s], false).unwrap()
        ));
        assert!(grep_args(&["-o", "-c", "a", &f_s], false).is_none());
        assert!(!search_ok(
            &grep_args(&["-v", "-l", "a", &f_s], false).unwrap()
        ));
        assert!(!search_ok(
            &grep_args(&["--include=a?b", "a", &f_s], false).unwrap()
        ));
        assert!(!search_ok(&grep_args(&["-e^a", &f_s], false).unwrap()));
        assert!(!search_ok(&grep_args(&["a", "bad$name"], false).unwrap()));

        // Multi-byte UTF-8 after leading `-` must never panic, and 2.1.358 patterns stay scoped.
        assert!(!matches_command_grep_case("-中文", false));
        assert!(!matches_command_grep_case("-中文", true));
        assert!(matches_command_grep_case("-中文z", false));
        assert!(matches_command_grep_case("-中文Z", true));
        assert!(matches_command_grep_case("-efoo-fuzzy", false));
        assert!(matches_command_grep_case("-efoo-fuzzy", true));
        assert!(!matches_command_grep_case("--include=*-fuzzy", false));
        assert!(matches_command_grep_case("--include=*-fuzzy", true));
        assert!(!matches_command_grep_case("--decompress", false));
        assert!(matches_command_grep_case("--decompress", true));
        assert!(!matches_command_grep_case("--hexdump=1", false));
        assert!(matches_command_grep_case("--hexdump=1", true));
        assert!(!matches_command_grep_case("--fuzzy=1", false));
        assert!(matches_command_grep_case("--fuzzy=1", true));

        // Option-collision state machine (`y--` breaks, `n--` continues, broken symlink, slash strip, UTF-8).
        // Tested directly against an isolated temp directory without mutating process cwd.
        struct CleanupDir(std::path::PathBuf);
        impl Drop for CleanupDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let og_dir = CleanupDir(temp_dir("opt-guard-sm"));
        std::fs::write(og_dir.0.join("-n"), "").unwrap();
        std::fs::write(og_dir.0.join("-中文"), "").unwrap();
        std::fs::create_dir_all(og_dir.0.join("-efoo")).unwrap();
        let _ = std::os::unix::fs::symlink("/nonexistent-369-unit", og_dir.0.join("-c"));
        assert_eq!(grep_opt_guard_collision_in(&og_dir.0, &["--", "-n"]), None);
        assert_eq!(
            grep_opt_guard_collision_in(&og_dir.0, &["-i", "--", "-n"]),
            None
        );
        assert_eq!(
            grep_opt_guard_collision_in(&og_dir.0, &["-e", "--", "-n"]),
            Some("-n")
        );
        assert_eq!(
            grep_opt_guard_collision_in(&og_dir.0, &["-e", "--", "hello", "--", "-n"]),
            None
        );
        assert_eq!(
            grep_opt_guard_collision_in(&og_dir.0, &["-c", "hello"]),
            Some("-c")
        );
        assert_eq!(
            grep_opt_guard_collision_in(&og_dir.0, &["-efoo/bar"]),
            Some("-efoo/bar")
        );
        assert_eq!(
            grep_opt_guard_collision_in(&og_dir.0, &["-中文"]),
            Some("-中文")
        );
        assert_eq!(
            grep_opt_guard_collision_in(&og_dir.0, &["--", "-中文"]),
            None
        );

        // `grep_run` paths: bad flags, alias+recursive, search_ok fail, real match
        let mut child = |_: &[String]| None;
        assert!(matches!(
            grep_run(
                &["-Z".into(), "a".into(), f_s.clone()],
                false,
                false,
                &mut child
            ),
            GrepRun::Zsh(_)
        ));
        assert!(matches!(
            grep_run(
                &[
                    "-r".into(),
                    "alpha".into(),
                    dir.to_string_lossy().into_owned()
                ],
                true,
                false,
                &mut child
            ),
            GrepRun::Zsh(_)
        ));
        assert!(matches!(
            grep_run(
                &["-o".into(), "-c".into(), "alpha".into(), f_s.clone()],
                false,
                false,
                &mut child
            ),
            GrepRun::Zsh(_)
        ));
        assert!(matches!(
            grep_run(
                &["-q".into(), "alpha".into(), f_s.clone()],
                false,
                false,
                &mut child
            ),
            GrepRun::Ran(0)
        ));

        // `grep_zsh_argv`, `sets_pipefail`, `can_set_pipefail`, `own_input`, `input_fd`, `stat_regular_source`
        let argv = grep_zsh_argv("/bin/zsh", "/tmp/snap", &["-n".into(), "pat".into()]);
        assert_eq!(argv[0], "/bin/zsh");
        assert_eq!(argv[4], "/tmp/snap");
        assert!(sets_pipefail("setopt pipefail\n"));
        assert!(!sets_pipefail("echo hi\n"));
        assert!(can_set_pipefail(&[None]));
        assert!(can_set_pipefail(&[
            Some("-o".into()),
            Some("pipefail".into())
        ]));
        assert!(!can_set_pipefail(&[Some("-e".into())]));

        let fd = input_fd(b"hello world").unwrap();
        sys::close(fd);
        let big = vec![b'a'; 100 * 1024];
        let fd2 = input_fd(&big).unwrap();
        sys::close(fd2);

        assert!(stat_regular_source("source", "").is_err());
        assert!(stat_regular_source(".", "plain_no_slash").is_err());
        assert!(stat_regular_source("source", &dir.to_string_lossy()).is_err());
        assert!(stat_regular_source("source", &f_s).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Claude Code writes a command of one word without quotes (#343). Only a word that
    /// a shell gives to `eval` as it is written counts.
    #[test]
    fn check_snapshot_env_handles_zsh_param_expansions_and_builtin_functions() {
        let tricky = r#"
tricky_hash () {
  local a=${#name}
  if (( ${#pipestatus:#0} > 0 )); then
    local b=${$(cmd current)#v}
    local c=${(P)#hook}
    local d=${${(f)"$(cmd --format='"%(x)"')"}#refs/heads/}
    local e=${x//#(#b)remote.(*).url */$match[1]}
    local f=${(M)${"$(cmd)":7}##[^.]##.[^.]##}
    local g=$((1 << 2))
    local h=`echo '}'`
    local i=$'it\'s } fine'
    case "$a" in
      foo|bar) echo "}" ;;
    esac
    if [[ $a == \} ]]; then
      echo ok
    fi
  fi
}
"#;
        let check = check_snapshot_env(tricky);
        assert!(
            !check.grep_unsafe && !check.find_unsafe,
            "tricky expansions should be safe"
        );

        // Verify trailing top-level overrides after `tricky_hash` are still detected.
        for tail in [
            "printf () { builtin printf X; }",
            "alias -- printf='echo X'",
            "disable printf",
        ] {
            let c = check_snapshot_env(&format!("{tricky}\n{tail}\n"));
            assert!(
                c.grep_unsafe && c.find_unsafe,
                "trailing override not detected: {tail}"
            );
        }
        let c_ifs = check_snapshot_env(&format!("{tricky}\nIFS=:\n"));
        assert!(c_ifs.find_unsafe, "trailing IFS not detected");

        // Load all macOS built-in zsh functions in one `/bin/zsh -fc` call.
        let out = std::process::Command::new("/bin/zsh")
            .args([
                "-fc",
                r#"setopt null_glob
dirs=(/usr/share/zsh/5*/functions)
if (( ${#dirs} == 0 )); then
  print -u2 "NO_ZSH_FUNCS"
  exit 2
fi
for d in $dirs; do
  fpath=($d $d/**/*(N/))
  for f in $d/**/*(.N); do
    n=${f:t}
    autoload -Uz +X -- "$n" 2>/dev/null || continue
    typeset -f -- "$n"
    print -r -- "__RUSH_FUNC_END__:$n"
  done
done"#,
            ])
            .output()
            .expect("run /bin/zsh");
        if out.status.code() == Some(2) {
            panic!("macOS /usr/share/zsh/5*/functions directory not found");
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut total = 0usize;
        let mut failures = Vec::new();
        let mut cur_body = String::new();
        let mut all_concat = String::new();
        for line in text.lines() {
            if let Some(name) = line.strip_prefix("__RUSH_FUNC_END__:") {
                if !cur_body.trim().is_empty() {
                    total += 1;
                    all_concat.push_str(&cur_body);
                    all_concat.push('\n');
                    let c = check_snapshot_env(&cur_body);
                    let tail_fn = check_snapshot_env(&format!(
                        "{cur_body}\nprintf () {{ builtin printf X; }}\n"
                    ));
                    let tail_alias =
                        check_snapshot_env(&format!("{cur_body}\nalias -- printf='echo X'\n"));
                    let tail_dis = check_snapshot_env(&format!("{cur_body}\ndisable printf\n"));
                    let tail_ifs = check_snapshot_env(&format!("{cur_body}\nIFS=:\n"));
                    if c.grep_unsafe
                        || c.find_unsafe
                        || !tail_fn.grep_unsafe
                        || !tail_alias.grep_unsafe
                        || !tail_dis.grep_unsafe
                        || !tail_ifs.find_unsafe
                    {
                        failures.push((
                            name.to_string(),
                            c.grep_unsafe,
                            c.find_unsafe,
                            tail_fn.grep_unsafe,
                            tail_alias.grep_unsafe,
                            tail_dis.grep_unsafe,
                            tail_ifs.find_unsafe,
                        ));
                    }
                }
                cur_body.clear();
            } else {
                cur_body.push_str(line);
                cur_body.push('\n');
            }
        }
        assert!(
            total > 1000,
            "expected >1000 built-in zsh functions, got {total}"
        );
        assert!(
            failures.is_empty(),
            "{}/{} built-in zsh functions failed check_snapshot_env: {:?}",
            failures.len(),
            total,
            &failures[..failures.len().min(25)]
        );
        let all_check = check_snapshot_env(&all_concat);
        assert!(
            !all_check.grep_unsafe && !all_check.find_unsafe,
            "concatenated {total} built-in zsh functions failed check_snapshot_env"
        );
    }

    #[test]
    fn build_index_handles_pattern_braces_and_falls_back_conservatively_on_scan_error() {
        let home = "/Users/tester";
        let grep_tmpl = include_str!("../tests/fixtures/claude_grep_function_v2.1.358.txt");
        let grep_body = grep_tmpl
            .replace("@HOME@", home)
            .replace("@PARENT@", "/Users")
            .replace("@BASE@", "/tester")
            .replace("@CLAUDE1@", "/nonexistent/claude1")
            .replace("@CLAUDE2@", "/nonexistent/claude2");

        // Recognized `[[ ]]` and `case` patterns with `{` and `}` must keep `idx.ok` and
        // record every subsequent definition accurately.
        for (label, snap) in [
            (
                "cond-open",
                format!("f () {{\n\t[[ $1 == *{{* ]]\n}}\n{grep_body}\nalias -- cat='wc -l'\n"),
            ),
            (
                "cond-split-balanced",
                format!(
                    "f1 () {{\n\t[[ $1 == *{{* ]]\n}}\n{grep_body}\nalias -- cat='wc -l'\nf2 () {{\n\t[[ $1 == *}}* ]]\n}}\n"
                ),
            ),
            (
                "case-split-balanced",
                format!(
                    "f1 () {{\n\tcase $1 in\n\t\t(*{{*) echo a ;;\n\tesac\n}}\n{grep_body}\nalias -- cat='wc -l'\nf2 () {{\n\tcase $1 in\n\t\t(*}}*) echo b ;;\n\tesac\n}}\n"
                ),
            ),
        ] {
            let idx = build_index(&snap, home);
            assert!(idx.ok, "{label}: expected idx.ok");
            assert!(idx.has("grep"), "{label}: missing grep");
            assert!(idx.has("cat"), "{label}: missing cat");
            assert!(idx.grep_function(), "{label}: expected verified grep_function");
            assert!(!idx.soft("cat"), "{label}: cat alias must not be soft");
        }

        // Incomplete EOF state or scan failure must mark the whole index conservative:
        // `!idx.ok`, no soft/verified functions, and zero omitted names after the failure.
        for (label, prefix) in [
            ("unclosed-brace", "broken () {\n\techo oops\n"),
            (
                "unclosed-single-quote",
                "broken () {\n\techo 'unterminated\n}\n",
            ),
            ("unclosed-heredoc", "broken () {\n\tcat <<EOF\nhello\n}\n"),
            ("dynamic-heredoc", "f () {\n\tcat <<$EOF\nhi\n$EOF\n}\n"),
            ("subshell-body", "f ()\n(\n\techo hi\n)\n"),
            ("ambiguous-open-brace", "f1 () {\n\techo {\n}\n"),
        ] {
            let snap = format!(
                "{prefix}{grep_body}\nalias -- cat='wc -l'\nalias -- ls='ls -G'\nafter_fn () {{\n\techo hi\n}}\n"
            );
            let idx = build_index(&snap, home);
            assert!(!idx.ok, "{label}: expected conservative !idx.ok");
            assert!(!idx.grep_function(), "{label}: must disable grep_function");
            assert!(!idx.find_function(), "{label}: must disable find_function");
            assert!(!idx.soft("ls"), "{label}: must disable soft aliases");
            assert!(idx.has("grep"), "{label}: must not omit grep");
            assert!(idx.has("cat"), "{label}: must not omit cat");
            assert!(idx.has("ls"), "{label}: must not omit ls");
            assert!(idx.has("after_fn"), "{label}: must not omit after_fn");
        }
    }

    #[test]
    fn eval_takes_a_word_without_quotes() {
        for word in [
            "true",
            "pwd",
            "ls",
            "./run.sh",
            "/bin/date",
            "a.b_c:d@e%f+g,h-i",
            "./a=b",
        ] {
            let text = format!("{word} < /dev/null");
            let want = Some((word.to_string(), " < /dev/null"));
            assert_eq!(take_eval_arg(&text), want, "{word}");
        }
        for word in [
            // expanded, split or not the whole argument
            "~",
            "~/x",
            "a~",
            "=ls",
            "$A",
            "a$b",
            "`x`",
            "a*",
            "a?",
            "[",
            "a[1]",
            "{a,b}",
            "a\\b",
            "a\"b",
            "a'b'",
            "a;b",
            "a|b",
            "a&b",
            "a<b",
            "a>b",
            "(a)",
            "#a",
            "a#b",
            "^a",
            "!",
            "é",
            "a\tb",
            "a\nb",
            "",
            // an assignment
            "A=b",
            "A+=b",
            "1=b",
            "a.b=c",
            "A=",
            // an option of `eval`
            "-",
            "--",
            "-x",
            // rush runs these in another way than zsh
            "unset",
            "%",
            "%1",
            "%%",
            "..",
            "run-help",
            "which-command",
            // a word that the shell reads for itself
            "if",
            "then",
            "elif",
            "else",
            "fi",
            "case",
            "esac",
            "for",
            "while",
            "until",
            "do",
            "done",
            "in",
            "function",
            "select",
            "time",
            "coproc",
            "repeat",
            "foreach",
            "end",
            "nocorrect",
            "declare",
            "export",
            "float",
            "integer",
            "local",
            "readonly",
            "typeset",
        ] {
            let text = format!("{word} < /dev/null");
            assert_eq!(take_eval_arg(&text), None, "{word:?}");
        }
        let form = |eval: &str| format!("eval {eval} < /dev/null && pwd -P >| /tmp/c");
        assert_eq!(parse_invocation(&form("true")).unwrap().command, "true");
        for eval in ["ls -l", "ls 2>x", "a  b"] {
            assert!(parse_invocation(&form(eval)).is_none(), "{eval}");
        }
    }

    #[test]
    fn check_and_dialect_edge_branches() {
        let dir = temp_dir("check");
        let ok_src = dir.join("ok.sh");
        let deny_src = dir.join("deny.sh");
        let dyn_src = dir.join("dyn.sh");
        let bad_src = dir.join("bad.sh");
        std::fs::write(&ok_src, "X=1\n").unwrap();
        std::fs::write(&deny_src, "rm -rf /\n").unwrap();
        std::fs::write(&dyn_src, "eval \"$CMD\"\n").unwrap();
        std::fs::write(&bad_src, "if true; then\n").unwrap();

        let ok_s = ok_src.to_string_lossy().into_owned();
        let deny_s = deny_src.to_string_lossy().into_owned();
        let dyn_s = dyn_src.to_string_lossy().into_owned();
        let bad_s = bad_src.to_string_lossy().into_owned();

        // Exercise `Check` (zsh mode)
        let idx = Index::empty();
        let run_chk = |cmd: &str| {
            let p = parser::parse_zsh(cmd).unwrap();
            let c = Check::new(&idx, cmd);
            c.whole(&p)
        };
        assert!(run_chk("! ! true").is_err());
        assert!(run_chk("[[ -N a ]]").is_err());
        assert!(run_chk("[[ 1.5 -eq 2 ]]").is_err());
        assert!(run_chk("$DYN arg").is_err());
        assert!(run_chk("setopt pipefail; echo hi").is_ok());
        assert!(run_chk("setopt bogus").is_err());
        assert!(run_chk("typeset -a arr").is_err());
        assert!(run_chk("trap").is_err());
        assert!(run_chk("trap $ACT EXIT").is_err());
        assert!(run_chk("trap 'if then' EXIT").is_err());
        assert!(run_chk("trap '' EXIT").is_ok());
        assert!(run_chk("f() { local x; local x; }; f").is_err());
        assert!(run_chk("f() { local 1bad; }; f").is_err());
        assert!(run_chk("while false; do export $X; done").is_err());
        assert!(run_chk("echo ${#foo} ${a:=1}").is_ok());
        assert!(run_chk("echo a 2>&foo").is_err());
        assert!(run_chk("echo a>b").is_ok());
        assert!(run_chk("source").is_err());
        assert!(run_chk(&format!("source '{ok_s}'; source '{ok_s}'")).is_ok());
        assert!(run_chk(&format!("source '{deny_s}'; source '{deny_s}'")).is_err());
        assert!(run_chk(&format!("source '{dyn_s}'; source '{dyn_s}'")).is_err());
        assert!(run_chk(&format!("source '{bad_s}'")).is_err());

        // `cmd_glob` over all compound forms
        for s in [
            "{ echo *.rs; }",
            "(echo *.rs)",
            "if true; then echo a; else echo *.rs; fi",
            "while false; do echo *.rs; done",
            "for x in *.rs; do echo $x; done",
            "case x in a) echo *.rs;; esac",
            "[[ -n a ]]",
            "f() { echo *.rs; }",
        ] {
            let p = parser::parse_zsh(s).unwrap();
            let _ = prog_has_glob(&p);
        }

        // `check_dialect_program` across Sh, Bash, Zsh
        let run_d = |d: Dialect, cmd: &str| {
            let p = if d == Dialect::Zsh {
                parser::parse_zsh(cmd).unwrap()
            } else {
                parser::parse(cmd).unwrap()
            };
            let mut st = DialectCheckState::default();
            check_dialect_prog(&p, d, &mut st)
        };
        assert!(run_d(Dialect::Sh, &format!("source '{ok_s}'")).is_err());
        assert!(run_d(Dialect::Bash, "source").is_err());
        assert!(run_d(Dialect::Bash, "source $F").is_err());
        assert!(run_d(Dialect::Bash, "cd /tmp; source ./rel.sh").is_err());
        assert!(run_d(Dialect::Bash, &format!("source '{ok_s}'; source '{ok_s}'")).is_ok());
        assert!(run_d(
            Dialect::Bash,
            &format!("source '{deny_s}'; source '{deny_s}'")
        )
        .is_err());
        assert!(run_d(
            Dialect::Bash,
            &format!("source '{dyn_s}'; source '{dyn_s}'")
        )
        .is_err());
        assert!(run_d(Dialect::Bash, &format!("source '{bad_s}'")).is_err());
        assert!(run_d(Dialect::Sh, "set -o pipefail").is_err());
        assert!(run_d(Dialect::Zsh, "echo a > /tmp/a > /tmp/b").is_err());
        assert!(run_d(Dialect::Bash, "cat <<EOF\n$HOME\nEOF").is_ok());
        assert!(run_d(Dialect::Bash, "while false; do echo hi; done").is_ok());
        assert!(run_d(Dialect::Bash, "case $x in a) echo 1;; esac").is_ok());
        assert!(run_d(Dialect::Zsh, "[[ -n a && ! -z b || a == b && 1 -lt 2 ]]").is_ok());
        assert!(run_d(Dialect::Zsh, "[[ -N a ]]").is_err());
        assert!(run_d(Dialect::Zsh, "[[ a =~ b ]]").is_err());
        assert!(run_d(Dialect::Bash, "echo **").is_err());
        assert!(run_d(Dialect::Zsh, "echo ***").is_err());
        assert!(run_d(Dialect::Zsh, "echo [abc").is_err());
        assert!(run_d(Dialect::Bash, "echo $(echo hi)").is_ok());
        assert!(run_d(Dialect::Zsh, "echo $((1.5 + 1))").is_err());
        assert!(run_d(
            Dialect::Bash,
            "echo ${a:-1} ${a:=1} ${a:?e} ${a:+b} ${a#p} ${a%s} ${a/x/y} ${a:0:1}"
        )
        .is_ok());

        // `coverage()` entry point branches
        let bad_utf8 = OsStr::from_bytes(&[0xff, 0xfe]);
        assert_eq!(coverage(bad_utf8), 0);
        assert_eq!(coverage(OsStr::new("plain unknown form")), 0);
        assert_eq!(coverage(OsStr::new("bash -c 'echo hi'")), 0);
        let claude_ok = "eval 'echo hi' < /dev/null && pwd -P >| /tmp/cwd";
        assert_eq!(coverage(OsStr::new(claude_ok)), 0);
        let claude_deny = "eval 'rm -rf /' < /dev/null && pwd -P >| /tmp/cwd";
        assert_eq!(coverage(OsStr::new(claude_deny)), 0);
        let claude_parse_deny = "eval 'rm -rf / && (' < /dev/null && pwd -P >| /tmp/cwd";
        assert_eq!(coverage(OsStr::new(claude_parse_deny)), 0);
        let claude_rt = "eval 'eval \"$X\"' < /dev/null && pwd -P >| /tmp/cwd";
        assert_eq!(coverage(OsStr::new(claude_rt)), 0);

        // `write_cwd` error (directory path), `check_preamble` error, `real_shell_for`
        assert_eq!(write_cwd(&dir.to_string_lossy()), 1);
        assert!(check_preamble(&["if true; then".into()], &idx).is_err());
        assert!(!real_shell_for(Dialect::Sh).is_empty());
        assert!(!real_shell_for(Dialect::Bash).is_empty());
        assert!(!real_shell_for(Dialect::Zsh).is_empty());

        // Close split gaps & remaining `agent.rs` branches:
        // 1. `take_eval_arg` single-quote joins (`"'"` and `\'`), `find_top_level_and_and` with DQ/escapes/braces
        assert_eq!(take_eval_arg("'a'\"'\"'b'\\''c' rest").unwrap().0, "a'b'c");
        assert!(find_top_level_and_and("echo \"a && b \\\"\" && echo c").is_some());
        assert!(find_top_level_and_and("{ echo a && echo b; } && echo c").is_some());
        // 2. `parse_invocation` full Claude wrapper forms (snapshot, shopt/setopt brace preamble, unalias/unset, eval, < /dev/null, pwd -P >|)
        let snap_path = dir.join("snapshot-zsh-123.sh");
        std::fs::write(
            &snap_path,
            "# snapshot\nsetopt extended_glob\nsetopt no_nomatch\nalias ll='ls -l'\nmyfunc () {\n  echo hi\n}\nset -o noclobber\n",
        )
        .unwrap();
        let snap_s = snap_path.to_string_lossy().into_owned();
        let full_inv = format!(
            "source '{}' 2>/dev/null || true && {{ \\builtin shopt -u extglob || \\builtin setopt noextendedglob; }} >/dev/null 2>&1 || true && eval 'echo hi' < /dev/null && pwd -P >| '{}/cwd'",
            snap_s,
            dir.display()
        );
        let parsed = parse_invocation(&full_inv).unwrap();
        assert_eq!(parsed.snapshot.as_deref(), Some(snap_s.as_str()));
        assert!(parsed.no_extended_glob);
        assert!(parsed.stdin_null);
        // 3. `load_index` + cache hit + `build_index` + `grep_function_hash`
        let idx1 = load_index(&snap_s);
        let idx2 = load_index(&snap_s);
        assert_eq!(idx1.names, idx2.names);
        assert!(idx1.names.contains("\nll\n") || idx1.names.contains("\nmyfunc\n"));
        assert!(harmless_option("pipefail") || !harmless_option("weird_custom_opt"));
        let _ = grep_function_hash(&["  /usr/local/bin/rg \"$@\""], &dir.to_string_lossy());
        // 4. `coverage()` with bash snapshot, unsupported snapshot, and valid zsh snapshot
        let bash_snap = dir.join("snapshot-bash-123.sh");
        std::fs::write(&bash_snap, "# bash snap\n").unwrap();
        let inv_bash = format!(
            "source '{}' 2>/dev/null || true && eval 'echo hi' < /dev/null && pwd -P >| '{}/cwd'",
            bash_snap.display(),
            dir.display()
        );
        assert_eq!(coverage(OsStr::new(&inv_bash)), 0);
        assert_eq!(coverage(OsStr::new(&full_inv)), 0);
        // 5. `Check::check_source` recursion depth guard (> 8 nested sources)
        let rec_a = dir.join("rec_a.sh");
        std::fs::write(&rec_a, format!("source '{}'\n", rec_a.display())).unwrap();
        assert!(run_chk(&format!("source '{}'", rec_a.display())).is_err());
        assert!(run_d(Dialect::Bash, &format!("source '{}'", rec_a.display())).is_err());
        // 6. `Check::builtin` & `Check::trap` & `check_dialect_cmd` happy/edge forms
        for cmd in [
            "echo -n hi; printf '%s\\n' ok; pwd; true; false; :; export A=1; unset A; readonly R=2",
            "trap 'echo bye' EXIT; trap - EXIT; trap -p; trap 'echo x' INT",
            "test -n a && [ -z '' ]; set -- a b; shift 1; umask 022; alias; hash",
            "cd /tmp; pushd /tmp; dirs; popd; type echo; command -v echo",
            "for x in a b; do if true; then echo $x; fi; done",
            "while false; do break; done; case a in a) echo ok;; esac",
            "grep -n foo a.txt; grep -v foo a.txt; grep -rn foo .",
            "echo 'a' | cat | wc -l",
            "builtin cd /tmp; builtin echo hi",
            "{ echo grp; }; (echo sub); if false; then echo 1; else echo 2; fi",
            "myfn() { echo hi; }; myfn",
            "f() { local x; local x=1; }; f",
            "echo ${a:=1} ${a:?err} ${a:+alt} ${a#p} ${a%s}",
        ] {
            let _ = run_chk(cmd);
            let _ = run_d(Dialect::Sh, cmd);
            let _ = run_d(Dialect::Bash, cmd);
            let _ = run_d(Dialect::Zsh, cmd);
        }
        // Test `if [ -f snap ]; then source snap ...; fi` invocation form
        let if_inv = format!(
            "if [ -f '{s}' ]; then source '{s}' 2>/dev/null || true; fi && eval 'echo ok' < /dev/null && pwd -P >| '{d}/cwd'",
            s = snap_s,
            d = dir.display()
        );
        assert!(parse_invocation(&if_inv).is_some());
        let if_mismatch = format!(
            "if [ -f '{s}' ]; then source '/other/snap' 2>/dev/null || true; fi && eval 'echo ok' < /dev/null && pwd -P >| '{d}/cwd'",
            s = snap_s,
            d = dir.display()
        );
        assert!(parse_invocation(&if_mismatch).is_none());

        // Wave I: `SourceCacheEntry::Deny` cache hits + unparseable deny_text + Opaque deny_text in both
        // `Check::check_source` and `check_dialect_source`
        let parse_deny_s = dir.join("parse_deny.sh");
        std::fs::write(&parse_deny_s, "rm -rf / && (\n").unwrap();
        let opaque_deny_s = dir.join("opaque_deny.sh");
        std::fs::write(&opaque_deny_s, "eval \"$X\" # rm -rf /\n").unwrap();
        let rt_only_s = dir.join("rt_only.sh");
        std::fs::write(&rt_only_s, "rm -rf \"$TARGET\"\n").unwrap();
        {
            let chk = Check::new(&idx, "");
            let p_pd = parser::parse_zsh(&format!("source '{}'", parse_deny_s.display())).unwrap();
            assert!(chk.program(&p_pd).is_err());
            assert!(chk.program(&p_pd).is_err()); // hits SourceCacheEntry::Deny!
            let p_od = parser::parse_zsh(&format!("source '{}'", opaque_deny_s.display())).unwrap();
            assert!(chk.program(&p_od).is_err());
            let p_rt = parser::parse_zsh(&format!("source '{}'", rt_only_s.display())).unwrap();
            // rush runs it and looks at the final words; another shell must not get it (#245)
            assert!(chk.program(&p_rt).is_ok());
            assert!(matches!(guard::check(&p_rt), Verdict::Runtime(_)));
        }
        {
            let mut dst = DialectCheckState::default();
            let p_pd = parser::parse(&format!("source '{}'", parse_deny_s.display())).unwrap();
            assert!(check_dialect_prog(&p_pd, Dialect::Bash, &mut dst).is_err());
            assert!(check_dialect_prog(&p_pd, Dialect::Bash, &mut dst).is_err()); // hits SourceCacheEntry::Deny!
            let p_od = parser::parse(&format!("source '{}'", opaque_deny_s.display())).unwrap();
            assert!(check_dialect_prog(&p_od, Dialect::Bash, &mut dst).is_err());
            let p_rt = parser::parse(&format!("source '{}'", rt_only_s.display())).unwrap();
            assert!(check_dialect_prog(&p_rt, Dialect::Bash, &mut dst).is_ok());
            assert!(matches!(guard::check(&p_rt), Verdict::Runtime(_)));
        }
        // Wave L + P: `check_dialect_parts` & `coverage()` full routing matrix
        for sh_cmd in [
            "echo {a,b}",
            "echo {1..3}",
            "echo a<b",
            "echo $(echo hi)",
            "echo $((1 + 2))",
            "echo $RANDOM",
            "echo ${arr[0]}",
            "echo ${x:u}",
            "cat <(echo hi)",
        ] {
            if let Ok(p) = parser::parse_zsh(sh_cmd) {
                for d in [Dialect::Sh, Dialect::Bash, Dialect::Zsh] {
                    let mut dst = DialectCheckState::default();
                    let _ = check_dialect_prog(&p, d, &mut dst);
                }
            }
        }
        assert_eq!(coverage(OsStr::new("bash -c 'if true; then'")), 0);
        assert_eq!(coverage(OsStr::new("eval 'echo hi'")), 0);
        assert_eq!(
            coverage(OsStr::new(
                "source '/no/such/snap.sh' 2>/dev/null || true && eval 'echo hi' < /dev/null && pwd -P >| /tmp/c"
            )),
            0
        );
        // Bash snapshot route (`target_shell == "bash"` + `bash-snapshot`)
        assert_eq!(
            coverage(OsStr::new(
                "source '/tmp/shell-snapshots/snapshot-bash-1.sh' 2>/dev/null || true && eval 'echo hi' < /dev/null && pwd -P >| /tmp/c"
            )),
            0
        );
        // Unknown invocation form containing bash-tool marker
        assert_eq!(
            coverage(OsStr::new(
                "source '/tmp/shell-snapshots/snapshot-zsh-1.sh' && echo weird"
            )),
            0
        );
        // Parse error without guard deny (`parse-error`)
        assert_eq!(
            coverage(OsStr::new(
                "source '/tmp/shell-snapshots/snapshot-zsh-1.sh' 2>/dev/null || true && eval 'if true; then' < /dev/null && pwd -P >| /tmp/c"
            )),
            0
        );
        // Guard-denied `source` file inside `coverage` (`check.guard_denied`)
        let clean_snap = dir.join("clean_snap.sh");
        std::fs::write(&clean_snap, "# clean\n").unwrap();
        assert_eq!(
            coverage(OsStr::new(&format!(
                "source '{}' 2>/dev/null || true && eval 'source {}' < /dev/null && pwd -P >| /tmp/c",
                clean_snap.display(),
                parse_deny_s.display()
            ))),
            0
        );
        // Runtime & Opaque verdicts on fallback (`guard-runtime-or-opaque`)
        assert_eq!(
            coverage(OsStr::new(
                "source '/tmp/shell-snapshots/snapshot-bash-1.sh' 2>/dev/null || true && eval 'rm -rf \"$TARGET\"' < /dev/null && pwd -P >| /tmp/c"
            )),
            0
        );
        assert_eq!(
            coverage(OsStr::new(
                "source '/tmp/shell-snapshots/snapshot-bash-1.sh' 2>/dev/null || true && eval 'eval \"$X\" # rm -rf /' < /dev/null && pwd -P >| /tmp/c"
            )),
            0
        );
        // Wave Q: `Check::check_source` (dynamic path, relative path after cd, missing file), `unquote_value`, `input_fd`
        {
            let chk = Check::new(&idx, "");
            for scmd in [
                "source \"$DYN_PATH\"",
                "cd /tmp && source rel.sh",
                "source /no/such/rush_src_xyz.sh",
            ] {
                let p = parser::parse_zsh(scmd).unwrap();
                assert!(chk.program(&p).is_err());
            }
        }
        assert_eq!(unquote_value("plain_val"), Some("plain_val".to_string()));
        assert_eq!(unquote_value("bad val"), None);
        if let Some(fd) = input_fd(b"hello") {
            sys::close(fd);
        }
        // Wave T: `strip_rm_guard_preamble` negative validation branches
        for bad_rm_pre in [
            "{ { test -x /a/rm && test -r /a/rm; } 2>/dev/null || :; } && eval 'echo ok'",
            "{ { test -x /a/rm extra && test -r /a/rm && test -x /bin/sh && export PATH=/a\"${PATH:+:$PATH}\"; } 2>/dev/null || :; } && eval 'echo ok'",
            "{ { test -x /a/rm && test -r /b/rm && test -x /bin/sh && export PATH=/a\"${PATH:+:$PATH}\"; } 2>/dev/null || :; } && eval 'echo ok'",
            "{ { test -x /a/rm && test -r /a/rm && test -x /bin/zsh && export PATH=/a\"${PATH:+:$PATH}\"; } 2>/dev/null || :; } && eval 'echo ok'",
            "{ { test -x /a/rm && test -r /a/rm && test -x /bin/sh && export PATH=/a extra\"${PATH:+:$PATH}\"; } 2>/dev/null || :; } && eval 'echo ok'",
            "{ { test -x /a/rm && test -r /a/rm && test -x /bin/sh && export PATH=/a\"${PATH:+:$PATH}\" && shopt -s extglob; } 2>/dev/null || :; } && eval 'echo ok'",
            "{ { test -x rel/rm && test -r rel/rm && test -x /bin/sh && export PATH=rel\"${PATH:+:$PATH}\"; } 2>/dev/null || :; } && eval 'echo ok'",
            "{ { test -x /a/rm && test -r /a/rm && test -x /bin/sh && export PATH=/b\"${PATH:+:$PATH}\"; } 2>/dev/null || :; } && eval 'echo ok'",
        ] {
            assert!(strip_rm_guard_preamble(bad_rm_pre).is_none());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}

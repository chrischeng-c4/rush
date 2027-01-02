//! Guard of agent prefix mode: commands that destroy data outside the work of the agent
//! are not run.
//!
//! The rules are those of `cap`'s agent guard (`cap/src/agent_guard.rs`):
//!
//! - `sudo`, `doas`, `dd`, `mkfs*`
//! - `diskutil`, except the forms that only read ([`diskutil`])
//! - `rm`, `rmdir`, `unlink` with a target that is not below the Git root of the
//!   current directory (the root itself is not below it)
//! - `find -delete`
//! - `git reset --hard`, `git clean -f`
//! - `gh`/`glab`: an `api` `DELETE`, `repo delete` without a confirmation, and a delete
//!   mutation of `api graphql` ([`remote`])
//!
//! cap reads the command as text. If the text has shell syntax, cap cannot read it and
//! blocks it when a word such as `rm` or `find` is anywhere in it. rush has the syntax
//! tree, so the guard looks at each command of the tree:
//!
//! - before anything runs, with the words that are literal ([`check`]);
//! - when rush runs the command itself, again with the words after expansion, for each
//!   program that rush starts ([`deny_argv`]). `rm "$file"` is decided there.
//!
//! The guard looks into `env`, `command`, `nice`, `nohup`, `time`, `exec`, `timeout`,
//! `xargs`, `find -exec`, `sh -c`, `eval`, `emulate -c` and `trap`, into a here-document
//! that a shell reads ([`Input`]), and behind the reserved words that the parser takes for
//! a command name (`coproc`, `repeat`; [`after_reserved`]). It cannot look into a script
//! file or into a program that starts other programs. It prevents accidents; it is not a
//! sandbox.

mod again;
mod defined;
mod plain;
mod remote;
mod values;
mod work;

pub(crate) use defined::{deny_names, encoded_function, risky_functions, with_snapshot};
pub(crate) use values::{reads, Reads};

use crate::ast::*;
use crate::expand::{brace_check, expand_braces};
use crate::parser;
use remote::Host;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use values::{Seen, Values};

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Allow,
    /// A command name that is not literal: the guard cannot tell what runs.
    Opaque,
    /// Not decided before the run: the words of a guarded command are not literal, or
    /// the current directory changes first.
    Runtime(String),
    Deny(String),
}

/// Runtime guard decision for an expanded `argv` about to execute in rush.
#[derive(Debug, Clone, PartialEq)]
pub enum ArgvAction {
    Allow,
    Deny(String),
}

impl Verdict {
    fn rank(&self) -> u8 {
        match self {
            Verdict::Allow => 0,
            Verdict::Opaque => 1,
            Verdict::Runtime(_) => 2,
            Verdict::Deny(_) => 3,
        }
    }

    fn join(self, other: Verdict) -> Verdict {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }
}

/// Programs that run the rest of their arguments as a command.
const WRAPPERS: &[&str] = &[
    "env",
    "command",
    "time",
    "nice",
    "nohup",
    "exec",
    "builtin",
    "noglob",
    "nocorrect",
    "caffeinate",
    "stdbuf",
    "setsid",
    "timeout",
    "gtimeout",
    "arch",
    "-",
];
/// Programs that run a command for each item of their input.
const RUNNERS: &[&str] = &["xargs", "gxargs", "parallel", "watch"];
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "rush", "fish"];

/// The name of a program as the rules have it. The file system of macOS takes `SUDO` for
/// `sudo`, so such a name counts as the one of the rules.
pub(crate) fn base(word: &str) -> &str {
    let name = last_part(word);
    // nearly every name ends here
    if name
        .bytes()
        .all(|b| b.is_ascii() && !b.is_ascii_uppercase())
    {
        return name;
    }
    in_any_case(name).unwrap_or(name)
}

fn last_part(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// The name in a rule that the file system takes for the same as `name`.
#[cold]
fn in_any_case(name: &str) -> Option<&'static str> {
    if !cfg!(target_os = "macos") || name.len() > 64 {
        return None;
    }
    let mut folded = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        match c {
            '\u{17f}' => folded.push('s'),
            '\u{df}' => folded.push_str("ss"),
            '\u{fb00}' => folded.push_str("ff"),
            '\u{fb01}' => folded.push_str("fi"),
            '\u{fb02}' => folded.push_str("fl"),
            '\u{fb05}' | '\u{fb06}' => folded.push_str("st"),
            c => folded.push(c),
        }
    }
    if folded.starts_with("mkfs") {
        return Some("mkfs");
    }
    [ALWAYS_DENIED, REMOVES, OTHERS, WRAPPERS, RUNNERS, SHELLS]
        .into_iter()
        .flatten()
        .copied()
        .find(|known| *known == folded)
}

thread_local! {
    /// The command of this judgement is simple text, for the rule of `diskutil`.
    static PLAIN: Cell<bool> = const { Cell::new(false) };
}

const ALWAYS_DENIED: &[&str] = &["sudo", "doas", "dd", "diskutil"];
const REMOVES: &[&str] = &["rm", "rmdir", "unlink"];
/// Other programs that a rule names.
const OTHERS: &[&str] = &["git", "gh", "glab", "find", "gfind", "bfs", "rg", "sort"];

fn always_denied(program: &str) -> Option<String> {
    match program {
        p if ALWAYS_DENIED.contains(&p) => Some(format!(
            "`{program}' is a privileged or disk-destructive command"
        )),
        p if p.starts_with("mkfs") => Some(format!("`{p}' creates a file system")),
        _ => None,
    }
}

/// The verbs of `diskutil` that only read, each with the options that `man diskutil` gives
/// for it. Aliases such as `information` or `ap` are not in the list.
const DISKUTIL_READS: &[(&[&str], &[&str])] = &[
    (&["list"], &["-plist"]),
    (&["info"], &["-plist", "-all"]),
    (&["apfs", "list"], &["-plist"]),
    (&["apfs", "listSnapshots"], &["-plist"]),
];

/// `diskutil` is denied, but for the verbs that only read, written out in front. The words
/// after the verb are the devices and options of it. `indirect`: another program gives
/// some of the words.
fn diskutil(args: Words, indirect: bool) -> Verdict {
    let written = |verb: &[&str]| {
        args.len() >= verb.len() && verb.iter().zip(args).all(|(v, a)| a.as_deref() == Some(*v))
    };
    let read = DISKUTIL_READS.iter().find(|(verb, _)| written(verb));
    let Some((verb, options)) = read.filter(|_| !indirect) else {
        return Verdict::Deny(
            "`diskutil' can destroy data; only `list', `info', `apfs list' and `apfs listSnapshots', written out in front, are let through".into(),
        );
    };
    let mut v = Verdict::Allow;
    for arg in &args[verb.len()..] {
        match arg.as_deref() {
            Some(a) if a.starts_with('-') && !options.contains(&a) => {
                return Verdict::Deny(format!(
                    "`diskutil {}' is let through only with the options {}",
                    verb.join(" "),
                    options.join(" and ")
                ));
            }
            Some(_) => {}
            None => {
                v = Verdict::Runtime("an argument of `diskutil' is known only when it runs".into());
            }
        }
    }
    v
}

fn is_remove(program: &str) -> bool {
    REMOVES.contains(&program)
}

fn is_guarded(program: &str) -> bool {
    always_denied(program).is_some()
        || is_remove(program)
        || program == "git"
        || program == "gh"
        || program == "glab"
        || SHELLS.contains(&program)
}

/// Programs that the guard restricts or inspects; `RUSTERM_AGENT_ARGS` never
/// adds arguments to them.
pub(crate) fn is_protected_name(program: &str) -> bool {
    always_denied(program).is_some()
        || is_remove(program)
        || SHELLS.contains(&program)
        || WRAPPERS.contains(&program)
        || RUNNERS.contains(&program)
        || OTHERS.contains(&program)
}

/// The words as a program gets them: rush leaves a NUL out when it starts one, and other
/// shells end the word there.
fn without_nul(words: Words) -> [Vec<Option<String>>; 2] {
    let cut = |w: &String| w.split('\0').next().unwrap_or_default().to_string();
    [
        words
            .iter()
            .map(|w| w.as_ref().map(|w| w.replace('\0', "")))
            .collect(),
        words.iter().map(|w| w.as_ref().map(cut)).collect(),
    ]
}

/// Where the command of one of `RUNNERS` starts in its arguments.
fn runner_command(args: Words) -> usize {
    let mut k = 0;
    while let Some(Some(a)) = args.get(k) {
        if !a.starts_with('-') {
            break;
        }
        k += 1;
        let takes_value = matches!(
            a.as_str(),
            "-I" | "-J"
                | "-L"
                | "-n"
                | "-P"
                | "-R"
                | "-S"
                | "-s"
                | "-E"
                | "-a"
                | "-d"
                | "-j"
                | "--arg-file"
                | "--delimiter"
                | "--interval"
                | "--jobs"
                | "--max-args"
                | "--max-chars"
                | "--max-procs"
        ) || a.len() > 2
            && a.bytes().skip(1).all(|c| c.is_ascii_alphanumeric())
            && a.ends_with(['I', 'J', 'L', 'n', 'P', 'R', 'S', 's', 'E', 'a', 'd', 'j']);
        k += usize::from(takes_value);
    }
    k
}

/// An option of `env` whose value is the next word: `-u NAME`, `--argv0 NAME`, or a
/// group that ends in such a letter (`-iu NAME`).
fn env_value_follows(opt: &str) -> bool {
    matches!(opt, "--chdir" | "--unset" | "--argv0")
        || (!opt.starts_with("--")
            && opt.starts_with('-')
            && opt.find(['C', 'u', 'P', 'S', 'a']) == Some(opt.len() - 1))
}

fn is_assignment(word: &str) -> bool {
    match word.split_once('=') {
        Some((name, _)) => {
            let name = name.strip_suffix('+').unwrap_or(name);
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        None => false,
    }
}

/// The text of a word that has no expansion in it.
pub fn literal(w: &Word) -> Option<String> {
    let mut out = String::new();
    for p in w {
        match p {
            Part::Lit(s) | Part::Quoted(s) => out.push_str(s),
            Part::DQ(inner) => out.push_str(&literal(inner)?),
            _ => return None,
        }
    }
    Some(out)
}

/// `literal` as `bash` and `sh` read the word, or with the expansions that can be
/// empty taken out. `None` if there is nothing besides what [`literal`] gives.
/// The guard only adds denials from it. `respelled` is set when the text differs for
/// another reason than an empty expansion.
fn other_literal(w: &[Part], respelled: &mut bool) -> Option<String> {
    fn sure_empty(p: &Part) -> bool {
        match p {
            Part::Param(pe) => {
                matches!(pe.op, ParamOp::Plain) && matches!(pe.name.as_str(), "@" | "*")
            }
            Part::CmdSub(prog) => match prog.items.as_slice() {
                [] => true,
                [item] if item.andor.rest.is_empty() => matches!(
                    item.andor.first.cmds.as_slice(),
                    [Command::Simple(sc)] if sc.redirs.is_empty()
                        && sc.assigns.is_empty()
                        && matches!(
                            sc.words.iter().map(literal).collect::<Vec<_>>().as_slice(),
                            [] | [Some(_)]
                        )
                        && sc.words.first().and_then(literal).is_none_or(|n| n == "true" || n == ":")
                ),
                _ => false,
            },
            _ => false,
        }
    }
    /// An expansion between literal text is taken as empty (`--ha${x}rd`).
    fn walk(parts: &[Part], out: &mut String, open: &mut bool, respelled: &mut bool) -> Option<()> {
        for (k, p) in parts.iter().enumerate() {
            match p {
                Part::Lit(t) => {
                    // `$"..."` is the string alone in bash
                    let t = match (parts.get(k + 1), t.strip_suffix('$')) {
                        (Some(Part::DQ(_)), Some(rest)) => {
                            *respelled = true;
                            rest
                        }
                        _ => t,
                    };
                    *open &= t.is_empty();
                    out.push_str(t);
                }
                Part::Quoted(t) => {
                    *open &= t.is_empty();
                    let start = out.len();
                    push_as_bash(t, out);
                    *respelled |= out[start..] != **t;
                }
                Part::DQ(inner) => walk(inner, out, open, respelled)?,
                p if sure_empty(p) => {}
                Part::Param(_) | Part::CmdSub(_) if !out.is_empty() => *open = true,
                _ => return None,
            }
        }
        Some(())
    }
    let mut out = String::new();
    let mut open = false;
    walk(w, &mut out, &mut open, respelled)?;
    // an expansion at the end of the word is not between literal text
    (!open && !out.is_empty()).then_some(out)
}

/// A `$'...'` string as `bash` reads it: it ends at a NUL, and `\x{hh}` is one
/// character (rush and zsh give a NUL and then `{hh}`).
fn push_as_bash(text: &str, out: &mut String) {
    let mut rest = text;
    while let Some(at) = rest.find('\0') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let hex = tail.strip_prefix('{').and_then(|t| {
            let end = t.bytes().take(9).position(|b| b == b'}')?;
            let c = char::from_u32(u32::from_str_radix(&t[..end], 16).ok()?)?;
            Some((c, &t[end + 1..]))
        });
        match hex {
            Some((c, after)) if c != '\0' => {
                out.push(c);
                rest = after;
            }
            _ => return,
        }
    }
    out.push_str(rest);
}

/// The command name as written is a pattern or a brace: another shell can make a
/// different name from it.
fn pattern_name(words: &[Word]) -> bool {
    let mut wrapped = false;
    for w in words {
        let Some(name) = literal(w) else {
            return false;
        };
        if is_assignment(&name) || (wrapped && name.starts_with('-')) {
            continue;
        }
        if WRAPPERS.contains(&base(&name)) {
            wrapped = true;
            continue;
        }
        if matches!(name.as_str(), "[" | "[[" | "{") {
            return false;
        }
        return w.iter().any(|p| {
            // a glob only in the last part of a path leaves the program unknown
            matches!(p, Part::Lit(t) if base(t).contains(['*', '?'])
                || (base(t).contains('[') && base(t).contains(']'))
                || (t.contains('{') && t.contains('}') && (t.contains(',') || t.contains(".."))))
        });
    }
    false
}

/// The word starts with a `{` that zsh reads as a reserved word where a command starts.
pub(crate) fn opens_block(w: &[Part]) -> bool {
    match w {
        [Part::Lit(s)] => s.len() > 1 && s.starts_with('{'),
        [Part::Lit(s), ..] => s.starts_with('{'),
        _ => false,
    }
}

/// The `{` of the text without quotes minus its `}`, also in the words of `${..}`: zsh
/// counts them as one.
fn brace_depth(w: &[Part]) -> i32 {
    w.iter()
        .map(|p| match p {
            Part::Lit(s) => s
                .bytes()
                .map(|c| i32::from(c == b'{') - i32::from(c == b'}'))
                .sum(),
            Part::Param(pe) => match &pe.op {
                ParamOp::Default { word, .. }
                | ParamOp::Assign { word, .. }
                | ParamOp::Error { word, .. }
                | ParamOp::Alt { word, .. }
                | ParamOp::TrimPrefix { word, .. }
                | ParamOp::TrimSuffix { word, .. } => brace_depth(word),
                ParamOp::Replace { pat, rep, .. } => brace_depth(pat) + brace_depth(rep),
                _ => 0,
            },
            _ => 0,
        })
        .sum()
}

/// The word ends with a `}` that has no `{` for it: zsh ends a block there. A `}` inside
/// a word, or before a quote or an expansion, is text.
pub(crate) fn ends_block(w: &[Part]) -> bool {
    matches!(w.last(), Some(Part::Lit(s)) if s.ends_with('}')) && brace_depth(w) < 0
}

/// The words of a simple command as zsh reads them: a `{` at the start of a command is a
/// reserved word also with the rest of the word next to it, and a `}` at the end of a
/// word ends a block if the word has no `{` for it. A `}` inside a word is text, and so
/// is `{}`, `{a,b}` or `x{y}` where no command starts. `None` if no word is cut.
fn unglued(words: &[Word]) -> Option<Vec<Word>> {
    fn text(w: &[Part]) -> Option<&str> {
        match w {
            [Part::Lit(s)] => Some(s),
            _ => None,
        }
    }
    // nearly every command ends here
    let cut = |w: &Word| (opens_block(w) && text(w) != Some("{}")) || ends_block(w);
    if !words.iter().any(cut) {
        return None;
    }
    let mut out: Vec<Word> = Vec::with_capacity(words.len() + 2);
    let mut cut_any = false;
    // a command can start at the next word; an argument such as `then` changes nothing
    let mut starts = true;
    let (mut count, mut time, mut function) = (false, false, false);
    for word in words {
        let mut w = word.clone();
        // counted once, not for each brace: a word can have very many
        let depth = if opens_block(&w) || ends_block(&w) {
            brace_depth(&w)
        } else {
            0
        };
        let mut opened = 0;
        if opens_block(&w) && (function || starts || depth > 0) {
            if let Some(Part::Lit(s)) = w.first_mut() {
                let all = s.len() - s.trim_start_matches('{').len();
                opened = if function || starts {
                    all
                } else {
                    all.min(depth as usize)
                };
                s.drain(..opened);
                if s.is_empty() {
                    w.remove(0);
                }
            }
            out.extend((0..opened).map(|_| brace("{")));
            starts = true;
            // `{2>&1 x`: the number belongs to the redirection
            if text(&w).is_some_and(|t| t.bytes().all(|b| b.is_ascii_digit())) {
                w.clear();
            }
        }
        let mut ended = 0;
        let left = opened as i32 - depth;
        if left > 0 && text(&w) != Some("}") {
            if let Some(Part::Lit(s)) = w.last_mut() {
                let all = s.len() - s.trim_end_matches('}').len();
                ended = all.min(left as usize);
                s.truncate(s.len() - ended);
                if s.is_empty() {
                    w.pop();
                }
            }
        }
        cut_any |= opened > 0 || ended > 0;
        if !w.is_empty() {
            let word = text(&w).unwrap_or("");
            let closes = matches!(word, "}" | "]]");
            if count {
                // the count of `repeat`
                (count, starts) = (false, true);
            } else if starts {
                count = word == "repeat";
                function |= word == "function";
                time = word == "time" || (time && matches!(word, "-p" | "--"));
                starts = time
                    || closes
                    || matches!(
                        word,
                        "{" | "!"
                            | "always"
                            | "if"
                            | "then"
                            | "elif"
                            | "else"
                            | "while"
                            | "until"
                            | "do"
                            | "coproc"
                            | "nocorrect"
                    );
            } else {
                starts = closes;
            }
            out.push(w);
        }
        out.extend((0..ended).map(|_| brace("}")));
        starts |= ended > 0;
    }
    cut_any.then_some(out)
}

fn brace(c: &str) -> Word {
    vec![Part::Lit(c.to_string())]
}

/// The commands of [`after_reserved`] in the words as they are, and in the words as zsh
/// reads them ([`unglued`]) with the command that a `}` ends there.
///
/// With `patterns`, also the commands behind a cut brace whose name is a pattern. The
/// guard leaves those out: `main` did not see them, and after `echo a}` zsh mostly reports
/// a parse error and runs nothing.
fn hidden(
    words: &[Word],
    redirs: &[Redirect],
    patterns: bool,
    f: &mut dyn FnMut(&[Word]) -> bool,
) -> bool {
    // `{ a >b} always { c; }`: the target ends the block, and only `always` can follow
    if redirs.iter().any(|r| ends_block(&r.word)) {
        for (at, word) in words.iter().enumerate() {
            if matches!(word.as_slice(), [Part::Lit(s)] if s == "always") {
                let mut tail = vec![brace("}")];
                tail.extend_from_slice(&words[at..]);
                if hidden(&tail, &[], patterns, f) {
                    return true;
                }
            }
        }
    }
    if after_reserved(words).into_iter().any(&mut *f) {
        return true;
    }
    let Some(cut) = unglued(words) else {
        return false;
    };
    let end = cut
        .iter()
        .position(|w| matches!(w.as_slice(), [Part::Lit(s)] if s == "}"))
        .unwrap_or(cut.len());
    f(&cut[..end])
        || after_reserved(&cut)
            .into_iter()
            .filter(|w| patterns || !pattern_name(w))
            .any(f)
}

/// The words of a simple command, and each command that zsh finds in them.
pub(crate) fn commands(words: &[Word], redirs: &[Redirect], f: &mut dyn FnMut(&[Word])) {
    f(words);
    hidden(words, redirs, true, &mut |w| {
        f(w);
        false
    });
}

/// The commands that zsh finds in the words of a simple command and the parser does not:
/// - after a reserved word that it does not know: `repeat 2 { a b }`, `time ! a`;
/// - after a `}`: in `{ a } always { b; }` it takes the last one for the end of the
///   first `{`, and in `repeat 2 if { a; b } c` it ends a command at the `;`;
/// - after a `]]`: in `repeat 2 if [[ x && y ]] a` it ends a command at the `&&`.
///
/// The words as they are must be judged too: another shell can read them as arguments.
/// Nothing here tells `echo } a` from the end of a block, so `a` is judged there too.
fn after_reserved(words: &[Word]) -> Vec<&[Word]> {
    fn bare(w: &Word) -> Option<&str> {
        match w.as_slice() {
            [Part::Lit(s)] => Some(s),
            _ => None,
        }
    }
    let next = |from: usize, names: &[&str]| {
        let named = |w: &Word| bare(w).is_some_and(|w| names.contains(&w));
        let at = words.iter().skip(from).position(named);
        at.map_or(words.len(), |at| from + at)
    };
    // the ends of what the parser has cut; a second `]]` is only an argument
    let mut ends: &[&str] = &["}", "]]"];
    let mut i = match words.first().and_then(bare) {
        Some("coproc" | "repeat" | "time" | "nocorrect" | "{") => 0,
        _ => next(0, ends),
    };
    // a brace so far: from there on only zsh can have these commands
    let mut braces = false;
    let mut found = Vec::new();
    while let Some(word) = words.get(i) {
        i += 1;
        match bare(word) {
            Some("repeat") => i += 1, // the count
            Some("time") => {
                i += usize::from(words.get(i).and_then(bare) == Some("-p"));
                i += usize::from(words.get(i).and_then(bare) == Some("--"));
            }
            Some(
                "coproc" | "nocorrect" | "!" | "always" | "if" | "then" | "elif" | "else" | "while"
                | "until" | "do",
            ) => {}
            Some("]]") => ends = &["}"],
            Some("{" | "}") => braces = true,
            // `repeat 2 if [[ x ]] a`
            Some("[[") => i = next(i, &["]]"]),
            Some("function") => i = next(i, &["{"]),
            _ => {
                // without a brace before it, a `}` can be an argument in bash
                let end = if braces { next(i, &["}"]) } else { words.len() };
                found.push(&words[i - 1..end]);
                i = next(i, ends);
            }
        }
    }
    found
}

/// The program that a command starts, as far as its words show.
enum Starts<'a> {
    Nothing,
    /// The word is not literal.
    Unknown,
    /// One of `RUNNERS`, with its arguments.
    Runner(Words<'a>),
    Program {
        /// Its base name.
        name: &'a str,
        /// Where its arguments start.
        args: usize,
        /// One of `WRAPPERS` starts it.
        wrapped: bool,
        /// `command -v` only prints what the name stands for.
        printed: bool,
    },
}

/// What the standard input of a command is, as far as its text shows.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
enum Input {
    #[default]
    Other,
    Pipe,
    Here(Here),
}

/// The text of a here-document or a `<<<`.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Here {
    /// What an expansion gives is a `*`, see [`action_text`].
    text: Rc<str>,
    /// There is no expansion in it.
    known: bool,
    /// It is at the command itself, not at a block around it or a string.
    own: bool,
    /// zsh reads something else too.
    more: bool,
}

impl Input {
    /// The input that the redirections of a command give it, if they change it. The text
    /// of a here-document counts also beside a file: zsh reads both.
    fn of(redirs: &[Redirect], own: bool) -> Option<Input> {
        let mut text = String::new();
        let (mut here, mut known, mut other) = (false, true, false);
        for r in redirs.iter().filter(|r| r.fd.unwrap_or(0) == 0) {
            let mut add = |word: &Word| {
                here = true;
                known &= literal(word).is_some();
                action_text(word, &mut text);
            };
            match r.op {
                RedirOp::HereDoc => add(&r.here.as_ref()?.borrow()),
                RedirOp::HereStr => {
                    add(&r.word);
                    text.push('\n');
                }
                RedirOp::In => other |= !literal(&r.word).is_some_and(|w| is_input(&w)),
                RedirOp::DupIn => other |= literal(&r.word).as_deref() != Some("0"),
                _ => {}
            }
        }
        if here {
            let text = text.into();
            return Some(Input::Here(Here {
                text,
                known,
                own,
                more: other,
            }));
        }
        other.then_some(Input::Other)
    }

    /// The same input for the commands of a string or a file.
    fn inside(&self) -> RefCell<Input> {
        let mut input = self.clone();
        if let Input::Here(here) = &mut input {
            here.own = false;
        }
        RefCell::new(input)
    }
}

struct Guard<'a> {
    cwd: Option<PathBuf>,
    /// The words are final (after expansion) and the current directory is the real one.
    runtime: bool,
    /// The command list can change the current directory before a command runs.
    moves: Cell<bool>,
    /// As `moves`, but `eval` and `emulate -c` count only for what their strings do.
    leaves: bool,
    /// The standard input of the commands, also in a block or a string.
    input: RefCell<Input>,
    depth: u32,
    /// The commands are the action of a `trap`: what is known only when they run is no
    /// reason to deny them.
    trap: bool,
    /// Rush runs none of these commands itself, so no check of the expanded words
    /// follows this one.
    unrun: bool,
    /// A `gh`/`glab` command has a GraphQL document that its words do not show.
    unverified: Cell<Option<Host>>,
    /// Where relative file names start when that is not `cwd` (`env -C`); `None`
    /// inside if it is not known. Only for the files that `gh`/`glab` read.
    files: RefCell<Option<Option<PathBuf>>>,
    /// `files` holds although the list can change the directory.
    files_stay: bool,
    /// Execution directory set explicitly by a wrapper (`env -C`, `find -execdir`):
    /// `None` if no wrapper changed it, `Some(Some(dir))` if known, `Some(None)` if unknown.
    wrapper_dir: RefCell<Option<Option<PathBuf>>>,
    /// The files that `source` reads are judged with the list; `None`: they are not.
    sources: Option<Sources<'a>>,
    /// What the command gives its variables.
    values: Values<'a>,
}

/// What finds the files that a command list reads with `source` or `.`.
struct Sources<'a> {
    list: List<'a>,
    /// Where the list can be when it starts.
    start: Travel,
    /// Where it can be at any of its commands. Only a list with a `source` needs it.
    travel: OnceCell<Travel>,
    /// The files that are being read, the outermost first.
    open: Vec<PathBuf>,
    /// A function of the list can be called later, from another directory.
    called_elsewhere: bool,
    shared: Rc<Shared>,
}

/// A command list, or the text of one that rush cannot parse.
#[derive(Clone, Copy)]
enum List<'a> {
    Program(&'a Program),
    Text(&'a str),
}

/// What all lists of one check have in common, so that files which read each other do
/// not make the work grow with the number of ways through them.
struct Shared {
    files: RefCell<HashMap<PathBuf, Option<Rc<SourceFile>>>>,
    verdicts: RefCell<HashMap<JudgedAs, Verdict>>,
    /// How many more files can be looked at.
    left: Cell<u32>,
}

/// A file, where it can be read, and all else that its verdict depends on.
#[derive(Clone, PartialEq, Eq, Hash)]
struct JudgedAs {
    path: PathBuf,
    dirs: Vec<PathBuf>,
    moves: bool,
    called_elsewhere: bool,
    input: Input,
    trap: bool,
}

struct SourceFile {
    text: String,
    /// The list, or why neither zsh nor another shell has this syntax for rush.
    list: Result<Program, String>,
}

/// The directories that a command list can be in, as far as its text shows.
#[derive(Clone, Default)]
struct Travel {
    dirs: Vec<PathBuf>,
    /// It can also be in others than the first.
    moves: bool,
    /// There are more than `dirs` holds.
    full: bool,
    /// The changes of the directory so far.
    changes: u32,
    /// One of them is in a function, so it can come at any time.
    in_function: bool,
    /// The files that were read, with the changes up to then.
    read: HashMap<PathBuf, u32>,
}

/// The largest file that `source` can read in rush. The guard does not read more either.
pub(crate) const SOURCE_MAX_BYTES: u64 = 65_536;
/// Files that read each other end by themselves (`Shared::verdicts`); this is for the stack.
const SOURCE_MAX_DEPTH: usize = 32;
const SOURCE_MAX_FILES: u32 = 1000;
const TRAVEL_MAX_DIRS: usize = 256;
/// Command strings in command strings.
const STRING_MAX_DEPTH: u32 = 4;

/// How many `find -exec` can be one inside the other.
const FIND_MAX_DEPTH: u32 = 8;

#[cfg(test)]
thread_local! {
    /// The judgements of command strings, for tests.
    static LOOKS: Cell<usize> = const { Cell::new(0) };
    /// The judgements of `find`, for tests.
    static FINDS: Cell<usize> = const { Cell::new(0) };
}

thread_local! {
    /// The judgement is in the second look of [`Guard::string_here`].
    static ELSEWHERE: Cell<bool> = const { Cell::new(false) };
    static FIND_DEPTH: Cell<u32> = const { Cell::new(0) };
    /// The places at which the judgement asked about the directory. Where a first look
    /// reaches none of them, the second one would have the same result.
    static DIRECTORY: Cell<usize> = const { Cell::new(0) };
    /// The judgement asked for a file.
    static FILES: Cell<bool> = const { Cell::new(false) };
}

fn asks_for_the_directory() {
    DIRECTORY.set(DIRECTORY.get() + 1);
}
const BRACE_MAX_WORDS: usize = 1000;

type Parse = fn(&str) -> Result<Program, parser::ParseError>;

/// The syntax of zsh, or else that of another shell.
fn parse_any(text: &str) -> Result<Program, parser::ParseError> {
    parser::parse_any(text)
}

/// A command of the list has a name that is not written out, so the text does not show it.
pub(crate) fn has_open_name(prog: &Program) -> bool {
    any_simple(prog, &mut |words, _| {
        words.first().is_some_and(|w| literal(w).is_none())
    })
}

/// Words that run what follows them in this shell.
const THIS_SHELL: &[&str] = &[
    "builtin",
    "command",
    "time",
    "noglob",
    "nocorrect",
    "-",
    "!",
    "{",
];

impl<'a> List<'a> {
    fn program(self) -> Option<&'a Program> {
        match self {
            List::Program(p) => Some(p),
            List::Text(_) => None,
        }
    }

    /// Call `f` with the words of each simple command, and if it is in a function. For a
    /// text these are guesses: a word that could be a command starts one.
    fn commands(&self, f: &mut dyn FnMut(Words, bool)) {
        match self {
            List::Program(p) => {
                any_simple(p, &mut |words, in_function| {
                    let words: Vec<Option<String>> = words.iter().map(literal).collect();
                    f(&words, in_function);
                    false
                });
            }
            List::Text(text) => {
                // where a function ends is not known
                let function = text.contains("()") || text.contains("function ");
                for TextCommand { words, .. } in text_commands(text) {
                    if words.first().is_some_and(Option::is_none) {
                        f(&words, function);
                    }
                    for (k, w) in words.iter().enumerate() {
                        let starts = match w.as_deref() {
                            // `grep x .`: the last word, so no file
                            Some("source" | ".") => k + 1 < words.len(),
                            Some(w) => changes_dir_name(w),
                            None => false,
                        };
                        if starts {
                            f(&words[k..], function);
                        }
                    }
                }
            }
        }
    }

    /// True if a command of the list can read a file with `source`.
    fn reads_files(&self) -> bool {
        let mut reads = false;
        self.commands(&mut |words, _| {
            let words = in_this_shell(words);
            let string = matches!(words.first(), Some(Some(n)) if matches!(n.as_str(), "eval" | "emulate" | "trap"));
            reads |= string || source_operand(words).is_some();
        });
        reads
    }
}

impl Shared {
    fn new() -> Rc<Shared> {
        Rc::new(Shared {
            files: RefCell::default(),
            verdicts: RefCell::default(),
            left: Cell::new(SOURCE_MAX_FILES),
        })
    }

    /// False if the check has looked at too many files.
    fn take(&self) -> bool {
        let left = self.left.get();
        self.left.set(left.saturating_sub(1));
        left > 0
    }

    /// The file, if it is one that rush would read.
    fn file(&self, path: &Path) -> Option<Rc<SourceFile>> {
        if let Some(known) = self.files.borrow().get(path) {
            return known.clone();
        }
        let file = read_source(path).map(|text| {
            // zsh or another shell reads it: what one of them can parse is judged
            let list = parse_any(&text).map_err(|e| e.msg.to_string());
            Rc::new(SourceFile { text, list })
        });
        self.files
            .borrow_mut()
            .insert(path.to_path_buf(), file.clone());
        file
    }
}

impl SourceFile {
    fn list(&self) -> List<'_> {
        match &self.list {
            Ok(p) => List::Program(p),
            Err(_) => List::Text(&self.text),
        }
    }
}

impl<'a> Sources<'a> {
    fn new(list: List<'a>, start: Travel, open: Vec<PathBuf>, shared: Rc<Shared>) -> Sources<'a> {
        Sources {
            list,
            start,
            travel: OnceCell::new(),
            open,
            called_elsewhere: false,
            shared,
        }
    }

    fn travel(&self) -> &Travel {
        self.travel.get_or_init(|| {
            let mut t = self.start.clone();
            t.follow(self.list, false, &mut self.open.clone(), &self.shared);
            t
        })
    }

    /// The sources of a list that this one runs in the same shell.
    fn within<'b>(&self, list: List<'b>) -> Sources<'b> {
        Sources {
            called_elsewhere: self.called_elsewhere,
            ..Sources::new(
                list,
                self.travel().as_start(),
                self.open.clone(),
                self.shared.clone(),
            )
        }
    }
}

impl Travel {
    fn at(dirs: Vec<PathBuf>, moves: bool) -> Travel {
        Travel {
            dirs,
            moves,
            ..Travel::default()
        }
    }

    /// All of these directories as those in which another list starts.
    fn as_start(&self) -> Travel {
        Travel {
            full: self.full,
            ..Travel::at(self.dirs.clone(), self.moves)
        }
    }

    fn change(&mut self, in_function: bool) {
        self.moves = true;
        self.changes += 1;
        self.in_function |= in_function;
    }

    fn add(&mut self, to: &Path) {
        for k in 0..self.dirs.len() {
            // as `cd` does: `..` takes the last name away
            let dir = lexical_normalize(&self.dirs[k].join(to));
            if self.dirs.contains(&dir) {
                continue;
            }
            if self.dirs.len() == TRAVEL_MAX_DIRS {
                self.full = true;
                return;
            }
            self.dirs.push(dir);
        }
    }

    fn follow(&mut self, list: List, outer: bool, open: &mut Vec<PathBuf>, shared: &Shared) {
        list.commands(&mut |words, inner| {
            let in_function = outer || inner;
            let words = in_this_shell(words);
            match words.first() {
                Some(Some(n)) if matches!(n.as_str(), "cd" | "chdir" | "pushd") => {
                    self.change(in_function);
                    match words[1..].iter().find(|a| !is_option(a)) {
                        Some(Some(to)) => self.add(Path::new(&*crate::raw::os(to))),
                        Some(None) => {}
                        None => {
                            if let Some(home) = std::env::var_os("HOME") {
                                self.add(Path::new(&home));
                            }
                        }
                    }
                }
                Some(Some(n)) if n == "popd" => self.change(in_function),
                Some(Some(n)) if n == "eval" || n == "emulate" => {
                    let text = if n == "eval" {
                        let words: Option<Vec<&str>> =
                            words[1..].iter().map(|w| w.as_deref()).collect();
                        words.map(|words| words.join(" "))
                    } else if let Some(script) = emulate_script(&words[1..]) {
                        script.clone()
                    } else {
                        return;
                    };
                    match text {
                        Some(text) if open.len() < SOURCE_MAX_DEPTH && shared.take() => {
                            self.follow(List::Text(&text), in_function, open, shared);
                        }
                        _ => self.change(in_function),
                    }
                }
                Some(None) => self.change(in_function),
                _ => {
                    let Some(file) = source_operand(words) else {
                        return;
                    };
                    let files = file
                        .map(|f| source_files(f, &self.dirs))
                        .unwrap_or_default();
                    if files.is_empty() {
                        // a file that is not read can do anything
                        self.change(in_function);
                    }
                    for (path, _) in files {
                        self.follow_file(path, in_function, open, shared);
                    }
                }
            }
        });
    }

    fn follow_file(
        &mut self,
        path: PathBuf,
        in_function: bool,
        open: &mut Vec<PathBuf>,
        shared: &Shared,
    ) {
        if open.contains(&path) || self.read.contains_key(&path) || is_claude_snapshot(&path) {
            return;
        }
        match shared.file(&path) {
            Some(file) if open.len() < SOURCE_MAX_DEPTH && shared.take() => {
                open.push(path.clone());
                self.follow(file.list(), in_function, open, shared);
                open.pop();
            }
            _ => self.change(in_function),
        }
        self.read.insert(path, self.changes);
    }
}

fn changes_dir_name(name: &str) -> bool {
    matches!(name, "cd" | "chdir" | "pushd" | "popd" | "eval")
}

fn is_option(word: &Option<String>) -> bool {
    word.as_deref().is_some_and(|w| w.starts_with('-'))
}

/// What can stand between a word of `THIS_SHELL` and the command.
fn is_prefix_word(word: &Option<String>) -> bool {
    is_option(word) || word.as_deref().is_some_and(is_assignment)
}

/// The words after those of `THIS_SHELL` and their options.
fn in_this_shell(words: Words) -> Words {
    let mut rest = words;
    while let [Some(first), tail @ ..] = rest {
        if !THIS_SHELL.contains(&first.as_str()) {
            break;
        }
        let options = tail.iter().take_while(|w| is_prefix_word(w)).count();
        rest = &tail[options..];
    }
    rest
}

/// Options of `bash` that are a word. It takes them with one `-` too.
const LONG_OPTIONS: &[&str] = &[
    "debug",
    "debugger",
    "dump-po-strings",
    "dump-strings",
    "help",
    "init-file",
    "login",
    "noediting",
    "noprofile",
    "norc",
    "posix",
    "protected",
    "rcfile",
    "restricted",
    "verbose",
    "version",
    "wordexp",
];

/// What the options of a shell say, and where they end.
#[derive(Default)]
struct ShellOptions {
    /// `-c`: the first operand is a command string.
    command: bool,
    /// `-s`: the commands come from the standard input.
    input: bool,
    /// The shell prints its version or help, and ends.
    prints: bool,
    /// The place of the first operand. It can be past the end.
    operand: usize,
}

/// The options can be between `-c` and its string (`sh -c -e -- 'a'`), and `+c` is `-c`.
/// A word that only looks like a long option is letters: `-rcfile` has a `c` in zsh, and
/// in bash after a short option.
fn shell_options(shell: &str, args: Words) -> ShellOptions {
    let bash = matches!(shell, "bash" | "sh");
    let named = matches!(shell, "zsh" | "ksh");
    // zsh: a name for `-s`
    let is_input_name = |name: &str| {
        let name = name.replace('_', "");
        shell == "zsh" && name.eq_ignore_ascii_case("shinstdin")
    };
    let mut found = ShellOptions::default();
    let mut short = false;
    while let Some(Some(a)) = args.get(found.operand) {
        if !a.starts_with(['-', '+']) {
            break;
        }
        found.operand += 1;
        if a == "-" || a == "--" || (a == "+" && shell == "zsh") {
            break;
        }
        let mut letters = &a[1..];
        let long = match a.strip_prefix("--") {
            Some(name) => Some(name),
            None if shell == "zsh" => a.strip_prefix("+-"),
            None => (bash && !short && a.starts_with('-') && LONG_OPTIONS.contains(&letters))
                .then_some(letters),
        };
        if let Some(name) = long {
            found.prints |= matches!(name, "version" | "help");
            // `fish --command`
            found.command |= name.starts_with("command");
            found.input |= is_input_name(name);
            found.operand += usize::from(matches!(name, "rcfile" | "init-file" | "emulate"));
            continue;
        }
        short = true;
        if named {
            // the rest of the word is the name of the option, if there is any
            if let Some((before, name)) = letters.split_once('o') {
                letters = before;
                let next = args.get(found.operand).and_then(Option::as_deref);
                found.input |= is_input_name(if name.is_empty() {
                    next.unwrap_or_default()
                } else {
                    name
                });
                found.operand += usize::from(name.is_empty());
            }
        } else {
            found.operand += letters.matches(['o', 'O']).count();
        }
        // ksh has no `+c`
        found.command |= letters.contains('c') && (shell != "ksh" || a.starts_with('-'));
        found.input |= letters.contains('s');
    }
    found
}

/// The command string of a shell, or `None` without `-c`.
fn operand_script<'a>(shell: &str, args: Words<'a>) -> Option<&'a Option<String>> {
    let options = shell_options(shell, args);
    args.get(options.operand).filter(|_| options.command)
}

/// The string that `emulate MODE -c` runs, from the arguments of `emulate`.
fn emulate_script(args: Words<'_>) -> Option<&Option<String>> {
    let mode = args.iter().position(|a| !is_option(a))?;
    operand_script("zsh", &args[mode + 1..])
}

/// True if a shell with these arguments has no script, so that it runs what its standard
/// input gives it.
fn reads_input(shell: &str, args: Words) -> bool {
    let options = shell_options(shell, args);
    // dash runs the string and then its input
    let string_only = options.command && !(shell == "dash" && options.input);
    if string_only || options.prints {
        return false;
    }
    match args.get(options.operand) {
        None => true,
        Some(script) => options.input || script.as_deref().is_some_and(is_input),
    }
}

/// The path is the standard input itself.
fn is_input(path: &str) -> bool {
    matches!(path, "/dev/stdin" | "/dev/fd/0")
}

/// The shell that the words start, if it runs what its standard input gives it.
fn reading_shell(words: Words<'_>) -> Option<&str> {
    // the options of `env` are read in both ways, as in `Guard::words`
    let env = words.iter().flatten().any(|w| base(w) == "env");
    [false, true]
        .into_iter()
        .take(1 + usize::from(env))
        .find_map(|all_env| match Guard::starts(words, all_env) {
            Starts::Program {
                name,
                args,
                printed: false,
                ..
            } if SHELLS.contains(&name) && reads_input(name, &words[args..]) => Some(name),
            _ => None,
        })
}

/// The shell that a pipe gives its commands, in a text that rush cannot parse. Only the
/// first command behind a pipe is looked at.
fn shell_behind_pipe(text: &str) -> Option<&'static str> {
    if !text.contains('|') {
        return None;
    }
    text_commands(text)
        .iter()
        .filter(|c| c.piped)
        .find_map(|c| {
            let block = c.words.iter().take_while(|w| w.as_deref() == Some("{"));
            let name = reading_shell(&c.words[block.count()..])?;
            SHELLS.iter().find(|s| **s == name).copied()
        })
}

/// The action of a `trap` as text. What an expansion gives is not known; a `*` stands for
/// it, which no rule takes for a name or an option.
fn action_text(parts: &[Part], out: &mut String) {
    for (k, p) in parts.iter().enumerate() {
        match p {
            // `$"..."` is the string alone in bash
            Part::Lit(t) if matches!(parts.get(k + 1), Some(Part::DQ(_))) => {
                out.push_str(t.strip_suffix('$').unwrap_or(t))
            }
            Part::Lit(t) | Part::Quoted(t) => out.push_str(t),
            Part::DQ(inner) => action_text(inner, out),
            _ => out.push('*'),
        }
    }
}

/// `text` without the names of the programs that remove files.
fn without_removals(text: &str) -> String {
    text.split_inclusive(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .filter(|w| !is_remove(w.trim_end_matches(|c: char| !c.is_ascii_alphanumeric())))
        .collect()
}

/// The words after the braces are expanded, if there are any: another shell gets the
/// command with them in it.
fn brace_words(source: &[Word]) -> Option<Vec<Option<String>>> {
    let brace = |w: &Word| {
        w.iter()
            .any(|p| matches!(p, Part::Lit(t) if t.contains('{')))
    };
    if !source.iter().any(brace) {
        return None;
    }
    let mut words = Vec::new();
    for w in source {
        if brace(w) && brace_check(w).is_ok() {
            words.extend(expand_braces(w).iter().map(literal));
        } else {
            words.push(literal(w));
        }
        if words.len() > BRACE_MAX_WORDS {
            return None;
        }
    }
    Some(words)
}

/// The file of a command that is `source` or `.`; `Some(None)` if it is not written
/// literally.
fn source_operand(words: Words<'_>) -> Option<Option<&str>> {
    let name = words.first()?.as_deref()?;
    if !matches!(name, "source" | ".") {
        return None;
    }
    let mut rest = &words[1..];
    if rest.first().is_some_and(|w| w.as_deref() == Some("--")) {
        rest = &rest[1..];
    }
    Some(rest.first().and_then(|w| w.as_deref()))
}

/// The files that `source file` can read, each with the directory in which its relative
/// path was found.
fn source_files(file: &str, dirs: &[PathBuf]) -> Vec<(PathBuf, Option<PathBuf>)> {
    let os = crate::raw::os(file);
    let path = Path::new(&*os);
    if path.is_absolute() {
        let found = path.is_file().then(|| (path.to_path_buf(), None));
        return found.into_iter().collect();
    }
    let mut found = Vec::new();
    for dir in dirs {
        let there = dir.join(path);
        // the same place when a part of it is made only by the command (`cd new`)
        let plain = lexical_normalize(&there);
        for p in [there, plain] {
            if p.is_file() && !found.iter().any(|(f, _)| *f == p) {
                found.push((p, Some(dir.clone())));
            }
        }
    }
    if !file.contains('/') {
        // the shells do not agree on the order, or on the current directory for `.`
        let in_path = std::env::var_os("PATH").and_then(|all| {
            std::env::split_paths(&all)
                .map(|d| d.join(path))
                .find(|p| p.is_file())
        });
        found.extend(in_path.map(|p| (p, None)));
    }
    found
}

/// The text of a file for `source`, if it is one that rush would read.
fn read_source(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file()
        || meta.len() > SOURCE_MAX_BYTES
        || is_claude_snapshot(path)
        || is_open_file(path)
    {
        return None;
    }
    std::fs::read(path).ok().map(crate::raw::string)
}

/// The guard can read the file, and nothing in it changes the directory.
pub(crate) fn stays_in_directory(path: &Path) -> bool {
    read_source(path).is_some_and(|text| parse_any(&text).is_ok_and(|p| !leaves_dir(&p)))
}

/// `/dev/stdin`, `/dev/fd/0`: to read it here takes it from the command.
pub(crate) fn is_open_file(path: &Path) -> bool {
    path.starts_with("/dev")
}

/// Claude Code writes this file and reads it before each command of bash. It defines the
/// functions of the user and runs none of them.
pub(crate) fn is_claude_snapshot(path: &Path) -> bool {
    let name = |p: Option<&Path>| Some(p?.file_name()?.to_string_lossy().into_owned());
    name(path.parent()).is_some_and(|d| d == "shell-snapshots")
        && name(Some(path)).is_some_and(|f| f.starts_with("snapshot-"))
}

/// A group of words in a text that rush cannot parse.
struct TextCommand {
    words: Vec<Option<String>>,
    /// It is the first one behind a `|`.
    piped: bool,
}

/// The words of a text that rush cannot parse, in groups that a separator ends. A word
/// with an expansion or a pattern is `None`. The text is only searched, so where the
/// quotes cannot be told (a here-document, or one that is not closed), each line is read
/// for itself too.
fn text_commands(text: &str) -> Vec<TextCommand> {
    let mut all = Vec::new();
    let closed = add_text_commands(text, &mut all);
    if !closed || text.contains("<<") {
        for line in text.replace("\\\n", "").lines() {
            add_text_commands(line, &mut all);
        }
    }
    all
}

/// False if a quote is open at the end.
fn add_text_commands(text: &str, all: &mut Vec<TextCommand>) -> bool {
    // a `|` is before the words
    let mut piped = false;
    // the first group of those that a `|` without a blank after it joins (`a|b|c`)
    let mut joined: Option<usize> = None;
    let mut words: Vec<Option<String>> = Vec::new();
    // the word so far, and if all of it is known
    let mut word: Option<(String, bool)> = None;
    let mut quote = None;
    // the substitutions in double quotes that are open, each with its open brackets;
    // `None` is one in backticks
    let mut inside: Vec<Option<u32>> = Vec::new();
    let mut chars = text.chars().peekable();
    let mut before = ' ';
    while let Some(c) = chars.next() {
        let previous = std::mem::replace(&mut before, c);
        if c == '\\' && quote != Some('\'') && chars.next_if_eq(&'\n').is_some() {
            continue;
        }
        let substitution =
            quote == Some('"') && (c == '`' || (c == '$' && chars.next_if_eq(&'(').is_some()));
        if substitution {
            inside.push((c == '$').then_some(0));
            quote = None;
        } else if quote.is_none() {
            let ends = match (c, inside.last_mut()) {
                ('(', Some(Some(open))) => {
                    *open += 1;
                    false
                }
                (')', Some(Some(0))) | ('`', Some(None)) => true,
                (')', Some(Some(open))) => {
                    *open -= 1;
                    false
                }
                _ => false,
            };
            if ends {
                inside.pop();
                quote = Some('"');
            } else if c == '#' && word.is_none() && previous != '(' {
                // zsh: `(#i)` is a part of a pattern
                while chars.next_if(|c| *c != '\n').is_some() {}
                continue;
            } else if !c.is_whitespace() && !";|&()<>`".contains(c) {
                let (w, known) = word.get_or_insert_with(|| (String::new(), true));
                match c {
                    '\'' | '"' => quote = Some(c),
                    '\\' => w.extend(chars.next()),
                    '$' | '*' | '?' | '~' => *known = false,
                    c => w.push(c),
                }
                continue;
            }
        } else {
            let (w, known) = word.get_or_insert_with(|| (String::new(), true));
            match c {
                c if quote == Some(c) => quote = None,
                '\\' if quote == Some('"') => w.extend(chars.next()),
                '$' if quote == Some('"') => *known = false,
                c => w.push(c),
            }
            continue;
        }
        // `c` ends the word, and most often the command
        let digits = |w: &str| !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit());
        if matches!(c, '<' | '>') && word.as_ref().is_some_and(|(w, _)| digits(w)) {
            // `2>`: not a word
            word = None;
        }
        words.extend(word.take().map(|(w, known)| known.then_some(w)));
        if matches!(c, ' ' | '\t') {
            continue;
        }
        if !words.is_empty() {
            all.push(TextCommand {
                words: std::mem::take(&mut words),
                piped,
            });
            piped = false;
        }
        let first = joined.take();
        match c {
            // not `||` and `>|`
            '|' => {
                piped = !matches!(previous, '|' | '>');
                if chars.peek().is_some_and(|c| !c.is_whitespace()) {
                    joined = first.or(Some(all.len()));
                }
            }
            '&' if previous == '|' => {}
            '\n' | '(' => {}
            ')' => {
                // `case x in bash|sh)`, `(bash|sh)`: most often a pattern
                let pattern = first.map_or(all.len(), |k| k.min(all.len()));
                all[pattern..].iter_mut().for_each(|c| c.piped = false);
                piped = false;
            }
            _ => piped = false,
        }
    }
    words.extend(word.map(|(w, known)| known.then_some(w)));
    if !words.is_empty() {
        all.push(TextCommand { words, piped });
    }
    quote.is_none() && inside.is_empty()
}

type Words<'a> = &'a [Option<String>];

impl<'a> Guard<'a> {
    /// The guard of a whole command, in the current directory.
    fn first(list: List<'a>, unrun: bool) -> Guard<'a> {
        values::reset();
        defined::reset();
        PLAIN.set(matches!(list, List::Program(prog)
            if prog.diskutil_text.as_deref().is_some_and(plain::diskutil_is_plain)));
        Guard {
            unrun,
            ..Guard::first_within(list, std::env::current_dir().ok())
        }
    }

    /// The same for a list that belongs to the command that is judged.
    fn first_within(list: List<'a>, cwd: Option<PathBuf>) -> Guard<'a> {
        let start = Travel::at(cwd.iter().cloned().collect(), false);
        Guard {
            cwd,
            runtime: false,
            moves: Cell::new(true),
            leaves: list.program().is_some_and(leaves_dir),
            input: RefCell::default(),
            depth: 0,
            trap: false,
            unrun: true,
            unverified: Cell::new(None),
            files: RefCell::new(None),
            files_stay: false,
            wrapper_dir: RefCell::new(None),
            sources: Some(Sources::new(list, start, Vec::new(), Shared::new())),
            values: Values::new(list.program(), None),
        }
    }

    /// The guard of one program that rush is about to start.
    fn at_run() -> Guard<'static> {
        Guard {
            cwd: std::env::current_dir().ok(),
            runtime: true,
            moves: Cell::new(false),
            leaves: false,
            input: RefCell::default(),
            depth: 0,
            trap: false,
            unrun: true,
            unverified: Cell::new(None),
            files: RefCell::new(None),
            files_stay: false,
            wrapper_dir: RefCell::new(None),
            sources: None,
            values: Values::default(),
        }
    }

    fn words(&self, words: Words, indirect: bool) -> Verdict {
        let cost = words
            .iter()
            .map(|w| work::WORD + w.as_ref().map_or(0, String::len));
        if !work::charge(cost.sum()) {
            return Verdict::Deny(work::TOO_LARGE.into());
        }
        if words.iter().flatten().any(|w| w.contains('\0')) {
            let [dropped, cut] = without_nul(words);
            return self
                .started(words, indirect)
                .join(self.started(&dropped, indirect))
                .join(self.started(&cut, indirect));
        }
        self.started(words, indirect)
    }

    fn started(&self, words: Words, indirect: bool) -> Verdict {
        let mut v = self.program_words(words, indirect, false);
        // `env` has options whose value the first reading takes for the program. A
        // second reading knows them; both count, so that neither hides a command.
        if words.iter().flatten().any(|w| base(w) == "env") {
            v = v.join(self.program_words(words, indirect, true));
        }
        v.join(self.env_split(words)).join(self.defined(words))
    }

    /// `env -S 'a b'`: the string is split into the command and its arguments.
    fn env_split(&self, words: Words) -> Verdict {
        let all = words;
        let mut words = words.iter().map(|w| w.as_deref());
        if !words.any(|w| w.is_some_and(|w| base(w) == "env")) {
            return Verdict::Allow;
        }
        while let Some(Some(opt)) = words.next() {
            let value = if let Some(v) = opt.strip_prefix("--split-string") {
                v.strip_prefix('=')
            } else if opt.starts_with('-') && !opt.starts_with("--") {
                match opt.split_once('S') {
                    Some((_, v)) => Some(v).filter(|v| !v.is_empty()),
                    None => {
                        if env_value_follows(opt) {
                            words.next();
                        }
                        continue;
                    }
                }
            } else if env_value_follows(opt) {
                words.next();
                continue;
            } else if opt.starts_with("--") || is_assignment(opt) {
                continue;
            } else {
                break;
            };
            let Some(mut text) = value
                .map(str::to_string)
                .or_else(|| words.next().flatten().map(str::to_string))
            else {
                break;
            };
            for w in words.by_ref() {
                text.push(' ');
                text.push_str(w.unwrap_or("\"$x\""));
            }
            // `env -C dir -S '...'` and `env -S '-C dir ...'`: judge as `env` arguments.
            let before = all.iter().position(|w| w.as_deref() == Some(opt));
            let before_words = &all[..before.unwrap_or(0)];
            let as_env = format!("env {text}");
            let v = self.after_wrappers(before_words, || self.nested(&as_env, false));
            if !remote::env_chdirs(before_words).is_empty()
                && (text.contains("-C") || text.contains("--chdir"))
            {
                return v.join(self.nested(&as_env, false));
            }
            return v;
        }
        Verdict::Allow
    }

    fn program_words(&self, words: Words, indirect: bool, all_env: bool) -> Verdict {
        match Self::starts(words, all_env) {
            Starts::Nothing => Verdict::Allow,
            Starts::Unknown => Verdict::Opaque,
            Starts::Runner(args) => self.scan(args),
            Starts::Program {
                name,
                args,
                wrapped,
                ..
            } => {
                // the read-only forms are let through for the name as it is only
                let written = words[args - 1].as_deref().map(last_part);
                if name == "diskutil" && written != Some(name) {
                    return Verdict::Deny(
                        "`diskutil' can destroy data; write its name in lower case".into(),
                    );
                }
                self.after_wrappers(&words[..args], || {
                    self.one_program(name, &words[args..], wrapped, indirect)
                })
            }
        }
    }

    fn starts(words: Words<'_>, all_env: bool) -> Starts<'_> {
        let mut i = 0;
        let mut wrapped = false;
        let mut printed = false;
        loop {
            let word = match words.get(i) {
                None => return Starts::Nothing,
                Some(None) => return Starts::Unknown,
                Some(Some(w)) => w.as_str(),
            };
            i += 1;
            if is_assignment(word) {
                continue;
            }
            let name = base(word);
            if RUNNERS.contains(&name) {
                return Starts::Runner(&words[i..]);
            }
            if !WRAPPERS.contains(&name) {
                return Starts::Program {
                    name,
                    args: i,
                    wrapped,
                    printed,
                };
            }
            wrapped = true;
            // options of the wrapper, and the value of an option that takes one
            while let Some(Some(opt)) = words.get(i) {
                if !opt.starts_with('-') || opt == "-" {
                    break;
                }
                i += 1;
                printed |= name == "command" && opt.contains(['v', 'V']);
                let takes_value = matches!(
                    (name, opt.as_str()),
                    ("env", "-u" | "-C" | "-P" | "-S")
                        | ("nice", "-n")
                        | (
                            "timeout" | "gtimeout",
                            "-s" | "-k" | "--signal" | "--kill-after"
                        )
                        | ("caffeinate", "-t" | "-w")
                        | ("stdbuf", "-i" | "-o" | "-e")
                        | ("arch", "-arch" | "-e" | "-d")
                ) || (all_env && name == "env" && env_value_follows(opt))
                    // `exec -la NAME`
                    || (name == "exec" && opt.find('a') == Some(opt.len() - 1));
                if takes_value {
                    i += 1;
                }
                if opt == "--" {
                    break;
                }
            }
            if matches!(name, "timeout" | "gtimeout") {
                i += 1; // the duration
            }
        }
    }

    fn one_program(&self, program: &str, args: Words, wrapped: bool, indirect: bool) -> Verdict {
        if program == "diskutil" {
            let v = diskutil(args, indirect);
            // A program that rush starts is judged by its final words. Text for another
            // shell has to be simple.
            let simple = self.depth == 0 && !self.trap && PLAIN.get();
            if v != Verdict::Allow || self.runtime || simple {
                return v;
            }
            return Verdict::Runtime(
                "`diskutil' is let through as a simple command, or when rush starts it".into(),
            );
        }
        if let Some(reason) = always_denied(program) {
            return Verdict::Deny(reason);
        }
        match program {
            "rm" | "rmdir" | "unlink" => {
                if indirect {
                    Verdict::Deny(format!("`{program}' gets its targets from another program; the guard cannot check them"))
                } else {
                    self.remove(program, args)
                }
            }
            "find" | "gfind" | "bfs" => self.find(args),
            "git" => self.git(args, !wrapped && !indirect),
            "gh" => self.gh(args).join(self.remote(Host::GitHub, args)),
            "glab" => self.glab(args).join(self.remote(Host::GitLab, args)),
            "eval" => {
                let mut text = String::new();
                for a in args {
                    match a {
                        Some(a) => {
                            text.push_str(a);
                            text.push(' ');
                        }
                        None => return Verdict::Opaque,
                    }
                }
                self.nested(&text, true)
            }
            "emulate" => match emulate_script(args) {
                // zsh runs it, whatever the mode
                Some(Some(script)) => self.string_here(script, true, parse_any),
                Some(None) => Verdict::Opaque,
                None => Verdict::Allow,
            },
            "rg" | "sort" => {
                for (k, a) in args.iter().enumerate() {
                    let a = match a {
                        Some(a) => a,
                        None => continue,
                    };
                    let helper = ["--pre", "--hostname-bin", "--compress-program"]
                        .iter()
                        .find_map(|opt| {
                            let rest = a.strip_prefix(opt)?;
                            match rest.strip_prefix('=') {
                                Some(v) => Some(Some(v.to_string())),
                                None if rest.is_empty() => Some(args.get(k + 1).cloned().flatten()),
                                None => None,
                            }
                        });
                    if let Some(Some(h)) = helper {
                        if is_guarded(base(&h)) {
                            return Verdict::Deny(format!("`{program} {a}' runs `{h}' on files"));
                        }
                    }
                }
                Verdict::Allow
            }
            p if SHELLS.contains(&p) => self.shell(p, args, indirect),
            _ => Verdict::Allow,
        }
    }

    /// Arguments of a program that runs commands: look at each place where a guarded
    /// program starts.
    fn scan(&self, args: Words) -> Verdict {
        let mut v = Verdict::Allow;
        let start = runner_command(args);
        for (k, a) in args.iter().enumerate() {
            if let Some(a) = a {
                // in another case, a word further on is more likely a text than a program
                let starts = k == start && (base(a) != last_part(a) || WRAPPERS.contains(&base(a)));
                if is_guarded(last_part(a)) || starts {
                    v = v.join(self.after_wrappers(args, || self.words(&args[k..], true)));
                }
            }
        }
        v
    }

    fn find(&self, args: Words) -> Verdict {
        // each level judges what is behind it once more, so the time doubles with them
        let depth = FIND_DEPTH.get();
        if depth >= FIND_MAX_DEPTH {
            return Verdict::Deny("too many levels of `find -exec' in `find -exec'".into());
        }
        #[cfg(test)]
        FINDS.set(FINDS.get() + 1);
        FIND_DEPTH.set(depth + 1);
        let v = self.find_in(args);
        FIND_DEPTH.set(depth);
        v
    }

    fn find_in(&self, args: Words) -> Verdict {
        let mut v = Verdict::Allow;
        for (k, a) in args.iter().enumerate() {
            match a.as_deref() {
                Some("-delete") => {
                    return Verdict::Deny(
                        "`find -delete' removes files; give `rm' the names instead".into(),
                    )
                }
                Some("-exec" | "-execdir" | "-ok" | "-okdir") => {
                    let rest = &args[k + 1..];
                    let end = rest
                        .iter()
                        .position(|w| matches!(w.as_deref(), Some(";" | "+")))
                        .unwrap_or(rest.len());
                    // `-execdir` runs in the directory of each file
                    let run = || self.words(&rest[..end], true);
                    let judged = if matches!(args[k].as_deref(), Some("-execdir" | "-okdir")) {
                        self.with_files(None, run)
                    } else {
                        run()
                    };
                    v = v.join(match judged {
                        Verdict::Opaque => Verdict::Allow,
                        other => other,
                    });
                    // nothing is stricter, and the other places take as long
                    if matches!(v, Verdict::Deny(_)) {
                        return v;
                    }
                }
                _ => {}
            }
        }
        v
    }

    /// `direct`: rush itself starts git with these words; no other program does.
    fn git(&self, args: Words, direct: bool) -> Verdict {
        let mut i = 0;
        let sub = loop {
            match args.get(i) {
                None | Some(None) => return Verdict::Allow,
                Some(Some(a)) => {
                    if matches!(
                        a.as_str(),
                        "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path"
                    ) {
                        i += 2;
                    } else if a.starts_with('-') {
                        i += 1;
                    } else {
                        break a.as_str();
                    }
                }
            }
        };
        let rest = &args[i + 1..];
        match sub {
            "reset" => {
                for arg in rest {
                    let Some(a) = arg.as_deref() else { continue };
                    if a == "--" {
                        break;
                    }
                    if git_long(a, "hard") {
                        return Verdict::Deny(
                            "`git reset --hard' discards changes of the work tree; `git reset --keep' stops instead of overwriting uncommitted changes (the branch still moves)".into(),
                        );
                    }
                }
                Verdict::Allow
            }
            "clean" => {
                for arg in rest {
                    let Some(a) = arg.as_deref() else { continue };
                    if a == "--" {
                        break;
                    }
                    if git_long(a, "force")
                        || (a.starts_with('-') && !a.starts_with("--") && a.contains('f'))
                    {
                        return Verdict::Deny(
                            "`git clean -f' removes files that Git does not track; `git clean -n' only lists them".into(),
                        );
                    }
                }
                Verdict::Allow
            }
            "push" => self.git_push(rest, direct),
            "branch" => Self::git_branch(rest),
            "checkout" => Self::git_checkout(rest),
            "switch" => Self::git_switch(rest),
            "worktree" => Self::git_worktree(rest),
            _ => Verdict::Allow,
        }
    }

    fn git_push(&self, rest: Words, direct: bool) -> Verdict {
        // Only the final words of a git that rush starts can be let through. Before the
        // run they are not final, and another shell can make other words of them.
        if direct && leased_push(rest) {
            if self.runtime {
                return Verdict::Allow;
            }
            if !self.unrun {
                return Verdict::Runtime(
                    "`git push' with `--force-with-lease' is let through only when rush runs it"
                        .into(),
                );
            }
        }
        let mut after_dashdash = false;
        let mut j = 0;
        while j < rest.len() {
            let Some(a) = rest[j].as_deref() else {
                j += 1;
                continue;
            };
            if !after_dashdash {
                if a == "--" {
                    after_dashdash = true;
                    j += 1;
                    continue;
                }
                if matches!(
                    a,
                    "-o" | "--push-option" | "--repo" | "--receive-pack" | "--exec"
                ) {
                    j += 2;
                    continue;
                }
                if git_long(a, "mirror") || git_long(a, "prune") {
                    return Verdict::Deny(format!(
                        "`git push {a}' can rewrite or remove remote refs"
                    ));
                }
                if git_long(a, "force")
                    || git_long(a, "force-with-lease")
                    || git_long(a, "delete")
                    || (a.starts_with('-')
                        && !a.starts_with("--")
                        && (a.contains('f') || a.contains('d')))
                {
                    return Verdict::Deny(
                        "`git push' with force or delete rewrites or removes remote refs; only `--force-with-lease=refs/heads/BRANCH:FULL_COMMIT_ID REMOTE [SOURCE]:refs/heads/BRANCH' is let through, not for main, master or a tag".into(),
                    );
                }
            }
            if a.starts_with(':') && a.len() > 1 {
                return Verdict::Deny(
                    "`git push' with a `:branch' refspec deletes a remote ref".into(),
                );
            }
            if a.starts_with('+') && a.len() > 1 {
                return Verdict::Deny(
                    "`git push' with a `+refspec' force-updates a remote ref".into(),
                );
            }
            j += 1;
        }
        Verdict::Allow
    }

    fn git_branch(rest: Words) -> Verdict {
        let mut has_delete = false;
        let mut has_force = false;
        let mut j = 0;
        while j < rest.len() {
            let Some(a) = rest[j].as_deref() else {
                j += 1;
                continue;
            };
            if a == "--" {
                break;
            }
            if matches!(
                a,
                "-u" | "--set-upstream-to"
                    | "--contains"
                    | "--no-contains"
                    | "--merged"
                    | "--no-merged"
                    | "--points-at"
                    | "--sort"
                    | "--format"
                    | "--color"
                    | "--column"
            ) {
                j += 2;
                continue;
            }
            if a.starts_with('-') && !a.starts_with("--") {
                if a.contains('D') {
                    return Verdict::Deny("`git branch -D' force-deletes a branch".into());
                }
                if a.contains('d') {
                    has_delete = true;
                }
                if a.contains('f') {
                    has_force = true;
                }
            } else if git_long(a, "delete") {
                has_delete = true;
            } else if git_long(a, "force") {
                has_force = true;
            }
            j += 1;
        }
        if has_delete && has_force {
            return Verdict::Deny("`git branch --delete --force' force-deletes a branch".into());
        }
        Verdict::Allow
    }

    fn git_checkout(rest: Words) -> Verdict {
        let mut j = 0;
        while j < rest.len() {
            let Some(a) = rest[j].as_deref() else {
                j += 1;
                continue;
            };
            if a == "--" {
                if j + 1 < rest.len() {
                    return Verdict::Deny("`git checkout --' discards working tree changes".into());
                }
                break;
            }
            if matches!(a, "-b" | "-B" | "--orphan" | "--conflict") {
                j += 2;
                continue;
            }
            if git_long(a, "force") {
                return Verdict::Deny(
                    "`git checkout --force' discards working tree changes".into(),
                );
            }
            if a.starts_with('-') && !a.starts_with("--") {
                // short options; `-b' and `-B' take the rest of the word as their value
                for c in a[1..].chars() {
                    if c == 'b' || c == 'B' {
                        break;
                    }
                    if c == 'f' {
                        return Verdict::Deny(
                            "`git checkout -f' discards working tree changes".into(),
                        );
                    }
                }
            }
            j += 1;
        }
        Verdict::Allow
    }

    fn git_switch(rest: Words) -> Verdict {
        let mut j = 0;
        while j < rest.len() {
            let Some(a) = rest[j].as_deref() else {
                j += 1;
                continue;
            };
            if a == "--" {
                break;
            }
            if matches!(
                a,
                "-c" | "-C" | "--create" | "--force-create" | "--orphan" | "--conflict"
            ) {
                j += 2;
                continue;
            }
            if git_long(a, "discard-changes")
                || git_long(a, "force")
                || (a.starts_with('-') && !a.starts_with("--") && a.contains('f'))
            {
                return Verdict::Deny(
                    "`git switch --discard-changes' discards working tree changes".into(),
                );
            }
            j += 1;
        }
        Verdict::Allow
    }

    fn git_worktree(rest: Words) -> Verdict {
        let mut is_remove = false;
        for arg in rest {
            let Some(a) = arg.as_deref() else { continue };
            if a == "--" {
                break;
            }
            if !is_remove {
                if !a.starts_with('-') {
                    if a == "remove" {
                        is_remove = true;
                    } else {
                        return Verdict::Allow;
                    }
                }
                continue;
            }
            if git_long(a, "force")
                || (a.starts_with('-') && !a.starts_with("--") && a.contains('f'))
            {
                return Verdict::Deny(
                    "`git worktree remove --force' removes a worktree with uncommitted changes"
                        .into(),
                );
            }
        }
        Verdict::Allow
    }

    /// `repo delete` and the delete mutations of `api graphql`.
    fn remote(&self, host: Host, args: Words) -> Verdict {
        let judged = remote::judge(host, args, self.read_dir().as_deref());
        if judged.unverified {
            self.unverified.set(Some(host));
        }
        judged.verdict
    }

    /// Where a relative file name of a command starts, if that is known.
    fn file_dir(&self) -> Option<PathBuf> {
        let dir = match &*self.files.borrow() {
            Some(dir) => dir.clone(),
            None => self.cwd.clone(),
        };
        dir.filter(|_| self.runtime || self.files_stay || !self.moves.get())
    }

    /// [`Self::file_dir`] for a check that reads from it.
    fn read_dir(&self) -> Option<PathBuf> {
        asks_for_the_directory();
        FILES.set(true);
        self.file_dir()
    }

    /// Judge with another execution directory set by a wrapper (`env -C`, `find -execdir`).
    fn with_files(&self, dir: Option<PathBuf>, judge: impl FnOnce() -> Verdict) -> Verdict {
        let saved_files = self.files.replace(Some(dir.clone()));
        let saved_wrapper = self.wrapper_dir.replace(Some(dir));
        let verdict = judge();
        self.files.replace(saved_files);
        self.wrapper_dir.replace(saved_wrapper);
        verdict
    }

    /// `judge` the words, in the directory that `env -C` in `wrappers` gives.
    fn after_wrappers(&self, wrappers: Words, judge: impl FnOnce() -> Verdict) -> Verdict {
        let chdirs = remote::env_chdirs(wrappers);
        if chdirs.is_empty() {
            return judge();
        }
        let mut dir = self.read_dir();
        for step in chdirs {
            dir = match step {
                Some(to) if to.is_empty() => Some(PathBuf::new()),
                Some(to) if self.runtime || !has_dynamic_path_chars(&to) => {
                    let os = crate::raw::os(&to);
                    let p = Path::new(&*os);
                    if p.is_absolute() {
                        Some(p.to_path_buf())
                    } else {
                        dir.map(|base| base.join(p))
                    }
                }
                _ => None,
            };
        }
        self.with_files(dir, judge)
    }

    /// The whole command list, with what only the list as a whole can show.
    fn whole(&self, prog: &Program) -> Verdict {
        let v = self.whole_program(prog);
        let Some(text) = &prog.control_text else {
            return v;
        };
        if !defined::inside() {
            if let Some(why) = deny_controls(text) {
                return Verdict::Deny(why);
            }
        }
        // a control character can take the place of a pattern, for example
        v.join(parser::as_it_stands(|| match parse_any(text) {
            Ok(prog) => self.whole_program(&prog),
            Err(e) => deny_unread(text, Unread::Syntax(&e.msg))
                .or_else(|| deny_pipe(text, &e.msg))
                .map_or(Verdict::Allow, Verdict::Deny),
        }))
    }

    fn whole_program(&self, prog: &Program) -> Verdict {
        let v = self.program(prog);
        match self.unverified.get() {
            Some(host) => v.join(remote::written_in(host, prog, self.read_dir().as_deref())),
            None => v,
        }
    }

    fn gh(&self, args: Words) -> Verdict {
        let mut i = 0;
        let sub = loop {
            match args.get(i) {
                None | Some(None) => return Verdict::Allow,
                Some(Some(a)) => {
                    if matches!(a.as_str(), "-R" | "--repo") {
                        i += 2;
                    } else if a.starts_with('-') {
                        i += 1;
                    } else {
                        break a.as_str();
                    }
                }
            }
        };
        if sub != "api" {
            return Verdict::Allow;
        }
        let rest = &args[i + 1..];
        let mut j = 0;
        while j < rest.len() {
            let Some(a) = rest[j].as_deref() else {
                j += 1;
                continue;
            };
            if a == "--" {
                break;
            }
            if a == "-X" || a == "--method" {
                if let Some(Some(m)) = rest.get(j + 1) {
                    if m.eq_ignore_ascii_case("DELETE") {
                        return Verdict::Deny(
                            "`gh api -X DELETE' deletes a GitHub resource".into(),
                        );
                    }
                }
                j += 2;
                continue;
            }
            if let Some(m) = a.strip_prefix("-X").or_else(|| a.strip_prefix("--method=")) {
                let m = m.strip_prefix('=').unwrap_or(m);
                if m.eq_ignore_ascii_case("DELETE") {
                    return Verdict::Deny("`gh api -X DELETE' deletes a GitHub resource".into());
                }
            } else if matches!(
                a,
                "-H" | "--header"
                    | "-f"
                    | "-F"
                    | "--raw-field"
                    | "--field"
                    | "-q"
                    | "--jq"
                    | "-t"
                    | "--template"
                    | "--input"
                    | "--cache"
                    | "--hostname"
            ) {
                j += 2;
                continue;
            }
            j += 1;
        }
        Verdict::Allow
    }

    fn glab(&self, args: Words) -> Verdict {
        let mut i = 0;
        let sub = loop {
            match args.get(i) {
                None | Some(None) => return Verdict::Allow,
                Some(Some(a)) => {
                    if matches!(a.as_str(), "-R" | "--repo" | "--hostname") {
                        i += 2;
                    } else if a.starts_with('-') {
                        i += 1;
                    } else {
                        break a.as_str();
                    }
                }
            }
        };
        if sub != "api" {
            return Verdict::Allow;
        }
        let rest = &args[i + 1..];
        let mut j = 0;
        while j < rest.len() {
            let Some(a) = rest[j].as_deref() else {
                j += 1;
                continue;
            };
            if a == "--" {
                break;
            }
            if a == "-X" || a == "--method" {
                if let Some(Some(m)) = rest.get(j + 1) {
                    if m.eq_ignore_ascii_case("DELETE") {
                        return Verdict::Deny(
                            "`glab api -X DELETE' deletes a GitLab resource".into(),
                        );
                    }
                }
                j += 2;
                continue;
            }
            if let Some(m) = a.strip_prefix("-X").or_else(|| a.strip_prefix("--method=")) {
                let m = m.strip_prefix('=').unwrap_or(m);
                if m.eq_ignore_ascii_case("DELETE") {
                    return Verdict::Deny("`glab api -X DELETE' deletes a GitLab resource".into());
                }
            } else if matches!(
                a,
                "-H" | "--header"
                    | "-f"
                    | "-F"
                    | "--raw-field"
                    | "--field"
                    | "--input"
                    | "--hostname"
                    | "-R"
                    | "--repo"
            ) {
                j += 2;
                continue;
            }
            j += 1;
        }
        Verdict::Allow
    }

    fn shell(&self, program: &str, args: Words, indirect: bool) -> Verdict {
        let operand = match operand_script(program, args) {
            Some(Some(script)) => self.nested(script, false),
            _ => Verdict::Allow,
        };
        self.first_script(program, args, indirect)
            .join(operand)
            .join(self.ksh_operand(program, args))
    }

    /// ksh runs its operands as a command when the first one is no file: it reads the
    /// first one as shell text and puts the others behind it as they are.
    fn ksh_operand(&self, program: &str, args: Words) -> Verdict {
        if program != "ksh" {
            return Verdict::Allow;
        }
        let options = shell_options(program, args);
        if options.command || options.input {
            return Verdict::Allow;
        }
        let Some([Some(first), rest @ ..]) = args.get(options.operand..) else {
            return Verdict::Allow;
        };
        // `ksh ./t*.sh`: a file
        let file = first.contains(['*', '?', '[', '~'])
            && !first.contains([' ', '\t', '\n', ';', '|', '&', '$', '`', '(', '<', '>', '{']);
        if file {
            return Verdict::Allow;
        }
        let mut text = first.clone();
        for word in rest {
            match word {
                Some(w) => text.push_str(&format!(" '{}'", w.replace('\'', "'\\''"))),
                None => text.push_str(" \"$x\""),
            }
        }
        self.nested(&text, false)
    }

    fn first_script(&self, program: &str, args: Words, indirect: bool) -> Verdict {
        let mut i = 0;
        while let Some(a) = args.get(i) {
            let a = match a {
                Some(a) => a,
                None => return Verdict::Opaque,
            };
            if !a.starts_with('-') || a == "-" || a == "--" {
                break;
            }
            i += 1;
            if a.starts_with("--") {
                continue;
            }
            if a.contains('c') {
                return match args.get(i) {
                    Some(Some(script)) => self.nested(script, false),
                    Some(None) => Verdict::Opaque,
                    None => Verdict::Allow,
                };
            }
            if a.ends_with('o') {
                i += 1;
            }
        }
        if indirect {
            return Verdict::Deny(format!(
                "`{program}' gets what it runs from another program; the guard cannot check it"
            ));
        }
        Verdict::Allow
    }

    /// What a `source` in the words reads, judged as a part of the command list.
    fn sourced(&self, words: Words) -> Verdict {
        let Some(Some(file)) = source_operand(in_this_shell(words)) else {
            return Verdict::Allow;
        };
        // only root can change what is in `/etc`
        if !file.starts_with("/etc/") || file.contains("..") {
            FILES.set(true);
        }
        let Some(sources) = &self.sources else {
            return Verdict::Allow;
        };
        let travel = sources.travel();
        let files = source_files(file, &travel.dirs);
        if travel.full && !file.starts_with('/') {
            return Verdict::Runtime(format!("the directory of `{file}' is not known"));
        }
        let mut v = Verdict::Allow;
        for (path, dir) in files {
            if sources.open.contains(&path) {
                continue;
            }
            let Some(source) = sources.shared.file(&path) else {
                continue;
            };
            if sources.open.len() >= SOURCE_MAX_DEPTH || !sources.shared.take() {
                if deny_unread(&source.text, Unread::Name).is_some() || source.list().reads_files()
                {
                    v = v.join(Verdict::Runtime(format!(
                        "the command reads too many files to check `{file}'"
                    )));
                }
                continue;
            }
            v = v.join(self.sourced_file(file, path, dir, &source, sources));
        }
        v
    }

    fn sourced_file(
        &self,
        file: &str,
        path: PathBuf,
        dir: Option<PathBuf>,
        source: &SourceFile,
        sources: &Sources,
    ) -> Verdict {
        let travel = sources.travel();
        // the directory changes after the file is read, and its functions are still there
        let called_elsewhere = sources.called_elsewhere
            || travel.in_function
            || travel.read.get(&path).is_none_or(|n| *n < travel.changes);
        // a relative path was found in `dir`, so that is where the command is
        let dir_there = dir.as_ref().filter(|d| d.is_dir());
        let mut start = match &dir {
            // the command makes it, so what is in it is not known
            Some(d) => Travel::at(vec![d.clone()], dir_there.is_none()),
            None => travel.as_start(),
        };
        if called_elsewhere && dir.is_some() {
            start.dirs.extend(travel.dirs.iter().cloned());
        }
        let key = JudgedAs {
            path: path.clone(),
            dirs: start.dirs.clone(),
            moves: start.moves,
            called_elsewhere,
            input: self.input.borrow().clone(),
            trap: self.trap,
        };
        // a sourced file is found from the directory, and its verdict may be kept
        asks_for_the_directory();
        if let Some(known) = sources.shared.verdicts.borrow().get(&key) {
            return known.clone();
        }
        // a file that reads this one again adds nothing to what is found here
        let mut verdicts = sources.shared.verdicts.borrow_mut();
        verdicts.insert(key.clone(), Verdict::Allow);
        drop(verdicts);
        let mut open = sources.open.clone();
        open.push(path);
        let list = source.list();
        let inner = Guard {
            cwd: dir_there.cloned().or_else(|| self.cwd.clone()),
            runtime: false,
            moves: Cell::new(start.moves || source.list.as_ref().is_ok_and(changes_dir)),
            leaves: start.moves || source.list.as_ref().is_ok_and(leaves_dir),
            input: self.input.borrow().inside(),
            depth: self.depth,
            trap: self.trap,
            unrun: true,
            unverified: Cell::new(None),
            files: RefCell::new(None),
            files_stay: false,
            wrapper_dir: self.wrapper_dir.clone(),
            sources: Some(Sources {
                called_elsewhere,
                ..Sources::new(list, start, open, sources.shared.clone())
            }),
            // not those of the command: the verdict is kept for the file
            values: Values::new(list.program(), None),
        };
        let judged = match &source.list {
            Ok(prog) => inner.whole(prog),
            Err(msg) => match deny_unread(&source.text, Unread::Syntax(msg)) {
                Some(why) => Verdict::Deny(why),
                None => inner.sourced_by(list),
            },
        };
        let v = match judged {
            Verdict::Runtime(what) if what.contains('`') && what.ends_with("')") => {
                Verdict::Runtime(what)
            }
            Verdict::Runtime(what) => Verdict::Runtime(format!("{what} (in `{file}')")),
            Verdict::Opaque if self.trap => Verdict::Allow,
            Verdict::Opaque => match deny_unread(&source.text, Unread::Name) {
                Some(_) => Verdict::Runtime(format!(
                    "a command name in `{file}' is known only when it runs"
                )),
                None => Verdict::Allow,
            },
            v => v,
        };
        sources.shared.verdicts.borrow_mut().insert(key, v.clone());
        v
    }

    /// Only the files that a list reads, for a list that rush cannot parse.
    fn sourced_by(&self, list: List) -> Verdict {
        let mut v = Verdict::Allow;
        list.commands(&mut |words, _| {
            let words = in_this_shell(words);
            let judged = match words.first() {
                Some(Some(n)) if n == "eval" => {
                    let text: Option<Vec<&str>> = words[1..].iter().map(|w| w.as_deref()).collect();
                    text.map_or(Verdict::Allow, |t| self.nested(&t.join(" "), true))
                }
                _ => self.sourced(words),
            };
            v = std::mem::replace(&mut v, Verdict::Allow).join(judged);
        });
        v
    }

    /// `$(cd x && . ./f)`: a list of its own, with its own changes of the directory.
    fn substitution(&self, prog: &Program) -> Verdict {
        // true for a `source` too
        if self.runtime || !changes_dir(prog) {
            return self.program(prog);
        }
        let inner = Guard {
            cwd: self.cwd.clone(),
            runtime: self.runtime,
            moves: Cell::new(true),
            leaves: self.leaves || leaves_dir(prog),
            input: self.input.borrow().inside(),
            depth: self.depth,
            trap: self.trap,
            unrun: self.unrun,
            unverified: Cell::new(None),
            // as without the substitution: better a wrong file than none
            files: RefCell::new(Some(self.file_dir())),
            files_stay: true,
            wrapper_dir: self.wrapper_dir.clone(),
            sources: self.sources.as_ref().map(|s| s.within(List::Program(prog))),
            values: Values::new(None, Some(&self.values)),
        };
        let v = inner.program(prog);
        if let Some(host) = inner.unverified.get() {
            self.unverified.set(Some(host));
        }
        v
    }

    /// A command string that another shell runs, or this one (`eval`).
    fn nested(&self, text: &str, this_shell: bool) -> Verdict {
        self.string_here(text, this_shell, parser::parse)
    }

    /// A string that starts where the command is. After a `cd` that is another directory,
    /// which only rush knows when it runs the command.
    fn string_here(&self, text: &str, this_shell: bool, parse: Parse) -> Verdict {
        // in such a look the directory is not known at any depth: two looks at each
        // level would double with the depth
        if ELSEWHERE.get() {
            return self.string(text, this_shell, parse, true);
        }
        let asked = DIRECTORY.get();
        let v = self.string(text, this_shell, parse, false);
        let elsewhere = self.sources.as_ref().is_some_and(|s| s.called_elsewhere);
        if !(self.leaves || elsewhere) || matches!(v, Verdict::Deny(_)) || DIRECTORY.get() == asked
        {
            return v;
        }
        ELSEWHERE.set(true);
        let moved = self.string(text, this_shell, parse, true);
        ELSEWHERE.set(false);
        v.join(match moved {
            Verdict::Deny(why) => Verdict::Runtime(why),
            moved => moved,
        })
    }

    /// `moved`: the directory in which the string starts is not known.
    fn string(&self, text: &str, this_shell: bool, parse: Parse, moved: bool) -> Verdict {
        if !work::charge(text.len()) {
            return Verdict::Deny(work::TOO_LARGE.into());
        }
        #[cfg(test)]
        LOOKS.set(LOOKS.get() + 1);
        if self.depth >= STRING_MAX_DEPTH {
            return Verdict::Deny("too many levels of commands in commands".into());
        }
        if text.contains('\0') {
            // a shell leaves it out of its input, or ends the string there
            let cut = text.split('\0').next().unwrap_or_default();
            return self
                .string_text(text, this_shell, parse, moved)
                .join(self.string_text(&text.replace('\0', ""), this_shell, parse, moved))
                .join(self.string_text(cut, this_shell, parse, moved));
        }
        self.string_text(text, this_shell, parse, moved)
    }

    fn string_text(&self, text: &str, this_shell: bool, parse: Parse, moved: bool) -> Verdict {
        match parse(text) {
            Ok(prog) => self.string_list(text, &prog, this_shell, moved),
            Err(e) => {
                let why = deny_controls(text);
                if let Some(why) = why.or_else(|| deny_unread(text, Unread::Syntax(&e.msg))) {
                    return Verdict::Deny(why);
                }
                // bash has syntax that only the parser for zsh reads (`[[`)
                let v = match parser::parse_zsh(text) {
                    Ok(prog) => self.string_list(text, &prog, this_shell, moved),
                    Err(_) => deny_pipe(text, &e.msg).map_or(Verdict::Allow, Verdict::Deny),
                };
                // the list is only a text: look at the files that it reads
                let sources = self.sources.as_ref().filter(|_| this_shell);
                v.join(match sources.map(|s| s.within(List::Text(text))) {
                    Some(sources) => {
                        let inner = Guard {
                            cwd: self.cwd.clone(),
                            runtime: false,
                            moves: Cell::new(true),
                            leaves: true,
                            input: self.input.borrow().inside(),
                            depth: self.depth + 1,
                            trap: self.trap,
                            unrun: true,
                            unverified: Cell::new(None),
                            files: RefCell::new(None),
                            files_stay: false,
                            wrapper_dir: self.wrapper_dir.clone(),
                            sources: Some(sources),
                            values: Values::new(None, Some(&self.values)),
                        };
                        match inner.sourced_by(List::Text(text)) {
                            Verdict::Runtime(what) => Verdict::Deny(what),
                            v => v,
                        }
                    }
                    None => Verdict::Allow,
                })
            }
        }
    }

    /// The list that `text` is.
    fn string_list(&self, text: &str, prog: &Program, this_shell: bool, moved: bool) -> Verdict {
        let list = List::Program(prog);
        let inner = Guard {
            cwd: self.cwd.clone(),
            runtime: false,
            moves: Cell::new(moved || changes_dir(prog)),
            leaves: moved || leaves_dir(prog),
            input: self.input.borrow().inside(),
            depth: self.depth + 1,
            trap: self.trap,
            unrun: true,
            unverified: Cell::new(None),
            // `cd x && sh -c ...`: the string runs in another directory
            files: RefCell::new(match self.file_dir() {
                Some(_) if self.files.borrow().is_none() => None,
                dir => Some(dir),
            }),
            files_stay: false,
            wrapper_dir: self.wrapper_dir.clone(),
            sources: self
                .sources
                .as_ref()
                .filter(|_| this_shell)
                .map(|s| s.within(list)),
            values: Values::new(Some(prog), Some(&self.values)),
        };
        match inner.whole(prog) {
            Verdict::Runtime(what) => Verdict::Deny(format!(
                "{what} (in a command string; the guard cannot check it when it runs)"
            )),
            Verdict::Opaque => {
                deny_unread(text, Unread::Name).map_or(Verdict::Allow, Verdict::Deny)
            }
            v => v,
        }
    }

    /// The action of a `trap`, which this shell runs later. Most are for clean-up
    /// (`rm -rf "$tmp"`), so only what is written out in it is judged.
    fn trap(&self, source: &[Word], words: Words) -> Verdict {
        let rest = in_this_shell(words);
        if !matches!(rest.first(), Some(Some(n)) if n == "trap") {
            return Verdict::Allow;
        }
        let mut args = &source[words.len() - rest.len() + 1..];
        if args.first().and_then(literal).as_deref() == Some("--") {
            args = &args[1..];
        }
        // with one word, that is a signal
        let [action, _, ..] = args else {
            return Verdict::Allow;
        };
        let mut text = String::new();
        action_text(action, &mut text);
        self.later(&text)
    }

    /// Commands that this shell can run at any time after this one.
    fn later(&self, text: &str) -> Verdict {
        if self.depth >= STRING_MAX_DEPTH {
            return Verdict::Deny("too many levels of commands in commands".into());
        }
        if !work::charge(text.len()) {
            return Verdict::Deny(work::TOO_LARGE.into());
        }
        let prog = match parse_any(text) {
            Ok(p) => p,
            Err(e) => {
                return deny_controls(text)
                    .or_else(|| deny_unread(&without_removals(text), Unread::Syntax(&e.msg)))
                    .or_else(|| deny_pipe(text, &e.msg))
                    .map_or(Verdict::Allow, Verdict::Deny)
            }
        };
        let called_elsewhere = self.sources.as_ref().is_some_and(|s| s.called_elsewhere);
        let inner = Guard {
            cwd: self.cwd.clone(),
            runtime: false,
            moves: Cell::new(self.moves.get() || called_elsewhere || changes_dir(&prog)),
            leaves: self.leaves || called_elsewhere || leaves_dir(&prog),
            input: self.input.borrow().inside(),
            depth: self.depth + 1,
            trap: true,
            unrun: self.unrun,
            unverified: Cell::new(None),
            files: RefCell::new(Some(self.file_dir())),
            files_stay: false,
            wrapper_dir: self.wrapper_dir.clone(),
            sources: self
                .sources
                .as_ref()
                .map(|s| s.within(List::Program(&prog))),
            values: Values::default(),
        };
        match inner.whole(&prog) {
            Verdict::Opaque => Verdict::Allow,
            v => v,
        }
    }

    fn remove(&self, program: &str, args: Words) -> Verdict {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        self.remove_with_rules(program, args, home.as_deref(), DEFAULT_PROTECTED_RULES)
    }

    fn remove_with_rules(
        &self,
        program: &str,
        args: Words,
        home: Option<&Path>,
        rules: ProtectedRules<'_>,
    ) -> Verdict {
        self.remove_with_limits(program, args, home, rules, DEFAULT_SCAN_LIMITS)
    }

    fn remove_with_limits(
        &self,
        program: &str,
        args: Words,
        home: Option<&Path>,
        rules: ProtectedRules<'_>,
        limits: ScanLimits,
    ) -> Verdict {
        // BSD `rm', `rmdir' and `unlink' stop reading options at the first operand:
        // a later word that starts with `-' is a path.
        let mut operands: Vec<&Option<String>> = Vec::new();
        let mut options = true;
        for arg in args {
            match arg {
                Some(a) if options && a == "--" => options = false,
                Some(a) if options && a.starts_with('-') && a != "-" => {}
                _ => {
                    options = false;
                    operands.push(arg)
                }
            }
        }
        if operands.is_empty() {
            return Verdict::Allow;
        }
        let wrapper_dir = self.wrapper_dir.borrow().clone();
        let wrapper_unknown = matches!(wrapper_dir, Some(None));
        let mut trap_unknown: Option<&str> = None;
        if !self.runtime {
            // what about an operand is known only when the command runs
            asks_for_the_directory();
            let unknown = |op: &Option<String>| match op {
                // a word that the shell can still change: a pattern (including zsh
                // extendedglob `^`, `#`, `(`, `)`, `|`, `<`, `>` and bash extglob),
                // a brace, `~`, `=name`
                Some(t) if has_dynamic_path_chars(t) => Some("targets"),
                None => Some("targets"),
                Some(t) if self.moves.get() && wrapper_dir.is_none() && !t.starts_with('/') => {
                    Some("directory")
                }
                Some(_) => None,
            };
            if self.trap {
                trap_unknown = operands.iter().find_map(|op| unknown(op));
                operands.retain(|op| unknown(op).is_none());
                if operands.is_empty() && !wrapper_unknown && defined::inside() {
                    return Verdict::Allow;
                }
            } else if !wrapper_unknown {
                if let Some(what) = operands.iter().find_map(|op| unknown(op)) {
                    let verb = if what == "targets" { "are" } else { "is" };
                    return Verdict::Runtime(format!(
                        "the {what} of `{program}' {verb} known only when it runs"
                    ));
                }
            }
        }
        let orig_cwd = self
            .cwd
            .as_ref()
            .and_then(|c| std::fs::canonicalize(c).ok());
        let effective_cwd = match wrapper_dir {
            Some(Some(ref wdir)) => {
                if wdir.as_os_str().is_empty() {
                    return Verdict::Deny(format!(
                        "`{program}': the working directory is not known"
                    ));
                }
                match std::fs::canonicalize(wdir).ok().filter(|p| p.is_dir()) {
                    Some(c) => Some(c),
                    None => {
                        return Verdict::Deny(format!(
                            "`{program}': the directory `{}' is not known",
                            crate::raw::os_string(wdir)
                        ));
                    }
                }
            }
            Some(None) => None,
            None => match orig_cwd.clone() {
                Some(c) => Some(c),
                None => {
                    return Verdict::Deny(format!(
                        "`{program}': the current directory is not known"
                    ));
                }
            },
        };
        let recursive = rm_is_recursive(program, args, self.runtime);
        let current_workspace = effective_cwd.as_deref().and_then(workspace_root);
        let mut git_roots: Vec<PathBuf> = Vec::new();
        if let Some(ref r) = current_workspace {
            git_roots.push(r.clone());
        }
        if let Some(ref c) = orig_cwd {
            if let Some(r) = workspace_root(c) {
                if !git_roots.contains(&r) {
                    git_roots.push(r);
                }
            }
        }
        let in_git = !git_roots.is_empty();
        let mut protected: Option<ProtectedSet<'_>> = None;

        for op in &operands {
            let Some(op) = op.as_deref() else {
                continue;
            };
            if !self.runtime && has_dynamic_path_chars(op) {
                continue;
            }
            if op == "~" {
                return Verdict::Deny(format!("`{program} ~' targets the home directory"));
            }
            if let Some(reason) = protected_reference_reason(program, op) {
                return Verdict::Deny(reason);
            }
            let target = if let Some(rest) = op.strip_prefix("~/") {
                match home.filter(|h| !h.to_string_lossy().trim().is_empty()) {
                    Some(base) => {
                        let rest = rest.trim_start_matches('/');
                        if rest.is_empty() {
                            resolve_path(base, true)
                        } else {
                            resolve_target(base, rest)
                        }
                    }
                    None => {
                        return Verdict::Deny(format!(
                            "`{program} {op}': the home directory is not known"
                        ));
                    }
                }
            } else if op.starts_with('/') {
                resolve_target(Path::new("/"), op)
            } else if let Some(ref cwd) = effective_cwd {
                resolve_target(cwd, op)
            } else {
                continue;
            };
            let target = match target {
                Ok(t) => t,
                Err(reason) => {
                    return Verdict::Deny(format!("`{program}' target `{op}': {reason}"));
                }
            };
            let set = match protected {
                Some(ref s) => s,
                None => {
                    let root_refs: Vec<&Path> = git_roots.iter().map(PathBuf::as_path).collect();
                    match ProtectedSet::new(current_workspace.as_deref(), &root_refs, home, rules) {
                        Ok(s) => protected.insert(s),
                        Err(reason) => {
                            return Verdict::Deny(format!("`{program}' target `{op}': {reason}"));
                        }
                    }
                }
            };
            if let Some(reason) = set.check(program, op, &target) {
                return Verdict::Deny(reason);
            }
            if recursive {
                if let Some(reason) = set.check_contains(program, op, &target, limits) {
                    return Verdict::Deny(reason);
                }
            }
        }
        if wrapper_unknown {
            if self.runtime || self.trap {
                return Verdict::Deny(format!("`{program}': the working directory is not known"));
            }
            return Verdict::Runtime(format!(
                "the directory of `{program}' is known only when it runs"
            ));
        }
        if let Some(what) = trap_unknown {
            if !in_git {
                let verb = if what == "targets" { "are" } else { "is" };
                return Verdict::Runtime(format!(
                    "the {what} of `{program}' {verb} known only when it runs"
                ));
            }
        }
        Verdict::Allow
    }

    // ----- the syntax tree -----

    fn program(&self, p: &Program) -> Verdict {
        let mut v = Verdict::Allow;
        for item in &p.items {
            v = v.join(self.pipeline(&item.andor.first));
            for (_, pl) in &item.andor.rest {
                v = v.join(self.pipeline(pl));
            }
        }
        v
    }

    fn pipeline(&self, pl: &Pipeline) -> Verdict {
        let mut v = Verdict::Allow;
        for (k, c) in pl.cmds.iter().enumerate() {
            let block = self.input.borrow().clone();
            if k > 0 {
                self.input.replace(Input::Pipe);
            }
            v = v.join(self.command(c, k > 0));
            self.input.replace(block);
        }
        v
    }

    /// `behind`: the pipe is that of the command itself, not of a block around it.
    fn command(&self, c: &Command, behind: bool) -> Verdict {
        // zsh reads both in `... | sh < file`
        let own_input = |redirs: &[Redirect], own: bool| {
            if behind || redirs.is_empty() {
                return;
            }
            if let Some(input) = Input::of(redirs, own) {
                self.input.replace(input);
            }
        };
        match c {
            Command::Simple(sc) => {
                let mut v = Verdict::Allow;
                for (_, w) in &sc.assigns {
                    v = v.join(self.word(w));
                }
                v = v.join(self.assigned(&sc.assigns));
                for w in &sc.words {
                    v = v.join(self.word(w));
                }
                v = v.join(self.redirs(&sc.redirs));
                own_input(&sc.redirs, true);
                v = v.join(self.simple(&sc.words));
                hidden(&sc.words, &sc.redirs, false, &mut |words| {
                    v = std::mem::replace(&mut v, Verdict::Allow).join(self.simple(words));
                    false
                });
                v
            }
            Command::FuncDef(_, body, _) => {
                let here = self.moves.get();
                let elsewhere = self.sources.as_ref().is_some_and(|s| s.called_elsewhere);
                self.moves.set(here || elsewhere);
                let v = self.command(body, false);
                self.moves.set(here);
                v
            }
            Command::Compound(comp, redirs) => {
                let v = self.redirs(redirs);
                own_input(redirs, false);
                v.join(match comp {
                    Compound::Brace(p) | Compound::Subshell(p) => self.program(p),
                    Compound::If { conds, els } => {
                        let mut v = Verdict::Allow;
                        for (c, b) in conds {
                            v = v.join(self.program(c)).join(self.program(b));
                        }
                        match els {
                            Some(p) => v.join(self.program(p)),
                            None => v,
                        }
                    }
                    Compound::While { cond, body, .. } => {
                        self.program(cond).join(self.program(body))
                    }
                    Compound::For {
                        var, words, body, ..
                    } => {
                        let words = words.as_deref().unwrap_or_default();
                        let mut v = self.looped(var, words);
                        for w in words {
                            v = v.join(self.word(w));
                        }
                        v.join(self.program(body))
                    }
                    Compound::Case { word, arms, .. } => {
                        let mut v = self.word(word);
                        for (pats, body) in arms {
                            for p in pats {
                                v = v.join(self.word(p));
                            }
                            v = v.join(self.program(body));
                        }
                        v
                    }
                    Compound::Cond { expr, .. } => self.cond_expr(expr),
                })
            }
        }
    }

    /// `... | sh`, `sh <<EOF`: the shell runs what its input gives it.
    fn shell_of_input(&self, words: Words) -> Verdict {
        let input = self.input.borrow().clone();
        if input == Input::Other {
            return Verdict::Allow;
        }
        if let Input::Here(here) = &input {
            if matches!(source_operand(in_this_shell(words)), Some(Some(file)) if is_input(file)) {
                return self.here(here, true);
            }
        }
        match (reading_shell(words), input) {
            (Some(_), Input::Pipe) if defined::inside() => Verdict::Allow,
            (Some(name), Input::Pipe) => Verdict::Deny(format!(
                "`{name}' runs what the pipe gives it; the guard cannot check it"
            )),
            (Some(_), Input::Here(here)) => self.here(&here, false),
            _ => Verdict::Allow,
        }
    }

    /// The text of a here-document that a shell runs, by the rules for `sh -c` and `eval`.
    fn here(&self, here: &Here, this_shell: bool) -> Verdict {
        // rush checks what the shell gets when it starts it (`deny_input`)
        let later = here.own && !this_shell;
        if !here.known {
            return match deny_unread(&here.text, Unread::Name) {
                Some(why) if !later => Verdict::Deny(why),
                // `check_source`: rush runs the commands of the file itself. If another
                // shell gets them, the verdict on the whole command stops that.
                _ if later && self.depth == 0 && self.unrun && self.sources.is_none() => {
                    Verdict::Allow
                }
                _ => Verdict::Opaque,
            };
        }
        // a shell in the text reads the rest of it, which is looked at here
        let outer = self.input.take();
        let judge = |moved| self.string(&here.text, this_shell, parser::parse, moved);
        let mut v = judge(false);
        asks_for_the_directory();
        if self.moves.get() && !matches!(v, Verdict::Deny(_)) {
            v = match judge(true) {
                Verdict::Deny(why) if later => Verdict::Runtime(why),
                moved => moved,
            };
        }
        self.input.replace(outer);
        v
    }

    /// The words of a simple command.
    fn simple(&self, source: &[Word]) -> Verdict {
        let words: Vec<Option<String>> = source.iter().map(literal).collect();
        if words.iter().flatten().any(|w| w.contains('\0')) {
            for words in without_nul(&words) {
                if let v @ Verdict::Deny(_) = self.shell_of_input(&words) {
                    return v;
                }
            }
        }
        self.shell_of_input(&words)
            .join(self.words(&words, false))
            .join(self.sourced(&words))
            .join(self.trap(source, &words))
            .join(self.again(source, &words))
            .join(self.other_words(source, &words))
    }

    /// What only another shell than rush would make of the words.
    fn other_words(&self, source: &[Word], words: Words) -> Verdict {
        let mut v = Verdict::Allow;
        if !self.runtime && !self.trap && pattern_name(source) {
            v = Verdict::Runtime("the command name is a pattern".into());
        }
        // most programs: no more work than this
        let relevant = match words.first() {
            Some(Some(word)) => {
                let n = base(word);
                is_guarded(n)
                    || WRAPPERS.contains(&n)
                    || RUNNERS.contains(&n)
                    || matches!(
                        n,
                        "find"
                            | "gfind"
                            | "bfs"
                            | "rg"
                            | "sort"
                            | "eval"
                            | "emulate"
                            | "source"
                            | "."
                    )
                    || word.contains('{')
                    || n.starts_with(['=', '$'])
                    || n.contains('\0')
                    || is_assignment(n)
            }
            _ => true,
        };
        if !relevant {
            return v;
        }
        if let Some(expanded) = brace_words(source) {
            v = v
                .join(self.shell_of_input(&expanded))
                .join(self.sourced(&expanded))
                .join(self.words(&expanded, false));
        }
        // in a trap, a value is known only when it runs
        if !self.trap && words.contains(&None) {
            // each reading is judged with the input of the command
            let input = match &*self.input.borrow() {
                Input::Here(here) => here.text.len(),
                _ => 0,
            };
            let (readings, all) = self.values.readings(source, input);
            for reading in readings {
                let judged = self
                    .shell_of_input(&reading)
                    .join(self.words(&reading, false));
                v = v.join(match judged {
                    // the words are checked again when rush runs the command
                    Verdict::Deny(why) => Verdict::Runtime(format!(
                        "with a value that the command has for a variable, {why}"
                    )),
                    v => v,
                });
            }
            // past a limit, only what a value can make a guarded command is denied
            if !all && may_be_made(&self.values, source) {
                v = v.join(Verdict::Runtime(
                    "the command has too many combinations of variable values to check them all; \
                     write the words literally"
                        .into(),
                ));
            }
        }
        let mut respelled = false;
        let other: Vec<Option<String>> = source
            .iter()
            .zip(words)
            .map(|(w, lit)| {
                let other = other_literal(w, &mut respelled).or_else(|| lit.clone());
                // zsh: `=git` is the path of `git`
                other.map(|o| match o.strip_prefix('=') {
                    Some(rest) if !rest.is_empty() => {
                        respelled = true;
                        rest.to_string()
                    }
                    _ => o,
                })
            })
            .collect();
        // in a trap, an expansion that is taken as empty is one that is not known
        if other != words && (respelled || !self.trap) {
            v = v.join(match self.words(&other, false) {
                // only an expansion taken as empty: the words are checked again
                // when rush runs the command, and another shell does not get it
                Verdict::Deny(why) if !respelled && !self.unrun => {
                    Verdict::Runtime(format!("if an expansion is empty, {why}"))
                }
                v => v,
            });
        }
        v
    }

    fn cond_expr(&self, expr: &CondExpr) -> Verdict {
        match expr {
            CondExpr::Word(w) => self.word(w),
            CondExpr::Unary(op, w) => self.word(w).join(self.compared(&[], op, w)),
            CondExpr::Binary(l, op, r) => self
                .word(l)
                .join(self.word(r))
                .join(self.compared(l, op, r)),
            CondExpr::Not(e) => self.cond_expr(e),
            CondExpr::And(a, b) | CondExpr::Or(a, b) => self.cond_expr(a).join(self.cond_expr(b)),
        }
    }

    fn redirs(&self, redirs: &[Redirect]) -> Verdict {
        let mut v = Verdict::Allow;
        for r in redirs {
            v = v.join(self.word(&r.word));
            if let Some(h) = &r.here {
                v = v.join(self.word(&h.borrow()));
            }
        }
        v
    }

    /// Command substitutions in a word are commands too.
    fn word(&self, parts: &[Part]) -> Verdict {
        let mut v = Verdict::Allow;
        for p in parts {
            v = v.join(match p {
                Part::Lit(_) | Part::Quoted(_) | Part::Tilde(_) => Verdict::Allow,
                Part::DQ(inner) => self.word(inner),
                Part::Arith(inner) => self.word(inner).join(self.arithmetic(inner)),
                Part::CmdSub(prog) => self.substitution(prog),
                Part::Param(pe) => match &pe.op {
                    ParamOp::Plain | ParamOp::Length | ParamOp::Modify(_) => Verdict::Allow,
                    ParamOp::Assign { word, .. } => {
                        let value = self.text_value(&pe.name, &again::text_of(word));
                        self.word(word).join(value)
                    }
                    ParamOp::Default { word, .. }
                    | ParamOp::Error { word, .. }
                    | ParamOp::Alt { word, .. }
                    | ParamOp::TrimPrefix { word, .. }
                    | ParamOp::TrimSuffix { word, .. } => self.word(word),
                    ParamOp::Replace { pat, rep, .. } => self.word(pat).join(self.word(rep)),
                    ParamOp::Substr { off, len } => {
                        let v = self.word(off).join(self.arithmetic(off));
                        match len {
                            Some(l) => v.join(self.word(l)).join(self.arithmetic(l)),
                            None => v,
                        }
                    }
                },
            });
        }
        v
    }
}

/// True if a command of the list can change the current directory.
fn changes_dir(p: &Program) -> bool {
    any_simple(p, &mut |words, _| {
        let mut words = words.iter().map(literal);
        let mut first = words.next();
        while matches!(&first, Some(Some(n)) if THIS_SHELL.contains(&n.as_str())) {
            first = words.by_ref().find(|w| !is_prefix_word(w));
        }
        match first {
            Some(Some(n)) if n == "emulate" => emulate_script(&words.collect::<Vec<_>>()).is_some(),
            Some(Some(n)) => changes_dir_name(&n) || matches!(n.as_str(), "." | "source"),
            Some(None) => true,
            None => false,
        }
    })
}

/// [`changes_dir`], but an `eval` or `emulate -c` with a literal string changes it only if
/// the string does.
fn leaves_dir(p: &Program) -> bool {
    leaves_within(p, 0)
}

fn leaves_within(p: &Program, depth: u32) -> bool {
    any_simple(p, &mut |words, _| {
        let mut words = words.iter().map(literal);
        let mut first = words.next();
        while matches!(&first, Some(Some(n)) if THIS_SHELL.contains(&n.as_str())) {
            first = words.by_ref().find(|w| !is_prefix_word(w));
        }
        let string = match first {
            Some(Some(n)) if n == "eval" => words.collect::<Option<Vec<_>>>().map(|args| {
                let skip = usize::from(args.first().is_some_and(|a| a == "--"));
                args[skip..].join(" ")
            }),
            Some(Some(n)) if n == "emulate" => match emulate_script(&words.collect::<Vec<_>>()) {
                Some(script) => script.clone(),
                None => return false,
            },
            Some(Some(n)) => return changes_dir_name(&n) || matches!(n.as_str(), "." | "source"),
            Some(None) => return true,
            None => return false,
        };
        // past the depth that the guard reads, the directory counts as left
        string.is_none_or(|s| {
            depth >= STRING_MAX_DEPTH
                || parse_any(&s).map_or(true, |p| leaves_within(&p, depth + 1))
        })
    })
}

/// True if `f` is true for the words of a simple command of the list, also after a
/// reserved word, in a compound command or in the body of a function (then its second
/// argument is true). The order is that of the text.
pub(crate) fn any_simple(p: &Program, f: &mut dyn FnMut(&[Word], bool) -> bool) -> bool {
    list_any(p, false, f)
}

fn list_any(p: &Program, func: bool, f: &mut dyn FnMut(&[Word], bool) -> bool) -> bool {
    fn cmd(c: &Command, func: bool, f: &mut dyn FnMut(&[Word], bool) -> bool) -> bool {
        match c {
            Command::Simple(sc) => {
                f(&sc.words, func) || hidden(&sc.words, &sc.redirs, true, &mut |w| f(w, func))
            }
            Command::FuncDef(_, body, _) => cmd(body, true, f),
            Command::Compound(comp, _) => match comp {
                Compound::Brace(p) | Compound::Subshell(p) => list_any(p, func, f),
                Compound::If { conds, els } => {
                    conds
                        .iter()
                        .any(|(c, b)| list_any(c, func, f) || list_any(b, func, f))
                        || els.as_ref().is_some_and(|p| list_any(p, func, f))
                }
                Compound::While { cond, body, .. } => {
                    list_any(cond, func, f) || list_any(body, func, f)
                }
                Compound::For { body, .. } => list_any(body, func, f),
                Compound::Case { arms, .. } => arms.iter().any(|(_, b)| list_any(b, func, f)),
                Compound::Cond { .. } => false,
            },
        }
    }
    p.items.iter().any(|i| {
        i.andor.first.cmds.iter().any(|c| cmd(c, func, f))
            || i.andor
                .rest
                .iter()
                .any(|(_, pl)| pl.cmds.iter().any(|c| cmd(c, func, f)))
    })
}

fn workspace_root(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|d| d.join(".git").exists())
        .and_then(|d| std::fs::canonicalize(d).ok())
}

const MAX_SYMLINK_DEPTH: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileId {
    dev: u64,
    ino: u64,
}

impl FileId {
    fn from_meta(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }
}

fn file_id_follow(path: &Path) -> Option<FileId> {
    std::fs::metadata(path).ok().as_ref().map(FileId::from_meta)
}

fn file_id_nofollow(path: &Path) -> Option<FileId> {
    std::fs::symlink_metadata(path)
        .ok()
        .as_ref()
        .map(FileId::from_meta)
}

fn push_unique_id(out: &mut Vec<FileId>, id: FileId) {
    if !out.contains(&id) {
        out.push(id);
    }
}

fn collect_path_ids(out: &mut Vec<FileId>, path: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        let is_symlink = meta.file_type().is_symlink();
        push_unique_id(out, FileId::from_meta(&meta));
        if is_symlink {
            if let Some(id) = file_id_follow(path) {
                push_unique_id(out, id);
            }
        }
    }
}

struct ResolvedPath {
    path: PathBuf,
    /// `(st_dev, st_ino)` for every existing component below `/`, including the final
    /// component when it exists. For an unfollowed trailing symlink this is the link's
    /// own identity.
    ids: Vec<FileId>,
    /// Identity of the resolved target itself when it exists.
    target_id: Option<FileId>,
}

#[derive(Debug)]
enum PathStep {
    Parent,
    Normal(std::ffi::OsString),
}

fn push_steps(queue: &mut std::collections::VecDeque<PathStep>, path: &Path, front: bool) {
    let steps = path.components().filter_map(|c| match c {
        Component::ParentDir => Some(PathStep::Parent),
        Component::Normal(part) => Some(PathStep::Normal(part.to_os_string())),
        Component::Prefix(_) | Component::RootDir | Component::CurDir => None,
    });
    if front {
        let items: Vec<PathStep> = steps.collect();
        for step in items.into_iter().rev() {
            queue.push_front(step);
        }
    } else {
        queue.extend(steps);
    }
}

/// Resolve `path` left-to-right like the kernel: expand symbolic links before applying
/// `..`, and apply lexical normalization only to a nonexistent tail. Unreadable
/// directories, symlink loops, or other I/O errors return `Err` so callers fail closed.
/// Also collects `(st_dev, st_ino)` for every existing component encountered without
/// extra `stat` calls.
fn resolve_path(path: &Path, follow_last: bool) -> Result<ResolvedPath, String> {
    let start: std::borrow::Cow<Path> = if path.is_absolute() {
        std::borrow::Cow::Borrowed(path)
    } else {
        let cwd = std::env::current_dir()
            .map_err(|e| format!("cannot determine current directory: {e}"))?;
        std::borrow::Cow::Owned(cwd.join(path))
    };
    let mut cur = PathBuf::from("/");
    let mut ids: Vec<FileId> = Vec::new();
    let mut queue = std::collections::VecDeque::new();
    push_steps(&mut queue, &start, false);
    let mut missing: usize = 0;
    let mut symlinks: usize = 0;

    while let Some(step) = queue.pop_front() {
        match step {
            PathStep::Parent => {
                if missing > 0 {
                    cur.pop();
                    missing -= 1;
                } else {
                    let dotdot = cur.join("..");
                    std::fs::symlink_metadata(&dotdot).map_err(|e| {
                        format!("cannot traverse `{}`: {e}", crate::raw::os_string(&cur))
                    })?;
                    if cur != Path::new("/") {
                        cur.pop();
                        ids.pop();
                    }
                }
            }
            PathStep::Normal(name) => {
                if missing > 0 {
                    cur.push(name);
                    missing += 1;
                    continue;
                }
                let next = cur.join(&name);
                match std::fs::symlink_metadata(&next) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        if !queue.is_empty() || follow_last {
                            symlinks += 1;
                            if symlinks > MAX_SYMLINK_DEPTH {
                                return Err(format!(
                                    "too many levels of symbolic links at `{}`",
                                    crate::raw::os_string(&next)
                                ));
                            }
                            let target = std::fs::read_link(&next).map_err(|e| {
                                format!("cannot read link `{}`: {e}", crate::raw::os_string(&next))
                            })?;
                            if target.as_os_str().is_empty() {
                                return Err(format!(
                                    "empty symbolic link target at `{}`",
                                    crate::raw::os_string(&next)
                                ));
                            }
                            if target.is_absolute() {
                                cur = PathBuf::from("/");
                                ids.clear();
                                missing = 0;
                            }
                            push_steps(&mut queue, &target, true);
                        } else {
                            ids.push(FileId::from_meta(&meta));
                            cur = next;
                        }
                    }
                    Ok(meta) => {
                        if !queue.is_empty() && !meta.file_type().is_dir() {
                            return Err(format!(
                                "`{}` is not a directory",
                                crate::raw::os_string(&next)
                            ));
                        }
                        ids.push(FileId::from_meta(&meta));
                        cur = next;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        cur = next;
                        missing = 1;
                    }
                    Err(e) => {
                        return Err(format!(
                            "cannot inspect `{}`: {e}",
                            crate::raw::os_string(&next)
                        ));
                    }
                }
            }
        }
    }
    let target_id = if missing > 0 {
        None
    } else if cur == Path::new("/") {
        file_id_nofollow(Path::new("/"))
    } else {
        ids.last().copied()
    };
    Ok(ResolvedPath {
        path: cur,
        ids,
        target_id,
    })
}

/// The path that a delete command acts on. The last component is not followed when it
/// is a symbolic link (`rm link' removes the link), unless a trailing `/' asks for it.
fn resolve_target(cwd: &Path, operand: &str) -> Result<ResolvedPath, String> {
    let operand_os = crate::raw::os(operand);
    let path = Path::new(&*operand_os);
    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let follow_last = operand.ends_with('/') || operand == "." || operand.ends_with("/.");
    resolve_path(&candidate, follow_last)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(p) => result.push(p.as_os_str()),
            Component::RootDir => result.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            Component::Normal(part) => result.push(part),
        }
    }
    result
}

/// Issue 225: a `git push` that can rewrite or delete only branches that it names in full,
/// each with the full id of the commit that it replaces. Git refuses a branch that moved.
/// Every word must be known, and an option that is not listed makes this false: `--force`
/// and a `+refspec` make git ignore the lease. A short name could be a tag. In a SHA-1
/// repository git reads 64 characters as a name, so only 40 are an id. A word with a
/// space, a control character or a pattern character is not taken: no name needs one, and
/// rush drops a NUL when it starts git.
fn leased_push(rest: Words) -> bool {
    let mut leases: Vec<&str> = Vec::new();
    let mut operands: Vec<&str> = Vec::new();
    for word in rest {
        let Some(a) = word.as_deref() else {
            return false;
        };
        if !a
            .chars()
            .all(|c| !c.is_whitespace() && !c.is_control() && !"{}*?[]\\".contains(c))
        {
            return false;
        }
        if let Some(lease) = a.strip_prefix("--force-with-lease=") {
            let Some((name, id)) = lease.split_once(':') else {
                return false;
            };
            let full = id.len() == 40
                && id.bytes().all(|b| b.is_ascii_hexdigit())
                && id.bytes().any(|b| b != b'0');
            if !full || !leasable(name) {
                return false;
            }
            leases.push(name);
        } else if a.starts_with('-') {
            if !matches!(
                a,
                "--atomic"
                    | "--dry-run"
                    | "-n"
                    | "--quiet"
                    | "-q"
                    | "--verbose"
                    | "-v"
                    | "--porcelain"
                    | "--progress"
            ) {
                return false;
            }
        } else {
            operands.push(a);
        }
    }
    let Some((_remote, refspecs)) = operands.split_first() else {
        return false;
    };
    !refspecs.is_empty()
        && refspecs.iter().all(|spec| {
            !spec.starts_with('+')
                && spec
                    .split_once(':')
                    .is_some_and(|(_, to)| leases.contains(&to))
        })
}

/// A full branch name that [`leased_push`] can change. The names of the usual default
/// branches are compared without case: a remote can be on such a file system.
fn leasable(name: &str) -> bool {
    name.strip_prefix("refs/heads/").is_some_and(|branch| {
        !branch.is_empty()
            && !branch.eq_ignore_ascii_case("main")
            && !branch.eq_ignore_ascii_case("master")
    })
}

/// Whether `arg` names the git long option `--name` the way git's option parser reads it:
/// the full name or any prefix of it, with or without `=value`. A prefix that fits more
/// than one option makes git fail, so matching it too is harmless.
fn git_long(arg: &str, name: &str) -> bool {
    match arg.strip_prefix("--") {
        Some(body) => {
            let body = body.split('=').next().unwrap_or("");
            !body.is_empty() && name.starts_with(body)
        }
        None => false,
    }
}

/// Why the guard cannot look at the commands of a text one by one.
#[derive(Debug, Clone, Copy)]
pub enum Unread<'a> {
    /// The parser stopped with this message.
    Syntax(&'a str),
    /// A command name or a command string is known only when it runs, and rush does
    /// not run the command itself.
    Name,
}

/// The message of the parser without the parts that it copies from the command.
fn syntax_reason(msg: &str) -> &str {
    if msg.starts_with("syntax error near unexpected token") {
        "syntax error"
    } else if msg.starts_with("here-document delimiter `") {
        "a here-document has no end"
    } else {
        msg
    }
}

/// Commands that run a text as code, or a command in their arguments.
const RUNS_TEXT: &[&str] = &[
    ".", "eval", "source", "trap", "emulate", "xargs", "find", "sched", "zpty", "fc",
];

/// Shells do not agree on the control characters in `$'...'`, and a normal command has none.
/// So where a text can run as code, they are not judged at all.
fn deny_controls(text: &str) -> Option<String> {
    if !parser::has_control_key(text) {
        return None;
    }
    let runs =
        |name: &&str| RUNS_TEXT.contains(name) || SHELLS.contains(name) || WRAPPERS.contains(name);
    let names = || text.split(plain::parts).map(base).filter(runs);
    // `.` and `-` are also a directory and the standard input
    let name = match names().find(|name| !matches!(*name, "." | "-")) {
        Some(name) => name,
        None => {
            let name = names().next()?;
            if plain::dots_are_arguments(text) {
                return None;
            }
            name
        }
    };
    Some(format!(
        "the command has `{name}' and a control character such as `\\C-x' or `\\cx' in a $'...' string, which shells read in different ways; write that character in another way, for example `\\x18'"
    ))
}

/// The denial of [`deny_text`] with its cause. The message has fixed words only:
/// nothing of the command is printed back.
pub fn deny_unread(text: &str, why: Unread) -> Option<String> {
    let _judgement = work::Judgement::start();
    let found = guarded_words(text).or_else(|| guarded_words(&known_commands(text)?));
    if work::over() {
        return Some(work::TOO_LARGE.into());
    }
    let found = found?;
    let (last, first) = found.split_last()?;
    let mut list = String::new();
    for (k, w) in first.iter().enumerate() {
        if k > 0 {
            list.push_str(", ");
        }
        list.push_str(&format!("`{w}'"));
    }
    if !list.is_empty() {
        list.push_str(" and ");
    }
    list.push_str(&format!("`{last}'"));
    Some(match why {
        Unread::Syntax(msg) => format!(
            "the command has {list} in it and syntax that rush cannot read ({}), so the guard cannot check it; run it as separate, simpler commands",
            syntax_reason(msg)
        ),
        Unread::Name => format!(
            "the command has {list} in it and a command name or command string that is not literal (such as `\"$cmd\"'), so the guard cannot check it; write it literally, or run the parts as separate commands"
        ),
    })
}

/// The commands of a text with the names that the rules know, if one of them is written in
/// another case. A word that is no command stays as it is: `MM/DD` is not `dd`.
fn known_commands(text: &str) -> Option<String> {
    if !text
        .bytes()
        .any(|b| b.is_ascii_uppercase() || !b.is_ascii())
    {
        return None;
    }
    let mut changed = false;
    let mut all = String::new();
    for command in text_commands(text) {
        let mut starts = true;
        for word in command.words.iter().flatten() {
            let name = base(word);
            if starts && name != last_part(word) {
                changed = true;
                all.push_str(name);
            } else {
                all.push_str(word);
            }
            all.push(' ');
            let before = WRAPPERS.contains(&name)
                || RUNNERS.contains(&name)
                || THIS_SHELL.contains(&word.as_str())
                || is_assignment(word)
                || word.starts_with('-');
            starts &= before;
        }
        all.push('\n');
    }
    changed.then_some(all)
}

/// `... | sh` in a text that rush cannot parse: denied as in one that it can.
fn deny_pipe(text: &str, msg: &str) -> Option<String> {
    let name = shell_behind_pipe(text)?;
    Some(format!(
        "`{name}' runs what the pipe gives it, and the command has syntax that rush cannot read ({}), so the guard cannot check it",
        syntax_reason(msg)
    ))
}

/// The rule for a command that rush cannot read: block it if a guarded word is in it.
/// This is how cap reads every command with shell syntax.
pub fn deny_text(text: &str) -> Option<String> {
    deny_unread(text, Unread::Name)
}

/// The words for which [`deny_text`] blocks `text`: those of the text as written, or
/// of the text with the quoting of a shell taken out. Each step only adds denials.
fn guarded_words(text: &str) -> Option<Vec<&'static str>> {
    any_reading(text, true, |text| guarded_in(text, true))
}

/// [`deny_text`] without the other values of `${NAME:-word}`.
pub fn denies_as_written(text: &str) -> bool {
    let _judgement = work::Judgement::start();
    any_reading(text, false, |text| guarded_in(text, true)).is_some() || work::over()
}

/// True if `set` has a word that a guarded command of several words needs, and `set` and
/// `command` together are such a command with a word that `command` does not have. A rule
/// whose words are all in `command` is for the check of the command itself.
pub fn completes_command(set: &str, command: &str) -> bool {
    let _judgement = work::Judgement::start();
    if any_reading(set, true, |set| is_part(set).then_some(())).is_none() {
        return work::over();
    }
    let own = RefCell::new(HashSet::new());
    any_reading(command, true, |text| {
        let mut own = own.borrow_mut();
        own.extend(word_list(text).into_iter().map(String::from));
        own.extend(plus_words(text).map(String::from));
        None::<()>
    });
    let own = own.into_inner();
    let combined = format!("{set} {command}");
    any_reading(&combined, true, |text| {
        adds_to_a_rule(text, |word| !own.contains(word)).then_some(())
    })
    .is_some()
        || work::over()
}

/// True if the values can make a guarded command of the words of a command. For the
/// commands that are not all judged: it reads each value once.
fn may_be_made(values: &Values, source: &[Word]) -> bool {
    let (own, others, names) = values.texts(source);
    let mut from_values = seen_in(&others);
    for name in names {
        let Some(seen) = values.seen(name, seen_in) else {
            return true;
        };
        from_values.guarded |= seen.guarded;
        if !work::charge(seen.words.len() * work::WORD) {
            return true;
        }
        from_values.words.extend(seen.words.iter().cloned());
    }
    if from_values.guarded {
        return true;
    }
    if from_values.words.is_empty() {
        return false;
    }
    let mut all = seen_in(&own).words;
    all.extend(from_values.words.iter().cloned());
    let all: HashSet<&str> = all.iter().map(String::as_str).collect();
    let plus: Vec<&str> = all.get("+").into_iter().copied().collect();
    let adds = |word: &str| from_values.words.contains(word);
    rule_added(MULTI_WORD, &all, &plus, adds) || rule_added(OTHER_FORMS, &all, &plus, adds)
}

/// The words of `text` that a rule can need. `+`, `:` and `~f` stand for a `+ref`, a
/// `:ref` and short options with `f` in them.
///
/// Names of mutations are many. One that no rule writes out is left out if every host that
/// takes it for a removal has such a name already.
fn seen_in(text: &str) -> Seen {
    let words = RefCell::new(HashSet::new());
    any_reading(text, true, |text| {
        let mut words = words.borrow_mut();
        for word in word_list(text) {
            let written = is_written(word) || word.eq_ignore_ascii_case("delete");
            let new_host = || {
                [Host::GitHub, Host::GitLab].into_iter().any(|host| {
                    host.deletes(word) && !words.iter().any(|w: &String| host.deletes(w))
                })
            };
            if written || new_host() {
                words.insert(word.to_string());
            }
        }
        if has_plus_word(text) {
            words.insert("+".to_string());
        }
        for word in text.split_whitespace() {
            let word = word.trim_start_matches(['\'', '"']);
            if word.len() > 1 && word.starts_with(':') {
                words.insert(":".to_string());
            } else if word.starts_with('-') && !word.starts_with("--") {
                for c in ['f', 'd', 'D'] {
                    if word.contains(c) {
                        words.insert(format!("~{c}"));
                    }
                }
            }
        }
        None::<()>
    });
    Seen {
        guarded: any_reading(text, true, |text| guarded_in(text, true)).is_some(),
        words: words.into_inner(),
    }
}

/// What one word of a rule can be.
#[derive(Clone, Copy)]
enum Need {
    Word(&'static str),
    /// A long option of `git`, also when it is cut short.
    Long(&'static str),
    AnyCase(&'static str),
    /// A `+ref`.
    Plus,
    /// A mark of [`seen_in`].
    Mark(&'static str),
    Deletes(Host),
}

/// The rules of several words in [`guarded_in`]: a text is one of these commands if it has
/// a word for each part. `multi_word_rules_are_those_of_guarded_in` keeps the two alike.
const MULTI_WORD: &[&[&[Need]]] = {
    use Need::{AnyCase, Deletes, Long, Plus, Word};
    const GIT: &[Need] = &[Word("git")];
    const FORCE: &[Need] = &[Word("-f"), Long("force")];
    const YES: &[Need] = &[Word("--yes"), Word("-y"), Word("--confirm")];
    &[
        &[
            &[Word("find")],
            &[
                Word("-delete"),
                Word("-exec"),
                Word("-execdir"),
                Word("-ok"),
                Word("-okdir"),
            ],
        ],
        &[GIT, &[Long("hard"), Word("clean")]],
        &[
            GIT,
            &[Word("push")],
            &[
                Long("force"),
                Word("-f"),
                Long("force-with-lease"),
                Long("delete"),
                Word("-d"),
                Long("mirror"),
                Long("prune"),
                Plus,
            ],
        ],
        &[GIT, &[Word("checkout")], FORCE],
        &[GIT, &[Word("branch")], &[Word("-D")]],
        &[
            GIT,
            &[Word("switch")],
            &[Long("discard-changes"), Word("-f"), Long("force")],
        ],
        &[GIT, &[Word("worktree")], &[Word("remove")], FORCE],
        &[
            &[Word("gh")],
            &[Word("api")],
            &[Word("DELETE")],
            &[Word("-X"), Word("-XDELETE"), Word("--method")],
        ],
        &[
            &[Word("glab")],
            &[Word("api")],
            &[AnyCase("DELETE"), AnyCase("-XDELETE")],
            &[Word("-X"), Word("--method"), AnyCase("-XDELETE")],
        ],
        &[&[Word("gh")], &[Word("repo")], &[Word("delete")], YES],
        &[
            &[Word("glab")],
            &[Word("repo"), Word("project")],
            &[Word("delete")],
            YES,
        ],
        &[
            &[Word("gh")],
            &[Word("graphql")],
            &[Word("mutation")],
            &[Deletes(Host::GitHub)],
        ],
        &[
            &[Word("glab")],
            &[Word("graphql")],
            &[Word("mutation")],
            &[Deletes(Host::GitLab)],
        ],
    ]
};

/// Forms that the check of the words denies and that are not in [`MULTI_WORD`].
const OTHER_FORMS: &[&[&[Need]]] = {
    use Need::{AnyCase, Long, Mark, Word};
    const GIT: &[Need] = &[Word("git")];
    &[
        &[GIT, &[Word("push")], &[Mark("~f"), Mark("~d"), Mark(":")]],
        &[GIT, &[Word("checkout")], &[Mark("~f")]],
        &[GIT, &[Word("switch")], &[Mark("~f")]],
        &[GIT, &[Word("worktree")], &[Word("remove")], &[Mark("~f")]],
        &[GIT, &[Word("branch")], &[Mark("~D")]],
        &[
            GIT,
            &[Word("branch")],
            &[Mark("~d"), Long("delete")],
            &[Mark("~f"), Long("force")],
        ],
        &[
            &[Word("gh")],
            &[Word("api")],
            &[AnyCase("DELETE"), AnyCase("-XDELETE")],
            &[Word("-X"), Word("--method"), AnyCase("-XDELETE")],
        ],
    ]
};

/// True if `text` has all the words of a rule, and `adds` is true for one of them.
fn adds_to_a_rule(text: &str, adds: impl Fn(&str) -> bool) -> bool {
    let words: HashSet<&str> = word_list(text).into_iter().collect();
    let plus: Vec<&str> = plus_words(text).collect();
    rule_added(MULTI_WORD, &words, &plus, adds)
}

fn rule_added(
    rules: &[&[&[Need]]],
    words: &HashSet<&str>,
    plus: &[&str],
    adds: impl Fn(&str) -> bool,
) -> bool {
    rules.iter().any(|rule| {
        let mut added = false;
        let all = rule.iter().all(|part| {
            let mut found = false;
            for need in part.iter() {
                let mut take = |word: &str| {
                    found = true;
                    added |= adds(word);
                };
                match need {
                    Need::Word(w) => words.get(w).into_iter().for_each(|w| take(w)),
                    Need::Long(name) => words
                        .iter()
                        .filter(|w| git_long(w, name))
                        .for_each(|w| take(w)),
                    Need::AnyCase(name) => words
                        .iter()
                        .filter(|w| w.eq_ignore_ascii_case(name))
                        .for_each(|w| take(w)),
                    Need::Plus => plus.iter().for_each(|w| take(w)),
                    Need::Mark(mark) => words.get(mark).into_iter().for_each(|w| take(w)),
                    Need::Deletes(host) => words
                        .iter()
                        .filter(|w| host.deletes(w))
                        .for_each(|w| take(w)),
                }
            }
            found
        });
        all && added
    })
}

/// The first result of `f` for the ways in which `text` can be read.
fn any_reading<T>(text: &str, defaults: bool, f: impl Fn(&str) -> Option<T>) -> Option<T> {
    // each way of reading is work, and nothing is read past the limit
    let guarded_in = |text: &str| {
        if !work::charge(text.len()) {
            return None;
        }
        let other = || f(&other_values(text).filter(|_| defaults)?);
        f(text).or_else(other)
    };
    guarded_in(text).or_else(|| {
        if !text.contains(['\\', '\'', '"', '$', '`']) {
            return None;
        }
        let joined = text.replace("\\\n", "");
        [Decode::None, Decode::Strings, Decode::All]
            .into_iter()
            .flat_map(|d| [(d, false), (d, true)])
            .find_map(|(decode, empty)| guarded_in(&unquoted(&joined, decode, empty)))
    })
}

/// `text` with a blank for the `-` of `${NAME:-word}` and `${NAME-word}`, which would be
/// read as a part of the word. The other signs, as in `${NAME:=word}`, are never one.
fn other_values(text: &str) -> Option<String> {
    let mut rest = &text[text.find("${")?..];
    let mut out = text[..text.len() - rest.len()].to_string();
    let mut any = false;
    while let Some(at) = rest.find("${") {
        let name = &rest[at + 2..];
        // the name can have flags before it (`(L)`) and an index behind it
        let end = name.find(|c: char| !c.is_ascii_alphanumeric() && !"_()[]@*#!?=~^".contains(c));
        let (name, tail) = name.split_at(end.unwrap_or(name.len()));
        out.push_str(&rest[..at + 2]);
        out.push_str(name);
        rest = match tail.strip_prefix(":-").or_else(|| tail.strip_prefix('-')) {
            Some(word) => {
                any = true;
                out.push(' ');
                word
            }
            None => tail,
        };
    }
    out.push_str(rest);
    // `${${A}:-word}`, `${a[$i]:-word}`
    for end in ["}:-", "]:-"] {
        if out.contains(end) {
            any = true;
            out = out.replace(end, " ");
        }
    }
    any.then_some(out)
}

/// Which backslash escapes [`unquoted`] turns into their characters.
#[derive(Clone, Copy, PartialEq)]
enum Decode {
    None,
    /// Those in a `$'...'` string.
    Strings,
    /// All, for a string whose start cannot be told (`sh -c "\$'...'"`).
    All,
}

/// `text` without quotes and backslashes, and with `empty` without expansions, as if
/// each one gave nothing. One pass: the time is linear.
fn unquoted(text: &str, decode: Decode, empty: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    // open `${`, `$(`, `(` and backtick: the closer, and where to cut the output
    let mut open: Vec<(char, Option<usize>)> = Vec::new();
    let mut string = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if decode == Decode::All || (decode == Decode::Strings && string) {
                    match escape(&mut chars) {
                        // bash ends the string at a NUL
                        Some('\0') if string => {
                            while let Some(c) = chars.next() {
                                match c {
                                    '\\' => {
                                        chars.next();
                                    }
                                    '\'' => break,
                                    _ => {}
                                }
                            }
                            string = false;
                        }
                        Some('\0') | None => {}
                        Some(c) => out.push(c),
                    }
                }
            }
            '\'' => string = false,
            '"' => {}
            '$' => match chars.peek() {
                Some('\'') => {
                    chars.next();
                    string = true;
                }
                Some('"') => {}
                Some(&n @ ('(' | '{')) if empty => {
                    chars.next();
                    let close = if n == '(' { ')' } else { '}' };
                    open.push((close, Some(out.len())));
                }
                Some(&n) if empty && (n.is_ascii_alphabetic() || n == '_') => {
                    while chars
                        .peek()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
                    {
                        chars.next();
                    }
                }
                Some(&n) if empty && (n.is_ascii_digit() || "@*#?!$-".contains(n)) => {
                    chars.next();
                }
                _ => out.push('$'),
            },
            '`' if empty => match open.last() {
                Some(&('`', at)) => {
                    open.pop();
                    out.truncate(at.unwrap_or(out.len()));
                }
                _ => open.push(('`', Some(out.len()))),
            },
            '(' if empty && !open.is_empty() => {
                open.push((')', None));
                out.push(c);
            }
            ')' | '}' if empty && open.last().is_some_and(|o| o.0 == c) => {
                match open.pop().and_then(|o| o.1) {
                    Some(at) => out.truncate(at),
                    None => out.push(c),
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// The character of the escape after a backslash in a `$'...'` string.
fn escape(chars: &mut std::iter::Peekable<std::str::Chars>) -> Option<char> {
    fn number(
        chars: &mut std::iter::Peekable<std::str::Chars>,
        radix: u32,
        mut value: u32,
        max: usize,
    ) -> Option<char> {
        for _ in 0..max {
            let Some(d) = chars.peek().and_then(|c| c.to_digit(radix)) else {
                break;
            };
            chars.next();
            value = value.wrapping_mul(radix).wrapping_add(d);
        }
        char::from_u32(value)
    }
    match chars.next()? {
        'x' => {
            let braced = chars.next_if_eq(&'{').is_some();
            let c = number(chars, 16, 0, if braced { 8 } else { 2 });
            if braced {
                chars.next_if_eq(&'}');
            }
            c
        }
        'u' => number(chars, 16, 0, 4),
        'U' => number(chars, 16, 0, 8),
        d @ '0'..='7' => number(chars, 8, d as u32 - '0' as u32, 2),
        'c' => {
            // `\c@` is a NUL; other control characters are not part of a word
            match chars.next()? {
                '@' => Some('\0'),
                _ => Some(' '),
            }
        }
        'n' | 't' | 'r' | 'a' | 'b' | 'e' | 'E' | 'f' | 'v' => Some(' '),
        // a letter that is no escape stays
        other => Some(other),
    }
}

/// The rules for one reading of a text.
fn word_list(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .filter(|w| !w.is_empty())
        .collect()
}

/// A `+ref` for `git push`.
fn has_plus_word(text: &str) -> bool {
    plus_words(text).next().is_some()
}

fn plus_words(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace()
        .map(|w| w.trim_start_matches(['\'', '"']))
        .filter(|w| w.starts_with('+'))
}

/// A word that a rule of several words in [`guarded_in`] can need.
fn is_part(text: &str) -> bool {
    is_written(text)
        || word_list(text)
            .into_iter()
            .any(|w| Host::GitHub.deletes(w) || Host::GitLab.deletes(w))
}

/// The words of [`is_part`] that the rules write out: all but the names of mutations.
fn is_written(text: &str) -> bool {
    const WORDS: &[&str] = &[
        "find",
        "-delete",
        "-exec",
        "-execdir",
        "-ok",
        "-okdir",
        "git",
        "clean",
        "push",
        "-f",
        "-d",
        "-D",
        "checkout",
        "branch",
        "switch",
        "worktree",
        "remove",
        "gh",
        "glab",
        "api",
        "-X",
        "-XDELETE",
        "--method",
        "repo",
        "project",
        "-y",
        "--yes",
        "--confirm",
        "graphql",
        "mutation",
    ];
    const LONG: &[&str] = &[
        "hard",
        "force",
        "force-with-lease",
        "delete",
        "mirror",
        "prune",
        "discard-changes",
    ];
    has_plus_word(text)
        || word_list(text).into_iter().any(|w| {
            WORDS.contains(&w)
                || LONG.iter().any(|name| git_long(w, name))
                || w.eq_ignore_ascii_case("-XDELETE")
        })
}

/// `singles`: also the words that are guarded by themselves.
fn guarded_in(text: &str, singles: bool) -> Option<Vec<&'static str>> {
    let words = word_list(text);
    let has = |w: &str| words.contains(&w);
    let long = |name: &str| words.iter().any(|w| git_long(w, name));
    let found = ["rm", "rmdir", "unlink", "sudo", "doas", "dd", "diskutil"]
        .iter()
        .find(|w| singles && has(w))
        .map(|w| vec![*w])
        .or_else(|| {
            words
                .iter()
                .any(|w| singles && w.starts_with("mkfs"))
                .then(|| vec!["mkfs*"])
        })
        .or_else(|| {
            let action = ["-delete", "-exec", "-execdir", "-ok", "-okdir"]
                .into_iter()
                .find(|w| has(w))?;
            has("find").then(|| vec!["find", action])
        })
        .or_else(|| {
            (has("git")
                && (long("hard")
                    || has("clean")
                    || (has("push")
                        && (long("force")
                            || has("-f")
                            || long("force-with-lease")
                            || long("delete")
                            || has("-d")
                            || long("mirror")
                            || long("prune")
                            || has_plus_word(text)))
                    || (has("checkout") && (has("-f") || long("force")))
                    || (has("branch") && has("-D"))
                    || (has("switch") && (long("discard-changes") || has("-f") || long("force")))
                    || (has("worktree") && has("remove") && (has("-f") || long("force")))))
            .then(|| git_words(&has, &long))
        })
        .or_else(|| {
            (has("gh")
                && has("api")
                && has("DELETE")
                && (has("-X") || has("-XDELETE") || has("--method")))
            .then(|| vec!["gh", "api", "DELETE"])
        })
        .or_else(|| {
            (has("glab")
                && has("api")
                && words.iter().any(|w| {
                    w.eq_ignore_ascii_case("DELETE") || w.eq_ignore_ascii_case("-XDELETE")
                })
                && (has("-X")
                    || has("--method")
                    || words.iter().any(|w| w.eq_ignore_ascii_case("-XDELETE"))))
            .then(|| vec!["glab", "api", "DELETE"])
        })
        .or_else(|| {
            [(Host::GitHub, "gh"), (Host::GitLab, "glab")]
                .into_iter()
                .filter(|(_, cli)| has(cli))
                .find_map(|(host, cli)| {
                    if (has("repo") || (host == Host::GitLab && has("project")))
                        && has("delete")
                        && (has("--yes") || has("-y") || has("--confirm"))
                    {
                        return Some(vec![cli, "repo", "delete"]);
                    }
                    (has("graphql") && has("mutation") && words.iter().any(|w| host.deletes(w)))
                        .then(|| vec![cli, "api", "graphql"])
                })
        });
    found
}

/// Which words made a `git` text destructive. It only names them: the decision is made
/// in [`guarded_words`].
fn git_words(has: &dyn Fn(&str) -> bool, long: &dyn Fn(&str) -> bool) -> Vec<&'static str> {
    if long("hard") {
        return vec!["git", "--hard"];
    }
    if has("clean") {
        return vec!["git", "clean"];
    }
    let flag = [
        ("--force", long("force")),
        ("-f", has("-f")),
        ("--force-with-lease", long("force-with-lease")),
        ("--delete", long("delete")),
        ("-d", has("-d")),
        ("-D", has("-D")),
        ("--discard-changes", long("discard-changes")),
        ("--mirror", long("mirror")),
        ("--prune", long("prune")),
    ]
    .into_iter()
    .find_map(|(name, there)| there.then_some(name))
    // what is left of the rule: a word that starts with `+'
    .unwrap_or("+refspec");
    let sub = ["push", "checkout", "branch", "switch", "worktree"]
        .into_iter()
        .find(|w| has(w));
    ["git"].into_iter().chain(sub).chain([flag]).collect()
}

/// The check before anything runs.
pub fn check(prog: &Program) -> Verdict {
    check_as(prog, false)
}

/// The check of a sourced file that rush is about to take, without the files that it
/// reads in turn. `check` has judged it as a part of the command too.
pub fn check_source(prog: &Program) -> Verdict {
    check_as(prog, true)
}

/// The check of a command that rush cannot parse, so that another shell gets it: its
/// own text, and the files that it reads.
pub fn deny_unparsed(text: &str, msg: &str) -> Option<String> {
    let _judgement = work::Judgement::start();
    let why = deny_controls(text)
        .or_else(|| deny_unread(text, Unread::Syntax(msg)))
        .or_else(|| deny_pipe(text, msg));
    if why.is_some() {
        return why;
    }
    let list = List::Text(text);
    if let Verdict::Deny(why) = Guard::first(list, false).defined_in_text(text) {
        return Some(why);
    }
    if !list.reads_files() {
        return None;
    }
    let judge = || {
        remote::new_judgement();
        Guard::first(list, false).sourced_by(list)
    };
    let judged = values::second_look(judge);
    if work::over() {
        return Some(work::TOO_LARGE.into());
    }
    match judged {
        Verdict::Deny(why) => Some(why),
        Verdict::Runtime(what) => Some(format!(
            "{what}, and the command has syntax that rush cannot read ({}), so the guard cannot check it when it runs",
            syntax_reason(msg)
        )),
        _ => None,
    }
}

fn check_as(prog: &Program, unrun: bool) -> Verdict {
    let _judgement = work::Judgement::start();
    let _scan_cache = ScanCacheGuard::start();
    // the caller of `check_source` takes a `Runtime` for an `Allow`
    let verdict = if unrun {
        values::without(|| judge(prog, true))
    } else {
        values::second_look(|| judge(prog, false))
    };
    if work::over() {
        return Verdict::Deny(work::TOO_LARGE.into());
    }
    verdict
}

fn judge(prog: &Program, unrun: bool) -> Verdict {
    remote::new_judgement();
    let mut g = Guard::first(List::Program(prog), unrun);
    g.moves = Cell::new(changes_dir(prog));
    g.leaves = leaves_dir(prog);
    if unrun {
        // the caller of `check_source` looks at the files that the file reads
        g.sources = None;
    }
    let v = g.whole(prog);
    v.join(g.waiting())
}

#[derive(Clone, Copy)]
struct ProtectedRules<'a> {
    prefixes: &'a [&'a str],
    exact: &'a [&'a str],
}

const DEFAULT_PROTECTED_RULES: ProtectedRules<'static> = ProtectedRules {
    prefixes: &[
        "/System",
        "/bin",
        "/sbin",
        "/usr/bin",
        "/usr/sbin",
        "/usr/lib",
        "/etc",
        "/private/etc",
        "/dev",
    ],
    exact: &[
        "/Applications",
        "/Library",
        "/Users",
        "/Volumes",
        "/cores",
        "/opt",
        "/private",
        "/private/tmp",
        "/private/var",
        "/proc",
        "/sys",
        "/tmp",
        "/usr",
        "/var",
    ],
};

fn has_dynamic_path_chars(s: &str) -> bool {
    s.contains([
        '*', '?', '[', ']', '{', '}', '~', '^', '#', '(', ')', '|', '<', '>',
    ]) || s.starts_with('=')
}

#[derive(Clone, Copy)]
struct ScanLimits {
    max_dirs: usize,
    max_entries: usize,
    max_depth: usize,
}

const DEFAULT_SCAN_LIMITS: ScanLimits = ScanLimits {
    max_dirs: 10_000,
    max_entries: 100_000,
    max_depth: 64,
};

/// Whether `rm` is invoked recursively (`-r`, `-R`, `--recursive` or any unambiguous
/// GNU prefix `--r`..`--recursiv`, or a short flag cluster containing `r`/`R`, anywhere
/// before `--` so GNU `rm` permutation is covered). Before runtime, an unknown word
/// (variable/expansion or dynamic text such as `*` from a double-quoted `trap`) before
/// `--` is conservatively treated as potentially recursive.
fn rm_is_recursive(program: &str, args: Words, runtime: bool) -> bool {
    if program != "rm" {
        return false;
    }
    for arg in args {
        let Some(a) = arg.as_deref() else {
            return true;
        };
        if a == "--" {
            break;
        }
        if !runtime && has_dynamic_path_chars(a) {
            return true;
        }
        if (a.len() >= 3 && "--recursive".starts_with(a))
            || (a.starts_with('-')
                && !a.starts_with("--")
                && a.len() > 1
                && a[1..].contains(['r', 'R']))
        {
            return true;
        }
    }
    false
}

type ScanCacheKey = (PathBuf, usize, usize, usize);
type ScanCacheMap = HashMap<ScanCacheKey, Result<(), String>>;

thread_local! {
    static SCAN_CACHE: RefCell<Option<ScanCacheMap>> = const { RefCell::new(None) };
}

struct ScanCacheGuard(Option<ScanCacheMap>);

impl ScanCacheGuard {
    fn start() -> Self {
        Self(SCAN_CACHE.replace(Some(HashMap::new())))
    }
}

impl Drop for ScanCacheGuard {
    fn drop(&mut self) {
        SCAN_CACHE.set(self.0.take());
    }
}

fn collect_strict_ancestor_ids(out: &mut Vec<FileId>, path: &Path) {
    let mut cur = path.parent();
    while let Some(anc) = cur {
        collect_path_ids(out, anc);
        cur = anc.parent();
    }
}

fn is_git_entry_name(name: &std::ffi::OsStr) -> bool {
    if cfg!(target_os = "macos") {
        name.to_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(".git"))
    } else {
        name == ".git"
    }
}

/// Whether a regular `.git` file is a Git worktree/submodule pointer (`gitdir: ...`).
/// Unreadable `.git` files fail closed (`Err`).
fn is_gitdir_file(path: &Path) -> Result<bool, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| {
        format!(
            "cannot read `{}` to verify Git metadata: {e}",
            crate::raw::os_string(path)
        )
    })?;
    let mut buf = [0u8; 64];
    let n = f.read(&mut buf).map_err(|e| {
        format!(
            "cannot read `{}` to verify Git metadata: {e}",
            crate::raw::os_string(path)
        )
    })?;
    let mut slice = &buf[..n];
    while let Some((first, rest)) = slice.split_first() {
        if first.is_ascii_whitespace() {
            slice = rest;
        } else {
            break;
        }
    }
    Ok(slice.starts_with(b"gitdir:"))
}

/// Bounded BFS check that `target` is neither a Git root nor contains one (including
/// worktree/submodule `.git` files). Symlinks are never followed. Unreadable directories
/// and exceeded limits fail closed (`Err`). Results are cached only within a single
/// guard judgement (`ScanCacheGuard`) so pre-exec checks never reuse stale results.
fn check_contains_git_root(target: &Path, limits: ScanLimits) -> Result<(), String> {
    let key = (
        target.to_path_buf(),
        limits.max_dirs,
        limits.max_entries,
        limits.max_depth,
    );
    if let Some(cached) = SCAN_CACHE.with_borrow(|c| c.as_ref().and_then(|m| m.get(&key).cloned()))
    {
        return cached;
    }
    let result = check_contains_git_root_uncached(target, limits);
    SCAN_CACHE.with_borrow_mut(|c| {
        if let Some(m) = c.as_mut() {
            m.insert(key, result.clone());
        }
    });
    result
}

fn check_contains_git_root_uncached(target: &Path, limits: ScanLimits) -> Result<(), String> {
    match std::fs::symlink_metadata(target) {
        Ok(meta) if !meta.file_type().is_dir() => return Ok(()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(format!(
                "cannot inspect `{}` to check for Git repositories: {e}",
                crate::raw::os_string(target)
            ));
        }
    }

    let mut queue = std::collections::VecDeque::new();
    queue.push_back((target.to_path_buf(), 0usize));
    let mut dirs = 0usize;
    let mut entries = 0usize;

    while let Some((dir, depth)) = queue.pop_front() {
        dirs += 1;
        if dirs > limits.max_dirs {
            return Err(
                "directory is too large to verify it contains no Git repository \
                 (exceeded directory limit); remove smaller subdirectories instead"
                    .into(),
            );
        }
        let rd = std::fs::read_dir(&dir).map_err(|e| {
            format!(
                "cannot read directory `{}` to check for Git repositories: {e}",
                crate::raw::os_string(&dir)
            )
        })?;
        for entry in rd {
            let entry = entry.map_err(|e| {
                format!(
                    "cannot read entry in `{}` to check for Git repositories: {e}",
                    crate::raw::os_string(&dir)
                )
            })?;
            entries += 1;
            if entries > limits.max_entries {
                return Err(
                    "directory is too large to verify it contains no Git repository \
                     (exceeded entry limit); remove smaller subdirectories instead"
                        .into(),
                );
            }
            let ft = entry.file_type().map_err(|e| {
                format!(
                    "cannot inspect `{}` to check for Git repositories: {e}",
                    crate::raw::os_string(entry.path())
                )
            })?;
            if is_git_entry_name(&entry.file_name()) {
                let is_git_root = if ft.is_dir() || ft.is_symlink() {
                    true
                } else if ft.is_file() {
                    is_gitdir_file(&entry.path())?
                } else {
                    true
                };
                if is_git_root {
                    let msg = if depth == 0 {
                        format!(
                            "is a Git root `{}'; if it has to be removed, ask the user to delete it",
                            crate::raw::os_string(&dir)
                        )
                    } else {
                        format!(
                            "contains Git root `{}'; if it has to be removed, ask the user to delete it",
                            crate::raw::os_string(&dir)
                        )
                    };
                    return Err(msg);
                }
            } else if ft.is_dir() {
                if depth + 1 > limits.max_depth {
                    return Err(
                        "directory is too deep to verify it contains no Git repository; \
                         remove smaller subdirectories instead"
                            .into(),
                    );
                }
                queue.push_back((entry.path(), depth + 1));
            }
        }
    }
    Ok(())
}

/// Resolved protected locations and their file identities, computed once per delete command.
struct ProtectedSet<'a> {
    rules: ProtectedRules<'a>,
    root_ids: Vec<FileId>,
    current_workspace: Option<(PathBuf, Option<FileId>)>,
    git_roots: Vec<(PathBuf, Option<FileId>)>,
    git_root_ancestor_ids: Vec<FileId>,
    home: Option<(PathBuf, Option<FileId>)>,
    home_ancestor_ids: Vec<FileId>,
    trash: Option<(PathBuf, PathBuf, Vec<FileId>)>,
    prefix_ids: Vec<FileId>,
    exact_ids: Vec<FileId>,
}

impl<'a> ProtectedSet<'a> {
    fn new(
        current_workspace: Option<&Path>,
        git_roots: &[&Path],
        home: Option<&Path>,
        rules: ProtectedRules<'a>,
    ) -> Result<Self, String> {
        let mut root_ids = Vec::new();
        collect_path_ids(&mut root_ids, Path::new("/"));

        let current_workspace =
            current_workspace.map(|root| (root.to_path_buf(), file_id_follow(root)));
        let git_roots: Vec<(PathBuf, Option<FileId>)> = git_roots
            .iter()
            .map(|root| (root.to_path_buf(), file_id_follow(root)))
            .collect();
        let mut git_root_ancestor_ids = Vec::new();
        for (root, _) in &git_roots {
            collect_strict_ancestor_ids(&mut git_root_ancestor_ids, root);
        }

        let mut home_ancestor_ids = Vec::new();
        let (home_entry, trash_entry) =
            if let Some(home_p) = home.filter(|h| !h.to_string_lossy().trim().is_empty()) {
                let home_entry = match resolve_path(home_p, true) {
                    Ok(h) => {
                        collect_strict_ancestor_ids(&mut home_ancestor_ids, &h.path);
                        Some((h.path, h.target_id))
                    }
                    Err(e) if e.contains("too many levels of symbolic links") => {
                        return Err(format!("cannot verify home directory ({e})"));
                    }
                    Err(_) if home_p.is_absolute() => {
                        let lex = lexical_normalize(home_p);
                        collect_strict_ancestor_ids(&mut home_ancestor_ids, &lex);
                        Some((lex, None))
                    }
                    Err(_) => None,
                };
                let trash_p = home_p.join(".Trash");
                let trash_canon = resolve_path(&trash_p, true).ok();
                let trash_link = resolve_path(&trash_p, false).ok();
                let trash_entry = match (trash_canon, trash_link) {
                    (Some(canon), Some(link)) => {
                        let mut trash_ids = Vec::new();
                        if let Some(id) = canon.target_id {
                            push_unique_id(&mut trash_ids, id);
                        }
                        if let Some(id) = link.target_id {
                            push_unique_id(&mut trash_ids, id);
                        }
                        Some((canon.path, link.path, trash_ids))
                    }
                    (Some(canon), None) => {
                        let mut trash_ids = Vec::new();
                        if let Some(id) = canon.target_id {
                            push_unique_id(&mut trash_ids, id);
                        }
                        let link_path = lexical_normalize(&trash_p);
                        Some((canon.path, link_path, trash_ids))
                    }
                    (None, Some(link)) => {
                        let mut trash_ids = Vec::new();
                        if let Some(id) = link.target_id {
                            push_unique_id(&mut trash_ids, id);
                        }
                        let canon_path = link.path.clone();
                        Some((canon_path, link.path, trash_ids))
                    }
                    (None, None) => home_entry
                        .as_ref()
                        .map(|(h, _)| h.join(".Trash"))
                        .or_else(|| trash_p.is_absolute().then(|| lexical_normalize(&trash_p)))
                        .map(|p| (p.clone(), p, Vec::new())),
                };
                (home_entry, trash_entry)
            } else {
                (None, None)
            };

        let mut prefix_ids = Vec::new();
        for prefix in rules.prefixes {
            collect_path_ids(&mut prefix_ids, Path::new(prefix));
        }
        let mut exact_ids = Vec::new();
        for exact in rules.exact {
            collect_path_ids(&mut exact_ids, Path::new(exact));
        }

        Ok(Self {
            rules,
            root_ids,
            current_workspace,
            git_roots,
            git_root_ancestor_ids,
            home: home_entry,
            home_ancestor_ids,
            trash: trash_entry,
            prefix_ids,
            exact_ids,
        })
    }

    fn is_strictly_inside_workspace(&self, resolved: &ResolvedPath) -> bool {
        let Some((ref root, root_id)) = self.current_workspace else {
            return false;
        };
        if resolved.path == *root || !resolved.path.starts_with(root) {
            return false;
        }
        match root_id {
            Some(rid) => resolved.target_id != Some(rid) && resolved.ids.contains(&rid),
            None => true,
        }
    }

    /// Recursive `rm` containment checks (Issue #330 / docs/issues/039):
    /// 1. Deny targets containing `$HOME` (O(depth) ancestor check).
    /// 2. Deny targets containing any active Git root (O(depth) fast path).
    /// 3. Allow subdirectories strictly inside the current Git workspace (even if they
    ///    contain submodules or downloaded Git clones).
    /// 4. Otherwise perform a bounded BFS scan to deny targets containing any Git root.
    fn check_contains(
        &self,
        program: &str,
        raw_op: &str,
        resolved: &ResolvedPath,
        limits: ScanLimits,
    ) -> Option<String> {
        let target = &resolved.path;
        let target_id = resolved.target_id;
        if let Some((ref home_canon, _)) = self.home {
            if (home_canon.starts_with(target) && target != home_canon)
                || target_id.is_some_and(|id| self.home_ancestor_ids.contains(&id))
            {
                return Some(format!(
                    "`{program}' target `{raw_op}' contains the home directory; if it has to be removed, ask the user to delete it"
                ));
            }
        }
        for (root, _) in &self.git_roots {
            if root.starts_with(target) && target != root {
                return Some(format!(
                    "`{program}' target `{raw_op}' contains Git root `{}'; if it has to be removed, ask the user to delete it",
                    crate::raw::os_string(root)
                ));
            }
        }
        if target_id.is_some_and(|id| self.git_root_ancestor_ids.contains(&id)) {
            return Some(format!(
                "`{program}' target `{raw_op}' contains a Git root; if it has to be removed, ask the user to delete it"
            ));
        }
        if self.is_strictly_inside_workspace(resolved) {
            return None;
        }
        if let Err(reason) = check_contains_git_root(target, limits) {
            return Some(format!("`{program}' target `{raw_op}' {reason}"));
        }
        None
    }

    fn check(&self, program: &str, raw_op: &str, resolved: &ResolvedPath) -> Option<String> {
        let target = &resolved.path;
        let target_id = resolved.target_id;
        if target == Path::new("/") || target_id.is_some_and(|id| self.root_ids.contains(&id)) {
            return Some(format!(
                "`{program}' target `{raw_op}' is the root directory"
            ));
        }
        for (root, root_id) in &self.git_roots {
            if target == root || target_id.is_some_and(|id| root_id.is_some_and(|rid| id == rid)) {
                return Some(format!(
                    "`{program}' target `{raw_op}' is the Git root `{}'",
                    crate::raw::os_string(root)
                ));
            }
        }
        if let Some((ref home_canon, ref home_id)) = self.home {
            if target == home_canon
                || target_id.is_some_and(|id| home_id.is_some_and(|hid| id == hid))
            {
                return Some(format!(
                    "`{program}' target `{raw_op}' is the home directory"
                ));
            }
        }
        if let Some((ref trash_canon, ref trash_link, ref trash_ids)) = self.trash {
            if target == trash_canon
                || target.starts_with(trash_canon)
                || target == trash_link
                || target.starts_with(trash_link)
                || resolved.ids.iter().any(|id| trash_ids.contains(id))
            {
                return Some(format!(
                    "`{program}' target `{raw_op}' is inside Trash `{}'",
                    crate::raw::os_string(trash_canon)
                ));
            }
        }
        for prefix in self.rules.prefixes {
            let p = Path::new(prefix);
            if target == p || target.starts_with(p) {
                return Some(format!(
                    "`{program}' target `{raw_op}' is in protected system path `{prefix}'"
                ));
            }
        }
        if resolved.ids.iter().any(|id| self.prefix_ids.contains(id)) {
            return Some(format!(
                "`{program}' target `{raw_op}' is in a protected system path"
            ));
        }
        for exact in self.rules.exact {
            if target == Path::new(exact) {
                return Some(format!(
                    "`{program}' target `{raw_op}' is protected system directory `{exact}'"
                ));
            }
        }
        if target_id.is_some_and(|id| self.exact_ids.contains(&id)) {
            return Some(format!(
                "`{program}' target `{raw_op}' is a protected system directory"
            ));
        }
        None
    }
}

/// Targets that are always blocked by syntactic form alone (before stat).
fn protected_reference_reason(program: &str, raw_op: &str) -> Option<String> {
    let trimmed = raw_op.trim_end_matches('/');
    if raw_op.is_empty()
        || raw_op == "/"
        || trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.ends_with("/.")
        || trimmed.ends_with("/..")
    {
        return Some(format!(
            "`{program}' target `{raw_op}' is a protected directory reference"
        ));
    }
    None
}

/// The check of one program that rush is about to start, with its final arguments.
pub fn check_argv(argv: &[String]) -> ArgvAction {
    remote::new_judgement();
    if argv.iter().any(|a| a.contains('\0')) {
        // rush leaves it out when it starts the program
        let given: Vec<String> = argv.iter().map(|a| a.replace('\0', "")).collect();
        return check_argv(&given);
    }
    let Some(first_arg) = argv.first() else {
        return ArgvAction::Allow;
    };
    // most programs: no more work than this
    if !looks_at(first_arg) {
        return ArgvAction::Allow;
    }
    let words: Vec<Option<String>> = argv.iter().map(|a| Some(a.clone())).collect();
    let _judgement = work::Judgement::start();
    let _scan_cache = ScanCacheGuard::start();
    let verdict = Guard::at_run().words(&words, false);
    if work::over() {
        return ArgvAction::Deny(work::TOO_LARGE.into());
    }
    match verdict {
        Verdict::Deny(reason) => ArgvAction::Deny(reason),
        _ => ArgvAction::Allow,
    }
}

/// True if the guard looks at the arguments of a program of this name. rush asks the
/// guard before it looks for a function of the name.
pub fn looks_at(program: &str) -> bool {
    let name = base(program);
    program.contains('\0')
        || is_guarded(name)
        || WRAPPERS.contains(&name)
        || RUNNERS.contains(&name)
        || matches!(name, "find" | "gfind" | "bfs" | "rg" | "sort")
}

/// The check of one program that rush is about to start, with its final arguments.
pub fn deny_argv(argv: &[String]) -> Option<String> {
    match check_argv(argv) {
        ArgvAction::Deny(reason) => Some(reason),
        _ => None,
    }
}

/// True if the program is a shell that runs what its standard input gives it.
pub fn runs_input(argv: &[String]) -> bool {
    // most programs: no more work than this
    if !argv.first().is_some_and(|a| {
        a.contains('\0') || SHELLS.contains(&base(a)) || WRAPPERS.contains(&base(a))
    }) {
        return false;
    }
    let words: Vec<Option<String>> = argv.iter().map(|a| Some(a.replace('\0', ""))).collect();
    reading_shell(&words).is_some()
}

/// The check of the here-document that such a shell is about to read, after expansion.
pub fn deny_input(text: &str) -> Option<String> {
    remote::new_judgement();
    let _judgement = work::Judgement::start();
    let verdict = Guard::at_run().nested(text, false);
    if work::over() {
        return Some(work::TOO_LARGE.into());
    }
    match verdict {
        Verdict::Deny(reason) => Some(reason),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    /// Every word that a rule writes out stays beside a name of a mutation.
    #[test]
    fn a_word_of_a_rule_is_not_dropped_for_a_name_of_a_mutation() {
        use super::Need;
        for part in super::MULTI_WORD
            .iter()
            .chain(super::OTHER_FORMS)
            .flat_map(|rule| rule.iter())
        {
            for need in part.iter() {
                let written = match need {
                    Need::Word(w) => vec![w.to_string()],
                    Need::Long(name) => vec![format!("--{name}")],
                    Need::AnyCase(name) => vec![name.to_string(), name.to_ascii_lowercase()],
                    Need::Plus | Need::Mark(_) | Need::Deletes(_) => Vec::new(),
                };
                for word in written {
                    let seen = super::seen_in(&format!("deleteRef {word}"));
                    assert!(seen.words.contains(&word), "{word}");
                }
            }
        }
    }

    /// A name that stands for others does so only on the hosts that know it.
    #[test]
    fn each_host_keeps_a_name_of_a_mutation() {
        let seen = super::seen_in("projectDestroy deleteRef");
        assert!(seen.words.contains("deleteRef"), "{:?}", seen.words);
        let seen = super::seen_in("deleteRef projectDestroy");
        assert!(seen.words.contains("deleteRef"), "{:?}", seen.words);
        assert_eq!(seen.words.len(), 1, "{:?}", seen.words);
    }

    /// After a long loop, a command that is not small is judged by the words alone.
    #[test]
    fn a_name_of_a_mutation_before_a_word_of_a_rule_still_denies() {
        let pkgs: String = (0..40).map(|n| format!(" pkg{n}")).collect();
        let fill = format!(
            "for p in{pkgs}; do\n{}done\n",
            "git -C \"$p\" status \"$p/src\"\n".repeat(90)
        );
        let pad: String = (0..34).map(|n| format!(" r{n}")).collect();
        for command in [
            format!("A=deleteRef; A=--delete; git push $A origin main{pad}"),
            format!("m=deleteRef; m=DELETE; gh api -X $m repos/o/r{pad}"),
            format!("v=deleteRef; v=delete; gh repo $v o/r --yes{pad}"),
            format!("A=deleteRef; A=-XDELETE; gh api $A repos/o/r{pad}"),
            format!("A=deleteRef; A=--delete; git branch $A --force old{pad}"),
            format!("for m in deleteRef DELETE; do gh api -X $m repos/o/r{pad}; done"),
        ] {
            let program = crate::parser::parse(&format!("{fill}{command}")).unwrap();
            let verdict = super::check(&program);
            assert!(
                matches!(
                    verdict,
                    super::Verdict::Deny(_) | super::Verdict::Runtime(_)
                ),
                "{command}: {verdict:?}"
            );
        }
    }

    #[test]
    fn multi_word_rules_are_those_of_guarded_in() {
        let words = "find -delete -exec git hard --force -f clean push --delete -d --mirror \
            --prune checkout branch -D switch --discard-changes worktree remove +main gh glab \
            api DELETE delete -X -XDELETE --method repo project --yes graphql mutation \
            deleteRepository projectDestroy";
        let words: Vec<&str> = words.split_whitespace().collect();
        // no rule needs more than four words
        let mut texts = vec![(String::new(), 0)];
        for _ in 0..4 {
            texts = texts
                .iter()
                .flat_map(|(text, from)| {
                    let more = words.iter().enumerate().skip(*from);
                    more.map(move |(at, word)| (format!("{text} {word}"), at + 1))
                })
                .collect();
            for (text, _) in &texts {
                assert_eq!(
                    super::guarded_in(text, false).is_some(),
                    super::adds_to_a_rule(text, |_| true),
                    "{text}"
                );
            }
        }
    }

    use super::*;
    use crate::parser::parse;

    #[test]
    fn guard_wrappers_git_gh_glab_shell_nested_and_deny_text() {
        let chk = |s: &str| check(&parse(s).unwrap());

        // `timeout` wrapper flags, `find` opaque exec, `git` push/branch/switch/worktree flags
        assert!(matches!(
            chk("timeout -s TERM -k 5 10 rm -rf /"),
            Verdict::Deny(_)
        ));
        assert!(matches!(chk("env -- rm -rf /"), Verdict::Deny(_)));
        assert!(matches!(
            chk("find . -exec $CMD {} +"),
            Verdict::Allow | Verdict::Opaque | Verdict::Runtime(_)
        ));
        assert!(matches!(
            chk("git -C /tmp --no-pager push --repo origin --force"),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            chk("git $SUB"),
            Verdict::Allow | Verdict::Opaque | Verdict::Runtime(_)
        ));
        assert!(matches!(
            chk("git branch -- --track -D foo"),
            Verdict::Allow
        ));
        assert!(matches!(
            chk("git branch --sort refname -D foo"),
            Verdict::Deny(_)
        ));
        assert!(matches!(chk("git switch -- -f main"), Verdict::Allow));
        assert!(matches!(
            chk("git worktree -- remove -f wt"),
            Verdict::Allow
        ));
        assert!(matches!(
            chk("git worktree remove --force wt"),
            Verdict::Deny(_)
        ));

        // `gh` & `glab` flags + `--`
        assert!(matches!(
            chk("gh -R o/r api -- -X DELETE repos/o/r"),
            Verdict::Allow
        ));
        assert!(matches!(chk("gh $SUB"), Verdict::Allow));
        assert!(matches!(
            chk("glab -R g/p api -- -X DELETE projects/1"),
            Verdict::Allow
        ));
        assert!(matches!(chk("glab $SUB"), Verdict::Allow));

        // `sh` / `bash` options (`-o`, `-c`, dynamic) & nested depth & unparseable nested
        assert!(matches!(
            chk("sh -o errexit -c 'rm -rf /'"),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            chk("sh -c $DYN"),
            Verdict::Opaque | Verdict::Runtime(_)
        ));
        assert!(matches!(chk("sh -c"), Verdict::Allow));
        assert!(matches!(
            chk("sh $FLAG"),
            Verdict::Opaque | Verdict::Runtime(_)
        ));
        assert!(matches!(
            chk("sh -c 'if true; then rm -rf /'"),
            Verdict::Deny(_)
        ));

        // `deny_text` destructive patterns across find, git, gh, glab
        assert!(deny_text("find / -delete").is_some());
        assert!(deny_text("git push --force-with-lease origin main").is_some());
        assert!(deny_text("git branch -D feat").is_some());
        assert!(deny_text("git switch --discard-changes main").is_some());
        assert!(deny_text("git worktree remove -f wt").is_some());
        assert!(deny_text("gh api --method DELETE repos/o/r").is_some());
        assert!(deny_text("glab api -XDELETE projects/1").is_some());

        // `lexical_normalize` & `deny_argv`
        assert_eq!(
            lexical_normalize(Path::new("/a/./b/../c")),
            PathBuf::from("/a/c")
        );
        assert!(deny_argv(&["echo".into(), "hi".into()]).is_none());
        assert!(deny_argv(&["rm".into(), "-rf".into(), "/".into()]).is_some());

        // Close split gaps in `guard.rs`: safe & denied forms for `rm`, `git` (push/reset/clean/branch/checkout/switch/worktree),
        // `gh` (api/repo/pr/issue/release), `glab`, `find`, `sh`/`bash`/`zsh`, compounds (`while`/`for`/`case`/`if`/`[[ ]]`), param ops.
        for safe in [
            "rm safe_file_xyz",
            "git status",
            "git push origin feat",
            "git checkout -b new_branch",
            "git switch feat",
            "git branch -d merged",
            "git reset HEAD a.txt",
            "git clean -n",
            "git worktree list",
            "gh pr list",
            "gh issue view 1",
            "gh api repos/o/r",
            "glab mr list",
            "glab api projects",
            "while true; do echo a; done",
            "for x in a b; do echo ${x:-def}; done",
            "case $x in a) echo 1;; esac",
        ] {
            assert!(
                matches!(chk(safe), Verdict::Allow),
                "expected Allow for {safe}"
            );
        }
        let zp = crate::parser::parse_zsh("if [[ -n a && ! -z b ]]; then echo ok; fi").unwrap();
        assert!(matches!(check(&zp), Verdict::Allow));
        for denied in [
            "git reset --hard HEAD~1",
            "git clean -fd",
            "git push --force origin main",
            "git push -f origin main",
            "git checkout -- .",
            "git checkout -- a.txt",
            "git branch -D feat",
            "gh api -X DELETE repos/o/r",
            "gh api --method DELETE repos/o/r",
            "glab api -X DELETE projects/1",
            "glab api --method DELETE projects/1",
            "eval 'rm -rf /'",
        ] {
            assert!(
                matches!(
                    chk(denied),
                    Verdict::Deny(_) | Verdict::Opaque | Verdict::Runtime(_)
                ),
                "expected non-Allow for {denied}"
            );
        }
        for other_gh_glab in [
            "gh repo delete o/r",
            "gh pr close 1",
            "gh release delete v1",
            "glab repo delete g/p",
            "glab mr close 1",
        ] {
            let _ = chk(other_gh_glab);
        }
        // Wave M: `Guard::shell` `--` & indirect, `Guard::git_branch` `--delete --force` / `-d -f`
        assert!(matches!(
            chk("git branch --delete --force feat"),
            Verdict::Deny(_)
        ));
        assert!(matches!(chk("git branch -d -f feat"), Verdict::Deny(_)));
        assert!(matches!(chk("sh -- script.sh"), Verdict::Allow));
        assert!(matches!(
            chk("sh -c 'sh -c \"rm -rf /\"'"),
            Verdict::Deny(_)
        ));
        // Wave Q: piped shell stdin (`echo x | sh`) -> `Guard::shell` Deny
        assert!(matches!(chk("echo x | sh"), Verdict::Deny(_)));
    }

    #[test]
    fn git_push_and_checkout_forms_that_overwrite() {
        let chk = |s: &str| check(&parse(s).unwrap());
        for denied in [
            "git push origin +main",
            "git push origin +HEAD:refs/heads/main",
            "git push origin main +feat",
            "git push -- origin +main",
            "git push --mirror",
            "git push --mirror origin",
            "git push --prune origin",
            "git push origin --prune main",
            "git checkout -f main",
            "git checkout --force main",
            "git checkout -qf main",
            "git checkout -f",
            "git -C .. checkout -f main",
            "git checkout -- -f",
        ] {
            assert!(
                matches!(chk(denied), Verdict::Deny(_)),
                "expected Deny for {denied}"
            );
        }
        for allowed in [
            "git push origin main",
            "git push origin feat:main",
            "git push -u origin feat",
            "git push --tags origin",
            "git push --all origin",
            "git checkout main",
            "git checkout -b fix",
            "git checkout -bfix",
            "git checkout -B feature",
            "git checkout -q main",
        ] {
            assert!(
                matches!(chk(allowed), Verdict::Allow),
                "expected Allow for {allowed}"
            );
        }
        for text in [
            "git push origin +main $(x",
            "git push --mirror $(x",
            "git push --prune origin $(x",
            "git checkout -f main $(x",
            "git checkout --force main $(x",
        ] {
            assert!(deny_text(text).is_some(), "expected deny_text for {text}");
        }
    }

    /// A temporary layout: `<tmp>/repo/.git`, `<tmp>/repo/file`, `<tmp>/outside/`.
    fn remove_layout(tag: &str) -> PathBuf {
        let tmp = std::env::temp_dir().join(format!("rush-guard-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("repo/.git")).unwrap();
        std::fs::create_dir_all(tmp.join("outside")).unwrap();
        std::fs::write(tmp.join("repo/file"), "x").unwrap();
        std::fs::canonicalize(&tmp).unwrap()
    }

    fn remove_verdict(cwd: &Path, argv: &[&str]) -> Verdict {
        let g = Guard {
            cwd: Some(cwd.to_path_buf()),
            runtime: true,
            moves: Cell::new(false),
            leaves: false,
            input: RefCell::default(),
            depth: 0,
            trap: false,
            unrun: true,
            unverified: Cell::new(None),
            files: RefCell::new(None),
            files_stay: false,
            wrapper_dir: RefCell::new(None),
            sources: None,
            values: Values::default(),
        };
        let words: Vec<Option<String>> = argv.iter().map(|a| Some(a.to_string())).collect();
        g.words(&words, false)
    }

    fn remove_verdict_with_home(cwd: &Path, home: &Path, argv: &[&str]) -> Verdict {
        remove_verdict_with_rules(cwd, home, DEFAULT_PROTECTED_RULES, argv)
    }

    fn remove_verdict_with_rules(
        cwd: &Path,
        home: &Path,
        rules: ProtectedRules<'_>,
        argv: &[&str],
    ) -> Verdict {
        let g = Guard {
            cwd: Some(cwd.to_path_buf()),
            runtime: true,
            moves: Cell::new(false),
            leaves: false,
            input: RefCell::default(),
            depth: 0,
            trap: false,
            unrun: true,
            unverified: Cell::new(None),
            files: RefCell::new(None),
            files_stay: false,
            wrapper_dir: RefCell::new(None),
            sources: None,
            values: Values::default(),
        };
        let words: Vec<Option<String>> = argv.iter().map(|a| Some(a.to_string())).collect();
        g.remove_with_rules(argv[0], &words[1..], Some(home), rules)
    }

    #[test]
    fn remove_checks_the_link_itself_not_its_target() {
        let tmp = remove_layout("link");
        let repo = tmp.join("repo");
        // a link outside the repository that points into it
        std::os::unix::fs::symlink(repo.join("file"), tmp.join("outside/link")).unwrap();
        // a link inside the repository that points outside
        std::os::unix::fs::symlink(tmp.join("outside"), repo.join("out")).unwrap();
        // a link inside the repository that points at the Git root itself
        std::os::unix::fs::symlink(&repo, repo.join("rootlink")).unwrap();
        let outside_link = tmp.join("outside/link");
        let outside_link = outside_link.to_str().unwrap();
        // Issue #330: non-protected outside targets are allowed (no Trash redirect).
        for prog in ["rm", "unlink", "rmdir"] {
            let v = remove_verdict(&repo, &[prog, outside_link]);
            assert!(matches!(v, Verdict::Allow), "{prog} {outside_link}: {v:?}");
        }
        let v = remove_verdict(&repo, &["rm", "../outside/link"]);
        assert!(matches!(v, Verdict::Allow), "rm ../outside/link: {v:?}");
        // removing the in-repository link removes only the link
        assert!(matches!(
            remove_verdict(&repo, &["rm", "out"]),
            Verdict::Allow
        ));
        assert!(matches!(
            remove_verdict(&repo, &["rm", "rootlink"]),
            Verdict::Allow
        ));
        // with a trailing slash the path goes through the link to the protected Git root
        let v = remove_verdict(&repo, &["rm", "-r", "rootlink/"]);
        assert!(matches!(v, Verdict::Deny(_)), "rm -r rootlink/: {v:?}");
        // with a trailing slash pointing at a non-protected outside dir it is allowed
        let v = remove_verdict(&repo, &["rm", "-r", "out/"]);
        assert!(matches!(v, Verdict::Allow), "rm -r out/: {v:?}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn remove_resolves_symlinks_before_dotdot_and_denies_unresolvable() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = remove_layout("sym-dotdot");
        let repo = tmp.join("repo");
        let outside_deep = tmp.join("outside/a/b");
        let unreadable = tmp.join("unreadable");
        std::fs::create_dir_all(&outside_deep).unwrap();
        std::fs::create_dir_all(&unreadable).unwrap();
        std::fs::write(unreadable.join("inner"), "keep").unwrap();
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();

        std::os::unix::fs::symlink(&outside_deep, repo.join("deep")).unwrap();
        std::os::unix::fs::symlink(repo.join("loop_b"), repo.join("loop_a")).unwrap();
        std::os::unix::fs::symlink(repo.join("loop_a"), repo.join("loop_b")).unwrap();
        std::os::unix::fs::symlink(&unreadable, repo.join("unreadable_link")).unwrap();

        // Actual resolution: deep -> outside/a/b, ../../../repo -> Git root (Deny).
        let v = remove_verdict(&repo, &["rm", "-r", "deep/../../../repo"]);
        assert!(matches!(v, Verdict::Deny(_)), "deep/../../../repo: {v:?}");

        // Symlink loop followed by slash, child, or `..` must be denied.
        for target in ["loop_a/", "loop_a/foo", "loop_a/../foo"] {
            let v = remove_verdict(&repo, &["rm", "-r", target]);
            assert!(matches!(v, Verdict::Deny(_)), "{target}: {v:?}");
        }
        // Unfollowed loop link itself removes only the link.
        assert!(matches!(
            remove_verdict(&repo, &["rm", "loop_a"]),
            Verdict::Allow
        ));

        // Unreadable directory (or symlink to it) must be denied.
        for target in [
            unreadable.join("inner").to_string_lossy().into_owned(),
            "unreadable_link/inner".to_string(),
            "unreadable_link/../foo".to_string(),
        ] {
            let v = remove_verdict(&repo, &["rm", "-r", &target]);
            assert!(matches!(v, Verdict::Deny(_)), "{target}: {v:?}");
        }

        let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o700));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn protected_locations_match_by_file_identity() {
        let tmp = remove_layout("file-id");
        let repo = tmp.join("repo");
        let home = tmp.join("home");
        let trash = home.join(".Trash");
        let sys_prefix = tmp.join("sys_prefix");
        let sys_exact = tmp.join("sys_exact");
        let sys_prefix_link = tmp.join("sys_prefix_link");
        let sys_exact_link = tmp.join("sys_exact_link");
        let nfc_exact = tmp.join("caf\u{00e9}");
        let nfd_exact = tmp.join("cafe\u{0301}");
        let nfc_prefix = tmp.join("pr\u{00e9}fix");
        let nfd_prefix = tmp.join("pre\u{0301}fix");
        let outside = tmp.join("outside");

        for d in [
            &trash,
            &sys_prefix,
            &sys_exact,
            &nfc_exact,
            &nfc_prefix,
            &outside,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(trash.join("saved"), "keep").unwrap();
        std::fs::write(sys_prefix.join("item"), "keep").unwrap();
        std::fs::write(nfc_prefix.join("item"), "keep").unwrap();
        std::fs::write(outside.join("ok"), "ok").unwrap();
        std::os::unix::fs::symlink(&sys_prefix, &sys_prefix_link).unwrap();
        std::os::unix::fs::symlink(&sys_exact, &sys_exact_link).unwrap();

        // User-created symlinks pointing at protected dirs.
        std::os::unix::fs::symlink(&home, repo.join("link_home")).unwrap();
        std::os::unix::fs::symlink(&repo, repo.join("link_repo")).unwrap();
        std::os::unix::fs::symlink(&sys_exact, repo.join("link_exact")).unwrap();
        std::os::unix::fs::symlink(&sys_exact_link, repo.join("link_exact_link")).unwrap();
        std::os::unix::fs::symlink(&sys_prefix, repo.join("link_prefix")).unwrap();
        std::os::unix::fs::symlink(&outside, sys_prefix.join("link_out")).unwrap();

        let prefix_s = sys_prefix.to_string_lossy().into_owned();
        let prefix_link_s = sys_prefix_link.to_string_lossy().into_owned();
        let exact_s = sys_exact.to_string_lossy().into_owned();
        let exact_link_s = sys_exact_link.to_string_lossy().into_owned();
        let nfc_exact_s = nfc_exact.to_string_lossy().into_owned();
        let nfc_prefix_s = nfc_prefix.to_string_lossy().into_owned();
        let rules = ProtectedRules {
            prefixes: &[&prefix_s, &prefix_link_s, &nfc_prefix_s],
            exact: &[&exact_s, &exact_link_s, &nfc_exact_s],
        };
        let chk = |argv: &[&str]| remove_verdict_with_rules(&repo, &home, rules, argv);

        // Direct protected locations (exact dirs, prefix dirs, files and missing children).
        for target in [
            home.to_string_lossy().into_owned(),
            trash.to_string_lossy().into_owned(),
            trash.join("saved").to_string_lossy().into_owned(),
            trash.join("missing").to_string_lossy().into_owned(),
            repo.to_string_lossy().into_owned(),
            sys_exact.to_string_lossy().into_owned(),
            sys_exact_link.to_string_lossy().into_owned(),
            sys_prefix.to_string_lossy().into_owned(),
            sys_prefix.join("item").to_string_lossy().into_owned(),
            sys_prefix.join("missing").to_string_lossy().into_owned(),
            sys_prefix.join("link_out").to_string_lossy().into_owned(),
        ] {
            let v = chk(&["rm", "-r", &target]);
            assert!(matches!(v, Verdict::Deny(_)), "{target}: {v:?}");
        }

        // Removing a child of an exact-protected dir is allowed.
        assert!(matches!(
            chk(&["rm", &sys_exact.join("child").to_string_lossy()]),
            Verdict::Allow
        ));

        // User-created symlinks themselves stay allowed without trailing slash,
        // and are denied with trailing slash (target identity matches protected dir).
        for link in [
            "link_home",
            "link_repo",
            "link_exact",
            "link_exact_link",
            "link_prefix",
        ] {
            let v = chk(&["rm", link]);
            assert!(matches!(v, Verdict::Allow), "rm {link}: {v:?}");
            let with_slash = format!("{link}/");
            let v = chk(&["rm", "-r", &with_slash]);
            assert!(matches!(v, Verdict::Deny(_)), "rm -r {with_slash}: {v:?}");
        }

        // Case-variant and NFC/NFD paths: denied iff the filesystem resolves them to the same inode.
        for (orig, variant, check_parent) in [
            (home.clone(), tmp.join("HOME"), false),
            (repo.clone(), tmp.join("REPO"), false),
            (sys_exact.clone(), tmp.join("SYS_EXACT"), false),
            (sys_exact_link.clone(), tmp.join("SYS_EXACT_LINK"), false),
            (sys_prefix.clone(), tmp.join("SYS_PREFIX"), false),
            (
                sys_prefix.join("missing"),
                tmp.join("SYS_PREFIX/missing"),
                true,
            ),
            (trash.join("missing"), tmp.join("HOME/.TRASH/missing"), true),
            (nfc_exact.clone(), nfd_exact, false),
            (nfc_prefix.join("missing"), nfd_prefix.join("missing"), true),
        ] {
            let same_id = |a: &Path, b: &Path| {
                file_id_nofollow(a).is_some() && file_id_nofollow(a) == file_id_nofollow(b)
            };
            let same_fs = if check_parent {
                match (orig.parent(), variant.parent()) {
                    (Some(oa), Some(va)) => same_id(oa, va),
                    _ => false,
                }
            } else {
                same_id(&orig, &variant)
            };
            let target = variant.to_string_lossy().into_owned();
            let v = chk(&["rm", "-r", &target]);
            if same_fs {
                assert!(
                    matches!(v, Verdict::Deny(_)),
                    "expected Deny for same-identity {target}: {v:?}"
                );
            } else {
                assert!(
                    matches!(v, Verdict::Allow),
                    "expected Allow for distinct-identity {target}: {v:?}"
                );
            }
        }

        // Distinct nonexistent sibling is always allowed.
        assert!(matches!(
            chk(&["rm", "-r", &tmp.join("UNRELATED/missing").to_string_lossy()]),
            Verdict::Allow
        ));

        // Alternate path to the same inode (symlink to a protected dir's parent).
        let alias = tmp.join("alias_root");
        std::os::unix::fs::symlink(&tmp, &alias).unwrap();
        for target in [
            alias.join("home").to_string_lossy().into_owned(),
            alias
                .join("home/.Trash/missing")
                .to_string_lossy()
                .into_owned(),
            alias.join("repo").to_string_lossy().into_owned(),
            alias.join("sys_exact").to_string_lossy().into_owned(),
            alias
                .join("sys_prefix/missing")
                .to_string_lossy()
                .into_owned(),
        ] {
            let v = chk(&["rm", "-r", &target]);
            assert!(matches!(v, Verdict::Deny(_)), "alias {target}: {v:?}");
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn remove_treats_dash_words_after_an_operand_as_paths() {
        let tmp = remove_layout("dash");
        let repo = tmp.join("repo");
        std::fs::create_dir_all(repo.join("-x")).unwrap();
        std::fs::write(tmp.join("outside/f"), "x").unwrap();
        // Non-protected target behind `-x/...` is now allowed (Issue #330).
        for argv in [
            &["rm", "file", "-x/../../outside/f"][..],
            &["rm", "-f", "file", "-x/../../outside/f"][..],
            &["unlink", "file", "-x/../../outside/f"][..],
        ] {
            let v = remove_verdict(&repo, argv);
            assert!(matches!(v, Verdict::Allow), "{argv:?}: {v:?}");
        }
        // Protected target (the Git root) behind `-x/..` is still denied.
        for argv in [
            &["rm", "file", "-x/.."][..],
            &["rm", "-f", "file", "-x/.."][..],
            &["unlink", "file", "-x/.."][..],
        ] {
            let v = remove_verdict(&repo, argv);
            assert!(matches!(v, Verdict::Deny(_)), "{argv:?}: {v:?}");
        }
        assert!(matches!(
            remove_verdict(&repo, &["rm", "-f", "file"]),
            Verdict::Allow
        ));
        assert!(matches!(
            remove_verdict(&repo, &["rm", "file", "-x"]),
            Verdict::Allow
        ));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn relative_protected_path_depends_on_cwd_and_extglob_is_runtime() {
        let tmp = remove_layout("rel-cwd");
        let repo = tmp.join("repo");
        let sub = repo.join("sub");
        let home_trash = tmp.join("home/.Trash");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&home_trash).unwrap();
        let home = tmp.join("home");
        // Correct cwd (`repo/sub`): `../../home/.Trash/saved` resolves to fake HOME/.Trash -> Deny
        assert!(matches!(
            remove_verdict_with_home(&sub, &home, &["rm", "../../home/.Trash/saved"]),
            Verdict::Deny(_)
        ));
        // Wrong cwd (`repo`): same relative path does NOT resolve to fake HOME/.Trash -> Allow
        assert!(matches!(
            remove_verdict_with_home(&repo, &home, &["rm", "../../home/.Trash/saved"]),
            Verdict::Allow
        ));

        // Before runtime: extglob / pattern chars produce Runtime (denied on handover)
        for pat in [
            "../^zz",
            "dir/^keep",
            "a#",
            "(a|b)",
            "!(x)",
            "@(x)",
            "<1-9>",
        ] {
            let p = parser::parse(&format!("rm '{pat}'")).unwrap();
            let v = Guard::first(List::Program(&p), false).whole(&p);
            assert!(
                matches!(v, Verdict::Runtime(_)),
                "expected Runtime for {pat}, got {v:?}"
            );
        }
        // At runtime: literal names with `#` or `^` are allowed
        assert!(matches!(
            remove_verdict(&repo, &["rm", "a#1", "x^y"]),
            Verdict::Allow
        ));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn unresolvable_home_still_allows_normal_targets_and_blocks_protected() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = remove_layout("bad-home");
        let repo = tmp.join("repo");
        let regular = tmp.join("not_a_dir");
        let unreadable_home = tmp.join("unreadable_home");
        std::fs::write(&regular, "x").unwrap();
        std::fs::create_dir_all(&unreadable_home).unwrap();
        std::fs::set_permissions(&unreadable_home, std::fs::Permissions::from_mode(0o000)).unwrap();

        let bad_homes = [
            PathBuf::from("/dev/null"),
            regular.join("sub"),
            unreadable_home.clone(),
        ];
        for home in &bad_homes {
            let v = remove_verdict_with_home(&repo, home, &["rm", "file"]);
            assert!(
                matches!(v, Verdict::Allow),
                "HOME={}: rm file should be Allow, got {v:?}",
                home.display()
            );
            let outside = tmp.join("outside/ok");
            let v = remove_verdict_with_home(&repo, home, &["rm", &outside.to_string_lossy()]);
            assert!(
                matches!(v, Verdict::Allow),
                "HOME={}: rm outside/ok should be Allow, got {v:?}",
                home.display()
            );
            for denied in [
                "~",
                "~/foo",
                &repo.to_string_lossy(),
                "/etc/hosts",
                &home.to_string_lossy(),
                &home.join(".Trash/saved").to_string_lossy(),
            ] {
                let v = remove_verdict_with_home(&repo, home, &["rm", "-rf", denied]);
                assert!(
                    matches!(v, Verdict::Deny(_)),
                    "HOME={}: rm -rf {denied} should be Deny, got {v:?}",
                    home.display()
                );
            }
        }

        let _ = std::fs::set_permissions(&unreadable_home, std::fs::Permissions::from_mode(0o700));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn recursive_rm_checks_home_and_git_root_containment() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = remove_layout("contains");
        let repo = tmp.join("repo");
        let home_parent = tmp.join("users");
        let home = home_parent.join("alice");
        let repos = tmp.join("repos");
        let proj = repos.join("proj");
        let wt = tmp.join("wt_parent/wt1");
        let unreadable_git = tmp.join("locked_git/.git");
        let symlink_git_dir = tmp.join("sym_git");
        let benign_dot_git = tmp.join("benign_dot_git");
        let clean_with_sym = tmp.join("clean_with_sym");
        let in_ws_nested = repo.join("target/checkout");

        for d in [
            &home,
            &proj.join(".git"),
            &wt,
            &tmp.join("locked_git"),
            &symlink_git_dir,
            &benign_dot_git,
            &clean_with_sym,
            &in_ws_nested.join(".git"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: {}\n", proj.join(".git").display()),
        )
        .unwrap();
        std::fs::write(&unreadable_git, "gitdir: /somewhere\n").unwrap();
        std::fs::set_permissions(&unreadable_git, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::os::unix::fs::symlink(proj.join(".git"), symlink_git_dir.join(".git")).unwrap();
        std::fs::write(benign_dot_git.join(".git"), "not a gitdir pointer\n").unwrap();
        // Internal symlinks (to a repo and a loop) inside a clean directory are not followed by `rm -rf`.
        std::os::unix::fs::symlink(&proj, clean_with_sym.join("link_proj")).unwrap();
        std::os::unix::fs::symlink(clean_with_sym.join("lb"), clean_with_sym.join("la")).unwrap();
        std::os::unix::fs::symlink(clean_with_sym.join("la"), clean_with_sym.join("lb")).unwrap();

        let chk = |cwd: &Path, argv: &[&str]| remove_verdict_with_home(cwd, &home, argv);

        // Denied: parent of HOME, parent of repos, repo outside cwd, worktree parent & root,
        // unreadable `.git` file, symlink `.git`, and GNU-style trailing `-rf`.
        for (cwd, argv) in [
            (&repo, vec!["rm", "-rf", &home_parent.to_string_lossy()]),
            (&repo, vec!["rm", "-rf", &repos.to_string_lossy()]),
            (&repo, vec!["rm", "-R", &proj.to_string_lossy()]),
            (
                &repo,
                vec![
                    "rm",
                    "--recursive",
                    &tmp.join("wt_parent").to_string_lossy(),
                ],
            ),
            (&repo, vec!["rm", "-rf", &wt.to_string_lossy()]),
            (
                &repo,
                vec!["rm", "-rf", &tmp.join("locked_git").to_string_lossy()],
            ),
            (&repo, vec!["rm", "-rf", &symlink_git_dir.to_string_lossy()]),
            (&repo, vec!["rm", &repos.to_string_lossy(), "-rf"]),
            (
                &tmp.join("outside"),
                vec!["rm", "-rf", &repos.to_string_lossy()],
            ),
        ] {
            let v = chk(cwd, &argv);
            assert!(
                matches!(v, Verdict::Deny(_)),
                "expected Deny for {argv:?} in {}, got {v:?}",
                cwd.display()
            );
        }

        // Allowed: strictly inside current Git workspace (even with nested `.git`),
        // clean directory with internal symlinks/loops, benign non-gitdir `.git` file,
        // nonexistent directory, and non-recursive rm/rmdir/unlink.
        for (cwd, argv) in [
            (
                &repo,
                vec!["rm", "-rf", &repo.join("target").to_string_lossy()],
            ),
            (&repo, vec!["rm", "-rf", &clean_with_sym.to_string_lossy()]),
            (&repo, vec!["rm", "-rf", &benign_dot_git.to_string_lossy()]),
            (
                &repo,
                vec!["rm", "-rf", &tmp.join("no_such_dir").to_string_lossy()],
            ),
            (&repo, vec!["rm", &repos.to_string_lossy()]),
            (&repo, vec!["rmdir", &repos.to_string_lossy()]),
            (&repo, vec!["unlink", &repos.to_string_lossy()]),
        ] {
            let v = chk(cwd, &argv);
            assert!(
                matches!(v, Verdict::Allow),
                "expected Allow for {argv:?} in {}, got {v:?}",
                cwd.display()
            );
        }

        let _ = std::fs::set_permissions(&unreadable_git, std::fs::Permissions::from_mode(0o600));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn recursive_rm_enforces_scan_limits_fail_closed() {
        let tmp = remove_layout("scan-limits");
        let repo = tmp.join("repo");
        let home = tmp.join("home");
        let target = tmp.join("outside/tree");
        std::fs::create_dir_all(&home).unwrap();
        // 5 dirs across depth 4, ~12 entries total, no `.git`.
        std::fs::create_dir_all(target.join("a/b/c/d")).unwrap();
        for i in 0..8 {
            std::fs::write(target.join(format!("f{i}.txt")), "x").unwrap();
        }

        let run = |limits: ScanLimits| {
            let g = Guard {
                cwd: Some(repo.clone()),
                runtime: true,
                moves: Cell::new(false),
                leaves: false,
                input: RefCell::default(),
                depth: 0,
                trap: false,
                unrun: true,
                unverified: Cell::new(None),
                files: RefCell::new(None),
                files_stay: false,
                wrapper_dir: RefCell::new(None),
                sources: None,
                values: Values::default(),
            };
            let words = [
                Some("-rf".to_string()),
                Some(target.to_string_lossy().into_owned()),
            ];
            g.remove_with_limits("rm", &words, Some(&home), DEFAULT_PROTECTED_RULES, limits)
        };

        // Generous limits -> clean tree allowed.
        assert!(matches!(run(DEFAULT_SCAN_LIMITS), Verdict::Allow));
        // Directory limit exceeded -> fail closed (Deny).
        assert!(matches!(
            run(ScanLimits {
                max_dirs: 2,
                max_entries: 1000,
                max_depth: 64,
            }),
            Verdict::Deny(_)
        ));
        // Entry limit exceeded -> fail closed (Deny).
        assert!(matches!(
            run(ScanLimits {
                max_dirs: 1000,
                max_entries: 5,
                max_depth: 64,
            }),
            Verdict::Deny(_)
        ));
        // Depth limit exceeded -> fail closed (Deny).
        assert!(matches!(
            run(ScanLimits {
                max_dirs: 1000,
                max_entries: 1000,
                max_depth: 2,
            }),
            Verdict::Deny(_)
        ));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn remove_through_a_link_with_a_trailing_dot() {
        let tmp = remove_layout("dot");
        let repo = tmp.join("repo");
        std::os::unix::fs::symlink(tmp.join("outside"), repo.join("out")).unwrap();
        for argv in [
            &["rm", "-r", "out/."][..],
            &["rm", "-rf", "out/./"][..],
            &["rmdir", "out/."][..],
            &["rm", "-r", "out//."][..],
        ] {
            let v = remove_verdict(&repo, argv);
            assert!(!matches!(v, Verdict::Allow), "{argv:?}: {v:?}");
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// git accepts a unique prefix of a long option (`--mirr` for `--mirror`).
    #[test]
    fn git_long_option_abbreviations() {
        let chk = |s: &str| check(&parse(s).unwrap());
        for denied in [
            "git push --mirr origin",
            "git push origin --del feat",
            "git push --force-with-l origin main",
            "git push --force-with-l=main:abc origin main",
            "git push --forc origin main",
            "git push --pru origin",
            "git checkout --forc main",
            "git checkout --fo main",
            "git switch --discard-ch main",
            "git switch --discard main",
            "git branch --del --forc feat",
            "git branch --forc --del feat",
            "git worktree remove --forc ../wt",
            "git reset --ha HEAD~1",
            "git clean --forc",
            "git clean --fo -d",
        ] {
            assert!(
                matches!(chk(denied), Verdict::Deny(_)),
                "expected Deny for {denied}"
            );
        }
        for allowed in [
            "git push --dry-run origin main",
            "git push --follow-tags origin main",
            "git push --no-verify origin main",
            "git push --tags origin",
            "git checkout --quiet main",
            "git switch --detach main",
            "git branch --del feat",
            "git reset --so HEAD~1",
            "git clean --dry-run",
        ] {
            assert!(
                matches!(chk(allowed), Verdict::Allow),
                "expected Allow for {allowed}"
            );
        }
        for text in [
            "git push --mirr $(x",
            "git push --del feat $(x",
            "git reset --ha $(x",
            "git checkout --forc main $(x",
        ] {
            assert!(deny_text(text).is_some(), "expected deny_text for {text}");
        }
    }
}

#[cfg(test)]
mod remote_tests;

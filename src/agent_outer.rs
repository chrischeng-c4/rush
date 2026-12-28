//! The outer shell of a tool request (issue 284).
//!
//! With `CLAUDE_CODE_SHELL_PREFIX` Claude Code gives its shell a text that restores the
//! working directory and starts the prefix, with the request in quotes. When the shell is
//! the bash or sh shim, the guard's rules for a text deny it: they see the `rm` of the
//! probe in the quotes, next to `"$PWD"`. The shim can leave the look to `rush-agent`, but
//! only if the text does nothing else and `rush-agent` sees all that the request does.
//!
//! `parse_invocation` cannot tell that. It reads the part before the command more loosely
//! than a shell, and rush may give the whole request to bash after a look at the command
//! alone. So the text is read here once more, from the first byte to the last, and every
//! byte is in a form of Claude Code or in a plain value. Any other text has the usual rules.

use crate::agent::{parse_invocation, same_file, take_eval_arg, take_word};
use crate::{guard, parser, raw};
use std::collections::{HashMap, HashSet};

/// How Claude Code 2.1.358 and 2.1.348 restore the working directory before the prefix.
const RESTORE: [&str; 2] = [
    r#"${BASH_VERSINFO+false}${ZSH_VERSION+false} || { \builtin [ "$PWD" = "${__CLAUDE_CC_RETURN_TO-}" ] || \builtin [ ! -d "${__CLAUDE_CC_RETURN_TO-}" ] || \builtin cd -P -- "$__CLAUDE_CC_RETURN_TO" >/dev/null || \builtin exit 126; \builtin unset -v __CLAUDE_CC_RETURN_TO; }; "#,
    r#"\builtin [ "$PWD" = "${__CLAUDE_CC_RETURN_TO-}" ] || \builtin [ ! -d "${__CLAUDE_CC_RETURN_TO-}" ] || \builtin cd -P -- "$__CLAUDE_CC_RETURN_TO" >/dev/null || \builtin exit 126; \builtin unset -v __CLAUDE_CC_RETURN_TO; "#,
];

const VERSION_GUARD: &str = r#"{ case "${BASH_VERSINFO-}" in '2'|'3') \builtin printf '%s\n' '__CLAUDE_CODE_DID_NOT_RUN_BASH_TOO_OLD='"${BASH_VERSION-}" >&2; \builtin exit 126; \exit 126;; esac; } && "#;

/// The options that Claude Code turns off. Others can change how a command is read.
const OPTIONS: &[&str] = &[
    "extglob",
    "failglob",
    "NO_EXTENDED_GLOB",
    "NO_BARE_GLOB_QUAL",
    "NO_BRACE_CCL",
    "NO_MAGIC_EQUAL_SUBST",
    "NO_RC_QUOTES",
    "NO_EQUALS",
];

/// Variables that change where the guard finds a file, how a shell reads the command, or
/// what it starts.
const SPECIAL: &[&str] = &[
    "HOME",
    "PWD",
    "OLDPWD",
    "CDPATH",
    "ENV",
    "ZDOTDIR",
    "IFS",
    "OPTIND",
    "HISTCMD",
    "HISTCHARS",
    "NULLCMD",
    "READNULLCMD",
    "POSIXLY_CORRECT",
    "SHELLOPTS",
    "PS4",
];

/// The text only restores the directory and starts this rush as the prefix, with a request
/// that `agent::run` gives to the guard.
pub(crate) fn is_known(text: &str) -> bool {
    let rest = RESTORE
        .iter()
        .find_map(|r| text.strip_prefix(r))
        .unwrap_or(text);
    // nearly every other command ends here
    if !rest.starts_with(['/', '\'']) {
        return false;
    }
    let Some((program, rest)) = path(rest) else {
        return false;
    };
    let request = if program.ends_with("/rush-agent") {
        rest.strip_prefix(' ')
    } else {
        rest.strip_prefix(" --agent-prefix ")
    };
    let Some((request, "")) = request.and_then(take_eval_arg) else {
        return false;
    };
    // the command that `agent::run` checks is the one that a shell finds
    command(&request, false)
        .is_some_and(|c| parse_invocation(&request).is_some_and(|parsed| parsed.command == c))
        && std::env::current_exe().is_ok_and(|exe| same_file(&program, &raw::os_string(exe)))
}

/// All of a request is known, and `command` is what a shell runs of it. The part before the
/// command can have a `cd`: the caller looks at the command from there too.
pub(crate) fn is_request_of(request: &str, found: &str) -> bool {
    let request = request.trim_end_matches([' ', '\t', '\r', '\n']);
    command(request, true).is_some_and(|c| c == found)
}

/// The command of a request, if all of the request is known. `cd`: with a `cd` to a fixed
/// path before it.
fn command(request: &str, cd: bool) -> Option<String> {
    let mut rest = request;
    if let Some(r) = rest.strip_prefix(VERSION_GUARD) {
        rest = r;
    }
    if let Some(r) = one_of(rest, &["source ", ". "]) {
        let (file, r) = path(r)?;
        let (_, name) = file.rsplit_once("/shell-snapshots/")?;
        if !name.starts_with("snapshot-") || name.contains('/') {
            return None;
        }
        rest = quiet(r)?;
    }
    let mut set = String::new();
    loop {
        if let Some(r) = options(rest)
            .or_else(|| removed_names(rest))
            .or_else(|| rm_guard(rest))
        {
            rest = r;
        } else if let Some(r) = fixed_cd(rest).filter(|_| cd) {
            rest = r;
        } else if let Some(r) = default_value(rest).or_else(|| variables(rest)) {
            set.push_str(&rest[..rest.len() - r.len()]);
            rest = r;
        } else {
            break;
        }
    }
    let (command, rest) = take_eval_arg(one_of(rest, &["eval ", "\\builtin eval "])?)?;
    let rest = one_of(rest, &[" < /dev/null", " </dev/null"]).unwrap_or(rest);
    let rest = rest.strip_prefix(" && pwd -P")?;
    let rest = rest.strip_prefix(" 2>/dev/null").unwrap_or(rest);
    let (_, rest) = path(one_of(rest, &[" >| ", " > "])?)?;
    (rest.is_empty() && !hides_word(set, &command)).then_some(command)
}

/// A guarded word that is not in the command, but in a variable that the command can name.
/// `agent::run` looks for such a word only in the command.
fn hides_word(set: String, command: &str) -> bool {
    if set.is_empty() {
        return false;
    }
    if guard::deny_text(&set).is_some() {
        return true;
    }
    let reads = guard::reads(command);
    let read = read_names(&assigned(&set), command, reads);
    let path = reads.path || read.contains("PATH");
    // a command that reads `PATH` can take such a name out of it
    let set = if reads.all || path || takes_apart(command) {
        set
    } else {
        without_directories(&set)
    };
    // the words of `git push --force` can be in both
    let both = format!("{set}{command}");
    if (guard::deny_text(&both).is_some() && guard::deny_text(command).is_none())
        || (guard::denies_as_written(&both) && !guard::denies_as_written(command))
    {
        return true;
    }
    // A guarded word of the command itself is no reason to stop here. But only the
    // variables that it can read can be a part of what it does.
    let mut readable = String::new();
    for (name, value) in assigned(&set) {
        if reads.all || read.contains(name) || (reads.path && name == "PATH") {
            // the value only: the name is no word of a command
            readable.push_str(&format!("{value} ; "));
        }
    }
    guard::completes_command(&readable, command)
}

/// The words of `set`, with their quoting.
fn words(set: &str) -> impl Iterator<Item = &str> {
    let mut quote = None;
    let mut escaped = false;
    set.split(move |c: char| {
        if std::mem::take(&mut escaped) {
            return false;
        }
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (None | Some('"'), '\\') => escaped = true,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, _) => return matches!(c, ' ' | '\t' | '\n' | ';' | '&' | '|'),
        }
        false
    })
}

/// The names and values of the assignments in `set`.
fn assigned(set: &str) -> Vec<(&str, &str)> {
    words(set)
        .filter_map(|word| word.split_once('='))
        .filter(|(name, _)| parser::is_name(name))
        .collect()
}

/// What can be a name in a text, with the quoting of a shell taken out.
fn names(text: &str) -> Vec<String> {
    let plain = text.replace(['\\', '\'', '"'], "");
    plain
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .map(String::from)
        .collect()
}

/// The variables of `assigned` that the command names, and those that their values name.
fn read_names(assigned: &[(&str, &str)], command: &str, reads: guard::Reads) -> HashSet<String> {
    let mut todo = names(command);
    // `~` is `HOME`
    if command.contains('~') {
        todo.push("HOME".to_string());
    }
    if reads.path {
        todo.push("PATH".to_string());
    }
    // one look for each word, however many assignments there are
    let mut values: HashMap<&str, Vec<&str>> = HashMap::new();
    for (name, value) in assigned {
        values.entry(name).or_default().push(value);
    }
    let mut read = HashSet::new();
    while let Some(name) = todo.pop() {
        if let Some((name, of_name)) = values.remove_entry(name.as_str()) {
            read.insert(name.to_string());
            todo.extend(of_name.into_iter().flat_map(names));
        }
    }
    read
}

/// `set` without the names in `PATH` that have a `/` behind them. Such a name is no program:
/// `/opt/git/bin` is not the `git` of a `make clean`.
fn without_directories(set: &str) -> String {
    let mut out = String::new();
    let mut done = 0;
    for word in words(set) {
        // the word of an assignment only: `PATH=` in a value of another is a part of that
        let Some(value) = word.strip_prefix("PATH=") else {
            continue;
        };
        let start = word.as_ptr() as usize - set.as_ptr() as usize;
        let names = value.split('/').enumerate();
        let last = value.matches('/').count();
        // `a:/b/`: what is before the `:` ends another path
        let kept = names.map(|(k, name)| match name.rsplit_once(':') {
            Some((end, _)) if k < last => end,
            None if k < last => "",
            _ => name,
        });
        out.push_str(&set[done..start]);
        out.push_str("PATH=");
        out.push_str(&kept.collect::<Vec<_>>().join("/"));
        done = start + word.len();
    }
    out.push_str(&set[done..]);
    out
}

/// True if the command can get a name out of `PATH` without the name `PATH`: it can ask
/// where a program is, or it can take a part of a value.
fn takes_apart(command: &str) -> bool {
    const LOOKUPS: &[&str] = &[
        "which", "type", "whence", "where", "hash", "command", "commands", "path", "ENV",
    ];
    let looks_up = names(command)
        .iter()
        .any(|name| LOOKUPS.contains(&name.as_str()));
    // `=name` is the file of a program in zsh
    let equals = command
        .split(|c: char| c.is_ascii_whitespace() || ";&|(){},<>".contains(c))
        .any(|word| word.starts_with('='));
    looks_up || equals || command.contains('`') || has_part_of_a_value(command)
}

/// `$(...)`, or an expansion that is more than the whole value: `${a%/x}`, `$a:h`, `$a[1]`.
fn has_part_of_a_value(command: &str) -> bool {
    command.match_indices('$').any(|(at, _)| {
        let rest = &command[at + 1..];
        let (braced, rest) = match rest.strip_prefix('{') {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let after = &rest[name_len(rest)..];
        match braced {
            true => name_len(rest) == 0 || !after.starts_with('}'),
            false => after.starts_with(['(', ':', '[']),
        }
    })
}

/// `s` after the first of `forms` that it starts with.
fn one_of<'a>(s: &'a str, forms: &[&str]) -> Option<&'a str> {
    forms.iter().find_map(|form| s.strip_prefix(form))
}

/// The end of a part whose result does not matter.
fn quiet(s: &str) -> Option<&str> {
    let s = one_of(s, &[" 2>/dev/null", " >/dev/null 2>&1"])?;
    one_of(s, &[" || true && ", " || : && "])
}

/// A byte that means itself in a word without quotes, at any place in it.
fn is_plain(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"/_.-+@%,".contains(&b)
}

/// An absolute path: a word in single quotes, or one that is no pattern or list.
fn path(s: &str) -> Option<(String, &str)> {
    let (word, rest) = take_word(s)?;
    let known = word.starts_with('/') && (s.starts_with('\'') || word.bytes().all(is_plain));
    known.then_some((word, rest))
}

/// `cd path && `, with a path that every shell reads in the same way.
fn fixed_cd(s: &str) -> Option<&str> {
    let s = s.strip_prefix("cd ")?;
    let (_, rest) = take_word(s)?;
    let word = &s[..s.len() - rest.len()];
    let inside = |quote| word.strip_prefix(quote)?.strip_suffix(quote);
    let fixed = match (inside('\''), inside('"')) {
        (Some(text), _) => !text.contains('\''),
        (_, Some(text)) => !text.contains(['"', '$', '`', '\\', '!']),
        _ => word.bytes().all(is_plain),
    };
    rest.strip_prefix(" && ").filter(|_| fixed)
}

/// `{ \builtin shopt -u A || \builtin setopt B; } >/dev/null 2>&1 || true && `, or only
/// the `setopt`.
fn options(s: &str) -> Option<&str> {
    fn list<'a>(s: &'a str, end: &str) -> Option<&'a str> {
        let (names, _) = s.split_once(end)?;
        let known = names.split(' ').all(|name| OPTIONS.contains(&name));
        known.then(|| &s[names.len()..])
    }
    if let Some(s) = s.strip_prefix("\\builtin setopt ") {
        return quiet(list(s, " 2>")?);
    }
    let s = list(s.strip_prefix("{ \\builtin shopt -u ")?, " || ")?;
    let s = list(s.strip_prefix(" || \\builtin setopt ")?, "; }")?;
    quiet(s.strip_prefix("; }")?)
}

/// `{ \builtin unalias -- 'A'; \builtin unset -f -- 'A'; } >/dev/null 2>&1 || true && `.
fn removed_names(s: &str) -> Option<&str> {
    let mut s = s.strip_prefix("{ ")?;
    loop {
        s = one_of(s, &["\\builtin unalias -- '", "\\builtin unset -f -- '"])?;
        let (name, _) = s.split_once('\'')?;
        if !parser::is_name(name) {
            return None;
        }
        s = s[name.len()..].strip_prefix("'; ")?;
        if let Some(s) = s.strip_prefix('}') {
            return quiet(s);
        }
    }
}

/// The part that puts Claude Code's own `rm` first in `PATH`, if the program is there.
/// `parse_invocation` knows where that program can be.
fn rm_guard(s: &str) -> Option<&str> {
    let start = "{ { \\builtin test -x ";
    let word = s.strip_prefix(start)?;
    let (rm, _) = path(word)?;
    let dir = rm.strip_suffix("/rm")?;
    let quote = if word.starts_with('\'') { "'" } else { "" };
    let (rm, dir) = (
        format!("{quote}{rm}{quote}"),
        format!("{quote}{dir}{quote}"),
    );
    let probes = [
        format!(r#"PATH="/bin:${{PATH-}}" {rm} -f >/dev/null"#),
        format!("\\builtin test -r {rm}"),
    ];
    let s = s
        .strip_prefix(start)?
        .strip_prefix(&*rm)?
        .strip_prefix(" && ")?;
    let s = one_of(s, &[&probes[0], &probes[1]])?;
    let s = s.strip_prefix(" && \\builtin test -x /bin/sh && \\builtin export PATH=")?;
    let s = s
        .strip_prefix(&*dir)?
        .strip_prefix(r#""${PATH:+:$PATH}""#)?;
    let s = one_of(s, &[" && \\builtin shopt -s checkhash"]).unwrap_or(s);
    s.strip_prefix("; } 2>/dev/null || :; } && ")
}

/// `{ \builtin test -n "${A-}" || \builtin export A=...; } && `.
fn default_value(s: &str) -> Option<&str> {
    let s = s.strip_prefix("{ \\builtin test -n \"${")?;
    let (name, s) = s.split_once("-}\" || \\builtin export ")?;
    if !parser::is_name(name) || !s.strip_prefix(name)?.starts_with('=') {
        return None;
    }
    assignments(s, true)?.strip_prefix("; } && ")
}

/// `export A=... && `, `unset -v A && `, or the lines of `CLAUDE_ENV_FILE` with `: && `
/// after them.
fn variables(s: &str) -> Option<&str> {
    if let Some(s) = one_of(s, &["\\builtin unset -v ", "unset -v "]) {
        return assignments(s, true)?.strip_prefix(" && ");
    }
    let mut s = s;
    let mut lines = false;
    loop {
        if lines {
            s = s.trim_start_matches('\n');
            if let Some(s) = s.strip_prefix(": && ") {
                return Some(s);
            }
        }
        // bash 3.2 splits the value of `$A` after `\builtin export`, not after `export`
        s = match s.strip_prefix("export ") {
            Some(s) => assignments(s, false)?,
            None => assignments(s.strip_prefix("\\builtin export ")?, true)?,
        };
        if !lines {
            if let Some(s) = s.strip_prefix(" && ") {
                return Some(s);
            }
        }
        s = s.strip_prefix('\n')?;
        lines = true;
    }
}

/// Names with or without a value, with one space between them. Returns what follows.
fn assignments(mut s: &str, splits: bool) -> Option<&str> {
    loop {
        let name = &s[..name_len(s)];
        // zsh has many special names in small letters, such as `path` and `histchars`
        let special = SPECIAL.contains(&name)
            || name.starts_with("BASH")
            || name.starts_with("RUSH_")
            || (name.bytes().any(|b| b.is_ascii_lowercase()) && !name.ends_with("_proxy"));
        if !parser::is_name(name) || special {
            return None;
        }
        s = &s[name.len()..];
        if let Some(v) = s.strip_prefix('=') {
            s = value(v, splits)?;
            let set = &v[..v.len() - s.len()];
            if (name == "LANG" || name.starts_with("LC_")) && !is_safe_locale(set) {
                return None;
            }
        }
        match s.strip_prefix(' ') {
            Some(next) if name_len(next) > 0 => s = next,
            _ => return Some(s),
        }
    }
}

/// In some character sets a backslash or a quote is a part of the character before it.
fn is_safe_locale(value: &str) -> bool {
    let name = value.trim_matches(['"', '\'']);
    let utf8 = name.rsplit_once('.').is_some_and(|(_, set)| {
        set.eq_ignore_ascii_case("UTF-8") || set.eq_ignore_ascii_case("UTF8")
    });
    // without a value the variable counts as not set
    matches!(name, "" | "C" | "POSIX") || (utf8 && name.bytes().all(is_plain))
}

fn name_len(s: &str) -> usize {
    s.bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count()
}

/// Reads one value and returns what follows its last byte. The value starts no command.
/// It has no `[`, `` ` `` or `$(` even in quotes: bash and zsh read the value of some
/// variables as arithmetic, where an index can start a command.
fn value(s: &str, splits: bool) -> Option<&str> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut quoted = false;
    // in the other value of `"${NAME-...}"`
    let mut nested = false;
    while let Some(&c) = b.get(i) {
        match c {
            b'[' | b'`' => return None,
            b'"' if !nested => quoted = !quoted,
            b'\'' if !quoted => {
                let inside = s[i + 1..].split_once('\'')?.0;
                if inside.contains(['[', '`']) || inside.contains("$(") {
                    return None;
                }
                i += inside.len() + 1;
            }
            b'\\' if !nested => match b.get(i + 1) {
                Some(b'\n' | b'[' | b'`') | None => return None,
                Some(n) if n.is_ascii() => i += 1,
                Some(_) => return None,
            },
            b'}' if nested => nested = false,
            b'$' => {
                let brace = b.get(i + 1) == Some(&b'{');
                let start = i + 1 + usize::from(brace);
                let name = &s[start..start + name_len(&s[start..])];
                if !parser::is_name(name) || (splits && !quoted) {
                    return None;
                }
                i = start + name.len();
                if !brace {
                    continue;
                }
                if nested {
                    return None;
                }
                let rest = &s[i..];
                if !rest.starts_with('}') {
                    let other = one_of(rest, &[":-", ":+", "-", "+"]).filter(|_| quoted)?;
                    i = s.len() - other.len();
                    nested = true;
                    continue;
                }
            }
            b'"' | b'\'' | b'\\' if nested => return None,
            _ if quoted || is_plain(c) || matches!(c, b':' | b'=' | b'~') => {}
            // the end, if what follows is known
            _ => break,
        }
        i += 1;
    }
    (!quoted && !nested).then(|| &s[i..])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The requests that Claude Code sent, and later forms of it.
    #[test]
    fn requests_of_claude_code_are_known() {
        let read = |name: &str| {
            let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
            let text = std::fs::read_to_string(format!("{dir}/claude_invocations/{name}.inv"));
            // some of the files end with a new line that is not in the request
            text.unwrap().trim_end().to_string()
        };
        for name in [
            "bash-background",
            "bash-heredoc",
            "bash-quotes",
            "prefix-cd",
            "prefix-echo",
            "prefix-heredoc",
            "prefix-one-word",
            "prefix-quotes",
            "v21-bash-versinfo-guard",
            "v21-claude-env-multiline",
            "v21-dot-source-and-quotes",
            "v21-export-preamble",
            "v21-rm-guard-wrapper",
            "v21-snapshotless-unset",
        ] {
            // a name of rush is not known on purpose
            let text = read(name).replace("RUSH_", "MY_");
            let want = parse_invocation(&text).unwrap().command;
            assert_eq!(command(&text, false), Some(want), "{name}: {text}");
        }
        for name in ["v21-reversed-options-and-cd", "hook-compound"] {
            assert_eq!(command(&read(name), false), None, "{name}");
        }
        assert_eq!(command(&read("v21-export-preamble"), false), None);
    }

    #[test]
    fn a_text_that_is_cut_or_changed_does_not_panic() {
        let text = concat!(
            r#"{ \builtin test -n "${A-}" || \builtin export A="é${B:-é}"; } && "#,
            "export A='é' B=\\é C=$é D=${é} E=\"${F-$G}\"\n: && ",
            "eval 'é' < /dev/null && pwd -P >| /é"
        );
        for (at, _) in text.char_indices() {
            assert_eq!(command(&text[..at], false), None);
            assert_eq!(command(&text[at..], false), None, "{}", &text[at..]);
            let _ = is_known(&text[at..]);
            for more in ["é", "\n", "'", "\"", "$", "${", "\\", "`"] {
                let _ = command(&format!("{}{more}{}", &text[..at], &text[at..]), true);
                let _ = value(&format!("{more}{}", &text[at..]), false);
            }
        }
    }
}

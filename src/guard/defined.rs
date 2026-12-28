//! What the snapshot of Claude Code defines (issue 287). Another shell than rush reads the
//! snapshot, so a name in the command can be a function or an alias of it. The guard then
//! judges the definition too, by the rules for a `trap`: only what is written out in it.

use super::{parse_any, text_commands, Guard, List, Verdict, Words};
use crate::ast::Command;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// Where the text of a definition is. Most of a snapshot is never looked at.
enum Definition {
    Function(Range<usize>),
    /// A function that the snapshot has in base64.
    Decoded(String),
    /// The value, with its quotes.
    Alias(Range<usize>),
    /// A function in the text of another one, because the end of that is not known.
    Unknown,
}

#[derive(Default)]
struct Known {
    text: String,
    definitions: HashMap<String, Vec<Definition>>,
    /// The functions whose text is judged, or waits for it.
    seen: HashSet<String>,
    waiting: Vec<String>,
    /// The aliases that are being replaced.
    open: Vec<String>,
    /// An alias was replaced whose judgement depends on the repository.
    pushes: bool,
}

thread_local! {
    static KNOWN: RefCell<Option<Known>> = const { RefCell::new(None) };
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

/// A definition is judged. What a pipe gives a shell there is known only when it runs, and
/// that is no reason to deny it: `nvm` does it for each version.
pub(super) fn inside() -> bool {
    INSIDE.get()
}

/// The judgements in `judge` know the definitions of the snapshot with this text.
pub(crate) fn with_snapshot<T>(text: &str, judge: impl FnOnce() -> T) -> T {
    let known = Known {
        definitions: definitions(text),
        text: text.to_string(),
        ..Known::default()
    };
    let before = KNOWN.replace(Some(known));
    let out = judge();
    KNOWN.set(before);
    out
}

/// The functions of a snapshot that the guard has to look at when a command uses them. The
/// others are allowed wherever they run, with all that they call. The index of the snapshot
/// keeps this, because a function such as `nvm` calls a hundred others.
pub(crate) fn risky_functions(snapshot: &str, names: &str) -> Vec<String> {
    with_snapshot(snapshot, || {
        let mut functions: Vec<(String, Vec<String>)> = Vec::new();
        KNOWN.with_borrow(|known| {
            for (name, all) in known.iter().flat_map(|k| &k.definitions) {
                let function = |d: &Definition| !matches!(d, Definition::Alias(_));
                if all.iter().any(function) {
                    functions.push((name.clone(), Vec::new()));
                }
            }
        });
        let mut risky = HashSet::new();
        for (name, calls) in &mut functions {
            match judge_anywhere(name) {
                Some(found) => *calls = found,
                None => {
                    risky.insert(name.clone());
                }
            }
        }
        // what calls one of them is one too
        loop {
            let before = risky.len();
            for (name, calls) in &functions {
                if calls.iter().any(|c| risky.contains(c)) {
                    risky.insert(name.clone());
                }
            }
            if risky.len() == before {
                break;
            }
        }
        // a line in a string can look like a function
        for name in names.split(' ').filter(|n| !n.is_empty()) {
            if !functions.iter().any(|(function, _)| function == name) {
                risky.insert(name.to_string());
            }
        }
        let mut risky: Vec<String> = risky.into_iter().collect();
        risky.sort();
        risky
    })
}

/// The command has a name that is not known: why a definition that the text names is denied.
pub(crate) fn deny_names(text: &str) -> Option<String> {
    let _judgement = super::work::Judgement::start();
    reset();
    let guard = Guard::first(List::Text(text), false);
    let split = |c: char| !(c.is_alphanumeric() || "_-.!".contains(c));
    let words: HashSet<&str> = text.split(split).collect();
    let mut v = Verdict::Allow;
    for word in words {
        let word = word.trim_start_matches('-');
        if word.contains(char::is_alphanumeric) {
            v = v.join(guard.defined(&[Some(word.to_string())]));
        }
    }
    match v.join(guard.waiting()) {
        Verdict::Deny(why) => Some(why),
        _ => None,
    }
}

/// The functions that the function `name` calls, if its own text is allowed in every
/// directory.
fn judge_anywhere(name: &str) -> Option<Vec<String>> {
    let _judgement = super::work::Judgement::start();
    reset();
    super::FILES.set(false);
    let texts = KNOWN.with_borrow(|known| {
        let known = known.as_ref()?;
        let all = known.definitions.get(name)?;
        // an alias of the same name comes first
        let other = |d: &Definition| match d {
            Definition::Alias(at) => !only_flags(name, &known.text[at.clone()]),
            Definition::Unknown => true,
            _ => false,
        };
        if all.iter().any(other) {
            return None;
        }
        Some(
            all.iter()
                .filter_map(|d| known.function(d))
                .collect::<Vec<_>>(),
        )
    })?;
    // no directory: a removal is allowed only if all its targets are known when it runs
    let list = List::Text("");
    let guard = Guard::first_within(list, Some("/nonexistent".into()));
    for text in texts {
        // this depends on the repository
        if text.contains("push") || is_denied(&guard, &text) || super::work::over() {
            return None;
        }
    }
    // then the judgement can be another one at the next request
    let calls = KNOWN.with_borrow_mut(|known| {
        let known = known.as_mut()?;
        let known_later = known.pushes || super::FILES.get();
        (!known_later).then(|| std::mem::take(&mut known.waiting))
    });
    reset();
    calls
}

/// The alias only adds flags with no effect while the output is not a terminal.
fn only_flags(name: &str, value: &str) -> bool {
    crate::agent::unquote_value(value).is_some_and(|v| crate::agent::soft_alias(name, &v))
}

fn is_denied(guard: &Guard, text: &str) -> bool {
    INSIDE.set(true);
    let judged = guard.definition(text);
    INSIDE.set(false);
    matches!(judged, Verdict::Deny(_) | Verdict::Runtime(_))
}

impl Known {
    fn function(&self, definition: &Definition) -> Option<String> {
        match definition {
            Definition::Function(at) => Some(self.text[at.clone()].to_string()),
            Definition::Decoded(text) => Some(text.clone()),
            Definition::Alias(_) | Definition::Unknown => None,
        }
    }
}

/// A new judgement starts.
pub(super) fn reset() {
    KNOWN.with_borrow_mut(|known| {
        if let Some(known) = known {
            known.seen.clear();
            known.waiting.clear();
            known.open.clear();
            known.pushes = false;
        }
    });
}

fn definitions(text: &str) -> HashMap<String, Vec<Definition>> {
    let mut found: HashMap<String, Vec<Definition>> = HashMap::new();
    let mut add = |name: &str, definition| {
        found.entry(name.to_string()).or_default().push(definition);
    };
    let mut from = 0;
    while from < text.len() {
        let rest = &text[from..];
        let line = rest.split('\n').next().unwrap_or_default();
        let mut end = from + line.len();
        if let Some((name, value)) = line.strip_prefix("alias ").and_then(|r| r.split_once('=')) {
            let name = name.rsplit(' ').next().unwrap_or(name);
            let start = end - value.len();
            // a value can have more than one line
            let lines = text[end..].match_indices('\n').map(|(at, _)| end + at);
            let mut ends = lines.chain([text.len()]);
            end = ends.find(|at| is_closed(&text[start..*at])).unwrap_or(end);
            add(name, Definition::Alias(start..end));
        } else if let Some((name, body)) = encoded_function(line) {
            add(&name, Definition::Decoded(body));
        } else if let Some(name) = function_name(line) {
            if !line.trim_end().ends_with('}') {
                end = function_end(text, from, end);
            }
            add(name, Definition::Function(from..end));
        }
        from = end + 1;
    }
    for line in text.lines() {
        let start = line.strip_suffix(" () {");
        let start = start.or_else(|| {
            line.trim_start()
                .strip_prefix("function ")?
                .strip_suffix(" {")
        });
        let name = start.filter(|n| !n.starts_with(char::is_whitespace));
        if let Some(name) = name.filter(|n| !found.contains_key(*n)) {
            found.insert(name.to_string(), vec![Definition::Unknown]);
        }
    }
    found
}

/// Where the function ends that starts at `from`: behind the first `}` that starts a line. A
/// redirection can follow it, and in a string or a here document it does not count.
fn function_end(text: &str, from: usize, first_line: usize) -> usize {
    // Claude Code writes some functions in an `if`, with spaces in front
    let indented = text[from..].starts_with([' ', '\t']);
    let closed = text[first_line..]
        .match_indices('\n')
        .filter_map(|(at, _)| {
            let start = first_line + at + 1;
            let line = text[start..].split('\n').next().unwrap_or_default();
            let brace = if indented { line.trim_start() } else { line };
            let rest = brace.strip_prefix('}')?;
            (rest.is_empty() || rest.starts_with(' ')).then_some(start + line.len())
        });
    // the next definition often follows the real end
    let before_next = |end: &usize| {
        let next = text.get(end + 1..).unwrap_or_default();
        let next = next.split('\n').next().unwrap_or_default();
        let other = [
            "alias ",
            "eval ",
            "export ",
            "setopt ",
            "unsetopt ",
            "shopt ",
            "#",
        ];
        next.is_empty()
            || function_name(next).is_some()
            || indented && next.trim() == "fi"
            || other.iter().any(|start| next.starts_with(start))
    };
    let defines = |end: usize| {
        let next = text.get(end + 1..).unwrap_or_default();
        !next.is_empty() && !next.starts_with(['\n', '#'])
    };
    let head = text[from..].split('\n').next().unwrap_or_default();
    let brace = match head.trim_start().starts_with("function ") {
        true => head.find('{').unwrap_or(0),
        false => 0,
    };
    // one at a time: the rest of the snapshot is long
    let mut last = None;
    let mut defined = None;
    for end in closed.take(MAX_ENDS) {
        let body = &text[from..end];
        let next = before_next(&end);
        let closes = quotes_close(body);
        let open = closes == Some(false);
        let whole = match closes {
            Some(true) if next && !indented => true,
            Some(false) => false,
            // rush has no `function' keyword
            _ => parse_any(&body[brace..]).is_ok(),
        };
        if whole {
            return end;
        }
        // rush cannot parse each function: then a definition must follow, or it is the last end
        if next && !open {
            last = Some(end);
            if defined.is_none() && defines(end) {
                defined = last;
            }
        }
    }
    defined.or(last).unwrap_or(text.len())
}

/// Whether no quote is open at the end of a function. `None`: only the parser can say.
fn quotes_close(text: &str) -> Option<bool> {
    let mut open = None;
    let mut before = b' ';
    let mut bytes = text.bytes().peekable();
    while let Some(c) = bytes.next() {
        match (open, c) {
            (Some(b'\''), b'\'') => open = None,
            (Some(b'\''), _) => {}
            (_, b'\\') => {
                bytes.next();
            }
            // quotes in these are other quotes
            (Some(_), b'`') => return None,
            (Some(_), b'$') if matches!(bytes.peek(), Some(b'(' | b'{')) => return None,
            (Some(_), b'"') => open = None,
            (Some(_), _) => {}
            (None, b'\'') if before == b'$' => return None,
            (None, b'<') if before == b'<' => return None,
            (None, b'#') if before.is_ascii_whitespace() => return None,
            (None, b'\'' | b'"') => open = Some(c),
            _ => {}
        }
        before = c;
    }
    Some(open.is_none())
}

/// No single quote is open at the end of the value of an alias.
fn is_closed(value: &str) -> bool {
    let mut chars = value.chars();
    let mut before = ' ';
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '\'' => {
                let escapes = before == '$';
                loop {
                    match chars.next() {
                        None => return false,
                        Some('\'') => break,
                        Some('\\') if escapes => {
                            chars.next();
                        }
                        Some(_) => {}
                    }
                }
            }
            _ => {}
        }
        before = c;
    }
    true
}

/// The value of an alias without its quotes.
fn alias_value(value: &str) -> String {
    let parsed = crate::parser::parse_zsh(&format!(": {value}"));
    let word = parsed.ok().and_then(|prog| {
        let [Command::Simple(sc)] = prog.items.first()?.andor.first.cmds.as_slice() else {
            return None;
        };
        super::literal(sc.words.get(1)?)
    });
    word.unwrap_or_else(|| value.to_string())
}

/// A function in a snapshot of bash, with its name: `eval "$(echo '...' | base64 -d)"`.
pub(crate) fn encoded_function(line: &str) -> Option<(String, String)> {
    let (encoded, _) = line.strip_prefix("eval \"$(echo '")?.split_once('\'')?;
    let body = crate::raw::string(crate::tools::base64_decode(encoded.as_bytes())?);
    let name = function_name(body.lines().next()?)?.to_string();
    Some((name, body))
}

/// The name in the first line of a function: `name () {`, `name ()`, `function name {`.
fn function_name(line: &str) -> Option<&str> {
    let line = line.trim_end();
    let inner = line.trim_start();
    let line = if inner.starts_with("function ") {
        inner
    } else {
        line
    };
    let name = match line.strip_prefix("function ") {
        Some(rest) => rest.split([' ', '(', '{']).next()?,
        None => line.split_once("()")?.0.trim_end(),
    };
    let plain =
        !name.is_empty() && !name.contains(|c: char| c.is_whitespace() || "'\"$=".contains(c));
    plain.then_some(name)
}

/// `text` without the here documents whose delimiter has quotes: nothing in them is a name
/// that this shell runs. One without an end stays, and so does one that the shell can read
/// as code.
fn without_quoted_here(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((line, after)) = rest.split_once('\n') {
        out.push_str(line);
        out.push('\n');
        rest = after;
        let Some((_, here)) = line.split_once("<<").filter(|(_, h)| !h.starts_with('<')) else {
            continue;
        };
        let here = here.trim_start_matches('-').trim_start();
        let Some(quote) = here.chars().next().filter(|c| matches!(c, '\'' | '"')) else {
            continue;
        };
        let Some((end, _)) = here[1..].split_once(quote) else {
            continue;
        };
        let mut words = out.split(|c: char| c.is_whitespace() || ";&|(){}\"'`$".contains(c));
        if words.any(|w| matches!(w, "eval" | "source" | ".")) {
            continue;
        }
        let mut from = 0;
        for body in after.split_inclusive('\n') {
            from += body.len();
            if body.trim_start_matches('\t').trim_end_matches('\n') == end {
                rest = &after[from..];
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Says where the denied command is. The innermost place is enough.
fn in_snapshot(why: String, kind: &str, name: &str) -> String {
    if why.ends_with(PLACE) {
        return why;
    }
    format!("{why} (in the {kind} `{name}'{PLACE}")
}

const PLACE: &str = " of the shell snapshot)";

/// An alias can name another one, and so on.
const ALIAS_MAX_DEPTH: usize = 50;

/// How many lines that look like the end of a function are tried.
const MAX_ENDS: usize = 20;

/// Words that run a function or an alias that follows them.
const BEFORE: &[&str] = &[
    "noglob",
    "nocorrect",
    "time",
    "coproc",
    "!",
    "{",
    "-",
    "if",
    "then",
    "elif",
    "else",
    "while",
    "until",
    "do",
];

impl Guard<'_> {
    /// The definition of the name that the words start with. That of a function is judged
    /// at the end ([`Self::waiting`]).
    pub(super) fn defined(&self, words: Words) -> Verdict {
        let any = KNOWN.with_borrow(|k| k.as_ref().is_some_and(|k| !k.definitions.is_empty()));
        if !any {
            return Verdict::Allow;
        }
        let skipped = |w: &&Option<String>| {
            w.as_deref()
                .is_some_and(|w| BEFORE.contains(&w) || super::is_assignment(w))
        };
        let start = words.iter().take_while(skipped).count();
        let Some(Some(name)) = words.get(start) else {
            return Verdict::Allow;
        };
        let open = KNOWN.with_borrow(|k| k.as_ref().map_or(0, |k| k.open.len()));
        if open >= ALIAS_MAX_DEPTH {
            return Verdict::Deny("too many levels of aliases in the shell snapshot".into());
        }
        let unknown = KNOWN.with_borrow(|k| {
            let all = k.as_ref().and_then(|k| k.definitions.get(name));
            all.is_some_and(|all| all.iter().any(|d| matches!(d, Definition::Unknown)))
        });
        if unknown {
            return Verdict::Deny(format!(
                "`{name}' is a function of the shell snapshot whose text rush cannot find, so the guard cannot check it; run the commands in it directly"
            ));
        }
        let alias = KNOWN.with_borrow_mut(|known| {
            let known = known.as_mut()?;
            let definitions = known.definitions.get(name)?;
            let mut alias = None;
            for definition in definitions {
                match definition {
                    Definition::Function(_) | Definition::Decoded(_) => {
                        if known.seen.insert(name.clone()) {
                            known.waiting.push(name.clone());
                        }
                    }
                    Definition::Alias(value) if !known.open.contains(name) => {
                        known.pushes |= known.text[value.clone()].contains("push");
                        alias = Some(alias_value(&known.text[value.clone()]));
                    }
                    Definition::Alias(_) | Definition::Unknown => {}
                }
            }
            if alias.is_some() {
                known.open.push(name.clone());
            }
            alias
        });
        let Some(value) = alias else {
            return Verdict::Allow;
        };
        let plain = |c: char| c.is_ascii_alphanumeric() || " /_.-+@%,:=".contains(c);
        let v = if value.chars().all(plain) {
            // the arguments of the command follow those of the alias
            let mut all: Vec<Option<String>> =
                value.split_whitespace().map(|w| Some(w.into())).collect();
            all.extend(words[start + 1..].iter().cloned());
            self.words(&all, false)
        } else {
            let mut code = value;
            for word in &words[start + 1..] {
                code.push(' ');
                match word {
                    Some(word) => code.push_str(&format!("'{}'", word.replace('\'', r"'\''"))),
                    None => code.push_str("\"$1\""),
                }
            }
            self.later(&code)
        };
        KNOWN.with_borrow_mut(|known| known.as_mut().map(|k| k.open.pop()));
        match v {
            Verdict::Deny(why) => Verdict::Deny(in_snapshot(why, "alias", name)),
            Verdict::Runtime(why) => Verdict::Runtime(in_snapshot(why, "alias", name)),
            v => v,
        }
    }

    /// The functions that the command, or a function of it, names.
    pub(super) fn waiting(&self) -> Verdict {
        let mut v = Verdict::Allow;
        loop {
            let next = KNOWN.with_borrow_mut(|known| {
                let known = known.as_mut()?;
                let name = known.waiting.pop()?;
                let texts = known.definitions.get(&name)?.iter();
                let texts: Vec<String> = texts.filter_map(|d| known.function(d)).collect();
                Some((name, texts))
            });
            let Some((name, texts)) = next else {
                return v;
            };
            for text in texts {
                INSIDE.set(true);
                let judged = self.definition(&text);
                INSIDE.set(false);
                v = v.join(match judged {
                    Verdict::Deny(why) | Verdict::Runtime(why) => {
                        Verdict::Deny(in_snapshot(why, "function", &name))
                    }
                    _ => Verdict::Allow,
                });
            }
        }
    }

    fn definition(&self, text: &str) -> Verdict {
        if !super::work::charge(text.len()) {
            return Verdict::Deny(super::work::TOO_LARGE.into());
        }
        let parsed = parse_any(text);
        let list = parsed.as_ref().map_or(List::Text(text), List::Program);
        let mut inner = Guard::first_within(list, self.cwd.clone());
        inner.trap = true;
        inner.direct = false;
        match &parsed {
            Ok(prog) => inner.whole(prog),
            // where a string or a pattern is a command is not known, so only the names count
            Err(_) => {
                let mut v = Verdict::Allow;
                for command in text_commands(&without_quoted_here(text)) {
                    v = v.join(inner.words(&command.words, false));
                }
                v
            }
        }
    }

    /// The names in a command that rush cannot parse.
    pub(super) fn defined_in_text(&self, text: &str) -> Verdict {
        let mut v = Verdict::Allow;
        let text = without_quoted_here(text);
        for command in text_commands(&text) {
            v = v.join(self.defined(&command.words));
        }
        if text.contains("$'") {
            for command in text_commands(&crate::parser::with_plain_strings(&text)) {
                v = v.join(self.defined(&command.words));
            }
        }
        v.join(self.waiting())
    }
}

#[cfg(test)]
mod tests {
    fn risky_functions(snapshot: &str) -> Vec<String> {
        super::risky_functions(snapshot, "")
    }

    #[test]
    fn a_text_of_any_shell_has_the_control_characters_of_each() {
        for text in [r"$'su\c@x'", r"$'su\C-@x'", r"$'a\cb'; $'su\C-@x'"] {
            let mut found = false;
            let prog = super::parse_any(text).unwrap();
            super::super::any_simple(&prog, &mut |words, _| {
                found |= super::super::literal(&words[0]).is_some_and(|w| w.contains('\0'));
                false
            });
            assert!(found, "{text}");
        }
    }

    #[test]
    fn only_a_function_that_can_be_denied_is_risky() {
        let of = |body: &str| risky_functions(&format!("f () {{\n\t{body}\n}}\n"));
        for body in [
            "command grep \"$@\" || return 2",
            "rm -f \"$1\"",
            // the function can run in each directory
            "rm -f ./x",
            "f",
            "a | sh",
            ". /etc/os-release",
        ] {
            assert!(of(body).is_empty(), "{body}");
        }
        for body in [
            "sudo x",
            "rm -f /tmp/x",
            "git push \"$@\"",
            "if a; then sudo x; fi",
            "source ./x",
            ". /etc/../tmp/x",
            "gh api graphql --input x",
        ] {
            assert_eq!(of(body), ["f"], "{body}");
        }
        let calls = "a () {\n\tb\n}\nb () {\n\tc\n}\nc () {\n\tsudo x\n}\nd () {\n\ttrue\n}\n";
        assert_eq!(risky_functions(calls), ["a", "b", "c"]);
        let alias = "alias -- f='true'\nf () {\n\ttrue\n}\n";
        assert_eq!(risky_functions(alias), ["f"]);
        let inner = "if a; then\n  function f {\n  if b; then\n    c\n  fi\n  sudo x\n}\nfi\n";
        assert_eq!(risky_functions(inner), ["f"]);
        let harmless = inner.replace("sudo", "echo");
        assert!(super::risky_functions(&harmless, " f ").is_empty());
        let flags = "alias -- ls='ls -G'\nls () {\n\ttrue\n}\nf () {\n\tls x\n}\n";
        assert!(risky_functions(flags).is_empty());
        let used = "alias -- p='git push'\nf () {\n\tp x\n}\n";
        assert_eq!(risky_functions(used), ["f"]);
    }

    #[test]
    fn a_function_ends_at_its_own_brace() {
        let last = "\tsudo x\n}\n";
        for body in [
            "\techo $'a\\'\n}\n\n'\n",
            "\tx=\"${y:-\"\n}\n\n\"}\"\n",
            "\tx=\"$(printf \"a\n}\n\nb\")\"\n",
            "\techo '\n}\n# x\n'\n",
            "\tcat <<E\n}\n\nE\n",
        ] {
            let text = format!("f () {{\n{body}{last}");
            assert_eq!(risky_functions(&text), ["f"], "{body}");
        }
        for body in [
            "\techo '\n}\n# x\n'\n",
            "\techo $'a\\'\n}\n\n'\n",
            "\techo `echo '\n}\n\n'`\n",
            "\tcat <<'E'\n}\n\nE\n",
        ] {
            let text = format!("if a; then\n  function f {{\n{body}\tsudo x\n  }}\nfi\n");
            assert_eq!(risky_functions(&text), ["f"], "{body}");
        }
        // what `g` is is not known
        let text = format!("f () {{\n\tcat <<E\n}}\nE\n\techo '\n}}\ng () {{\n'\n{last}");
        assert_eq!(risky_functions(&text), ["f", "g"]);
        // rush cannot parse these
        for body in ["\techo $'a\\'\n}\n\n'\n", "\tcat <<'E'\n}\n\nE\n"] {
            let text = format!("f () {{\n\tx=(\n1\n)\n{body}\tsudo x\n}}\ng () {{\n\ttrue\n}}\n");
            assert_eq!(risky_functions(&text), ["f"], "{body}");
        }
        for next in ["if a; then\n", "[ -n x ] && true\n", "\n", "# x\n", ""] {
            for (start, end) in [("", "}"), ("  ", "  }")] {
                let text = format!(
                    "u () {{\n\ttrue\n}}\n{next}{start}function f {{\n\tsudo x\n{end}\nfi\ng () {{\n\ttrue\n}}\n"
                );
                assert_eq!(risky_functions(&text), ["f"], "{text}");
            }
        }
    }
}

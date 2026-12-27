//! What the snapshot of Claude Code defines (issue 287). Another shell than rush reads the
//! snapshot, so a name in the command can be a function or an alias of it. The guard then
//! judges the definition too, by the rules for a `trap`: only what is written out in it.

use super::{deny_unread, parse_any, text_commands, Guard, List, Unread, Verdict, Words};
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

/// Nothing in the definitions of the function `name` can be denied, wherever it runs. The
/// index of the snapshot keeps this, so that not each call reads the snapshot.
pub(crate) fn is_harmless(name: &str, snapshot: &str) -> bool {
    let Ok(call) = crate::parser::parse(name) else {
        return false;
    };
    with_snapshot(snapshot, || {
        let allowed = super::check(&call) == Verdict::Allow;
        KNOWN.with_borrow(|known| {
            let Some(known) = known else {
                return false;
            };
            // a text without a guarded word, and no other function
            let plain = |d: &Definition| {
                let text = match d {
                    Definition::Function(at) | Definition::Alias(at) => &known.text[at.clone()],
                    Definition::Decoded(text) => text,
                };
                deny_unread(text, Unread::Name).is_none()
            };
            allowed
                && known.seen.len() == 1
                && (known.definitions.get(name)).is_some_and(|all| all.iter().all(plain))
        })
    })
}

/// A new judgement starts.
pub(super) fn reset() {
    KNOWN.with_borrow_mut(|known| {
        if let Some(known) = known {
            known.seen.clear();
            known.waiting.clear();
            known.open.clear();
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
    found
}

/// Where the function ends that starts at `from`: behind the first `}` that starts a line. A
/// redirection can follow it, and in a here document it does not count.
fn function_end(text: &str, from: usize, first_line: usize) -> usize {
    let closed = text[first_line..]
        .match_indices("\n}")
        .filter_map(|(at, _)| {
            let end = first_line + at + 2;
            let rest = text[end..].split('\n').next().unwrap_or_default();
            (rest.is_empty() || rest.starts_with(' ')).then_some(end + rest.len())
        });
    let mut first = None;
    for end in closed.take(MAX_ENDS) {
        let body = &text[from..end];
        if !body.contains("<<") || parse_any(body).is_ok() {
            return end;
        }
        first = first.or(Some(end));
    }
    first.unwrap_or(text.len())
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

/// An alias can name another one, and so on.
const ALIAS_MAX_DEPTH: usize = 50;

/// How many lines can look like the end of a function.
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
                        alias = Some(alias_value(&known.text[value.clone()]));
                    }
                    Definition::Alias(_) => {}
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
        v
    }

    /// The functions that the command, or a function of it, names.
    pub(super) fn waiting(&self) -> Verdict {
        let mut v = Verdict::Allow;
        loop {
            let next = KNOWN.with_borrow_mut(|known| {
                let known = known.as_mut()?;
                let name = known.waiting.pop()?;
                let texts = known.definitions.get(&name)?.iter();
                Some(
                    texts
                        .filter_map(|d| match d {
                            Definition::Function(at) => Some(known.text[at.clone()].to_string()),
                            Definition::Decoded(text) => Some(text.clone()),
                            Definition::Alias(_) => None,
                        })
                        .collect::<Vec<_>>(),
                )
            });
            let Some(texts) = next else {
                return v;
            };
            for text in texts {
                INSIDE.set(true);
                let judged = self.definition(&text);
                INSIDE.set(false);
                v = v.join(match judged {
                    Verdict::Deny(why) | Verdict::Runtime(why) => {
                        Verdict::Deny(format!("{why} (in a function of the shell snapshot)"))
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
        for command in text_commands(&without_quoted_here(text)) {
            v = v.join(self.defined(&command.words));
        }
        v.join(self.waiting())
    }
}

#[cfg(test)]
mod tests {
    use super::is_harmless;

    #[test]
    fn only_a_function_without_guarded_words_is_harmless() {
        let of = |body: &str| is_harmless("grep", &format!("function grep {{\n  {body}\n}}\n"));
        assert!(of("command grep \"$@\" || return 2"));
        assert!(!of("sudo grep \"$@\""));
        assert!(!of("rm -f ./x"));
        assert!(!of("[ -n \"$1\" ] || rm -f \"$1\""));
        let other = "function grep {\n  other\n}\nother () {\n  true\n}\n";
        assert!(!is_harmless("grep", other));
        let alias = "alias -- grep='rm'\nfunction grep {\n  true\n}\n";
        assert!(!is_harmless("grep", alias));
        assert!(!is_harmless("grep", "find () {\n  true\n}\n"));
    }
}

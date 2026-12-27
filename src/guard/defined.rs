//! What the snapshot of Claude Code defines (issue 287). Another shell than rush reads the
//! snapshot, so a name in the command can be a function or an alias of it. The guard then
//! judges the definition too, by the rules for a `trap`: only what is written out in it.

use super::{parse_any, text_commands, Guard, List, Verdict, Words};
use crate::agent::unquote_value;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

enum Definition {
    Function(String),
    Alias(String),
}

#[derive(Default)]
struct Known {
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
        ..Known::default()
    };
    let before = KNOWN.replace(Some(known));
    let out = judge();
    KNOWN.set(before);
    out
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
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some((name, value)) = line.strip_prefix("alias ").and_then(|r| r.split_once('=')) {
            let name = name.rsplit(' ').next().unwrap_or(name);
            let value = unquote_value(value).unwrap_or_else(|| value.to_string());
            add(name, Definition::Alias(value));
        } else if let Some((name, body)) = encoded_function(line) {
            add(&name, Definition::Function(body));
        } else if let Some(name) = function_name(line) {
            let mut body = line.to_string();
            if !line.ends_with('}') {
                for line in lines.by_ref() {
                    body.push('\n');
                    body.push_str(line);
                    if line == "}" {
                        break;
                    }
                }
            }
            add(name, Definition::Function(body));
        }
    }
    found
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

/// An alias can name another one, and so on.
const ALIAS_MAX_DEPTH: usize = 50;

/// Words that run a function or an alias that follows them.
const BEFORE: &[&str] = &["noglob", "nocorrect", "time", "coproc", "!", "{", "-"];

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
                    Definition::Function(_) => {
                        if known.seen.insert(name.clone()) {
                            known.waiting.push(name.clone());
                        }
                    }
                    Definition::Alias(value) if !known.open.contains(name) => {
                        alias = Some(value.clone());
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
            self.later(&value)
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
                            Definition::Function(text) => Some(text.clone()),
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
                for command in text_commands(text) {
                    v = v.join(inner.words(&command.words, false));
                }
                v
            }
        }
    }

    /// The names in a command that rush cannot parse.
    pub(super) fn defined_in_text(&self, text: &str) -> Verdict {
        let mut v = Verdict::Allow;
        for command in text_commands(text) {
            v = v.join(self.defined(&command.words));
        }
        v.join(self.waiting())
    }
}

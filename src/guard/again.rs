//! Text that a shell reads as code once more (issue 287): the index of an array in the
//! arguments of its builtins, in a value and in arithmetic, the value of an array such as
//! `functions`, and the arguments of some builtins. Only what is written in the text is
//! judged. See docs/issues/037-guard-unknown-forms.md.

use super::{
    action_text, base, deny_unread, in_this_shell, is_assignment, literal, work, Guard, Input,
    Unread, Verdict, Words,
};
use crate::ast::*;
use crate::parser;

/// The arrays of zsh whose values are code, or say which program a name starts.
const CODE_ARRAYS: &[&str] = &[
    "functions",
    "dis_functions",
    "aliases",
    "dis_aliases",
    "galiases",
    "dis_galiases",
    "saliases",
    "dis_saliases",
    "commands",
];

/// A shell that starts, or that traces, expands the value of these.
const EXPANDED: &[&str] = &["PS4", "PROMPT4", "ENV", "BASH_ENV"];

/// zsh: the program of a redirection that has none.
const PROGRAMS: &[&str] = &["NULLCMD", "READNULLCMD"];

/// Builtins that take `name=value`.
const DECLARES: &[&str] = &["declare", "typeset", "local", "export", "readonly"];

/// Builtins that only print their arguments, look at them as text, or are judged elsewhere.
const PLAIN: &[&str] = &[
    ":",
    "true",
    "false",
    "echo",
    "cd",
    "chdir",
    "pushd",
    "popd",
    "eval",
    "trap",
    "source",
    ".",
    "emulate",
    "exec",
    "command",
    "builtin",
    "noglob",
    "nocorrect",
    "time",
    "type",
    "which",
    "whence",
    "where",
    "help",
    "bindkey",
    "bind",
];

/// Builtins of bash and of modules of zsh that are not in `zsh::BUILTINS`.
const MORE_BUILTINS: &[&str] = &[
    "compgen",
    "complete",
    "declare",
    "mapfile",
    "pcre_match",
    "private",
    "readarray",
    "sched",
    "stat",
    "strftime",
    "sysopen",
    "sysread",
    "sysseek",
    "syswrite",
    "zcurses",
    "zformat",
    "zparseopts",
    "zpty",
    "zregexparse",
    "zselect",
    "zstat",
    "zstyle",
    "zsocket",
    "ztcp",
    "ztie",
];

fn is_builtin(name: &str) -> bool {
    crate::zsh::BUILTINS.contains(&name) || MORE_BUILTINS.contains(&name)
}

/// Builtins that write a variable from what they read.
const READS: &[&str] = &["read", "sysread", "vared", "getln", "zstyle", "zparseopts"];

/// Both sides are arithmetic, or an index is one.
fn is_arithmetic(op: &str) -> bool {
    matches!(op, "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" | "-v")
}

fn has_substitution(text: &str) -> bool {
    text.contains("$(") || text.contains('`')
}

/// `name` or `name[key]` of one of [`CODE_ARRAYS`].
fn is_code_array(word: &str) -> bool {
    CODE_ARRAYS.contains(&word.split(['[', '+', '=']).next().unwrap_or(word))
}

/// The value in `name[key]=value`.
fn element_value(word: &str) -> Option<&str> {
    let (_, rest) = word.split_once('[')?;
    let end = rest.find("]=").map(|at| at + 2);
    end.or_else(|| rest.find("]+=").map(|at| at + 3))
        .map(|at| &rest[at..])
}

fn has_old_arithmetic(parts: &[Part]) -> bool {
    parts.iter().any(|part| match part {
        Part::Lit(text) => text.contains("$["),
        Part::DQ(inner) => has_old_arithmetic(inner),
        _ => false,
    })
}

/// A zsh global alias of this name replaces a verb of `diskutil` in code that is read
/// later, or its name is not known.
fn may_replace_a_verb(name: &str) -> bool {
    let name = name.trim_matches(['\'', '"']);
    super::is_diskutil_verb(name) || name.contains(['$', '*', '`'])
}

/// The denial of a write of `galiases` with such a name, as a key or as an element.
fn global_alias(array: &str, value: &str) -> Verdict {
    let base = array.split(['[', '+', '=']).next().unwrap_or(array);
    if !matches!(base, "galiases" | "dis_galiases") {
        return Verdict::Allow;
    }
    let replaces = match array.split_once('[') {
        Some((_, key)) => may_replace_a_verb(key.split(']').next().unwrap_or(key)),
        None => value
            .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
            .any(may_replace_a_verb),
    };
    if replaces {
        replaced_verb()
    } else {
        Verdict::Allow
    }
}

fn replaced_verb() -> Verdict {
    Verdict::Deny("a global alias would replace a verb of `diskutil'".into())
}

pub(super) fn text_of(parts: &[Part]) -> String {
    let mut text = String::new();
    action_text(parts, &mut text);
    text
}

impl Guard<'_> {
    /// The assignments in front of a command, or without one.
    pub(super) fn assigned(&self, assigns: &[(String, Word)]) -> Verdict {
        let mut v = Verdict::Allow;
        for (name, value) in assigns {
            v = v.join(self.index(name, false));
            v = v.join(self.value(name, value));
        }
        v
    }

    fn value(&self, name: &str, value: &[Part]) -> Verdict {
        let plain = name.trim_end_matches('+');
        if let v @ Verdict::Deny(_) = global_alias(plain, &text_of(value)) {
            return v;
        }
        if is_code_array(plain) && name.contains('[') {
            return match literal(&value.to_vec()) {
                Some(text) => self.later(&text),
                None => Verdict::Opaque,
            };
        }
        self.text_value(plain, &text_of(value))
    }

    /// The words that a loop gives a variable.
    pub(super) fn looped(&self, name: &str, words: &[Word]) -> Verdict {
        let judged = words.iter().map(|w| self.text_value(name, &text_of(w)));
        judged.fold(Verdict::Allow, Verdict::join)
    }

    pub(super) fn arithmetic(&self, parts: &[Part]) -> Verdict {
        let text = text_of(parts);
        let mut v = self.index(&text, false);
        if !self.trap && text.contains('[') && text.contains('*') {
            // `a[$k]`: the value of `k` is a part of the index
            let word = vec![Part::DQ(parts.to_vec())];
            for reading in self.values.readings(&[word], 0).0 {
                for text in reading.iter().flatten() {
                    v = v.join(self.index(text, false));
                }
            }
        }
        v
    }

    pub(super) fn compared(&self, left: &[Part], op: &str, right: &[Part]) -> Verdict {
        if !is_arithmetic(op) {
            return Verdict::Allow;
        }
        self.arithmetic(left).join(self.arithmetic(right))
    }

    /// The words of a simple command.
    pub(super) fn again(&self, source: &[Word], words: Words) -> Verdict {
        let mut v = Verdict::Allow;
        // `$[ 1 + 1 ]` is arithmetic too, and rush takes it for words
        if let Some(at) = source.iter().position(|w| has_old_arithmetic(w)) {
            let texts: Vec<String> = source[at..].iter().map(|w| text_of(w)).collect();
            v = self.index(&texts.join(" "), true);
        }
        // most programs: no more work than this
        let Some(Some(first)) = words.first() else {
            return v;
        };
        let mut start = words.len() - in_this_shell(words).len();
        while matches!(words.get(start), Some(Some(w)) if is_assignment(w)) {
            start += 1;
        }
        let Some(Some(name)) = words.get(start) else {
            return v;
        };
        // zsh: `a['x']=1` is an assignment, and rush takes it for a name
        if name.contains('[') && name != "[" {
            v = v.join(self.index(name, false));
            v = v.join(global_alias(name, ""));
            if is_code_array(name) {
                v = v.join(match element_value(&text_of(&source[start])) {
                    Some(text) => self.later(text),
                    None => Verdict::Allow,
                });
            }
        } else if is_code_array(name) && source[start].len() > 1 {
            return v.join(Verdict::Opaque);
        }
        let env = [first, name].iter().any(|w| base(w) == "env");
        if PLAIN.contains(&name.as_str()) && !env {
            return v;
        }
        if !env && !is_builtin(name) {
            return v;
        }
        let args = &source[start + 1..];
        let texts: Vec<String> = args.iter().map(|w| text_of(w)).collect();
        v = v.join(self.arguments(name, &texts, env));
        if !self.trap && words[start..].contains(&None) {
            for reading in self.values.readings(&source[start..], 0).0 {
                let texts: Vec<String> = reading
                    .into_iter()
                    .skip(1)
                    .map(|w| w.unwrap_or_else(|| "*".into()))
                    .collect();
                v = v.join(self.arguments(name, &texts, env));
            }
        }
        v
    }

    /// The arguments of a builtin, or of `env`. A `*` stands for what is not known.
    fn arguments(&self, name: &str, args: &[String], env: bool) -> Verdict {
        let mut v = Verdict::Allow;
        let after = |letter: char| option_values(args, letter);
        if env {
            for (name, value) in args.iter().filter_map(|a| a.split_once('=')) {
                v = v.join(self.text_value(name, value));
            }
            return v;
        }
        match name {
            "print" | "printf" => {
                let mut format = (name == "printf").then_some(0);
                for target in after('v') {
                    v = v.join(self.index(target, false));
                    if EXPANDED.contains(&target) {
                        v = v.join(self.expanded(&args.join(" ")));
                    }
                    if is_code_array(target) && target.contains('[') {
                        let value = args.iter().filter(|a| *a != target && !a.starts_with('-'));
                        v = v.join(self.code(value));
                    }
                    format = format.map(|_| if args[0] == "-v" { 2 } else { 1 });
                }
                if name == "print" {
                    let options = args.iter().take_while(|a| *a != "--").enumerate();
                    for (k, arg) in options.filter(|(_, a)| a.starts_with('-')) {
                        // `-f FORMAT` or `-fFORMAT`
                        let format = match arg.split_once('f') {
                            Some((_, "")) => args.get(k + 1).map(String::as_str),
                            Some((_, format)) => Some(format),
                            None => None,
                        };
                        if format.is_some_and(takes_numbers) {
                            for arg in args
                                .iter()
                                .skip(k + 1)
                                .filter(|a| Some(a.as_str()) != format)
                            {
                                v = v.join(self.index(arg, false));
                            }
                        }
                    }
                }
                if let Some(at) = format.filter(|at| args.get(*at).is_some_and(|a| a == "--")) {
                    format = Some(at + 1);
                }
                let numbers = |at: &usize| args.get(*at).is_some_and(|f| takes_numbers(f));
                if let Some(at) = format.filter(numbers) {
                    for arg in &args[at + 1..] {
                        v = v.join(self.index(arg, false));
                    }
                }
                let prompt = |a: &String| a.starts_with('-') && a.contains('P');
                if name == "print" && args.iter().take_while(|a| a.starts_with('-')).any(prompt) {
                    v = v.join(self.expanded(&args.join(" ")));
                }
                return v;
            }
            "[" | "test" if !args.iter().any(|a| is_arithmetic(a)) => return v,
            "alias" => {
                // a file that is read can have one that the command never uses
                let in_file = match &self.sources {
                    Some(sources) => !sources.open.is_empty(),
                    None => self.depth == 0,
                };
                let global = args.iter().any(|a| a.starts_with('-') && a.contains('g'));
                for (name, code) in args.iter().filter_map(|a| a.split_once('=')) {
                    if global && may_replace_a_verb(name) {
                        v = v.join(replaced_verb());
                    }
                    if !in_file {
                        v = v.join(self.later(code));
                    }
                }
                return v;
            }
            "hash" => {
                let named = args.iter().filter_map(|a| Some(a.split_once('=')?.1));
                for program in named.chain(after('p')) {
                    v = v.join(self.later(program));
                }
                return v;
            }
            "zstyle" => {
                let evaluates = args
                    .first()
                    .is_some_and(|a| a.starts_with('-') && a.contains('e'));
                if evaluates {
                    v = self.later(&args.get(3..).unwrap_or_default().join(" "));
                }
            }
            "zpty" => {
                let options = args.iter().take_while(|a| a.starts_with('-'));
                let other = |a: &String| a.contains(['w', 'r', 't', 'd', 'L']);
                if !options.clone().any(other) {
                    let code = args.get(options.count() + 1..).unwrap_or_default();
                    v = self.later(&code.join(" "));
                }
            }
            "zregexparse" => {
                for arg in args {
                    let action = arg.strip_prefix('{').and_then(|a| a.strip_suffix('}'));
                    if let Some(code) = action.or_else(|| arg.strip_prefix('-')) {
                        v = v.join(self.later(code));
                    }
                }
            }
            "sched" => v = self.later(&args.get(1..).unwrap_or_default().join(" ")),
            "compgen" | "complete" | "mapfile" | "readarray" => {
                for code in after('C') {
                    v = v.join(self.later(code));
                }
                for words in after('W') {
                    v = v.join(self.expanded(words));
                }
            }
            _ => {}
        }
        let flag = |letters: &[char]| {
            args.iter()
                .any(|a| a.starts_with('-') && a.contains(letters))
        };
        let array = DECLARES.contains(&name) && (name != "export" || flag(&['a', 'A']));
        for arg in args {
            // in `name=value`, only the value can have an index
            if !is_assignment(arg) {
                v = v.join(self.index(arg, false));
            }
            if let Some((name, value)) = arg.split_once('=') {
                v = v.join(self.text_value(name, value));
                // bash reads the elements again
                if array && value.starts_with('(') {
                    v = v.join(self.expanded(value));
                }
            }
        }
        if matches!(name, "read" | "mapfile" | "readarray" | "sysread") {
            let input = self.input.borrow().clone();
            if let Input::Here(here) = input {
                v = v.join(self.index(&here.text, true));
                if args.iter().any(|a| EXPANDED.contains(&a.as_str())) {
                    v = v.join(self.expanded(&here.text));
                }
            }
        }
        let list = match name {
            "set" => flag(&['A']) || args.iter().any(|a| a.starts_with('+') && a.contains('A')),
            "read" => flag(&['A']),
            "zformat" | "zparseopts" => true,
            _ => false,
        };
        v.join(self.code_arrays(name, args, list))
    }

    pub(super) fn text_value(&self, name: &str, value: &str) -> Verdict {
        let v = if EXPANDED.contains(&name) {
            self.expanded(value)
        } else if PROGRAMS.contains(&name) {
            self.later(value)
        } else {
            Verdict::Allow
        };
        v.join(self.index(value, true))
    }

    /// Texts that become code. A `*` stands for what is not known.
    fn code<'t>(&self, texts: impl Iterator<Item = &'t String>) -> Verdict {
        texts.fold(Verdict::Allow, |v, text| {
            let known = match text.contains('*') {
                true => Verdict::Opaque,
                false => Verdict::Allow,
            };
            v.join(self.later(text)).join(known)
        })
    }

    /// A builtin that writes one of [`CODE_ARRAYS`]: the value is in its other arguments
    /// or in its input. The name alone is a plain variable for most of them. `list`: here
    /// it is the array.
    fn code_arrays(&self, name: &str, args: &[String], list: bool) -> Verdict {
        let mut v = Verdict::Allow;
        for (k, arg) in args.iter().enumerate().filter(|(_, a)| is_code_array(a)) {
            if let Some(value) = element_value(arg) {
                v = v.join(self.code(std::iter::once(&value.to_string())));
                continue;
            }
            let all = arg.split_once("=(").map(|(_, first)| first.to_string());
            if all.is_none() && !arg.contains('[') && !list {
                continue;
            }
            if READS.contains(&name) {
                let here = matches!(&*self.input.borrow(), Input::Here(here) if !here.more);
                let here = here && matches!(name, "read" | "sysread");
                let other = |a: &String| a.starts_with('-') && a.contains(['p', 'u', 'z']);
                if !self.trap && (!here || args.iter().any(other)) {
                    let array = arg.split('[').next().unwrap_or(arg);
                    return Verdict::Deny(format!(
                        "`{name}' writes `{array}' from an input that the guard cannot see; write the definition in the command"
                    ));
                }
            }
            let others = args.iter().enumerate();
            let others = others.filter(|(n, a)| *n != k && !a.starts_with('-'));
            v = v.join(self.code(others.map(|(_, a)| a).chain(&all)));
            let input = self.input.borrow().clone();
            if let Input::Here(here) = input {
                v = v.join(self.code(std::iter::once(&here.text.to_string())));
            }
        }
        v
    }

    /// The commands in the index of an array. `value`: the text is the value of a
    /// variable, so an index has a name before it.
    fn index(&self, text: &str, value: bool) -> Verdict {
        let mut v = Verdict::Allow;
        if !text.contains('[') || !has_substitution(text) {
            return v;
        }
        for (at, _) in text.match_indices('[') {
            let name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '*');
            if value && !text[..at].ends_with(name) {
                continue;
            }
            let rest = &text[at + 1..];
            let (closes, seen) = closes_first(rest);
            if !work::charge(if closes { seen } else { rest.len() }) {
                return Verdict::Deny(work::TOO_LARGE.into());
            }
            if closes {
                continue;
            }
            v = v.join(self.of_string(rest, |parts| {
                let mut v = Verdict::Allow;
                let mut brackets = Brackets::default();
                // the parts have lost some backslashes, so then the end is not sure
                let sure = !rest.contains(['\\', '"']);
                for part in parts {
                    match part {
                        Part::Lit(t) | Part::Quoted(t) => {
                            if sure && t.bytes().any(|c| brackets.closes(c)) {
                                return v;
                            }
                        }
                        part => v = v.join(self.word(std::slice::from_ref(part))),
                    }
                }
                v
            }));
        }
        v
    }

    /// The commands in a text that is expanded as in double quotes.
    fn expanded(&self, text: &str) -> Verdict {
        if !has_substitution(text) {
            return Verdict::Allow;
        }
        if !work::charge(text.len()) {
            return Verdict::Deny(work::TOO_LARGE.into());
        }
        self.of_string(text, |parts| self.word(parts))
    }

    fn of_string(&self, text: &str, judge: impl Fn(&[Part]) -> Verdict) -> Verdict {
        let parsed = parser::parse_dq_text(text);
        let parts = match parsed.as_deref() {
            Ok([Part::DQ(parts)]) => parts,
            Ok(parts) => parts,
            Err(e) => {
                return deny_unread(text, Unread::Syntax(&e.msg))
                    .map_or(Verdict::Allow, Verdict::Deny)
            }
        };
        match judge(parts) {
            Verdict::Runtime(what) => Verdict::Deny(format!(
                "{what} (in a text that the shell reads again; the guard cannot check it when it runs)"
            )),
            Verdict::Opaque => {
                deny_unread(text, Unread::Name).map_or(Verdict::Allow, Verdict::Deny)
            }
            v => v,
        }
    }
}

/// A format of `printf` that has a number, which is arithmetic. `*` alone: it is not known.
fn takes_numbers(format: &str) -> bool {
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' || chars.next_if_eq(&'%').is_some() {
            continue;
        }
        let sizes = |c: &char| c.is_ascii_digit() || "+- #.$'".contains(*c);
        while chars.next_if(sizes).is_some() {}
        // the length of a number; `%q` alone is a text
        while chars.next_if(|c| "hlLjztq".contains(*c)).is_some() {}
        if chars.next_if(|c| "*diouxXeEfFgGaA".contains(*c)).is_some() {
            return true;
        }
    }
    format == "*"
}

/// The index ends before there is anything in it that is expanded. And how much of the text
/// that took.
fn closes_first(rest: &str) -> (bool, usize) {
    let mut brackets = Brackets::default();
    let mut before = b' ';
    for (at, c) in rest.bytes().enumerate() {
        match c {
            b'`' => return (false, at),
            b'(' | b'{' if before == b'$' => return (false, at),
            c if brackets.closes(c) => return (true, at),
            _ => {}
        }
        before = c;
    }
    (true, rest.len())
}

/// Finds the end of an index. A `]` with a backslash or in double quotes does not end it. A
/// `[` counts there too, so that the end is never too early.
#[derive(Default)]
struct Brackets {
    depth: u32,
    escaped: bool,
    quoted: bool,
}

impl Brackets {
    /// `c` ends the index.
    fn closes(&mut self, c: u8) -> bool {
        let escaped = std::mem::take(&mut self.escaped);
        match c {
            b'[' => self.depth += 1,
            _ if escaped => {}
            b'\\' => self.escaped = true,
            b'"' => self.quoted = !self.quoted,
            _ if self.quoted => {}
            b']' if self.depth == 0 => return true,
            b']' => self.depth -= 1,
            _ => {}
        }
        false
    }
}

/// The values of an option of one letter: the next argument, or the rest of its own.
fn option_values(args: &[String], letter: char) -> impl Iterator<Item = &str> {
    args.iter().enumerate().filter_map(move |(k, arg)| {
        let letters = arg.strip_prefix('-').filter(|l| !l.starts_with('-'))?;
        let (_, rest) = letters.split_once(letter)?;
        match rest {
            "" => args.get(k + 1).map(String::as_str),
            rest => Some(rest),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{closes_first, takes_numbers};

    #[test]
    fn a_format_with_a_number_is_found() {
        for format in ["%d", "%5.2f", "%ld", "%qd", "%q%lld", "%-*s", "%%%x", "*"] {
            assert!(takes_numbers(format), "{format}");
        }
        for format in ["%s", "%-10s d", "%q d", "%q\\n", "%%d", "* %b", "d"] {
            assert!(!takes_numbers(format), "{format}");
        }
    }

    #[test]
    fn an_index_ends_at_its_own_bracket() {
        for rest in ["1] $(x)", "a[1]] $(x)", "\"]\"] $(x)", "\\]] $(x)", "1"] {
            assert!(closes_first(rest).0, "{rest}");
        }
        for rest in [
            "$(x)]",
            "\\]$(x)]",
            "\"]\"$(x)]",
            "a[1]`x`]",
            "${x}]",
            "\\[]$(x)]",
        ] {
            assert!(!closes_first(rest).0, "{rest}");
        }
    }
}

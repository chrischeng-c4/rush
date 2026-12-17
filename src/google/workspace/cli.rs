//! The part of `clap` 4.6 that gws 0.22.5 shows its users: how arguments are
//! read, what `--help` prints and how a wrong command line is described. The
//! builder names match, so command definitions read like the original's.
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write;

type Text = Cow<'static, str>;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ArgAction {
    Set,
    SetTrue,
    Append,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Number {
    U32,
    U64,
}

#[derive(Clone)]
pub(super) struct Arg {
    id: Text,
    long: Option<Text>,
    short: Option<char>,
    alias: Option<Text>,
    help: Text,
    value_name: Option<Text>,
    action: ArgAction,
    required: bool,
    default: Option<Text>,
    values: &'static [&'static str],
    number: Option<Number>,
    global: bool,
    conflicts: &'static [&'static str],
    order: usize,
}

impl Arg {
    pub(super) fn new(id: impl Into<Text>) -> Arg {
        Arg {
            id: id.into(),
            long: None,
            short: None,
            alias: None,
            help: Cow::Borrowed(""),
            value_name: None,
            action: ArgAction::Set,
            required: false,
            default: None,
            values: &[],
            number: None,
            global: false,
            conflicts: &[],
            order: 0,
        }
    }
    pub(super) fn long(mut self, long: impl Into<Text>) -> Arg {
        self.long = Some(long.into());
        self
    }
    pub(super) fn short(mut self, short: char) -> Arg {
        self.short = Some(short);
        self
    }
    pub(super) fn alias(mut self, alias: impl Into<Text>) -> Arg {
        self.alias = Some(alias.into());
        self
    }
    pub(super) fn help(mut self, help: impl Into<Text>) -> Arg {
        self.help = help.into();
        self
    }
    pub(super) fn value_name(mut self, name: impl Into<Text>) -> Arg {
        self.value_name = Some(name.into());
        self
    }
    pub(super) fn action(mut self, action: ArgAction) -> Arg {
        self.action = action;
        self
    }
    pub(super) fn required(mut self, required: bool) -> Arg {
        self.required = required;
        self
    }
    /// Positional arguments are those with no flag; the index is implicit.
    pub(super) fn index(self, _: usize) -> Arg {
        self
    }
    pub(super) fn default_value(mut self, value: impl Into<Text>) -> Arg {
        self.default = Some(value.into());
        self
    }
    pub(super) fn value_parser<const N: usize>(mut self, values: [&'static str; N]) -> Arg {
        self.values = match values[..] {
            ["text", "json"] => &["text", "json"],
            ["jailbreak"] => &["jailbreak"],
            _ => &["full", "metadata", "minimal", "raw"],
        };
        self
    }
    pub(super) fn number(mut self, number: Number) -> Arg {
        self.number = Some(number);
        self
    }
    pub(super) fn global(mut self, global: bool) -> Arg {
        self.global = global;
        self
    }
    pub(super) fn conflicts_with_all(mut self, ids: &'static [&'static str]) -> Arg {
        self.conflicts = ids;
        self
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }
    pub(super) fn long_name(&self) -> Option<&str> {
        self.long.as_deref()
    }
    pub(super) fn value_label(&self) -> Option<&str> {
        self.value_name.as_deref()
    }
    pub(super) fn is_required(&self) -> bool {
        self.required
    }
    pub(super) fn default_text(&self) -> Option<&str> {
        self.default.as_deref()
    }
    pub(super) fn help_text(&self) -> &str {
        &self.help
    }

    fn positional(&self) -> bool {
        self.long.is_none() && self.short.is_none()
    }

    fn takes_value(&self) -> bool {
        self.action != ArgAction::SetTrue
    }

    fn placeholder(&self) -> &str {
        self.value_name.as_deref().unwrap_or(&self.id)
    }

    /// The argument as usage lines and errors name it.
    fn shown(&self) -> String {
        if self.positional() {
            return format!("<{}>", self.placeholder());
        }
        let flag = match (&self.long, self.short) {
            (Some(long), _) => format!("--{long}"),
            (None, short) => format!("-{}", short.unwrap_or('?')),
        };
        if self.takes_value() {
            format!("{flag} <{}>", self.placeholder())
        } else {
            flag
        }
    }

    fn sort_key(&self) -> (usize, String) {
        let name = match self.short {
            Some(c) => format!(
                "{}{}",
                c.to_ascii_lowercase(),
                if c.is_lowercase() { '0' } else { '1' }
            ),
            None => self.long.as_deref().unwrap_or_default().to_string(),
        };
        (self.order, name)
    }
}

#[derive(Clone)]
pub(super) struct Command {
    pub(super) name: Text,
    about: Text,
    after_help: Text,
    args: Vec<Arg>,
    pub(super) subs: Vec<Command>,
    subcommand_required: bool,
    help_if_empty: bool,
    /// `auth setup` hands its words to a parser of its own.
    raw: bool,
}

const HELP_ABOUT: &str = "Print this message or the help of the given subcommand(s)";

pub(super) enum Error {
    /// `--help` or `help`: standard output, status 0.
    Help(String),
    /// Anything else: gws reports the whole text as a validation error.
    Usage(String),
}

#[derive(Default, Debug)]
pub(super) struct Matches {
    /// The subcommands taken, from the root.
    pub(super) path: Vec<String>,
    values: BTreeMap<String, Vec<String>>,
    /// The words left to `auth setup`.
    pub(super) rest: Vec<String>,
}

impl Matches {
    pub(super) fn get(&self, id: &str) -> Option<&str> {
        self.values.get(id)?.last().map(String::as_str)
    }
    pub(super) fn flag(&self, id: &str) -> bool {
        self.values.contains_key(id)
    }
    pub(super) fn set(&mut self, id: &str, value: String) {
        self.values.insert(id.to_string(), vec![value]);
    }
}

impl Command {
    pub(super) fn new(name: impl Into<Text>) -> Command {
        Command {
            name: name.into(),
            about: Cow::Borrowed(""),
            after_help: Cow::Borrowed(""),
            args: Vec::new(),
            subs: Vec::new(),
            subcommand_required: false,
            help_if_empty: false,
            raw: false,
        }
    }
    pub(super) fn about(mut self, about: impl Into<Text>) -> Command {
        self.about = about.into();
        self
    }
    pub(super) fn after_help(mut self, text: impl Into<Text>) -> Command {
        self.after_help = text.into();
        self
    }
    pub(super) fn arg(mut self, mut arg: Arg) -> Command {
        arg.order = self.args.iter().filter(|a| !a.positional()).count();
        self.args.push(arg);
        self
    }
    pub(super) fn subcommand(mut self, sub: Command) -> Command {
        self.subs.push(sub);
        self
    }
    pub(super) fn about_text(&self) -> &str {
        &self.about
    }
    pub(super) fn after_help_text(&self) -> &str {
        &self.after_help
    }
    pub(super) fn arguments(&self) -> &[Arg] {
        &self.args
    }
    /// A resource or service: a subcommand must follow, and nothing at all
    /// shows its help.
    pub(super) fn group(mut self) -> Command {
        self.subcommand_required = true;
        self.help_if_empty = true;
        self
    }
    pub(super) fn raw(mut self) -> Command {
        self.raw = true;
        self
    }
}

/// One command on the path, with the global options it inherits.
struct Level<'a> {
    command: &'a Command,
    args: Vec<&'a Arg>,
    bin: String,
}

impl<'a> Level<'a> {
    fn root(command: &'a Command) -> Level<'a> {
        Level {
            command,
            args: command.args.iter().collect(),
            bin: command.name.to_string(),
        }
    }

    fn child(&self, command: &'a Command) -> Level<'a> {
        let mut args: Vec<&Arg> = command.args.iter().collect();
        for arg in &self.args {
            if arg.global && !args.iter().any(|a| a.id == arg.id) {
                args.push(arg);
            }
        }
        Level {
            command,
            args,
            bin: format!("{} {}", self.bin, command.name),
        }
    }

    fn options(&self) -> Vec<&'a Arg> {
        let mut out: Vec<&Arg> = self
            .args
            .iter()
            .copied()
            .filter(|a| !a.positional())
            .collect();
        out.sort_by_key(|a| a.sort_key());
        out
    }

    fn positionals(&self) -> impl Iterator<Item = &'a Arg> + '_ {
        self.args.iter().copied().filter(|a| a.positional())
    }

    fn usage(&self) -> String {
        let mut out = self.bin.clone();
        if self.args.iter().any(|a| !a.positional() && !a.required) {
            out.push_str(" [OPTIONS]");
        }
        for arg in self.args.iter().filter(|a| a.required && !a.positional()) {
            let _ = write!(out, " {}", arg.shown());
        }
        for arg in self.positionals() {
            if arg.required {
                let _ = write!(out, " {}", arg.shown());
            } else {
                let _ = write!(out, " [{}]", arg.placeholder());
            }
        }
        if !self.command.subs.is_empty() {
            out.push_str(if self.command.subcommand_required {
                " <COMMAND>"
            } else {
                " [COMMAND]"
            });
        }
        out
    }

    /// The usage which names what was given, as some errors show it.
    fn usage_with(&self, used: &[&str]) -> String {
        let mut out = self.bin.clone();
        let wanted = |a: &&&Arg| a.required || used.contains(&&*a.id);
        for arg in self.args.iter().filter(wanted).filter(|a| !a.positional()) {
            let _ = write!(out, " {}", arg.shown());
        }
        for arg in self.args.iter().filter(wanted).filter(|a| a.positional()) {
            let _ = write!(out, " {}", arg.shown());
        }
        if self.command.subcommand_required {
            out.push_str(" <COMMAND>");
        }
        out
    }

    fn help(&self) -> String {
        let command = self.command;
        if command.raw {
            let about = &command.about;
            return format!(
                "{about}\n\nUsage: {} [ARGS]...\n\nArguments:\n  [ARGS]...\n",
                self.bin
            );
        }
        let mut out = String::new();
        if !command.about.is_empty() {
            let _ = write!(out, "{}\n\n", command.about);
        }
        let _ = writeln!(out, "Usage: {}", self.usage());
        if !command.subs.is_empty() {
            let mut rows: Vec<(String, String)> = command
                .subs
                .iter()
                .map(|s| (s.name.to_string(), s.about.to_string()))
                .collect();
            rows.push(("help".into(), HELP_ABOUT.into()));
            section(&mut out, "Commands", &rows);
        }
        let positionals: Vec<(String, String)> = self
            .positionals()
            .map(|a| (a.shown(), describe(a)))
            .collect();
        if !positionals.is_empty() {
            section(&mut out, "Arguments", &positionals);
        }
        let mut rows: Vec<(String, String)> = self
            .options()
            .into_iter()
            .map(|a| {
                let short = a.short.map_or("    ".to_string(), |c| format!("-{c}, "));
                (format!("{short}{}", a.shown()), describe(a))
            })
            .collect();
        rows.push(("-h, --help".into(), "Print help".into()));
        section(&mut out, "Options", &rows);
        if !command.after_help.is_empty() {
            let _ = writeln!(out, "\n{}", command.after_help);
        }
        out
    }
}

fn describe(arg: &Arg) -> String {
    let mut out = arg.help.to_string();
    let mut add = |note: String| {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&note);
    };
    if let Some(value) = &arg.default {
        add(format!("[default: {value}]"));
    }
    if !arg.values.is_empty() {
        add(format!("[possible values: {}]", arg.values.join(", ")));
    }
    out
}

fn section(out: &mut String, title: &str, rows: &[(String, String)]) {
    let width = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0);
    let _ = writeln!(out, "\n{title}:");
    for (name, text) in rows {
        // clap pads a name even when nothing follows it.
        let indent = format!("\n{}", " ".repeat(width + 4));
        let _ = writeln!(out, "  {name:<width$}  {}", text.replace('\n', &indent));
    }
}

/// The help of `help` itself, below `parent`.
fn help_of_help(parent: &str) -> String {
    format!("{HELP_ABOUT}\n\nUsage: {parent} help [COMMAND]...\n\nArguments:\n  [COMMAND]...  Print help for the subcommand(s)\n")
}

fn usage_error(message: String, usage: Option<String>) -> Error {
    let mut out = format!("error: {message}");
    if let Some(usage) = usage {
        let _ = write!(out, "\n\nUsage: {usage}");
    }
    out.push_str("\n\nFor more information, try '--help'.\n");
    Error::Usage(out)
}

/// strsim's Jaro similarity, which clap ranks suggestions by.
fn jaro(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let range = (a.len().max(b.len()) / 2).saturating_sub(1);
    let mut taken = vec![false; b.len()];
    let mut matched = Vec::new();
    for (i, &c) in a.iter().enumerate() {
        let low = i.saturating_sub(range);
        let high = (i + range + 1).min(b.len());
        if let Some(j) = (low..high).find(|&j| !taken[j] && b[j] == c) {
            taken[j] = true;
            matched.push(c);
        }
    }
    let others = b.iter().zip(&taken).filter(|(_, &t)| t).map(|(c, _)| c);
    let swaps = matched.iter().zip(others).filter(|(x, y)| x != y).count() / 2;
    let found = matched.len() as f64;
    if found == 0.0 {
        return 0.0;
    }
    (found / a.len() as f64 + found / b.len() as f64 + (found - swaps as f64) / found) / 3.0
}

/// The candidates close to `word`, the closest last.
fn similar<'a>(word: &str, candidates: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut found: Vec<(f64, &str)> = Vec::new();
    for candidate in candidates {
        let score = jaro(word, candidate);
        if score > 0.7 {
            let at = found.partition_point(|(s, _)| *s < score);
            found.insert(at, (score, candidate));
        }
    }
    found.into_iter().map(|(_, name)| name).collect()
}

fn longs<'a>(args: &'a [&'a Arg]) -> impl Iterator<Item = &'a str> {
    args.iter()
        .filter_map(|a| a.long.as_deref())
        .chain(std::iter::once("help"))
}

struct Parsing<'a> {
    levels: Vec<Level<'a>>,
    matches: Matches,
    /// Arguments given at the current level.
    present: Vec<&'a Arg>,
    positionals: usize,
}

impl<'a> Parsing<'a> {
    fn level(&self) -> &Level<'a> {
        &self.levels[self.levels.len() - 1]
    }

    fn present_ids(&self) -> Vec<&str> {
        self.present.iter().map(|a| &*a.id).collect()
    }

    fn missing_value(arg: &Arg) -> Error {
        let mut message = format!(
            "a value is required for '{}' but none was supplied",
            arg.shown()
        );
        if !arg.values.is_empty() {
            let _ = write!(message, "\n  [possible values: {}]", arg.values.join(", "));
        }
        usage_error(message, None)
    }

    fn check(arg: &Arg, value: &str) -> Result<(), Error> {
        let invalid = |why: String| {
            usage_error(
                format!("invalid value '{value}' for '{}': {why}", arg.shown()),
                None,
            )
        };
        if !arg.values.is_empty() && !arg.values.contains(&value) {
            if value.is_empty() {
                return Err(Self::missing_value(arg));
            }
            let message = format!(
                "invalid value '{value}' for '{}'\n  [possible values: {}]",
                arg.shown(),
                arg.values.join(", ")
            );
            return Err(usage_error(message, None));
        }
        match arg.number {
            Some(Number::U32) => {
                let n: i64 = value.parse().map_err(|e| invalid(format!("{e}")))?;
                if u32::try_from(n).is_err() {
                    return Err(invalid(format!("{n} is not in 0..={}", u32::MAX)));
                }
            }
            Some(Number::U64) => {
                value.parse::<u64>().map_err(|e| invalid(format!("{e}")))?;
            }
            None => {}
        }
        Ok(())
    }

    fn store(&mut self, arg: &'a Arg, value: Option<&str>) -> Result<(), Error> {
        if let Some(value) = value {
            Self::check(arg, value)?;
        }
        if self.present.iter().any(|a| a.id == arg.id) && arg.action != ArgAction::Append {
            let message = format!(
                "the argument '{}' cannot be used multiple times",
                arg.shown()
            );
            return Err(usage_error(message, Some(self.level().usage())));
        }
        self.present.push(arg);
        self.matches
            .values
            .entry(arg.id.to_string())
            .or_default()
            .push(value.unwrap_or_default().to_string());
        Ok(())
    }

    fn unknown_long(&self, name: &str, remaining: &[String]) -> Error {
        let level = self.level();
        let mut message = format!("unexpected argument '--{name}' found");
        if let Some(best) = similar(name, longs(&level.args)).pop() {
            let _ = write!(message, "\n\n  tip: a similar argument exists: '--{best}'");
            let mut used = self.present_ids();
            if let Some(arg) = level.args.iter().find(|a| a.long.as_deref() == Some(best)) {
                used.push(&arg.id);
            }
            let usage = if best == "help" {
                format!("{} --help", level.usage_with(&used))
            } else {
                level.usage_with(&used)
            };
            return usage_error(message, Some(usage));
        }
        // A flag of a subcommand which follows.
        let nested = level.command.subs.iter().filter_map(|sub| {
            let at = remaining.iter().position(|w| *w == *sub.name)?;
            let below = level.child(sub);
            let best = similar(name, longs(&below.args)).pop()?.to_string();
            Some((at, best, sub.name.to_string()))
        });
        if let Some((_, best, sub)) = nested.min_by_key(|n| n.0) {
            let _ = write!(message, "\n\n  tip: '{sub} --{best}' exists");
        } else if level.positionals().next().is_some() {
            let _ = write!(
                message,
                "\n\n  tip: to pass '--{name}' as a value, use '-- --{name}'"
            );
        }
        usage_error(message, Some(level.usage()))
    }

    fn unexpected(&self, word: &str) -> Error {
        let message = format!("unexpected argument '{word}' found");
        usage_error(message, Some(self.level().usage()))
    }

    fn unrecognized(level: &Level<'_>, word: &str) -> Error {
        let names = level.command.subs.iter().map(|s| &*s.name);
        let close = similar(word, names.chain(std::iter::once("help")));
        let mut message = format!("unrecognized subcommand '{word}'");
        if !close.is_empty() {
            let kind = if close.len() == 1 {
                "a similar subcommand exists"
            } else {
                "some similar subcommands exist"
            };
            let list: Vec<String> = close.iter().map(|n| format!("'{n}'")).collect();
            let _ = write!(message, "\n\n  tip: {kind}: {}", list.join(", "));
        }
        usage_error(message, Some(level.usage()))
    }

    /// `help [COMMAND]...`
    fn help(mut self, words: &[String]) -> Error {
        for (i, word) in words.iter().enumerate() {
            let level = self.level();
            if let Some(sub) = level.command.subs.iter().find(|s| *s.name == **word) {
                let next = level.child(sub);
                self.levels.push(next);
            } else if word == "help" && i + 1 == words.len() && !level.command.subs.is_empty() {
                return Error::Help(help_of_help(&level.bin));
            } else {
                // `help` offers no suggestions.
                let message = format!("unrecognized subcommand '{word}'");
                return usage_error(message, Some(level.usage()));
            }
        }
        Error::Help(self.level().help())
    }

    /// The end of the words given at one level.
    fn finish(&self, descended: bool, consumed: usize) -> Result<(), Error> {
        let level = self.level();
        for (i, arg) in self.present.iter().enumerate() {
            let conflict = self.present[i + 1..]
                .iter()
                .find(|other| arg.conflicts.contains(&&*other.id));
            if let Some(other) = conflict {
                let message = format!(
                    "the argument '{}' cannot be used with '{}'",
                    arg.shown(),
                    other.shown()
                );
                let used = [&*arg.id];
                return Err(usage_error(message, Some(level.usage_with(&used))));
            }
        }
        if !descended && level.command.help_if_empty && consumed == 0 {
            return Err(Error::Usage(level.help()));
        }
        let given = |a: &Arg| self.present.iter().any(|p| p.id == a.id);
        let missing: Vec<String> = level
            .args
            .iter()
            .filter(|a| a.required && !given(a))
            .map(|a| format!("\n  {}", a.shown()))
            .collect();
        if !missing.is_empty() {
            let message = format!(
                "the following required arguments were not provided:{}",
                missing.concat()
            );
            let used = self.present_ids();
            return Err(usage_error(message, Some(level.usage_with(&used))));
        }
        if !descended && level.command.subcommand_required {
            let names: Vec<&str> = level
                .command
                .subs
                .iter()
                .map(|s| &*s.name)
                .chain(std::iter::once("help"))
                .collect();
            let message = format!(
                "'{}' requires a subcommand but one was not provided\n  [subcommands: {}]",
                level.bin,
                names.join(", ")
            );
            return Err(usage_error(message, Some(level.usage())));
        }
        Ok(())
    }

    /// Options not given take their defaults.
    fn defaults(&mut self) {
        let level = &self.levels[self.levels.len() - 1];
        for arg in &level.args {
            if let Some(value) = &arg.default {
                self.matches
                    .values
                    .entry(arg.id.to_string())
                    .or_insert_with(|| vec![value.to_string()]);
            }
        }
    }

    fn run(mut self, words: &[String]) -> Result<Matches, Error> {
        let mut pending: Option<&'a Arg> = None;
        let mut escaped = false;
        let mut consumed = 0;
        let mut i = 0;
        while i < words.len() {
            let word = words[i].as_str();
            i += 1;
            if let Some(arg) = pending {
                if word == "-" || !word.starts_with('-') {
                    pending = None;
                    self.store(arg, Some(word))?;
                    continue;
                }
                if word == "--" {
                    return Err(Self::missing_value(arg));
                }
            }
            consumed += 1;
            let flag = !escaped && word.len() > 1 && word.starts_with('-');
            if !escaped && word == "--" {
                escaped = true;
            } else if flag && word.starts_with("--") {
                let body = &word[2..];
                let (name, attached) = match body.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None => (body, None),
                };
                let found =
                    self.level().args.iter().copied().find(|a| {
                        a.long.as_deref() == Some(name) || a.alias.as_deref() == Some(name)
                    });
                let help = found.is_none() && name == "help";
                if found.is_none() && !help {
                    return Err(self.unknown_long(name, &words[i..]));
                }
                if let Some(arg) = pending {
                    return Err(Self::missing_value(arg));
                }
                let takes = found.is_some_and(Arg::takes_value);
                if let Some(value) = attached.filter(|_| !takes) {
                    let shown = found.map_or("--help".to_string(), Arg::shown);
                    let message = format!(
                        "unexpected value '{value}' for '{shown}' found; no more were expected"
                    );
                    let mut used = self.present_ids();
                    if let Some(arg) = found {
                        used.push(&arg.id);
                    }
                    return Err(usage_error(message, Some(self.level().usage_with(&used))));
                }
                let Some(arg) = found else {
                    return Err(Error::Help(self.level().help()));
                };
                match attached {
                    Some(value) => self.store(arg, Some(value))?,
                    None if takes => pending = Some(arg),
                    None => self.store(arg, None)?,
                }
            } else if flag {
                let mut letters = word[1..].chars();
                while let Some(c) = letters.next() {
                    let found = self
                        .level()
                        .args
                        .iter()
                        .copied()
                        .find(|a| a.short == Some(c));
                    if found.is_none() && c != 'h' {
                        let message = format!("unexpected argument '-{c}' found");
                        return Err(usage_error(message, Some(self.level().usage())));
                    }
                    if let Some(arg) = pending {
                        return Err(Self::missing_value(arg));
                    }
                    let Some(arg) = found else {
                        return Err(Error::Help(self.level().help()));
                    };
                    if !arg.takes_value() {
                        self.store(arg, None)?;
                        continue;
                    }
                    let rest = letters.as_str();
                    if rest.is_empty() {
                        pending = Some(arg);
                    } else {
                        self.store(arg, Some(rest.strip_prefix('=').unwrap_or(rest)))?;
                    }
                    break;
                }
            } else {
                let level = self.level();
                let subs = !level.command.subs.is_empty();
                if !escaped && subs && word == "help" {
                    return Err(self.help(&words[i..]));
                }
                let sub = level.command.subs.iter().find(|s| *s.name == *word);
                if let Some(sub) = sub.filter(|_| !escaped) {
                    self.finish(true, consumed)?;
                    self.defaults();
                    let next = self.level().child(sub);
                    self.matches.path.push(sub.name.to_string());
                    self.levels.push(next);
                    self.present.clear();
                    self.positionals = 0;
                    consumed = 0;
                    if sub.raw {
                        self.matches.rest = words[i..].to_vec();
                        return Ok(self.matches);
                    }
                    continue;
                }
                let slot = level.positionals().nth(self.positionals);
                if let Some(arg) = slot {
                    self.positionals += 1;
                    self.store(arg, Some(word))?;
                } else if subs && !escaped {
                    return Err(Self::unrecognized(level, word));
                } else {
                    return Err(self.unexpected(word));
                }
            }
        }
        if let Some(arg) = pending {
            return Err(Self::missing_value(arg));
        }
        self.finish(false, consumed)?;
        self.defaults();
        Ok(self.matches)
    }
}

/// Reads `words`, those after the command's own name.
pub(super) fn parse(command: &Command, words: &[String]) -> Result<Matches, Error> {
    Parsing {
        levels: vec![Level::root(command)],
        matches: Matches::default(),
        present: Vec::new(),
        positionals: 0,
    }
    .run(words)
}

/// What printing the command's help writes, without reading anything.
pub(super) fn help(command: &Command) -> String {
    Level::root(command).help()
}

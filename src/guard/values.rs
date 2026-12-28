//! The values that a command gives its own variables (issue 298). Another shell than rush
//! expands them, so the guard tries each value that is written in the command. It does not
//! follow the order of the commands, and what comes from elsewhere is not known.

use super::{base, in_this_shell, literal};
use crate::ast::*;
use crate::parser::is_name;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// How many combinations of values are tried for one command.
const MAX: usize = 64;

/// How many words with values in them one judgement makes, in all of its strings.
const BUDGET: usize = 8192;

/// How many bytes of words with values in them one judgement copies.
const BYTES: usize = 4 << 20;

/// How many words one judgement judges with values in them. Each word costs a look at what
/// it names, and the combinations alone do not limit how many words each one has.
const WORDS: usize = 12_000;

/// A command is small if its combinations times its words are at most so many, and its
/// values and input at most [`SMALL_BYTES`]. Small commands have a limit of their own, so
/// that what comes before them does not take their check away.
const SMALL_SIZE: usize = 32;
const SMALL_BYTES: usize = 2048;
const SMALL_WORDS: usize = 8_000;

/// How many bytes of values one judgement reads for the check after a limit.
const READ: usize = 2 << 20;

/// So many bytes of the input of a command cost as much to judge as one word.
const BYTES_A_WORD: usize = 32;

thread_local! {
    static SPENT: Cell<usize> = const { Cell::new(0) };
    static JUDGED: Cell<usize> = const { Cell::new(0) };
    static COPIED: Cell<usize> = const { Cell::new(0) };
    static SMALL: Cell<usize> = const { Cell::new(0) };
    static READ_SO_FAR: Cell<usize> = const { Cell::new(0) };
}

/// A new judgement starts.
pub(super) fn reset() {
    SPENT.set(0);
    JUDGED.set(0);
    COPIED.set(0);
    SMALL.set(0);
    READ_SO_FAR.set(0);
}

/// True if the judgement had more to try than it does.
pub(super) fn over() -> bool {
    SPENT.get() > BUDGET || JUDGED.get() > WORDS || COPIED.get() > BYTES
}

/// Before a reading of `words` words, with `input` bytes of input, is judged: false if it
/// is one too many.
fn charge_judged(words: usize, input: usize) -> bool {
    JUDGED.set(JUDGED.get().saturating_add(words + input / BYTES_A_WORD));
    !over()
}

#[cfg(test)]
fn spent() -> usize {
    SPENT.get()
}

#[cfg(test)]
fn read_bytes() -> usize {
    READ_SO_FAR.get()
}

#[cfg(test)]
fn spent_bytes() -> usize {
    COPIED.get()
}

/// Before a copy of `bytes`: false if it is one too many.
fn charge_bytes(bytes: usize) -> bool {
    COPIED.set(COPIED.get().saturating_add(bytes));
    !over()
}

fn charge(work: usize) -> bool {
    SPENT.set(SPENT.get().saturating_add(work));
    !over()
}

/// The values in a command list, and in the lists around it. They are only looked for when
/// a command needs one.
#[derive(Default)]
pub(super) struct Values<'a> {
    list: Option<&'a Program>,
    outer: Option<&'a Values<'a>>,
    found: OnceCell<HashMap<String, Vec<String>>>,
    /// What the check after a limit saw in the values of a name.
    seen: RefCell<HashMap<String, Rc<Seen>>>,
}

/// The words of rules in a text.
#[derive(Default)]
pub(super) struct Seen {
    /// The text is a guarded command, or has a guarded name.
    pub guarded: bool,
    pub words: HashSet<String>,
}

impl<'a> Values<'a> {
    pub fn new(list: Option<&'a Program>, outer: Option<&'a Values<'a>>) -> Values<'a> {
        Values {
            list,
            outer,
            found: OnceCell::new(),
            seen: RefCell::default(),
        }
    }

    /// The fixed text of the words of `source`, the text of their other values, and the
    /// names of their variables.
    pub fn texts<'w>(&self, source: &'w [Word]) -> (String, String, Vec<&'w str>) {
        let (mut own, mut others, mut names) = (String::new(), String::new(), Vec::new());
        for word in source {
            texts_of(word, &mut own, &mut others, &mut names);
            own.push(' ');
        }
        names.sort_unstable();
        names.dedup();
        (own, others, names)
    }

    /// What `read` sees in the values of `name`, read once. `None` past the limit.
    pub fn seen(&self, name: &str, read: impl Fn(&str) -> Seen) -> Option<Rc<Seen>> {
        if let Some(seen) = self.seen.borrow().get(name) {
            return Some(seen.clone());
        }
        let values = self.of(name);
        let bytes: usize = values.iter().map(|v| v.len() + 1).sum();
        READ_SO_FAR.set(READ_SO_FAR.get().saturating_add(bytes));
        if READ_SO_FAR.get() > READ {
            return None;
        }
        let seen = Rc::new(read(&values.join(" ")));
        self.seen
            .borrow_mut()
            .insert(name.to_string(), seen.clone());
        Some(seen)
    }

    fn has_values(&self) -> bool {
        let own = !self.found().is_empty();
        own || self.outer.is_some_and(Values::has_values)
    }

    fn found(&self) -> &HashMap<String, Vec<String>> {
        self.found.get_or_init(|| {
            let mut found = Found::default();
            if let Some(list) = self.list {
                found.program(list);
            }
            found.values
        })
    }

    fn of(&self, name: &str) -> Vec<&str> {
        let mut values: Vec<&str> = self
            .found()
            .get(name)
            .into_iter()
            .flatten()
            .map(|v| &**v)
            .collect();
        values.extend(self.outer.into_iter().flat_map(|o| o.of(name)));
        values
    }

    /// Adds to `combinations` and `bytes` what `parts` can be, without making it.
    fn measure(&self, parts: &[Part], combinations: &mut usize, bytes: &mut usize) {
        for part in parts {
            match part {
                Part::Lit(text) | Part::Quoted(text) => *bytes += text.len(),
                Part::DQ(inner) => self.measure(inner, combinations, bytes),
                Part::Param(param) => {
                    let values = self.of(&param.name);
                    *bytes += values.iter().map(|v| v.len()).sum::<usize>();
                    let mut ways = values.len();
                    if let ParamOp::Default { word, .. }
                    | ParamOp::Assign { word, .. }
                    | ParamOp::Alt { word, .. } = &param.op
                    {
                        ways += 1;
                        self.measure(word, combinations, bytes);
                    }
                    *combinations = combinations.saturating_mul(ways.max(1)).min(MAX);
                }
                _ => {}
            }
            if *bytes > SMALL_BYTES {
                return;
            }
        }
    }

    fn is_small(&self, source: &[Word], input: usize) -> bool {
        let (mut combinations, mut bytes) = (1, input);
        for word in source {
            if bytes > SMALL_BYTES || source.len() > SMALL_SIZE {
                return false;
            }
            self.measure(word, &mut combinations, &mut bytes);
        }
        bytes <= SMALL_BYTES && combinations * source.len() <= SMALL_SIZE
    }

    /// The words with the values in them, once for each combination. Nothing if no value
    /// is known. As in bash, a value without quotes is split at blanks. `false`: there
    /// are more than are given.
    pub fn readings(&self, source: &[Word], input: usize) -> (Vec<Vec<Option<String>>>, bool) {
        if !ON.get() {
            let more = self.has_values() || source.iter().any(|w| has_other(w));
            WANTED.set(WANTED.get() || more);
            return (Vec::new(), true);
        }
        if SMALL.get() < SMALL_WORDS && self.is_small(source, input) {
            // what the large commands used does not count here
            let large = (SPENT.replace(0), JUDGED.replace(0), COPIED.replace(0));
            let made = self.make(source, input, true);
            SPENT.set(large.0);
            JUDGED.set(large.1);
            COPIED.set(large.2);
            return made;
        }
        self.make(source, input, false)
    }

    fn make(&self, source: &[Word], input: usize, small: bool) -> (Vec<Vec<Option<String>>>, bool) {
        if over() {
            return (Vec::new(), false);
        }
        // most commands have no word with a known value: nothing is copied for them
        let expanded: Vec<Option<Vec<Fields>>> = source
            .iter()
            .map(|word| match literal(word) {
                Some(_) => None,
                None => self.expand(word, Quotes::None, vec![Fields::default()]),
            })
            .collect();
        if over() || expanded.iter().all(Option::is_none) {
            return (Vec::new(), !over());
        }
        let ways: Vec<Vec<Vec<Option<String>>>> = source
            .iter()
            .zip(expanded)
            .map(|(word, expanded)| match expanded {
                Some(ways) => ways.into_iter().map(Fields::words).collect(),
                None => vec![vec![literal(word)]],
            })
            .collect();
        // the last word changes fastest
        let mut strides = vec![0; ways.len()];
        let mut count = 1;
        for (k, of_word) in ways.iter().enumerate().rev() {
            strides[k] = count;
            count = (count * of_word.len()).min(MAX);
        }
        if !charge(count) {
            return (Vec::new(), false);
        }
        let mut readings = Vec::with_capacity(count);
        let mut all = true;
        for n in 0..count {
            let pick = || {
                let of_words = ways.iter().zip(&strides);
                of_words.map(move |(of_word, stride)| &of_word[n / stride % of_word.len()])
            };
            let bytes = pick()
                .flatten()
                .map(|w| 1 + w.as_ref().map_or(0, String::len));
            // the readings so far are judged all the same
            let words = pick().flatten().count();
            let judged = if small {
                SMALL.set(SMALL.get().saturating_add(words + input / BYTES_A_WORD));
                SMALL.get() <= SMALL_WORDS
            } else {
                charge_judged(words, input)
            };
            if !judged || !charge_bytes(bytes.sum()) {
                all = false;
                break;
            }
            readings.push(pick().flatten().cloned().collect());
        }
        (readings, all)
    }

    /// Adds what `parts` can be to each of `ways`. `None` if a part is not known.
    fn expand(&self, parts: &[Part], quotes: Quotes, mut ways: Vec<Fields>) -> Option<Vec<Fields>> {
        for part in parts {
            match part {
                Part::Lit(text) | Part::Quoted(text) => {
                    if !charge_bytes(ways.len() * (text.len() + 1)) {
                        return None;
                    }
                    let split = quotes == Quotes::Split && matches!(part, Part::Lit(_));
                    ways.iter_mut().for_each(|way| way.add(text, split));
                }
                Part::DQ(inner) => {
                    ways.iter_mut().for_each(|way| way.push(""));
                    ways = self.expand(inner, Quotes::Double, ways)?;
                }
                Part::Param(param) => {
                    let (own, other) = match &param.op {
                        ParamOp::Plain => (true, None),
                        ParamOp::Default { word, .. } | ParamOp::Assign { word, .. } => {
                            (true, Some(word))
                        }
                        ParamOp::Alt { word, .. } => (false, Some(word)),
                        _ => return None,
                    };
                    let quoted = quotes == Quotes::Double;
                    let inside = if quoted { quotes } else { Quotes::Split };
                    let values = if own {
                        self.of(&param.name)
                    } else {
                        Vec::new()
                    };
                    if over() {
                        return None;
                    }
                    let work = match (other, &values[..]) {
                        // one possibility: no copy of what is there
                        (None, [value]) => {
                            if !charge_bytes(ways.len() * (value.len() + 1)) {
                                return None;
                            }
                            ways.iter_mut().for_each(|way| way.add(value, !quoted));
                            ways.len()
                        }
                        (Some(word), []) => {
                            ways = self.expand(word, inside, ways)?;
                            ways.len()
                        }
                        _ => {
                            let mut next = Vec::new();
                            // the other value first: it is the one that is always possible
                            if let Some(word) = other {
                                if !charge_bytes(ways.iter().map(Fields::size).sum()) {
                                    return None;
                                }
                                let other = self.expand(word, inside, ways.clone());
                                next.extend(other.unwrap_or_default());
                            }
                            for value in values {
                                for way in ways.iter().take(MAX.saturating_sub(next.len())) {
                                    if !charge_bytes(way.size() + value.len() + 1) {
                                        return None;
                                    }
                                    let mut way = way.clone();
                                    way.add(value, !quoted);
                                    next.push(way);
                                }
                            }
                            next.truncate(MAX);
                            ways = next;
                            ways.iter().map(|way| 1 + way.done.len()).sum()
                        }
                    };
                    if ways.is_empty() || !charge(work) {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        Some(ways)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Quotes {
    None,
    Double,
    /// None, in the other value of a variable: the text is split at blanks too.
    Split,
}

/// The words that one word of the source becomes.
#[derive(Clone, Default)]
struct Fields {
    done: Vec<String>,
    open: Option<String>,
    bytes: usize,
}

impl Fields {
    /// What a copy costs.
    fn size(&self) -> usize {
        self.bytes + self.done.len() + 1
    }

    fn add(&mut self, text: &str, split: bool) {
        if split {
            self.push_split(text);
        } else {
            self.push(text);
        }
    }

    fn push(&mut self, text: &str) {
        self.bytes += text.len();
        self.open.get_or_insert_with(String::new).push_str(text);
    }

    fn push_split(&mut self, value: &str) {
        if value.starts_with(char::is_whitespace) {
            self.done.extend(self.open.take());
        }
        for (k, piece) in value.split_whitespace().enumerate() {
            if k > 0 {
                self.done.extend(self.open.take());
            }
            self.push(piece);
        }
        if value.ends_with(char::is_whitespace) {
            self.done.extend(self.open.take());
        }
    }

    fn words(self) -> Vec<Option<String>> {
        self.done.into_iter().chain(self.open).map(Some).collect()
    }
}

/// The fixed text of `parts`, the text of their other values (`${X:-word}`), and the
/// names of the variables in them.
fn texts_of<'w>(
    parts: &'w [Part],
    own: &mut String,
    values: &mut String,
    names: &mut Vec<&'w str>,
) {
    for part in parts {
        match part {
            Part::Lit(text) | Part::Quoted(text) => own.push_str(text),
            Part::DQ(inner) => texts_of(inner, own, values, names),
            Part::Param(param) => {
                names.push(&param.name);
                if let ParamOp::Default { word, .. }
                | ParamOp::Assign { word, .. }
                | ParamOp::Alt { word, .. } = &param.op
                {
                    let mut other = String::new();
                    texts_of(word, &mut other, values, names);
                    values.push_str(&other);
                    values.push(' ');
                }
            }
            _ => {}
        }
    }
}

/// True if a word has another value in it, as in `${X:-word}`.
fn has_other(parts: &[Part]) -> bool {
    parts.iter().any(|part| match part {
        Part::DQ(inner) => has_other(inner),
        Part::Param(param) => matches!(
            param.op,
            ParamOp::Default { .. } | ParamOp::Assign { .. } | ParamOp::Alt { .. }
        ),
        _ => false,
    })
}

/// Collects the values that are written literally.
#[derive(Default)]
struct Found {
    values: HashMap<String, Vec<String>>,
    /// The words of each simple command, if they are wanted.
    commands: Option<Vec<Vec<Option<String>>>>,
}

impl Found {
    fn add(&mut self, name: &str, value: &[Part]) {
        let Some(value) = literal(&value.to_vec()) else {
            return;
        };
        let values = self.values.entry(name.to_string()).or_default();
        if values.len() < MAX && !values.contains(&value) {
            values.push(value);
        }
    }

    fn program(&mut self, p: &Program) {
        for item in &p.items {
            let rest = item.andor.rest.iter().map(|(_, p)| p);
            for pipeline in std::iter::once(&item.andor.first).chain(rest) {
                pipeline.cmds.iter().for_each(|c| self.command(c));
            }
        }
    }

    fn command(&mut self, c: &Command) {
        match c {
            Command::Simple(sc) => {
                if let Some(commands) = &mut self.commands {
                    let mut words: Vec<Option<String>> = sc.words.iter().map(literal).collect();
                    if let (Some(first), Some(word)) = (words.first_mut(), sc.words.first()) {
                        *first = program_word(word);
                    }
                    commands.push(words);
                }
                for (name, value) in &sc.assigns {
                    self.add(name, value);
                    self.word(value);
                }
                for word in &sc.words {
                    self.argument(word);
                    self.word(word);
                }
                self.redirs(&sc.redirs);
            }
            Command::FuncDef(_, body, _) => self.command(body),
            Command::Compound(comp, redirs) => {
                self.redirs(redirs);
                match comp {
                    Compound::Brace(p) | Compound::Subshell(p) => self.program(p),
                    Compound::If { conds, els } => {
                        for (cond, body) in conds {
                            self.program(cond);
                            self.program(body);
                        }
                        els.iter().for_each(|p| self.program(p));
                    }
                    Compound::While { cond, body, .. } => {
                        self.program(cond);
                        self.program(body);
                    }
                    Compound::For {
                        var, words, body, ..
                    } => {
                        for word in words.iter().flatten() {
                            self.add(var, word);
                            self.word(word);
                        }
                        self.program(body);
                    }
                    Compound::Case { word, arms, .. } => {
                        self.word(word);
                        for (patterns, body) in arms {
                            patterns.iter().for_each(|p| self.word(p));
                            self.program(body);
                        }
                    }
                    Compound::Cond { expr, .. } => self.cond(expr),
                }
            }
        }
    }

    /// The words of a `[[ ... ]]`.
    fn cond(&mut self, expr: &CondExpr) {
        match expr {
            CondExpr::Word(w) | CondExpr::Unary(_, w) => self.word(w),
            CondExpr::Binary(l, _, r) => {
                self.word(l);
                self.word(r);
            }
            CondExpr::Not(e) => self.cond(e),
            CondExpr::And(a, b) | CondExpr::Or(a, b) => {
                self.cond(a);
                self.cond(b);
            }
        }
    }

    /// `export A=b`, `local A="b c"`: also behind other names, where it does no harm.
    fn argument(&mut self, word: &Word) {
        let Some((Part::Lit(first), rest)) = word.split_first() else {
            return;
        };
        if let Some((name, start)) = first.split_once('=') {
            if is_name(name) {
                let mut value = vec![Part::Lit(start.to_string())];
                value.extend(rest.iter().cloned());
                self.add(name, &value);
            }
        }
    }

    fn redirs(&mut self, redirs: &[Redirect]) {
        for r in redirs {
            self.word(&r.word);
            if let Some(here) = &r.here {
                self.word(&here.borrow());
            }
        }
    }

    /// `${A:=b}` and the commands of a `$(...)`.
    fn word(&mut self, parts: &[Part]) {
        for part in parts {
            match part {
                Part::DQ(inner) | Part::Arith(inner) => self.word(inner),
                Part::CmdSub(list) => self.program(list),
                Part::Param(param) => match &param.op {
                    ParamOp::Assign { word, .. } => {
                        self.add(&param.name, word);
                        self.word(word);
                    }
                    ParamOp::Default { word, .. }
                    | ParamOp::Alt { word, .. }
                    | ParamOp::Error { word, .. }
                    | ParamOp::TrimPrefix { word, .. }
                    | ParamOp::TrimSuffix { word, .. } => self.word(word),
                    ParamOp::Replace { pat, rep, .. } => {
                        self.word(pat);
                        self.word(rep);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

/// How a command can read a variable without its name.
#[derive(Default, Clone, Copy)]
pub(crate) struct Reads {
    /// Any variable.
    pub all: bool,
    /// The directories of `PATH`, from the programs that it finds.
    pub path: bool,
    depth: u32,
}

/// Text with which a program reads its environment.
const ENVIRONMENT: &[&str] = &[
    "${!",
    "/proc/",
    "ENV[",
    "ENV{",
    "$ENV",
    "ENV.",
    "env[",
    "process.env",
];

/// The same as a whole name.
const ENVIRONMENT_NAMES: &[&str] = &["environ", "ENVIRON", "getenv"];

pub(crate) fn reads(command: &str) -> Reads {
    let mut reads = Reads::default();
    reads.look(command);
    reads
}

impl Reads {
    /// A string in a string, deeper than the guard reads them: all the variables then.
    fn look(&mut self, text: &str) {
        if self.depth >= super::STRING_MAX_DEPTH {
            self.all = true;
            return;
        }
        self.depth += 1;
        self.look_here(text);
        self.depth -= 1;
    }

    fn look_here(&mut self, text: &str) {
        let plain = text.replace(['\\', '\'', '"'], "");
        let prog = crate::parser::parse(text);
        let Ok(prog) = prog else {
            self.all = true;
            return;
        };
        self.all |= ENVIRONMENT.iter().any(|s| plain.contains(s));
        let name = |c: char| !c.is_ascii_alphanumeric() && c != '_';
        self.all |= plain.split(name).any(|w| ENVIRONMENT_NAMES.contains(&w));
        let mut found = Found {
            commands: Some(Vec::new()),
            ..Found::default()
        };
        found.program(&prog);
        for words in found.commands.unwrap_or_default() {
            if self.all {
                return;
            }
            self.command(&words);
        }
    }

    fn command(&mut self, words: &[Option<String>]) {
        let rest = in_this_shell(words);
        let looks_up = |w: &Option<String>| matches!(w.as_deref(), Some("-v" | "-V"));
        self.path |= words.first().and_then(|w| w.as_deref()) == Some("command")
            && words.iter().any(looks_up);
        let Some((first, args)) = rest.split_first() else {
            return;
        };
        let Some(name) = first.as_deref().map(base) else {
            // a command whose name is not known
            self.all = true;
            return;
        };
        let literal: Option<Vec<&str>> = args.iter().map(|a| a.as_deref()).collect();
        let option = |a: &Option<String>| a.as_deref().is_some_and(|a| a.starts_with(['-', '+']));
        match name {
            // `ps` can print the environment of a process
            "source" | "." | "ps" => self.all = true,
            "jq" => {
                let env = |a: &Option<String>| a.as_deref().is_some_and(|a| a.contains("env"));
                self.all |= args.iter().any(env);
            }
            "set" => self.all |= args.is_empty(),
            "which" | "type" | "whence" => self.path = true,
            // they print the variables, or give one the name of another
            "export" | "declare" | "typeset" | "readonly" | "local" => {
                let prints = args.iter().all(option);
                let asked =
                    |a: &Option<String>| option(a) && a.iter().any(|a| a.contains(['p', 'n', 'm']));
                self.all |= prints || args.iter().any(asked);
            }
            "eval" | "trap" => match literal {
                Some(args) => {
                    let args = args.strip_prefix(&["--"]).unwrap_or(&args);
                    let count = if name == "eval" {
                        args.len()
                    } else {
                        args.len().min(1)
                    };
                    self.look(&args[..count].join(" "));
                }
                None => self.all = true,
            },
            _ => {}
        }
        for (k, word) in rest.iter().enumerate() {
            match word.as_deref().map(base) {
                Some("printenv" | "compgen") => self.all = true,
                // with a program behind it, `env` only starts that program
                Some("env") => self.all |= prints_environment(&rest[k + 1..]),
                Some("sh" | "bash" | "zsh" | "dash" | "ksh") => {
                    let after = &rest[k + 1..];
                    let string = after.iter().position(|a| {
                        a.as_deref().is_some_and(|a| {
                            a.starts_with('-') && !a.starts_with("--") && a.contains('c')
                        })
                    });
                    match string.and_then(|c| after.get(c + 1)) {
                        Some(Some(script)) => self.look(script),
                        Some(None) => self.all = true,
                        // it reads a script, which can read anything
                        None => self.all = true,
                    }
                }
                _ => {}
            }
        }
    }
}

/// True if `env` with these words writes the variables, or changes which ones it writes.
fn prints_environment(args: &[Option<String>]) -> bool {
    args.iter().all(|a| {
        a.as_deref()
            .is_some_and(|a| a.starts_with('-') || a.contains('='))
    }) || args.iter().any(|a| a.as_deref() == Some("-u"))
}

/// The command name. In `"$DIR/bin/tool"` the program is known, and only its directory
/// is not.
fn program_word(word: &Word) -> Option<String> {
    literal(word).or_else(|| {
        let end = match word.last()? {
            Part::DQ(inner) => inner.last()?,
            part => part,
        };
        match end {
            Part::Lit(text) | Part::Quoted(text) => {
                text.rfind('/').map(|slash| text[slash..].to_string())
            }
            _ => None,
        }
    })
}

thread_local! {
    /// The judgement of the words as they are written comes first, without values.
    static ON: Cell<bool> = const { Cell::new(true) };
    static WANTED: Cell<bool> = const { Cell::new(false) };
}

/// Judge without the values, and then with them if there were any to put in. The values
/// are only one more reason to deny: with them on, what the guard reads and remembers on
/// the way is not the same, so the first judgement must not see them.
pub(super) fn second_look(judge: impl Fn() -> super::Verdict) -> super::Verdict {
    let first = without(&judge);
    if matches!(first, super::Verdict::Deny(_)) || !WANTED.get() {
        return first;
    }
    first.join(judge())
}

/// `judge` with no values put in.
pub(super) fn without<T>(judge: impl FnOnce() -> T) -> T {
    let on = ON.replace(false);
    WANTED.set(false);
    let out = judge();
    ON.set(on);
    out
}

#[cfg(test)]
mod tests {
    use super::{reads, spent, spent_bytes, BUDGET, BYTES, MAX};
    use crate::guard::{check, Verdict};

    fn judged(script: &str) -> (Verdict, usize) {
        let verdict = check(&crate::parser::parse(script).unwrap());
        (verdict, spent())
    }

    #[test]
    fn nested_strings_share_one_limit() {
        let values: Vec<String> = (0..16).map(|n| format!("'sh -c \"$A\" {n}'")).collect();
        let script = format!("for A in {}; do sh -c \"$A\"; done", values.join(" "));
        let (verdict, spent) = judged(&script);
        assert!(verdict != Verdict::Allow, "{verdict:?}");
        // one of the limits ends it: the limit of words comes before that of combinations
        assert!(super::over() && spent <= BUDGET + MAX * MAX, "{spent}");

        // commands of one word, so that the combinations end first: a string and the
        // one in it stay below the limit alone, and not together
        let values = spaced("x", 40);
        let level = "$A; ".repeat(60);
        let one = format!("for A in{values}; do eval '{level}'; done");
        assert!(judged(&one).1 <= BUDGET);
        let inner = level.replace('$', "\\$");
        let two = format!("for A in{values}; do eval '{level}eval \"{inner}\"'; done");
        let spent = judged(&two).1;
        assert!(spent > BUDGET && spent <= BUDGET + MAX * MAX, "{spent}");
    }

    #[test]
    fn many_references_in_one_word_count() {
        // a value can make a guarded command, so the limit is a reason to deny
        let script = format!("A='a b'; A=--force; git push {}", "$A".repeat(4000));
        let (verdict, spent) = judged(&script);
        assert!(verdict != Verdict::Allow, "{verdict:?}");
        assert!(spent > BUDGET && spent <= BUDGET * 2, "{spent}");
    }

    #[test]
    fn unknown_values_cost_nothing() {
        let script = format!("git add {} \"$x\" $(date)", "f ".repeat(6000));
        assert_eq!(judged(&script).1, 0);
    }

    /// The size of the values is the work, not only the number of references.
    #[test]
    fn long_values_end_at_the_limit_of_bytes() {
        // a value can make a guarded command, so the limit is a reason to deny
        // one long word each, so that the limit of words is not the first
        let a = format!("A='{}'; A=--force", "a".repeat(10_000));
        for script in [
            format!("{a}; git push{}", " $A".repeat(5000)),
            format!("{a}; git push {}", "$A".repeat(5000)),
            format!("{a}; {}", "git push $A; ".repeat(500)),
        ] {
            let (verdict, _) = judged(&script);
            assert!(verdict != Verdict::Allow, "{verdict:?}");
            let bytes = spent_bytes();
            assert!(bytes > BYTES && bytes <= BYTES + 64 * 20_000, "{bytes}");
        }
    }

    #[test]
    fn forms_that_read_a_variable_without_its_name() {
        for command in [
            "printenv X",
            "x=$(env)",
            "cat <(printenv)",
            "export -p",
            "export",
            "declare -p X",
            "declare -n r=X",
            "readonly",
            "set",
            "compgen -v",
            "n=A; echo ${!n}",
            "cat /proc/self/environ",
            ". ./f",
            "source f",
            "eval \"echo \\$$n\"",
            "eval 'x=$(printenv)'",
            "sh -c 'export -p'",
            "bash s.sh",
            "exec bash s.sh",
            "bash <<'E'\necho\nE",
            "python3 -c 'import os; print(os.environ)'",
            "ruby -e 'puts ENV.to_h'",
            "jq -n 'env | keys'",
            "awk 'BEGIN { for (k in ENVIRON) print k }'",
            "ps eww",
            "\"$cmd\" x",
            "a=(1); echo",
            "env -0",
            "env -u B",
            "env A=1",
            "\"$P/printenv\" x",
            "python3 -c 'from os import environ'",
        ] {
            assert!(reads(command).all, "{command}");
        }
        for command in [
            "git commit -m \"docs: set the env, source and export of git push --force\"",
            "set -euo pipefail; echo ok",
            "export A=1; declare -a b; local c=1",
            "eval 'echo a'; sh -c 'echo b'; bash -c 'git status'",
            "cat <<E\nprintenv and set\nE",
            "grep -rn \"git clean\" .; true",
            "echo the environment and /processes",
            "env A=1 make",
            "\"$S/bin/tool\" x; $HOME/.cargo/bin/cargo test",
        ] {
            assert!(!reads(command).all, "{command}");
        }
    }

    #[test]
    fn long_scripts_stay_below_the_limits() {
        let files: Vec<String> = (0..500).map(|n| format!("src/file-{n}.rs")).collect();
        let many: Vec<String> = (0..6000).map(|n| format!("src/file-{n}.rs")).collect();
        for script in [
            format!("for f in {}; do git add \"$f\"; done", files.join(" ")),
            format!("B='--oneline -5'\n{}", "git log $B\n".repeat(800)),
            format!(
                "A=x; cat <<E\n{}E\ngit log $A",
                "a line of text $A\n".repeat(5000)
            ),
            format!("x=--all; git add {} $x", many.join(" ")),
        ] {
            assert_eq!(judged(&script).0, Verdict::Allow, "{}", &script[..40]);
        }
    }

    #[test]
    fn a_long_chain_of_eval_ends() {
        let chain = format!("{}:", "eval ".repeat(20_000));
        assert!(super::reads(&chain).all);
    }

    #[test]
    fn listing_by_pattern_reads_every_variable() {
        for command in ["typeset -m 'A*'", "export -m A", "declare -m A"] {
            assert!(super::reads(command).all, "{command}");
        }
    }

    #[test]
    fn many_written_targets_after_two_values_are_two_readings() {
        let targets: String = (0..500).map(|n| format!(" x{n}")).collect();
        let script = format!("for f in a b; do rm $f{targets}; done");
        let prog = crate::parser::parse(&script).unwrap();
        super::reset();
        let values = super::Values::new(Some(&prog), None);
        let mut readings = 0;
        super::super::any_simple(&prog, &mut |words, _| {
            readings = readings.max(values.readings(words, 0).0.len());
            false
        });
        assert_eq!(readings, 2);
        assert!(!super::over());
    }

    fn spaced(prefix: &str, count: usize) -> String {
        (0..count).map(|n| format!(" {prefix}{n}")).collect()
    }

    /// The words of all readings of all the commands of `script`.
    fn words_made(script: &str) -> usize {
        let prog = crate::parser::parse(script).unwrap();
        super::reset();
        let values = super::Values::new(Some(&prog), None);
        let mut made = 0;
        super::super::any_simple(&prog, &mut |words, _| {
            made += values
                .readings(words, 0)
                .0
                .iter()
                .map(Vec::len)
                .sum::<usize>();
            false
        });
        made
    }

    #[test]
    fn many_values_and_many_words_end_at_the_limit_of_words() {
        let values = spaced("x", 64);
        let targets = spaced("t", 500);
        let lines = format!("rm -f $f{}\n", spaced("t", 100)).repeat(100);
        let nested = format!(
            "for a in 1 2 3 4; do for b in 1 2 3 4; do for c in 1 2 3 4; do rm $a $b $c{}; \
             done; done; done",
            spaced("t", 2000)
        );
        for script in [
            format!("for f in{values}; do rm $f{targets}; done"),
            format!("for f in{values}; do {lines}done"),
            nested,
        ] {
            assert!(words_made(&script) <= 20_000);
        }
    }

    fn too_many(script: &str) -> bool {
        matches!(judged(script).0, Verdict::Runtime(why) if why.contains("too many"))
    }

    #[test]
    fn a_limit_is_no_reason_to_deny_where_no_value_can_make_a_guarded_command() {
        let mut bad = Vec::new();
        for body in [
            r#"git -C "$p" status "$p/src""#,
            "gh pr view $p",
            "git log --oneline $p",
            "grep -n $p notes.txt",
            "cp $p $p.bak",
            "rm $p",
        ] {
            for (count, lines) in [(20, 500), (64, 100), (64, 500)] {
                let body = format!("{body}\n").repeat(lines);
                let script = format!("for p in{}; do {body}done", spaced("src/x", count));
                if too_many(&script) {
                    bad.push(format!(
                        "{count} values x {lines}: {}",
                        body.lines().next().unwrap()
                    ));
                }
            }
        }
        // words that a rule needs, but no command of theirs can come of them
        let body = "git -C $p status\n".repeat(500);
        if too_many(&format!(
            "for p in api web repo project main{}; do {body}done",
            spaced("x", 40)
        )) {
            bad.push("names of a repository".to_string());
        }
        let targets = spaced("t", 5000);
        if too_many(&format!(
            "for f in{}; do rm $f{targets}; done",
            spaced("x", 64)
        )) {
            bad.push("many targets".to_string());
        }
        assert!(bad.is_empty(), "denied:\n{}", bad.join("\n"));
    }

    #[test]
    fn a_limit_denies_where_a_value_can_make_a_guarded_command() {
        let padding = "git log $p\n".repeat(500);
        for (value, last) in [
            ("--force", "git push origin $p"),
            ("push", "git $p --force"),
            ("+main", "git push origin $p"),
            ("--hard", "bash -c \"git reset $p\""),
            ("/usr/bin/sudo", "$p true"),
            ("delete", "gh repo $p o/r --yes"),
        ] {
            let values = spaced("x", 60);
            let script = format!("for p in {value}{values}; do {padding}{last}\ndone");
            assert!(too_many(&script), "{value}: {last}");
        }
    }

    /// How often the command strings of `script` are judged.
    fn looks(script: &str) -> usize {
        crate::guard::LOOKS.set(0);
        judged(script);
        crate::guard::LOOKS.get()
    }

    #[test]
    fn a_string_is_judged_again_only_if_the_directory_can_matter() {
        assert_eq!(looks("cd d; eval 'cd d; ls'"), 1);
        assert_eq!(looks("cd d; eval \"eval 'eval ls'\""), 3);
        assert_eq!(looks("cd d; eval 'rm -f f'"), 2);
    }

    /// How often values are read for the check after a limit.
    fn bytes_read(script: &str) -> usize {
        judged(script);
        super::read_bytes()
    }

    #[test]
    fn values_are_read_once_after_a_limit() {
        let a = "a$".repeat(50_000);
        let script = format!("A='{a}'; {}", "git log \"$A\"; ".repeat(1000));
        assert!(bytes_read(&script) <= 2 * a.len());
    }

    #[test]
    fn nested_exec_of_find_ends() {
        let nested = "find . -exec ".repeat(26);
        for script in [format!("{nested}true"), format!("A='{nested}'; $A true")] {
            super::super::FINDS.set(0);
            assert!(judged(&script).0 != Verdict::Allow);
            assert!(
                super::super::FINDS.get() < 1000,
                "{}",
                super::super::FINDS.get()
            );
        }
        // one behind the other is not nested
        let list = format!("find . {}", "-exec true {} ';' ".repeat(30));
        assert!(judged(&list).0 == Verdict::Allow);
    }

    /// Guarded commands whose words come from variables.
    const FORMS: &[&str] = &[
        "A=:main; git push origin $A",
        "A=+main; git push origin $A",
        "A=-uf; git push $A origin main",
        "A=-fu; git push $A origin main",
        "A=-df; git branch $A old",
        "A=--delete; B=--force; git branch $A $B old",
        "A=-qf; git checkout $A main",
        "A=-qf; git switch $A main",
        "A=-XDELETE; gh api $A repos/o/r",
        "A=--method=delete; gh api $A repos/o/r",
        "m=delete; gh api -X $m repos/o/r",
    ];

    fn denied_after(before: &str, forms: &[&str]) -> Vec<String> {
        forms
            .iter()
            .filter(|form| judged(&format!("{before}{form}")).0 == Verdict::Allow)
            .map(|form| form.to_string())
            .collect()
    }

    fn long_loop() -> String {
        format!(
            "for f in{}; do git add $f{}; done; ",
            spaced("x", 64),
            spaced("t", 260)
        )
    }

    #[test]
    fn a_small_command_is_judged_after_a_long_loop() {
        let mut forms = FORMS.to_vec();
        // words in parts, which only a reading can see
        forms.push("A=r; ${A}m -rf /");
        forms.push("A=r; B=m; $A$B -rf /");
        let allowed = denied_after(&long_loop(), &forms);
        assert!(allowed.is_empty(), "allowed: {allowed:#?}");
    }

    #[test]
    fn the_check_after_all_limits_knows_the_forms() {
        // many small commands, which end their own limit
        let small = format!("for p in a b; do {}done; ", "git log $p; ".repeat(3000));
        let before = format!("{}{small}", long_loop());
        let allowed = denied_after(&before, FORMS);
        assert!(allowed.is_empty(), "allowed: {allowed:#?}");
    }

    #[test]
    fn long_loops_of_daily_commands_stay_allowed() {
        let mut bad = Vec::new();
        for body in [
            r#"git -C "$p" push origin HEAD"#,
            r#"git -C "$p" fetch --prune"#,
            r#"git -C "$p" checkout main"#,
            r#"git -C "$p" branch -a"#,
            r#"git -C "$p" clean -n"#,
            r#"gh api "repos/o/$p/pulls""#,
            r#"find "$p" -name '*.rs'"#,
        ] {
            let body = format!("{body}\n").repeat(300);
            let script = format!("for p in{}; do {body}done", spaced("pkg", 64));
            if judged(&script).0 != Verdict::Allow {
                bad.push(body.lines().next().unwrap().to_string());
            }
        }
        assert!(bad.is_empty(), "denied: {bad:#?}");
    }
}

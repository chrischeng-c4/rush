//! The values that a command gives its own variables (issue 298). Another shell than rush
//! expands them, so the guard tries each value that is written in the command. It does not
//! follow the order of the commands, and what comes from elsewhere is not known.

use super::literal;
use crate::ast::*;
use crate::parser::is_name;
use std::cell::OnceCell;
use std::collections::HashMap;

/// How many combinations of values are tried for one command.
const MAX: usize = 64;

/// The values in a command list, and in the lists around it. They are only looked for when
/// a command needs one.
#[derive(Default)]
pub(super) struct Values<'a> {
    list: Option<&'a Program>,
    outer: Option<&'a Values<'a>>,
    found: OnceCell<HashMap<String, Vec<String>>>,
}

impl<'a> Values<'a> {
    pub fn new(list: Option<&'a Program>, outer: Option<&'a Values<'a>>) -> Values<'a> {
        Values {
            list,
            outer,
            found: OnceCell::new(),
        }
    }

    fn of(&self, name: &str) -> Vec<&str> {
        let found = self.found.get_or_init(|| {
            let mut found = Found::default();
            if let Some(list) = self.list {
                found.program(list);
            }
            found.0
        });
        let mut values: Vec<&str> = found
            .get(name)
            .into_iter()
            .flatten()
            .map(|v| &**v)
            .collect();
        values.extend(self.outer.into_iter().flat_map(|o| o.of(name)));
        values
    }

    /// The words with the values in them, once for each combination. Nothing if no value
    /// is known. As in bash, a value without quotes is split at blanks.
    pub fn readings(&self, source: &[Word]) -> Vec<Vec<Option<String>>> {
        let mut readings = vec![Vec::new()];
        let mut any = false;
        for word in source {
            let ways: Vec<Vec<Option<String>>> = match literal(word) {
                Some(text) => vec![vec![Some(text)]],
                None => match self.expand(word, Quotes::None, vec![Fields::default()]) {
                    Some(ways) => {
                        any = true;
                        ways.into_iter().map(Fields::words).collect()
                    }
                    None => vec![vec![None]],
                },
            };
            readings = readings
                .iter()
                .flat_map(|before| ways.iter().map(move |way| [&before[..], way].concat()))
                .take(MAX)
                .collect();
        }
        if any {
            readings
        } else {
            Vec::new()
        }
    }

    /// Adds what `parts` can be to each of `ways`. `None` if a part is not known.
    fn expand(&self, parts: &[Part], quotes: Quotes, mut ways: Vec<Fields>) -> Option<Vec<Fields>> {
        for part in parts {
            match part {
                Part::Lit(text) if quotes == Quotes::Split => {
                    ways.iter_mut().for_each(|way| way.push_split(text));
                }
                Part::Lit(text) | Part::Quoted(text) => {
                    ways.iter_mut().for_each(|way| way.push(text));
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
                    let mut next = Vec::new();
                    // the other value first: it is the one that is always possible
                    if let Some(word) = other {
                        next.extend(self.expand(word, inside, ways.clone()).unwrap_or_default());
                    }
                    for value in own.then(|| self.of(&param.name)).into_iter().flatten() {
                        for way in ways.iter().take(MAX.saturating_sub(next.len())) {
                            let mut way = way.clone();
                            if quoted {
                                way.push(value);
                            } else {
                                way.push_split(value);
                            }
                            next.push(way);
                        }
                    }
                    if next.is_empty() {
                        return None;
                    }
                    next.truncate(MAX);
                    ways = next;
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
}

impl Fields {
    fn push(&mut self, text: &str) {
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

/// Collects the values that are written literally.
#[derive(Default)]
struct Found(HashMap<String, Vec<String>>);

impl Found {
    fn add(&mut self, name: &str, value: &[Part]) {
        let Some(value) = literal(&value.to_vec()) else {
            return;
        };
        let values = self.0.entry(name.to_string()).or_default();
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
                        arms.iter().for_each(|(_, body)| self.program(body));
                    }
                    Compound::Cond { .. } => {}
                }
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
        redirs.iter().for_each(|r| self.word(&r.word));
    }

    /// `${A:=b}` and the commands of a `$(...)`.
    fn word(&mut self, parts: &[Part]) {
        for part in parts {
            match part {
                Part::DQ(inner) => self.word(inner),
                Part::CmdSub(list) => self.program(list),
                Part::Param(param) => match &param.op {
                    ParamOp::Assign { word, .. } => {
                        self.add(&param.name, word);
                        self.word(word);
                    }
                    ParamOp::Default { word, .. } | ParamOp::Alt { word, .. } => self.word(word),
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{spent, BUDGET, MAX};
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
        assert!(spent > BUDGET && spent <= BUDGET + MAX * MAX, "{spent}");
    }

    #[test]
    fn many_references_in_one_word_count() {
        let script = format!("A='a b'; A=c; git log {}", "$A".repeat(4000));
        let (verdict, spent) = judged(&script);
        assert!(verdict != Verdict::Allow, "{verdict:?}");
        assert!(spent > BUDGET && spent <= BUDGET * 2, "{spent}");
    }

    #[test]
    fn unknown_values_cost_nothing() {
        let script = format!("git add {} \"$x\" $(date)", "f ".repeat(6000));
        assert_eq!(judged(&script).1, 0);
    }
}

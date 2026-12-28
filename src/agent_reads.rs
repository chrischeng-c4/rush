//! Issue 288: rush takes over a request of bash only if all of it only reads.
//!
//! A request that can delete, or can do something else that the guard looks at, takes
//! the same way as with zsh. Every node of the syntax is looked at, and each `match` and
//! pattern names all cases and fields, so that a new one does not compile until it is
//! looked at. What is not known to only read counts as able to delete.
//!
//! The same walk finds the operations on `$@` and `$*` that a request expands (issue 350).

use crate::ast::*;
use crate::guard::{literal, looks_at};
use std::collections::HashSet;

/// Commands that only read and print, and builtins that change the shell. None has an
/// option that writes a file or runs a program; `date`, `printf` and those that set
/// names are looked at further.
const READS: &[&str] = &[
    ":", "[", "test", "true", "false", "echo", "printf", "pwd", "cd", "export", "readonly",
    "local", "set", "shift", "exit", "return", "break", "continue", "unset", "umask", "wait",
    "cat", "ls", "head", "tail", "wc", "grep", "egrep", "fgrep", "cut", "tr", "date", "basename",
    "dirname", "sleep", "which", "type", "uname", "id", "whoami", "seq", "od",
];

/// True if all of the programs of a request, its preamble and its command, only read.
pub fn only_reads(programs: &[&Program]) -> bool {
    let mut reads = Reads::default();
    programs.iter().for_each(|p| reads.program(p, true));
    !reads.other && reads.unset.is_disjoint(&reads.functions)
}

/// What a request does with the operations on `$@` and `$*`.
pub enum PositionalOps {
    /// Nothing expands one, apart from the words that `alike` accepts.
    Alike,
    /// One is expanded.
    Expanded,
    /// The same shell can read text of the request again, so its words do not tell.
    ReadAgain,
}

/// `alike` accepts an argument of a command that may have such an operation.
pub fn positional_ops(prog: &Program, alike: &dyn Fn(&Word) -> bool) -> PositionalOps {
    let mut reads = Reads {
        alike: Some(alike),
        ..Reads::default()
    };
    reads.program(prog, true);
    match (reads.read_again, reads.expanded) {
        (true, _) => PositionalOps::ReadAgain,
        (false, true) => PositionalOps::Expanded,
        (false, false) => PositionalOps::Alike,
    }
}

/// Builtins that read an argument again as code or as arithmetic.
const READ_AGAIN: &[&str] = &[
    "eval",
    "trap",
    "alias",
    ".",
    "source",
    "emulate",
    "fc",
    "let",
    "zpty",
    "sched",
    "zstyle",
    "compgen",
    "complete",
    "mapfile",
    "readarray",
];

/// Builtins that write a variable: the index in its name is arithmetic.
const WRITE_A_NAME: &[&str] = &[
    "read", "printf", "print", "getopts", "set", "declare", "typeset", "local", "export",
    "readonly", "unset",
];

/// Words before the name of a command.
const BEFORE_A_NAME: &[&str] = &[
    "command",
    "builtin",
    "noglob",
    "nocorrect",
    "exec",
    "time",
    "coproc",
    "-",
    "!",
];

#[derive(Default)]
struct Reads<'a> {
    alike: Option<&'a dyn Fn(&Word) -> bool>,
    /// An operation on `$@` or `$*` is expanded outside an accepted word.
    expanded: bool,
    /// Text of the request can be read again by the same shell.
    read_again: bool,
    /// Something was seen that is not known to only read.
    other: bool,
    /// All names of functions of the request.
    functions: HashSet<String>,
    /// Those that were defined before this place, and in all cases.
    defined: HashSet<String>,
    unset: HashSet<String>,
}

impl Reads<'_> {
    /// `top` is true for the program of a request, where a definition always happens.
    fn program(&mut self, prog: &Program, top: bool) {
        let Program { items, .. } = prog;
        for ListItem { andor, bg } in items {
            let AndOr { first, rest } = andor;
            let always = top && !*bg && first.cmds.len() == 1;
            self.pipeline(first);
            if let (true, [Command::FuncDef(name, _, _)]) = (always, &first.cmds[..]) {
                self.defined.insert(name.clone());
            }
            for (_, pipeline) in rest {
                self.pipeline(pipeline);
            }
        }
    }

    fn pipeline(&mut self, pipeline: &Pipeline) {
        let Pipeline {
            negate: _,
            bangs: _,
            cmds,
        } = pipeline;
        cmds.iter().for_each(|cmd| self.command(cmd));
    }

    fn command(&mut self, cmd: &Command) {
        match cmd {
            Command::Simple(sc) => self.simple(sc),
            Command::Compound(compound, redirs) => {
                redirs.iter().for_each(|r| self.redirect(r));
                self.compound(compound);
            }
            Command::FuncDef(name, body, _) => {
                self.functions.insert(name.clone());
                self.command(body);
            }
        }
    }

    fn compound(&mut self, compound: &Compound) {
        match compound {
            Compound::Brace(p) | Compound::Subshell(p) => self.program(p, false),
            Compound::If { conds, els } => {
                for (cond, body) in conds {
                    self.program(cond, false);
                    self.program(body, false);
                }
                if let Some(els) = els {
                    self.program(els, false);
                }
            }
            Compound::While {
                until: _,
                cond,
                body,
            } => {
                self.program(cond, false);
                self.program(body, false);
            }
            Compound::For {
                var,
                line: _,
                words,
                body,
            } => {
                self.name(var);
                if let Some(words) = words {
                    words.iter().for_each(|w| self.word(w));
                }
                self.program(body, false);
            }
            Compound::Case {
                line: _,
                word,
                arms,
            } => {
                self.word(word);
                for (patterns, body) in arms {
                    patterns.iter().for_each(|w| self.word(w));
                    self.program(body, false);
                }
            }
            Compound::Cond { line: _, expr } => self.cond(expr),
        }
    }

    fn cond(&mut self, expr: &CondExpr) {
        match expr {
            CondExpr::Word(w) | CondExpr::Unary(_, w) => self.word(w),
            // `-eq` and the like evaluate both as arithmetic
            CondExpr::Binary(a, op, b) => {
                if matches!(&**op, "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge") {
                    self.arithmetic(a);
                    self.arithmetic(b);
                } else {
                    self.other |= sets_path(a) || sets_path(b);
                    self.word(a);
                    self.word(b);
                }
            }
            CondExpr::Not(a) => self.cond(a),
            CondExpr::And(a, b) | CondExpr::Or(a, b) => {
                self.cond(a);
                self.cond(b);
            }
        }
    }

    fn redirect(&mut self, redirect: &Redirect) {
        let Redirect {
            line: _,
            fd: _,
            op,
            word,
            here,
        } = redirect;
        // a name that is not written here can be that of any file
        let writes = match op {
            RedirOp::In | RedirOp::HereDoc | RedirOp::HereStr => false,
            RedirOp::Out
            | RedirOp::Append
            | RedirOp::DupIn
            | RedirOp::DupOut
            | RedirOp::ReadWrite
            | RedirOp::OutErr
            | RedirOp::AppendOutErr => true,
        };
        self.other |= writes && literal(word).is_none();
        self.word(word);
        if let Some(body) = here {
            self.word(&body.borrow());
        }
    }

    /// A name that gets a value. `PATH` decides what a name runs.
    fn name(&mut self, name: &str) {
        self.read_again |= defines_code(name);
        self.other |= name.split(['+', '[', '=']).next() == Some("PATH");
        self.subscript(name);
        self.text(name);
    }

    /// The subscript of a name is arithmetic, which can set `PATH`.
    fn subscript(&mut self, name: &str) {
        let Some((array, subscript)) = name.split_once('[') else {
            return;
        };
        self.other |= subscript.contains("PATH");
        // the parser keeps a subscript as text
        self.expanded |= crate::agent::positional_op_starts(subscript) > 0;
        self.read_again |= defines_code(array);
    }

    /// Words that bash evaluates as arithmetic.
    fn arithmetic(&mut self, parts: &[Part]) {
        self.other |= sets_path(parts);
        self.expanded |= quotes_positional_op(parts);
        self.word(parts);
    }

    /// Text that bash can read again, as in the arithmetic of a value.
    fn text(&mut self, text: &str) {
        self.other |= text.contains("$(") || text.contains('`');
    }

    fn word(&mut self, parts: &[Part]) {
        parts.iter().for_each(|part| self.part(part));
    }

    fn part(&mut self, part: &Part) {
        match part {
            Part::Lit(s) | Part::Quoted(s) => self.text(s),
            Part::DQ(inner) => self.word(inner),
            Part::Arith(inner) => self.arithmetic(inner),
            Part::CmdSub(prog) => self.program(prog, false),
            Part::Param(pe) => self.param(pe),
            Part::Tilde(user) => self.text(user),
        }
    }

    fn param(&mut self, pe: &ParamExp) {
        let ParamExp {
            name,
            braced: _,
            op,
        } = pe;
        self.subscript(name);
        self.text(name);
        self.expanded |=
            matches!(&**name, "@" | "*") && !matches!(op, ParamOp::Plain | ParamOp::Length);
        match op {
            ParamOp::Assign { colon: _, word } => {
                self.name(name);
                self.word(word);
            }
            ParamOp::Default { colon: _, word }
            | ParamOp::Error { colon: _, word }
            | ParamOp::Alt { colon: _, word }
            | ParamOp::TrimPrefix { long: _, word }
            | ParamOp::TrimSuffix { long: _, word } => self.word(word),
            ParamOp::Replace {
                all: _,
                anchor: _,
                pat,
                rep,
            } => {
                self.word(pat);
                self.word(rep);
            }
            ParamOp::Substr { off, len } => {
                self.arithmetic(off);
                if let Some(len) = len {
                    self.arithmetic(len);
                }
            }
            ParamOp::Plain | ParamOp::Length | ParamOp::Modify(_) => {}
        }
    }

    fn simple(&mut self, sc: &SimpleCmd) {
        let SimpleCmd {
            line: _,
            assigns,
            words,
            redirs,
        } = sc;
        for (name, value) in assigns {
            self.name(name);
            self.word(value);
        }
        for word in words {
            if !self.alike.is_some_and(|alike| alike(word)) {
                self.word(word);
            }
        }
        self.read_again |= reads_again(words);
        redirs.iter().for_each(|r| self.redirect(r));
        // `command` and `builtin` only name what follows, and never a function
        let named = words
            .iter()
            .take_while(|w| matches!(literal(w).as_deref(), Some("command" | "builtin")))
            .count();
        let Some((first, args)) = words[named..].split_first() else {
            return;
        };
        let Some(name) = literal(first) else {
            self.other = true;
            return;
        };
        // the guard sees such a command also if there is a function of its name
        if looks_at(&name) {
            self.other = true;
            return;
        }
        if named == 0 && self.defined.contains(&name) {
            return;
        }
        self.other |= !READS.contains(&&*name);
        match &*name {
            "export" | "readonly" | "local" => {
                for arg in args {
                    // the name is written in the request, also if the value is not
                    match arg.first() {
                        Some(Part::Lit(s)) if s.contains('=') => self.name(s),
                        _ => match literal(arg) {
                            Some(s) => self.name(&s),
                            None => self.other = true,
                        },
                    }
                }
            }
            "unset" => {
                for arg in args {
                    match literal(arg) {
                        Some(s) if s != "-f" => {
                            self.name(&s);
                            self.unset.insert(s);
                        }
                        _ => self.other = true,
                    }
                }
            }
            // `-v` writes a variable
            "printf" => {
                let format = args.first().and_then(literal);
                self.other |=
                    !args.is_empty() && format.is_none_or(|f| f.starts_with('-') && f != "--");
            }
            // other arguments can set the clock
            "date" => {
                self.other |= !args
                    .iter()
                    .all(|a| literal(a).is_some_and(|a| a == "-u" || a.starts_with('+')));
            }
            _ => {}
        }
    }
}

/// True if the command reads text again, or has a name that is not written here.
fn reads_again(words: &[Word]) -> bool {
    let mut flags = false;
    for word in words {
        let Some(name) = literal(word) else {
            return true;
        };
        if name
            .split_once('[')
            .is_some_and(|(array, _)| defines_code(array))
        {
            return true;
        }
        if BEFORE_A_NAME.contains(&&*name) {
            flags = true;
        } else if !(flags && name.starts_with('-')) {
            let index = |w: &Word| literal(w).is_some_and(|w| w.contains('['));
            return READ_AGAIN.contains(&&*name)
                || WRITE_A_NAME.contains(&&*name) && words.iter().any(index);
        }
    }
    false
}

/// zsh makes a function or an alias from the value of such a name.
fn defines_code(name: &str) -> bool {
    let name = name.trim_end_matches('+');
    name.ends_with("functions") || name.ends_with("aliases")
}

/// Arithmetic reads quoted text again.
fn quotes_positional_op(parts: &[Part]) -> bool {
    parts.iter().any(|part| match part {
        Part::Lit(s) | Part::Quoted(s) => crate::agent::positional_op_starts(s) > 0,
        Part::DQ(inner) | Part::Arith(inner) => quotes_positional_op(inner),
        Part::Param(_) | Part::CmdSub(_) | Part::Tilde(_) => false,
    })
}

/// True if the text of the words names `PATH`.
fn sets_path(parts: &[Part]) -> bool {
    parts.iter().any(|part| match part {
        Part::Lit(s) | Part::Quoted(s) => s.contains("PATH"),
        Part::DQ(inner) | Part::Arith(inner) => sets_path(inner),
        Part::Param(_) | Part::CmdSub(_) | Part::Tilde(_) => false,
    })
}

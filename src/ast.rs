//! Syntax tree of the supported shell language.

use std::cell::RefCell;
use std::rc::Rc;

pub type Word = Vec<Part>;

#[derive(Debug, Clone)]
pub enum Part {
    /// Unquoted literal text. Glob characters in it are active.
    Lit(String),
    /// Literal text that was quoted or escaped.
    Quoted(String),
    /// A double-quoted section. `Lit` parts inside it count as quoted.
    DQ(Vec<Part>),
    Param(Box<ParamExp>),
    CmdSub(Rc<Program>),
    Arith(Vec<Part>),
    /// `~` or `~user` at the start of a word.
    Tilde(String),
}

#[derive(Debug, Clone)]
pub struct ParamExp {
    pub name: String,
    /// Written as `${...}`.
    pub braced: bool,
    pub op: ParamOp,
}

#[derive(Debug, Clone)]
pub enum ParamOp {
    Plain,
    Length,
    Default {
        colon: bool,
        word: Word,
    },
    Assign {
        colon: bool,
        word: Word,
    },
    Error {
        colon: bool,
        word: Word,
    },
    Alt {
        colon: bool,
        word: Word,
    },
    TrimPrefix {
        long: bool,
        word: Word,
    },
    TrimSuffix {
        long: bool,
        word: Word,
    },
    Replace {
        all: bool,
        anchor: u8,
        pat: Word,
        rep: Word,
    },
    Substr {
        off: Word,
        len: Option<Word>,
    },
    /// Zsh history modifiers on a parameter (e.g. `${var:l}`, `${var:t:r}`).
    Modify(Vec<u8>),
}

#[derive(Debug, Clone, Default)]
pub struct Program {
    pub items: Vec<ListItem>,
    /// The whole text, if it can have a control character such as `\cX` in a `$'...'`, at any
    /// depth: the guard also judges it with that character as it stands.
    pub control_text: Option<Box<str>>,
    /// The text says `alias`, `aliases` or `galiases`: the guard then cannot trust how code
    /// that is read later is written.
    pub mentions_alias: bool,
    /// The text says `xargs` or `parallel`, which can write into a command string.
    pub mentions_xargs: bool,
}

#[derive(Debug, Clone)]
pub struct ListItem {
    pub andor: AndOr,
    pub bg: bool,
}

#[derive(Debug, Clone)]
pub struct AndOr {
    pub first: Pipeline,
    /// `(true, p)` is `&& p`; `(false, p)` is `|| p`.
    pub rest: Vec<(bool, Pipeline)>,
}

#[derive(Debug, Clone)]
pub struct Pipeline {
    pub negate: bool,
    /// The number of `!` before the pipeline.
    pub bangs: u32,
    pub cmds: Vec<Command>,
}

#[derive(Debug, Clone)]
pub enum Command {
    Simple(SimpleCmd),
    Compound(Compound, Vec<Redirect>),
    /// The name, the body and the line of the name.
    FuncDef(String, Rc<Command>, u32),
}

#[derive(Debug, Clone, Default)]
pub struct SimpleCmd {
    /// The line of the first word, from 1.
    pub line: u32,
    pub assigns: Vec<(String, Word)>,
    pub words: Vec<Word>,
    pub redirs: Vec<Redirect>,
}

#[derive(Debug, Clone)]
pub enum Compound {
    Brace(Program),
    Subshell(Program),
    If {
        conds: Vec<(Program, Program)>,
        els: Option<Program>,
    },
    While {
        until: bool,
        cond: Program,
        body: Program,
    },
    For {
        var: String,
        line: u32,
        words: Option<Vec<Word>>,
        body: Program,
    },
    Case {
        line: u32,
        word: Word,
        arms: Vec<(Vec<Word>, Program)>,
    },
    /// Zsh conditional expression `[[ ... ]]`.
    Cond {
        line: u32,
        expr: Box<CondExpr>,
    },
}

#[derive(Debug, Clone)]
pub enum CondExpr {
    Word(Word),
    Unary(String, Word),
    Binary(Word, String, Word),
    Not(Box<CondExpr>),
    And(Box<CondExpr>, Box<CondExpr>),
    Or(Box<CondExpr>, Box<CondExpr>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RedirOp {
    In,
    Out,
    Append,
    DupIn,
    DupOut,
    ReadWrite,
    HereDoc,
    HereStr,
    OutErr,
    AppendOutErr,
}

#[derive(Debug, Clone)]
pub struct Redirect {
    /// The line where the command of this redirection starts.
    pub line: u32,
    pub fd: Option<i32>,
    pub op: RedirOp,
    pub word: Word,
    /// Body of a here-document. The parser fills it when it reaches the body.
    pub here: Option<Rc<RefCell<Word>>>,
}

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
    pub op: ParamOp,
}

#[derive(Debug, Clone)]
pub enum ParamOp {
    Plain,
    Length,
    Default { colon: bool, word: Word },
    Assign { colon: bool, word: Word },
    Error { colon: bool, word: Word },
    Alt { colon: bool, word: Word },
    TrimPrefix { long: bool, word: Word },
    TrimSuffix { long: bool, word: Word },
    Replace { all: bool, pat: Word, rep: Word },
    Substr { off: Word, len: Option<Word> },
}

#[derive(Debug, Clone, Default)]
pub struct Program {
    pub items: Vec<ListItem>,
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
    pub cmds: Vec<Command>,
}

#[derive(Debug, Clone)]
pub enum Command {
    Simple(SimpleCmd),
    Compound(Compound, Vec<Redirect>),
    FuncDef(String, Rc<Command>),
}

#[derive(Debug, Clone, Default)]
pub struct SimpleCmd {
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
        words: Option<Vec<Word>>,
        body: Program,
    },
    Case {
        word: Word,
        arms: Vec<(Vec<Word>, Program)>,
    },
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
    pub fd: Option<i32>,
    pub op: RedirOp,
    pub word: Word,
    /// Body of a here-document. The parser fills it when it reaches the body.
    pub here: Option<Rc<RefCell<Word>>>,
}

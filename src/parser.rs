//! Lexer and recursive-descent parser for the supported POSIX sh subset.

use crate::ast::*;
use crate::raw;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Debug)]
pub struct ParseError {
    pub msg: String,
    /// The input ended before the construct was complete.
    pub incomplete: bool,
}

type PR<T> = Result<T, ParseError>;

#[derive(Debug)]
enum Tok {
    Word(Word),
    Op(&'static str),
    Io(i32),
    Newline,
    Eof,
}

struct Pending {
    delim: Vec<u8>,
    strip: bool,
    quoted: bool,
    body: Rc<RefCell<Word>>,
}

pub struct Parser<'a> {
    s: &'a [u8],
    pos: usize,
    tok: Option<Tok>,
    pending: Vec<Pending>,
    /// Where the last token started.
    tok_pos: usize,
    /// The line at `line_pos`: the lines are counted only once.
    line_pos: usize,
    line: u32,
    /// Enable proven zsh syntax extensions (`[[ ... ]]`, `${var:l}`, etc.).
    zsh: bool,
    /// The shell is not known: `$'...'` has the control characters of each one.
    any_shell: bool,
}

thread_local! {
    /// Control characters in `$'...'` stay as they stand.
    static AS_IT_STANDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `judge` parses with the control characters in `$'...'` as they stand.
pub fn as_it_stands<T>(judge: impl FnOnce() -> T) -> T {
    let before = AS_IT_STANDS.replace(true);
    let judged = judge();
    AS_IT_STANDS.set(before);
    judged
}

/// The text has a `$'` and what can be the start of a control character. Quotes and
/// backslashes can stand between, where the text is in another one.
fn can_have_keys(text: &[u8]) -> bool {
    let key = |w: &[u8]| w[0] == b'\\' && matches!(w[1], b'c' | b'C' | b'M');
    text.windows(2).any(key) && !strings(text).is_empty()
}

/// Where the text of each `$'...'` can start, also in a text that is in quotes itself.
fn strings(text: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    for (at, _) in text.iter().enumerate().filter(|(_, c)| **c == b'$') {
        let quotes = |c: &&u8| matches!(c, b'\'' | b'"' | b'\\');
        let end = at + 1 + text[at + 1..].iter().take_while(quotes).count();
        if text[at + 1..end].contains(&b'\'') {
            found.push(end);
        }
    }
    found
}

/// The word `diskutil` is in the text. Blocks are looked at for a `d` and a `k` three
/// apart first, without a branch for each byte, so a long text costs little.
fn says_diskutil(text: &[u8]) -> bool {
    let starts = text.len().saturating_sub(7);
    (0..starts).step_by(64).any(|at| {
        let end = (at + 64).min(starts);
        let pairs = text[at..end].iter().zip(&text[at + 3..end + 3]);
        pairs.fold(false, |hit, (&d, &k)| hit | ((d == b'd') & (k == b'k')))
            && text[at..end + 7].windows(8).any(|w| w == b"diskutil")
    })
}

/// A `$'...'` of the text has a control character. Its end can be taken too late, not too
/// early.
pub fn has_control_key(text: &str) -> bool {
    let text = text.as_bytes();
    can_have_keys(text)
        && strings(text).into_iter().any(|start| {
            // the backslashes in front of it can belong to the string
            let mut before = text[start - 1];
            for c in &text[start..] {
                match (before, c) {
                    (b'\\', b'c' | b'C' | b'M') => return true,
                    (b'\\', _) => {}
                    (_, b'\'') => return false,
                    _ => {}
                }
                before = *c;
            }
            false
        })
}

/// The text with the value of each `$'...'` in plain quotes.
pub fn with_plain_strings(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("$'") {
        let mut p = Parser::new(after.as_bytes());
        p.zsh = true;
        p.any_shell = true;
        let Ok(value) = p.read_ansi_c() else {
            break;
        };
        out.push_str(before);
        out.push_str(&format!("'{}'", value.replace('\'', r"'\''")));
        rest = &after[p.pos..];
    }
    out + rest
}

/// `\C-` and `\M-` in front of a character of `$'...'`.
#[derive(Default)]
struct Keys {
    control: bool,
    meta: bool,
    /// `\M-\C-`, not `\C-\M-`.
    meta_first: bool,
}

impl Keys {
    fn apply(self, c: u8) -> u8 {
        let meta = if self.meta { 0x80 } else { 0 };
        match c {
            b'?' if self.control && (!self.meta || self.meta_first) => 0x7f | meta,
            c if self.control => (c | meta) & 0x9f,
            c => c | meta,
        }
    }
}

const CLOSERS: &[&str] = &["then", "else", "elif", "fi", "do", "done", "esac", "}"];
pub const RESERVED: &[&str] = &[
    "if", "then", "else", "elif", "fi", "do", "done", "while", "until", "for", "case", "esac",
    "in", "{", "}", "!",
];

pub fn parse(src: &str) -> PR<Program> {
    parse_at(src, 1, false)
}

pub fn parse_zsh(src: &str) -> PR<Program> {
    parse_at(src, 1, true)
}

/// The syntax of zsh, or else that of another shell, for a judgement only.
pub fn parse_any(src: &str) -> PR<Program> {
    let parse = |zsh| {
        let mut p = Parser::new(src.as_bytes());
        p.zsh = zsh;
        p.any_shell = true;
        p.whole()
    };
    parse(true).or_else(|_| parse(false))
}

/// `parse` for a text whose first line is line `line` of the command.
fn parse_at(src: &str, line: u32, zsh: bool) -> PR<Program> {
    let mut p = Parser::new(src.as_bytes());
    p.line = line;
    p.zsh = zsh;
    p.whole()
}

/// Parse text with double-quote rules and no closing quote (used for PS1).
pub fn parse_dq_text(src: &str) -> PR<Word> {
    let mut p = Parser::new(src.as_bytes());
    Ok(vec![Part::DQ(p.read_dq(None)?)])
}

fn is_name_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn is_name_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

pub fn is_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && is_name_start(b[0]) && b.iter().all(|c| is_name_char(*c))
}

fn is_assign_prefix(lit: &[u8]) -> bool {
    lit.len() >= 2
        && lit[lit.len() - 1] == b'='
        && is_name_start(lit[0])
        && lit[..lit.len() - 1].iter().all(|c| is_name_char(*c))
}

fn push_quoted(parts: &mut Word, s: String) {
    if let Some(Part::Quoted(prev)) = parts.last_mut() {
        prev.push_str(&s);
    } else {
        parts.push(Part::Quoted(s));
    }
}

fn flush(parts: &mut Word, lit: &mut Vec<u8>) {
    if !lit.is_empty() {
        parts.push(Part::Lit(String::from_utf8_lossy(lit).into_owned()));
        lit.clear();
    }
}

fn tok_text(t: &Tok) -> String {
    match t {
        Tok::Word(w) => match w.first() {
            Some(Part::Lit(s)) => s.clone(),
            _ => "word".into(),
        },
        Tok::Op(o) => (*o).into(),
        Tok::Io(n) => n.to_string(),
        Tok::Newline => "newline".into(),
        Tok::Eof => "end of input".into(),
    }
}

impl<'a> Parser<'a> {
    pub fn new(s: &'a [u8]) -> Parser<'a> {
        Parser {
            tok_pos: 0,
            line_pos: 0,
            line: 1,
            zsh: false,
            any_shell: false,
            s,
            pos: 0,
            tok: None,
            pending: Vec::new(),
        }
    }

    fn whole(mut self) -> PR<Program> {
        let mut prog = self.parse_list()?;
        match self.next()? {
            Tok::Eof => {}
            t => return Err(self.unexpected(&t)),
        }
        if !self.pending.is_empty() {
            return Err(ParseError {
                msg: "here-document has no body".into(),
                incomplete: true,
            });
        }
        if says_diskutil(self.s) {
            prog.diskutil_text = std::str::from_utf8(self.s).ok().map(Box::from);
        }
        // from the text, so that no part of the parser can miss one
        if can_have_keys(self.s) {
            prog.control_text = std::str::from_utf8(self.s).ok().map(Box::from);
        }
        Ok(prog)
    }

    fn cur(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }

    fn at(&self, n: usize) -> Option<u8> {
        self.s.get(self.pos + n).copied()
    }

    fn lex_err<T>(&self, msg: &str) -> PR<T> {
        Err(ParseError {
            msg: msg.into(),
            incomplete: self.pos >= self.s.len(),
        })
    }

    fn unsupported<T>(&self, msg: &str) -> PR<T> {
        Err(ParseError {
            msg: msg.into(),
            incomplete: false,
        })
    }

    fn unexpected(&self, t: &Tok) -> ParseError {
        ParseError {
            msg: format!("syntax error near unexpected token `{}'", tok_text(t)),
            incomplete: matches!(t, Tok::Eof),
        }
    }

    // ---------- lexer ----------

    fn peek(&mut self) -> PR<&Tok> {
        if self.tok.is_none() {
            let t = self.lex()?;
            self.tok = Some(t);
        }
        Ok(self.tok.as_ref().unwrap())
    }

    fn next(&mut self) -> PR<Tok> {
        self.peek()?;
        Ok(self.tok.take().unwrap())
    }

    fn lex(&mut self) -> PR<Tok> {
        loop {
            match self.cur() {
                Some(b' ') | Some(b'\t') | Some(b'\r') => self.pos += 1,
                Some(b'\\') if self.at(1) == Some(b'\n') => self.pos += 2,
                _ => break,
            }
        }
        self.tok_pos = self.pos;
        let c = match self.cur() {
            None => return Ok(Tok::Eof),
            Some(c) => c,
        };
        let op = |p: &mut Self, s: &'static str| {
            p.pos += s.len();
            Ok(Tok::Op(s))
        };
        match c {
            b'#' => {
                while let Some(c) = self.cur() {
                    if c == b'\n' {
                        break;
                    }
                    self.pos += 1;
                }
                self.lex()
            }
            b'\n' => {
                self.pos += 1;
                self.read_heredocs()?;
                Ok(Tok::Newline)
            }
            b';' => {
                if self.at(1) == Some(b';') {
                    op(self, ";;")
                } else {
                    op(self, ";")
                }
            }
            b'&' => match (self.at(1), self.at(2)) {
                (Some(b'&'), _) => op(self, "&&"),
                (Some(b'>'), Some(b'>')) => op(self, "&>>"),
                (Some(b'>'), _) => op(self, "&>"),
                _ => op(self, "&"),
            },
            b'|' => match self.at(1) {
                Some(b'|') => op(self, "||"),
                Some(b'&') => self.unsupported("`|&' is not supported; use `2>&1 |'"),
                _ => op(self, "|"),
            },
            b'(' => op(self, "("),
            b')' => op(self, ")"),
            b'<' => match (self.at(1), self.at(2)) {
                (Some(b'<'), Some(b'<')) => op(self, "<<<"),
                (Some(b'<'), Some(b'-')) => op(self, "<<-"),
                (Some(b'<'), _) => op(self, "<<"),
                (Some(b'&'), _) => op(self, "<&"),
                (Some(b'>'), _) => op(self, "<>"),
                (Some(b'('), _) => {
                    self.unsupported("process substitution `<(...)' is not supported")
                }
                _ => op(self, "<"),
            },
            b'>' => match self.at(1) {
                Some(b'>') => op(self, ">>"),
                Some(b'&') => op(self, ">&"),
                Some(b'|') => op(self, ">|"),
                Some(b'(') => self.unsupported("process substitution `>(...)' is not supported"),
                _ => op(self, ">"),
            },
            b'0'..=b'9' => {
                let mut j = self.pos;
                while j < self.s.len() && self.s[j].is_ascii_digit() {
                    j += 1;
                }
                if j < self.s.len() && (self.s[j] == b'<' || self.s[j] == b'>') && j - self.pos < 6
                {
                    let n = std::str::from_utf8(&self.s[self.pos..j])
                        .unwrap()
                        .parse()
                        .unwrap_or(0);
                    self.pos = j;
                    Ok(Tok::Io(n))
                } else {
                    Ok(Tok::Word(self.read_word()?))
                }
            }
            _ => Ok(Tok::Word(self.read_word()?)),
        }
    }

    /// The line of a position, from 1.
    fn line_at(&mut self, pos: usize) -> u32 {
        let pos = pos.min(self.s.len());
        let newlines = |s: &[u8]| s.iter().filter(|c| **c == b'\n').count() as u32;
        if pos >= self.line_pos {
            self.line += newlines(&self.s[self.line_pos..pos]);
        } else {
            self.line -= newlines(&self.s[pos..self.line_pos]);
        }
        self.line_pos = pos;
        self.line
    }

    /// The line of the next token.
    fn here_line(&mut self) -> PR<u32> {
        self.peek()?;
        let pos = self.tok_pos;
        Ok(self.line_at(pos))
    }

    /// Take the bytes of one UTF-8 character at the cursor.
    fn take_char(&mut self, out: &mut Vec<u8>) {
        if let Some(c) = self.cur() {
            out.push(c);
            self.pos += 1;
            if c >= 0x80 {
                while let Some(n) = self.cur() {
                    if n & 0xC0 != 0x80 {
                        break;
                    }
                    out.push(n);
                    self.pos += 1;
                }
            }
        }
    }

    fn read_single_quote(&mut self) -> PR<String> {
        // cursor is after the opening quote
        let start = self.pos;
        while let Some(c) = self.cur() {
            if c == b'\'' {
                let s = String::from_utf8_lossy(&self.s[start..self.pos]).into_owned();
                self.pos += 1;
                return Ok(s);
            }
            self.pos += 1;
        }
        self.lex_err("unterminated single quote")
    }

    fn read_word(&mut self) -> PR<Word> {
        let mut parts: Word = Vec::new();
        let mut lit: Vec<u8> = Vec::new();
        loop {
            let c = match self.cur() {
                None => break,
                Some(c) => c,
            };
            match c {
                b' ' | b'\t' | b'\n' | b'\r' | b';' | b'&' | b'|' | b'<' | b'>' | b')' => break,
                b'(' => {
                    if parts.is_empty() && is_assign_prefix(&lit) {
                        return self.unsupported("arrays are not supported");
                    }
                    break;
                }
                b'\\' => {
                    self.pos += 1;
                    match self.cur() {
                        None => lit.push(b'\\'),
                        Some(b'\n') => self.pos += 1,
                        Some(_) => {
                            flush(&mut parts, &mut lit);
                            let mut ch = Vec::new();
                            self.take_char(&mut ch);
                            push_quoted(&mut parts, String::from_utf8_lossy(&ch).into_owned());
                        }
                    }
                }
                b'\'' => {
                    self.pos += 1;
                    let s = self.read_single_quote()?;
                    flush(&mut parts, &mut lit);
                    push_quoted(&mut parts, s);
                }
                b'"' => {
                    self.pos += 1;
                    flush(&mut parts, &mut lit);
                    let ps = self.read_dq(Some(b'"'))?;
                    parts.push(Part::DQ(ps));
                }
                b'$' => match self.parse_dollar(false)? {
                    Some(p) => {
                        flush(&mut parts, &mut lit);
                        match p {
                            Part::Quoted(s) => push_quoted(&mut parts, s),
                            p => parts.push(p),
                        }
                    }
                    None => lit.push(b'$'),
                },
                b'`' => {
                    flush(&mut parts, &mut lit);
                    let p = self.read_backtick()?;
                    parts.push(p);
                }
                b'~' if parts.is_empty() && (lit.is_empty() || is_assign_prefix(&lit)) => {
                    let mut j = self.pos + 1;
                    while j < self.s.len()
                        && (is_name_char(self.s[j]) || self.s[j] == b'-' || self.s[j] == b'.')
                    {
                        j += 1;
                    }
                    let end_ok = match self.s.get(j) {
                        None => true,
                        Some(c) => b"/ \t\n;&|<>)".contains(c),
                    };
                    if end_ok {
                        flush(&mut parts, &mut lit);
                        let user = String::from_utf8_lossy(&self.s[self.pos + 1..j]).into_owned();
                        parts.push(Part::Tilde(user));
                        self.pos = j;
                    } else {
                        lit.push(b'~');
                        self.pos += 1;
                    }
                }
                _ => {
                    lit.push(c);
                    self.pos += 1;
                }
            }
        }
        flush(&mut parts, &mut lit);
        Ok(parts)
    }

    /// Read double-quoted content. `term` is the closing byte; `None` reads to the end of input.
    fn read_dq(&mut self, term: Option<u8>) -> PR<Vec<Part>> {
        let mut parts: Word = Vec::new();
        let mut lit: Vec<u8> = Vec::new();
        loop {
            let c = match self.cur() {
                None => {
                    if term.is_some() {
                        return self.lex_err("unterminated double quote");
                    }
                    break;
                }
                Some(c) => c,
            };
            if Some(c) == term {
                self.pos += 1;
                break;
            }
            match c {
                b'\\' => match self.at(1) {
                    Some(n @ (b'$' | b'`' | b'\\')) => {
                        lit.push(n);
                        self.pos += 2;
                    }
                    Some(b'"') if term.is_some() => {
                        lit.push(b'"');
                        self.pos += 2;
                    }
                    Some(b'\n') => self.pos += 2,
                    _ => {
                        lit.push(b'\\');
                        self.pos += 1;
                    }
                },
                b'$' => match self.parse_dollar(true)? {
                    Some(p) => {
                        flush(&mut parts, &mut lit);
                        parts.push(p);
                    }
                    None => lit.push(b'$'),
                },
                b'`' => {
                    flush(&mut parts, &mut lit);
                    let p = self.read_backtick()?;
                    parts.push(p);
                }
                _ => {
                    lit.push(c);
                    self.pos += 1;
                }
            }
        }
        flush(&mut parts, &mut lit);
        Ok(parts)
    }

    fn read_backtick(&mut self) -> PR<Part> {
        self.pos += 1;
        let mut body: Vec<u8> = Vec::new();
        loop {
            match self.cur() {
                None => return self.lex_err("unterminated backquote"),
                Some(b'`') => {
                    self.pos += 1;
                    break;
                }
                Some(b'\\') if matches!(self.at(1), Some(b'`') | Some(b'\\') | Some(b'$')) => {
                    body.push(self.at(1).unwrap());
                    self.pos += 2;
                }
                Some(c) => {
                    body.push(c);
                    self.pos += 1;
                }
            }
        }
        let text = String::from_utf8_lossy(&body).into_owned();
        let line = self.line_at(self.pos);
        let lines = body.iter().filter(|c| **c == b'\n').count() as u32;
        let prog = parse_at(&text, line.saturating_sub(lines), self.zsh).map_err(|mut e| {
            e.incomplete = false;
            e
        })?;
        Ok(Part::CmdSub(Rc::new(prog)))
    }

    fn find_arith_end(&self, start: usize) -> Option<usize> {
        let mut depth = 0;
        let mut i = start;
        while i < self.s.len() {
            match self.s[i] {
                b'(' => depth += 1,
                b')' => {
                    if depth == 0 {
                        return if self.s.get(i + 1) == Some(&b')') {
                            Some(i)
                        } else {
                            None
                        };
                    }
                    depth -= 1;
                }
                _ => {}
            }
            i += 1;
        }
        None
    }

    /// The cursor is at `$`. Returns `None` when the `$` is a literal character.
    fn parse_dollar(&mut self, in_dq: bool) -> PR<Option<Part>> {
        match self.at(1) {
            Some(b'(') => {
                if self.at(2) == Some(b'(') {
                    if let Some(end) = self.find_arith_end(self.pos + 3) {
                        let inner = &self.s[self.pos + 3..end];
                        let mut sub = Parser::new(inner);
                        sub.line = self.line_at(self.pos);
                        sub.zsh = self.zsh;
                        let parts = sub.read_dq(None)?;
                        self.pos = end + 2;
                        return Ok(Some(Part::Arith(parts)));
                    }
                }
                self.pos += 2;
                let saved_tok = self.tok.take();
                let saved_pending = std::mem::take(&mut self.pending);
                let prog = self.parse_list()?;
                match self.next()? {
                    Tok::Op(")") => {}
                    t => return Err(self.unexpected(&t)),
                }
                self.pending = saved_pending;
                self.tok = saved_tok;
                Ok(Some(Part::CmdSub(Rc::new(prog))))
            }
            Some(b'{') => {
                self.pos += 2;
                Ok(Some(self.parse_braced(in_dq)?))
            }
            Some(b'\'') if !in_dq => {
                self.pos += 2;
                Ok(Some(Part::Quoted(self.read_ansi_c()?)))
            }
            Some(c) if is_name_start(c) => {
                let start = self.pos + 1;
                let mut j = start;
                while j < self.s.len() && is_name_char(self.s[j]) {
                    j += 1;
                }
                let name = String::from_utf8_lossy(&self.s[start..j]).into_owned();
                self.pos = j;
                Ok(Some(Part::Param(Box::new(ParamExp {
                    name,
                    braced: false,
                    op: ParamOp::Plain,
                }))))
            }
            Some(c) if c.is_ascii_digit() || b"@*#?$!-".contains(&c) => {
                self.pos += 2;
                let name = (c as char).to_string();
                Ok(Some(Part::Param(Box::new(ParamExp {
                    name,
                    braced: false,
                    op: ParamOp::Plain,
                }))))
            }
            _ => {
                self.pos += 1;
                Ok(None)
            }
        }
    }

    fn read_ansi_c(&mut self) -> PR<String> {
        let mut out: Vec<u8> = Vec::new();
        // each backslash keeps the next character, whatever the two mean
        let mut end = self.pos;
        loop {
            match self.s.get(end) {
                None => return self.lex_err("unterminated $'...' quote"),
                Some(b'\'') => break,
                Some(b'\\') => end += 2,
                Some(_) => end += 1,
            }
        }
        let decodes = !AS_IT_STANDS.get();
        let mut keys = Keys::default();
        while self.pos < end {
            let at = self.pos;
            let c = self.s[at];
            let start = out.len();
            if c == b'\\' && decodes && self.key(end, &mut keys, &mut out) {
                continue;
            }
            self.pos += 1;
            match c {
                b'\\' => {
                    let e = match self.cur() {
                        None => return self.lex_err("unterminated $'...' quote"),
                        Some(e) => e,
                    };
                    self.pos += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'r' => out.push(b'\r'),
                        b'a' => out.push(7),
                        b'b' => out.push(8),
                        b'e' | b'E' => out.push(27),
                        b'f' => out.push(12),
                        b'v' => out.push(11),
                        b'0'..=b'7' => {
                            let mut v = (e - b'0') as u32;
                            let mut n = 1;
                            while n < 3 {
                                match self.cur() {
                                    Some(d @ b'0'..=b'7') => {
                                        v = v * 8 + (d - b'0') as u32;
                                        self.pos += 1;
                                        n += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push(v as u8);
                        }
                        b'x' => {
                            let mut v = 0u32;
                            let mut n = 0;
                            while n < 2 {
                                match self.cur().and_then(|d| (d as char).to_digit(16)) {
                                    Some(d) => {
                                        v = v * 16 + d;
                                        self.pos += 1;
                                        n += 1;
                                    }
                                    None => break,
                                }
                            }
                            out.push(v as u8);
                        }
                        b'u' | b'U' => {
                            let max = if e == b'u' { 4 } else { 8 };
                            let mut v = 0u32;
                            let mut n = 0;
                            while n < max {
                                match self.cur().and_then(|d| (d as char).to_digit(16)) {
                                    Some(d) => {
                                        v = v * 16 + d;
                                        self.pos += 1;
                                        n += 1;
                                    }
                                    None => break,
                                }
                            }
                            let ch = char::from_u32(v).unwrap_or('\u{fffd}');
                            let mut b = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut b).as_bytes());
                        }
                        other => self.push_source(other, &mut out),
                    }
                }
                c => self.push_source(c, &mut out),
            }
            // the keys are for one character, but not for one from `\u`
            if c == b'\\' && matches!(self.s.get(at + 1), Some(b'u' | b'U')) {
                continue;
            }
            if let Some(c) = out.get_mut(start) {
                *c = std::mem::take(&mut keys).apply(*c);
            }
        }
        self.pos = end + 1;
        Ok(raw::string(out))
    }

    /// The start of a control character in `$'...'`, at a backslash. In zsh `\C-` or `\C`, and
    /// `\M-` or `\M`, change the character or the escape behind them. bash has `\cX`.
    fn key(&mut self, end: usize, keys: &mut Keys, out: &mut Vec<u8>) -> bool {
        let next = |n: usize| {
            self.s
                .get(self.pos + n)
                .copied()
                .filter(|_| self.pos + n < end)
        };
        match next(1) {
            Some(b'C') if self.zsh => {
                keys.control = true;
                keys.meta_first |= keys.meta;
            }
            Some(b'M') if self.zsh => keys.meta = true,
            Some(b'c') if !self.zsh || self.any_shell => {
                // in zsh the backslash behind `\c` starts an escape
                let Some(c) = next(2).filter(|c| !self.zsh || *c != b'\\') else {
                    return false;
                };
                self.pos += 3;
                out.push(c.to_ascii_uppercase() & 0x1f);
                return true;
            }
            _ => return false,
        }
        self.pos += if next(2) == Some(b'-') { 3 } else { 2 };
        true
    }

    /// The byte `c` of the source, with the cursor after it. `out` holds real bytes, so a
    /// character that stands for a byte (see `raw`) becomes that byte.
    fn push_source(&mut self, c: u8, out: &mut Vec<u8>) {
        match raw::byte_at(&self.s[self.pos - 1..]) {
            Some(b) => {
                out.push(b);
                self.pos += 3;
            }
            None => out.push(c),
        }
    }

    /// The cursor is after `${`.
    fn parse_braced(&mut self, in_dq: bool) -> PR<Part> {
        let mut length = false;
        if self.cur() == Some(b'#') {
            if let Some(n) = self.at(1) {
                if n != b'}' && (is_name_char(n) || b"@*?!$-#".contains(&n)) {
                    length = true;
                    self.pos += 1;
                }
            }
        }
        let name = match self.cur() {
            Some(c) if is_name_start(c) => {
                let start = self.pos;
                while self.cur().map(is_name_char).unwrap_or(false) {
                    self.pos += 1;
                }
                String::from_utf8_lossy(&self.s[start..self.pos]).into_owned()
            }
            Some(c) if c.is_ascii_digit() => {
                let start = self.pos;
                while self.cur().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    self.pos += 1;
                }
                String::from_utf8_lossy(&self.s[start..self.pos]).into_owned()
            }
            Some(c) if b"@*#?$!-".contains(&c) => {
                self.pos += 1;
                (c as char).to_string()
            }
            None => return self.lex_err("unterminated `${'"),
            _ => return self.unsupported("bad substitution"),
        };
        let op = if length {
            ParamOp::Length
        } else {
            match self.cur() {
                Some(b'}') => ParamOp::Plain,
                Some(b':') => match self.at(1) {
                    Some(o @ (b'-' | b'=' | b'?' | b'+')) => {
                        self.pos += 2;
                        let word = self.read_param_word(b"}", in_dq)?;
                        match o {
                            b'-' => ParamOp::Default { colon: true, word },
                            b'=' => ParamOp::Assign { colon: true, word },
                            b'?' => ParamOp::Error { colon: true, word },
                            _ => ParamOp::Alt { colon: true, word },
                        }
                    }
                    _ => {
                        if let Some((mods, end_pos)) = self.try_zsh_modifiers() {
                            self.pos = end_pos;
                            ParamOp::Modify(mods)
                        } else {
                            self.pos += 1;
                            let off = self.read_param_word(b":}", true)?;
                            let len = if self.cur() == Some(b':') {
                                self.pos += 1;
                                Some(self.read_param_word(b"}", true)?)
                            } else {
                                None
                            };
                            ParamOp::Substr { off, len }
                        }
                    }
                },
                Some(o @ (b'-' | b'=' | b'?' | b'+')) => {
                    self.pos += 1;
                    let word = self.read_param_word(b"}", in_dq)?;
                    match o {
                        b'-' => ParamOp::Default { colon: false, word },
                        b'=' => ParamOp::Assign { colon: false, word },
                        b'?' => ParamOp::Error { colon: false, word },
                        _ => ParamOp::Alt { colon: false, word },
                    }
                }
                Some(o @ (b'#' | b'%')) => {
                    let long = self.at(1) == Some(o);
                    self.pos += if long { 2 } else { 1 };
                    let word = self.read_param_word(b"}", false)?;
                    if o == b'#' {
                        ParamOp::TrimPrefix { long, word }
                    } else {
                        ParamOp::TrimSuffix { long, word }
                    }
                }
                Some(b'/') => {
                    let all = self.at(1) == Some(b'/');
                    self.pos += if all { 2 } else { 1 };
                    let anchor = if !all {
                        match self.cur() {
                            Some(b'#') if self.at(1) != Some(b'%') => {
                                self.pos += 1;
                                b'#'
                            }
                            Some(b'%') => {
                                self.pos += 1;
                                b'%'
                            }
                            _ => 0,
                        }
                    } else {
                        0
                    };
                    let pat = self.read_param_word(b"/}", false)?;
                    let rep = if self.cur() == Some(b'/') {
                        self.pos += 1;
                        self.read_param_word(b"}", in_dq)?
                    } else {
                        Vec::new()
                    };
                    ParamOp::Replace {
                        all,
                        anchor,
                        pat,
                        rep,
                    }
                }
                None => return self.lex_err("unterminated `${'"),
                _ => {
                    return self
                        .unsupported("bad substitution (this `${...}' form is not supported)")
                }
            }
        };
        if self.cur() != Some(b'}') {
            if self.cur().is_none() {
                return self.lex_err("unterminated `${'");
            }
            return self.unsupported("bad substitution");
        }
        self.pos += 1;
        Ok(Part::Param(Box::new(ParamExp {
            name,
            braced: true,
            op,
        })))
    }

    /// Read the word of a `${name<op>word}` form up to an unquoted stop byte (not consumed).
    fn read_param_word(&mut self, stops: &[u8], in_dq: bool) -> PR<Word> {
        let mut parts: Word = Vec::new();
        let mut lit: Vec<u8> = Vec::new();
        loop {
            let c = match self.cur() {
                None => return self.lex_err("unterminated `${'"),
                Some(c) => c,
            };
            if stops.contains(&c) {
                break;
            }
            match c {
                b'\\' => {
                    let n = self.at(1);
                    if in_dq && !matches!(n, Some(b'$' | b'`' | b'"' | b'\\' | b'}')) {
                        lit.push(b'\\');
                        self.pos += 1;
                    } else {
                        self.pos += 1;
                        if self.cur() == Some(b'\n') {
                            self.pos += 1;
                        } else if self.cur().is_some() {
                            flush(&mut parts, &mut lit);
                            let mut ch = Vec::new();
                            self.take_char(&mut ch);
                            push_quoted(&mut parts, String::from_utf8_lossy(&ch).into_owned());
                        }
                    }
                }
                b'\'' if !in_dq => {
                    self.pos += 1;
                    let s = self.read_single_quote()?;
                    flush(&mut parts, &mut lit);
                    push_quoted(&mut parts, s);
                }
                b'"' => {
                    self.pos += 1;
                    flush(&mut parts, &mut lit);
                    let ps = self.read_dq(Some(b'"'))?;
                    parts.push(Part::DQ(ps));
                }
                b'$' => match self.parse_dollar(in_dq)? {
                    Some(p) => {
                        flush(&mut parts, &mut lit);
                        parts.push(p);
                    }
                    None => lit.push(b'$'),
                },
                b'`' => {
                    flush(&mut parts, &mut lit);
                    let p = self.read_backtick()?;
                    parts.push(p);
                }
                _ => {
                    lit.push(c);
                    self.pos += 1;
                }
            }
        }
        flush(&mut parts, &mut lit);
        Ok(parts)
    }

    fn read_heredocs(&mut self) -> PR<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let pending = std::mem::take(&mut self.pending);
        for p in pending {
            let mut body: Vec<u8> = Vec::new();
            let mut found = false;
            while self.pos < self.s.len() {
                let end = self.s[self.pos..]
                    .iter()
                    .position(|c| *c == b'\n')
                    .map(|i| self.pos + i)
                    .unwrap_or(self.s.len());
                let mut line = &self.s[self.pos..end];
                self.pos = (end + 1).min(self.s.len());
                if p.strip {
                    while line.first() == Some(&b'\t') {
                        line = &line[1..];
                    }
                }
                if line == &p.delim[..] {
                    found = true;
                    break;
                }
                body.extend_from_slice(line);
                body.push(b'\n');
            }
            if !found {
                return Err(ParseError {
                    msg: format!(
                        "here-document delimiter `{}' not found",
                        String::from_utf8_lossy(&p.delim)
                    ),
                    incomplete: true,
                });
            }
            let word = if p.quoted {
                vec![Part::Quoted(String::from_utf8_lossy(&body).into_owned())]
            } else {
                let mut sub = Parser::new(&body);
                sub.zsh = self.zsh;
                vec![Part::DQ(sub.read_dq(None)?)]
            };
            *p.body.borrow_mut() = word;
        }
        Ok(())
    }

    // ---------- parser ----------

    fn kw(&mut self) -> PR<Option<&'static str>> {
        if let Tok::Word(w) = self.peek()? {
            if let [Part::Lit(s)] = w.as_slice() {
                for k in RESERVED {
                    if s == k {
                        return Ok(Some(k));
                    }
                }
            }
        }
        Ok(None)
    }

    fn expect_kw(&mut self, k: &str) -> PR<()> {
        if self.kw()?.map(|x| x == k).unwrap_or(false) {
            self.next()?;
            return Ok(());
        }
        let t = self.next()?;
        let mut e = self.unexpected(&t);
        e.msg.push_str(&format!(" (expected `{k}')"));
        Err(e)
    }

    fn expect_op(&mut self, o: &str) -> PR<()> {
        match self.next()? {
            Tok::Op(x) if x == o => Ok(()),
            t => {
                let mut e = self.unexpected(&t);
                e.msg.push_str(&format!(" (expected `{o}')"));
                Err(e)
            }
        }
    }

    fn skip_newlines(&mut self) -> PR<()> {
        while matches!(self.peek()?, Tok::Newline) {
            self.next()?;
        }
        Ok(())
    }

    pub fn parse_list(&mut self) -> PR<Program> {
        let mut items = Vec::new();
        loop {
            self.skip_newlines()?;
            match self.peek()? {
                Tok::Eof | Tok::Op(")") | Tok::Op(";;") => break,
                _ => {}
            }
            if let Some(k) = self.kw()? {
                if CLOSERS.contains(&k) {
                    break;
                }
            }
            let andor = self.parse_and_or()?;
            let mut bg = false;
            let sep = match self.peek()? {
                Tok::Op(";") => true,
                Tok::Op("&") => {
                    bg = true;
                    true
                }
                Tok::Newline => false,
                _ => {
                    items.push(ListItem { andor, bg });
                    break;
                }
            };
            if sep {
                self.next()?;
            }
            items.push(ListItem { andor, bg });
        }
        Ok(Program {
            items,
            control_text: None,
            diskutil_text: None,
        })
    }

    fn parse_and_or(&mut self) -> PR<AndOr> {
        let first = self.parse_pipeline()?;
        let mut rest = Vec::new();
        loop {
            let is_and = match self.peek()? {
                Tok::Op("&&") => true,
                Tok::Op("||") => false,
                _ => break,
            };
            self.next()?;
            self.skip_newlines()?;
            rest.push((is_and, self.parse_pipeline()?));
        }
        Ok(AndOr { first, rest })
    }

    fn parse_pipeline(&mut self) -> PR<Pipeline> {
        let mut negate = false;
        let mut bangs = 0;
        while self.kw()? == Some("!") {
            self.next()?;
            negate = !negate;
            bangs += 1;
        }
        let mut cmds = vec![self.parse_command()?];
        while matches!(self.peek()?, Tok::Op("|")) {
            self.next()?;
            self.skip_newlines()?;
            cmds.push(self.parse_command()?);
        }
        Ok(Pipeline {
            negate,
            bangs,
            cmds,
        })
    }

    fn is_redir_start(t: &Tok) -> bool {
        match t {
            Tok::Io(_) => true,
            Tok::Op(o) => matches!(
                *o,
                "<" | ">" | ">>" | "<<" | "<<-" | "<<<" | "<&" | ">&" | "<>" | ">|" | "&>" | "&>>"
            ),
            _ => false,
        }
    }

    fn parse_redirect(&mut self) -> PR<Redirect> {
        let line = self.here_line()?;
        let fd = match self.peek()? {
            Tok::Io(n) => {
                let n = *n;
                self.next()?;
                Some(n)
            }
            _ => None,
        };
        let o = match self.next()? {
            Tok::Op(o) => o,
            t => return Err(self.unexpected(&t)),
        };
        let op = match o {
            "<" => RedirOp::In,
            ">" | ">|" => RedirOp::Out,
            ">>" => RedirOp::Append,
            "<&" => RedirOp::DupIn,
            ">&" => RedirOp::DupOut,
            "<>" => RedirOp::ReadWrite,
            "<<" | "<<-" => RedirOp::HereDoc,
            "<<<" => RedirOp::HereStr,
            "&>" => RedirOp::OutErr,
            "&>>" => RedirOp::AppendOutErr,
            _ => return Err(self.unexpected(&Tok::Op(o))),
        };
        let word = match self.next()? {
            Tok::Word(w) => w,
            t => return Err(self.unexpected(&t)),
        };
        let mut here = None;
        if op == RedirOp::HereDoc {
            let mut quoted = false;
            let mut delim = String::new();
            for p in &word {
                match p {
                    Part::Lit(s) => delim.push_str(s),
                    Part::Quoted(s) => {
                        quoted = true;
                        delim.push_str(s);
                    }
                    Part::DQ(ps) => {
                        quoted = true;
                        for q in ps {
                            if let Part::Lit(s) = q {
                                delim.push_str(s);
                            }
                        }
                    }
                    _ => return self.unsupported("here-document delimiter must be a literal word"),
                }
            }
            let body = Rc::new(RefCell::new(Vec::new()));
            self.pending.push(Pending {
                delim: delim.into_bytes(),
                strip: o == "<<-",
                quoted,
                body: body.clone(),
            });
            here = Some(body);
        }
        Ok(Redirect {
            line,
            fd,
            op,
            word,
            here,
        })
    }

    fn parse_redirects(&mut self) -> PR<Vec<Redirect>> {
        let mut redirs = Vec::new();
        while Self::is_redir_start(self.peek()?) {
            redirs.push(self.parse_redirect()?);
        }
        Ok(redirs)
    }

    fn parse_command(&mut self) -> PR<Command> {
        let line = self.here_line()?;
        // the redirections of a compound command have the line where it starts
        let at = |mut redirs: Vec<Redirect>| {
            for r in &mut redirs {
                r.line = line;
            }
            redirs
        };
        if matches!(self.peek()?, Tok::Op("(")) {
            if self.cur() == Some(b'(') {
                return self.unsupported("`(( ... ))' is not supported; use `$(( ... ))'");
            }
            self.next()?;
            let p = self.parse_list()?;
            self.expect_op(")")?;
            let redirs = at(self.parse_redirects()?);
            return Ok(Command::Compound(Compound::Subshell(p), redirs));
        }
        if self.zsh
            && matches!(
                self.peek()?,
                Tok::Word(w) if matches!(w.as_slice(), [Part::Lit(s)] if s == "[[")
            )
        {
            self.next()?;
            let expr = self.parse_cond_or()?;
            self.skip_newlines()?;
            match self.next()? {
                Tok::Word(w) if matches!(w.as_slice(), [Part::Lit(s)] if s == "]]") => {}
                t => {
                    let mut e = self.unexpected(&t);
                    e.msg.push_str(" (expected `]]')");
                    return Err(e);
                }
            }
            let redirs = at(self.parse_redirects()?);
            return Ok(Command::Compound(
                Compound::Cond {
                    line,
                    expr: Box::new(expr),
                },
                redirs,
            ));
        }
        if let Some(k) = self.kw()? {
            let c = match k {
                "{" => {
                    self.next()?;
                    let p = self.parse_list()?;
                    self.expect_kw("}")?;
                    Compound::Brace(p)
                }
                "if" => {
                    self.next()?;
                    let mut conds = Vec::new();
                    let mut els = None;
                    loop {
                        let c = self.parse_list()?;
                        self.expect_kw("then")?;
                        let b = self.parse_list()?;
                        conds.push((c, b));
                        match self.kw()? {
                            Some("elif") => {
                                self.next()?;
                            }
                            Some("else") => {
                                self.next()?;
                                els = Some(self.parse_list()?);
                                self.expect_kw("fi")?;
                                break;
                            }
                            _ => {
                                self.expect_kw("fi")?;
                                break;
                            }
                        }
                    }
                    Compound::If { conds, els }
                }
                "while" | "until" => {
                    self.next()?;
                    let cond = self.parse_list()?;
                    self.expect_kw("do")?;
                    let body = self.parse_list()?;
                    self.expect_kw("done")?;
                    Compound::While {
                        until: k == "until",
                        cond,
                        body,
                    }
                }
                "for" => {
                    self.next()?;
                    let var = match self.next()? {
                        Tok::Word(w) => match w.as_slice() {
                            [Part::Lit(s)] if is_name(s) => s.clone(),
                            _ => return self.unsupported("bad variable name in `for'"),
                        },
                        t => return Err(self.unexpected(&t)),
                    };
                    self.skip_newlines()?;
                    let mut words = None;
                    if self.kw()? == Some("in") {
                        self.next()?;
                        let mut ws = Vec::new();
                        while let Tok::Word(_) = self.peek()? {
                            if let Tok::Word(w) = self.next()? {
                                ws.push(w);
                            }
                        }
                        words = Some(ws);
                    }
                    if matches!(self.peek()?, Tok::Op(";")) {
                        self.next()?;
                    }
                    self.skip_newlines()?;
                    self.expect_kw("do")?;
                    let body = self.parse_list()?;
                    self.expect_kw("done")?;
                    Compound::For {
                        var,
                        line,
                        words,
                        body,
                    }
                }
                "case" => {
                    self.next()?;
                    let word = match self.next()? {
                        Tok::Word(w) => w,
                        t => return Err(self.unexpected(&t)),
                    };
                    self.skip_newlines()?;
                    self.expect_kw("in")?;
                    let mut arms = Vec::new();
                    loop {
                        self.skip_newlines()?;
                        if self.kw()? == Some("esac") {
                            self.next()?;
                            break;
                        }
                        if matches!(self.peek()?, Tok::Op("(")) {
                            self.next()?;
                        }
                        let mut pats = Vec::new();
                        loop {
                            match self.next()? {
                                Tok::Word(w) => pats.push(w),
                                t => return Err(self.unexpected(&t)),
                            }
                            match self.next()? {
                                Tok::Op("|") => {}
                                Tok::Op(")") => break,
                                t => return Err(self.unexpected(&t)),
                            }
                        }
                        let body = self.parse_list()?;
                        arms.push((pats, body));
                        self.skip_newlines()?;
                        if matches!(self.peek()?, Tok::Op(";;")) {
                            self.next()?;
                        } else {
                            self.skip_newlines()?;
                            self.expect_kw("esac")?;
                            break;
                        }
                    }
                    Compound::Case { line, word, arms }
                }
                _ => {
                    let t = self.next()?;
                    return Err(self.unexpected(&t));
                }
            };
            let redirs = at(self.parse_redirects()?);
            return Ok(Command::Compound(c, redirs));
        }
        self.parse_simple()
    }

    fn parse_simple(&mut self) -> PR<Command> {
        let mut sc = SimpleCmd {
            line: self.here_line()?,
            ..Default::default()
        };
        loop {
            if Self::is_redir_start(self.peek()?) {
                sc.redirs.push(self.parse_redirect()?);
                continue;
            }
            match self.peek()? {
                Tok::Word(_) => {}
                Tok::Op("(")
                    if sc.words.len() == 1 && sc.assigns.is_empty() && sc.redirs.is_empty() =>
                {
                    let name = match sc.words[0].as_slice() {
                        [Part::Lit(s)] => s.clone(),
                        _ => return self.unsupported("bad function name"),
                    };
                    self.next()?;
                    self.expect_op(")")?;
                    self.skip_newlines()?;
                    let body = self.parse_command()?;
                    return Ok(Command::FuncDef(name, Rc::new(body), sc.line));
                }
                _ => break,
            }
            let mut w = match self.next()? {
                Tok::Word(w) => w,
                _ => unreachable!(),
            };
            if sc.words.is_empty() {
                if let Some(Part::Lit(first)) = w.first() {
                    if let Some(eq) = first.find('=') {
                        if is_name(&first[..eq]) {
                            let name = first[..eq].to_string();
                            let rest = first[eq + 1..].to_string();
                            if rest.is_empty() {
                                w.remove(0);
                            } else {
                                w[0] = Part::Lit(rest);
                            }
                            sc.assigns.push((name, w));
                            continue;
                        }
                        if first[..eq].ends_with('+') && is_name(&first[..eq - 1]) {
                            return self.unsupported("`+=' assignment is not supported");
                        }
                    }
                    if w.len() == 1 {
                        match first.as_str() {
                            "[[" => {
                                return self
                                    .unsupported("`[[ ... ]]' is not supported; use `[ ... ]'")
                            }
                            "function" => return self.unsupported(
                                "the `function' keyword is not supported; use `name() { ...; }'",
                            ),
                            "select" => return self.unsupported("`select' is not supported"),
                            _ => {}
                        }
                        if first.starts_with("((") {
                            return self
                                .unsupported("`(( ... ))' is not supported; use `$(( ... ))'");
                        }
                    }
                }
            }
            sc.words.push(w);
        }
        if sc.words.is_empty() && sc.assigns.is_empty() && sc.redirs.is_empty() {
            let t = self.next()?;
            return Err(self.unexpected(&t));
        }
        Ok(Command::Simple(sc))
    }

    /// Recognize proven zsh parameter modifiers starting at `self.pos` (which points at `:`):
    /// one or more `:l`, `:u`, `:t`, `:h`, `:e`, `:r` followed immediately by `}`.
    fn try_zsh_modifiers(&self) -> Option<(Vec<u8>, usize)> {
        if !self.zsh {
            return None;
        }
        let mut mods = Vec::new();
        let mut p = self.pos;
        while self.s.get(p) == Some(&b':') {
            let m = *self.s.get(p + 1)?;
            if !matches!(m, b'l' | b'u' | b't' | b'h' | b'e' | b'r') {
                return None;
            }
            mods.push(m);
            p += 2;
        }
        if !mods.is_empty() && self.s.get(p) == Some(&b'}') {
            Some((mods, p))
        } else {
            None
        }
    }

    // ---------- `[[ ... ]]` conditional expressions ----------

    fn peek_cond_binop(&mut self) -> PR<Option<String>> {
        match self.peek()? {
            Tok::Op("<") => Ok(Some("<".into())),
            Tok::Op(">") => Ok(Some(">".into())),
            Tok::Word(w) => match w.as_slice() {
                [Part::Lit(op)]
                    if matches!(
                        op.as_str(),
                        "==" | "="
                            | "!="
                            | "=~"
                            | "-eq"
                            | "-ne"
                            | "-lt"
                            | "-le"
                            | "-gt"
                            | "-ge"
                            | "-nt"
                            | "-ot"
                            | "-ef"
                    ) =>
                {
                    Ok(Some(op.clone()))
                }
                _ => Ok(None),
            },
            _ => Ok(None),
        }
    }

    fn parse_cond_or(&mut self) -> PR<CondExpr> {
        let mut lhs = self.parse_cond_and()?;
        loop {
            self.skip_newlines()?;
            if matches!(self.peek()?, Tok::Op("||")) {
                self.next()?;
                let rhs = self.parse_cond_and()?;
                lhs = CondExpr::Or(Box::new(lhs), Box::new(rhs));
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_cond_and(&mut self) -> PR<CondExpr> {
        let mut lhs = self.parse_cond_not()?;
        loop {
            self.skip_newlines()?;
            if matches!(self.peek()?, Tok::Op("&&")) {
                self.next()?;
                let rhs = self.parse_cond_not()?;
                lhs = CondExpr::And(Box::new(lhs), Box::new(rhs));
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_cond_not(&mut self) -> PR<CondExpr> {
        self.skip_newlines()?;
        if matches!(
            self.peek()?,
            Tok::Word(w) if matches!(w.as_slice(), [Part::Lit(s)] if s == "!")
        ) {
            let bang = match self.next()? {
                Tok::Word(w) => w,
                _ => unreachable!(),
            };
            // `[[ ! == ! ]]` treats `!` as LHS operand; otherwise `!` negates the next condition.
            if let Some(op) = self.peek_cond_binop()? {
                self.next()?;
                self.skip_newlines()?;
                let rhs = match self.next()? {
                    Tok::Word(w) => w,
                    t => return Err(self.unexpected(&t)),
                };
                return Ok(CondExpr::Binary(bang, op, rhs));
            }
            return Ok(CondExpr::Not(Box::new(self.parse_cond_not()?)));
        }
        if matches!(self.peek()?, Tok::Op("(")) {
            self.next()?;
            let e = self.parse_cond_or()?;
            self.skip_newlines()?;
            self.expect_op(")")?;
            return Ok(e);
        }
        self.parse_cond_atom()
    }

    fn parse_cond_atom(&mut self) -> PR<CondExpr> {
        self.skip_newlines()?;
        let w1 = match self.next()? {
            Tok::Word(w) => {
                if matches!(w.as_slice(), [Part::Lit(s)] if s == "]]") {
                    return Err(self.unexpected(&Tok::Word(w)));
                }
                w
            }
            t => return Err(self.unexpected(&t)),
        };
        if let Some(op) = self.peek_cond_binop()? {
            self.next()?;
            self.skip_newlines()?;
            let w2 = match self.next()? {
                Tok::Word(w) => w,
                t => return Err(self.unexpected(&t)),
            };
            return Ok(CondExpr::Binary(w1, op, w2));
        }
        if let [Part::Lit(op)] = w1.as_slice() {
            let b = op.as_bytes();
            if b.len() == 2 && b[0] == b'-' && b[1].is_ascii_alphabetic() {
                let is_operand = matches!(
                    self.peek()?,
                    Tok::Word(w) if !matches!(w.as_slice(), [Part::Lit(s)] if s == "]]")
                );
                if is_operand {
                    let op = op.clone();
                    let w2 = match self.next()? {
                        Tok::Word(w) => w,
                        _ => unreachable!(),
                    };
                    return Ok(CondExpr::Unary(op, w2));
                }
            }
        }
        Ok(CondExpr::Word(w1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_edge_syntax_escapes_and_errors() {
        // Here-doc with no body -> incomplete error
        assert!(parse("cat <<EOF").unwrap_err().incomplete);
        // Here-doc with double-quoted delimiter & non-literal delimiter error
        assert!(parse("cat <<\"EOF\"\nhi\nEOF\n").is_ok());
        assert!(parse("cat <<$DELIM\nhi\n").is_err());

        // Redirections: `<>`, `>|`, process substitution `>(...)`, missing target
        assert!(parse("cat <> /tmp/x >| /tmp/y").is_ok());
        assert!(parse("cat >(wc)").is_err());
        assert!(parse("cat >").is_err());
        assert!(parse("cat 2>").is_err());
        assert!(parse("echo hi; >").is_err());

        // Multibyte UTF-8, trailing backslash, tilde in word, DQ line continuation & backtick
        assert!(parse("echo café \\").is_ok());
        assert!(parse("echo a~b \"line\\\ncont `echo \\`hi\\` \\$x`\"").is_ok());
        assert!(parse("echo `unterminated").is_err());
        assert!(parse("echo `if true; then`").is_err());
        assert!(parse("echo $((1 + (2))").is_err());

        // ANSI-C `$'...'` escapes (octal, hex, unicode, control, unterminated)
        assert!(parse("echo $'\\r\\a\\b\\e\\E\\f\\v\\101\\x42\\u0043\\U0001F600'").is_ok());
        assert!(parse("echo $'unterminated").is_err());
        assert!(parse("echo $'bad\\").is_err());

        // Parameter expansions: `=`, `+`, escaped chars, DQ, `$`, backtick, unterminated & bad sub
        assert!(parse("echo ${a=1} ${a+2} ${a:-\"x\"`echo y`\\$\\a}").is_ok());
        assert!(parse("echo ${").is_err());
        assert!(parse("echo ${+}").is_err());
        assert!(parse("echo ${a").is_err());
        assert!(parse("echo ${a@}").is_err());
        assert!(parse("echo ${a:-").is_err());

        // Compound errors: `for`, `case`, `(( ... ))`, bad func name, `[[ ... ]]`
        assert!(parse("for 1bad in a; do :; done").is_err());
        assert!(parse("for; do :; done").is_err());
        assert!(parse("for x in a; echo hi").is_err());
        assert!(parse("case x in a) echo 1;; esac").is_ok());
        assert!(parse("case x in a) echo 1\nesac").is_ok());
        assert!(parse("case x; esac").is_err());
        assert!(parse("case x in ) ;; esac").is_err());
        assert!(parse("case x in a) echo 1; ) esac").is_err());
        assert!(parse("$x() { :; }").is_err());
        assert!(parse("(( 1 + 1 ))").is_err());
        assert!(parse("echo\n)").is_err());

        // Zsh `[[ ... ]]` edges: `! == x`, missing `]]`, bad token, invalid zsh modifier
        assert!(parse_zsh("[[ ! == foo ]]").is_ok());
        assert!(parse_zsh("[[ -n a").is_err());
        assert!(parse_zsh("[[ ; ]]").is_err());
        assert!(parse_zsh("[[ ! ; ]]").is_err());
        assert!(parse_zsh("[[ ( -n a ) ]]").is_ok());
        assert!(parse_zsh("[[ ( -n a").is_err());
        assert!(parse_zsh("echo ${a:z}").is_ok());

        // Close split gaps in `parser.rs`: comments, line continuations, heredocs (`<<-`),
        // here-strings (`<<<`), compound forms (if/elif/else, while, until, for, brace, subshell,
        // pipelines, `!`, `&&`/`||`, `&`), DQ escapes, param words with single quotes.
        assert!(parse("# comment\necho a\\\nb \"\\$\\`\\\\\\\"\" ${x:-'sq'}").is_ok());
        assert!(parse("cat <<-EOF\n\thello\n\tEOF\n").is_ok());
        assert!(parse("cat <<< 'hi'").is_ok());
        assert!(parse("if true; then echo 1; elif false; then echo 2; else echo 3; fi").is_ok());
        assert!(parse("while false; do :; done; until true; do :; done").is_ok());
        assert!(parse("for i; do echo $i; done; (echo sub) & ! true | false").is_ok());
        assert!(parse_zsh("[[ a == b && ( ! -z c || d != e ) ]]").is_ok());
        // Wave M + P + Q: `read_ansi_c` + unquoted/DQ `take_char` UTF-8 + `parse_command` unexpected token & case/brace
        assert!(parse("echo $'a\\nb\\tc\\1z\\x4z\\u41' '中文😀' café 中文 😀 \"中文😀\"").is_ok());
        assert!(parse("echo ${a=1} ${a+2} ${a:=3} ${a:+4}").is_ok());
        assert!(parse("echo a; )").is_err());
        assert!(parse("echo a; ;;").is_err());
        assert!(parse("case x in a|b) echo 1;; esac").is_ok());
    }
}

#[cfg(test)]
mod says_diskutil_tests {
    #[test]
    fn the_word_is_found_at_each_place() {
        for before in 0..200 {
            for after in [0, 1, 70] {
                let text = format!("{}diskutil{}", "x".repeat(before), "y".repeat(after));
                assert!(super::says_diskutil(text.as_bytes()), "{before} {after}");
                assert!(!super::says_diskutil(&text.as_bytes()[..before + 7]));
            }
        }
    }
}

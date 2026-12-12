//! A small regular expression engine for the in-process `grep` and `sed`.
//!
//! It accepts a part of POSIX basic and extended syntax that means the same in every
//! `grep` and `sed`: literals, `.`, bracket expressions, `^`, `$`, `*`, and in extended
//! syntax `+`, `?`, `{n,m}`, `|` and groups. For anything else `compile` returns `None`
//! and the caller starts the real program.
//!
//! The pattern becomes a small program for a set of threads (Thompson's construction),
//! so the time is linear in the text. A search gives the leftmost match and, of the
//! matches that start there, the longest: the POSIX rule.

#[derive(Clone)]
enum Node {
    Byte(u8),
    Any,
    /// The set, and true if it is a negated set.
    Class(Box<[bool; 256]>, bool),
    Bol,
    Eol,
    Cat(Vec<Node>),
    Alt(Vec<Node>),
    Rep(Box<Node>, u32, Option<u32>),
}

enum Inst {
    Byte(u8),
    Any,
    Class(Box<[bool; 256]>, bool),
    Split(usize, usize),
    Jmp(usize),
    Bol,
    Eol,
    Match,
}

pub struct Regex {
    prog: Vec<Inst>,
    /// The pattern can match the empty string.
    pub nullable: bool,
    /// `.` and a negated set take one UTF-8 character, not one byte.
    utf8: bool,
    /// Bytes that a match can start with; `None` if any byte, or if the match can be empty.
    first: Option<Box<[bool; 256]>>,
}

struct Parser<'a> {
    b: &'a [u8],
    pos: usize,
    ere: bool,
    icase: bool,
}

fn is_punct(c: u8) -> bool {
    c.is_ascii_punctuation()
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    fn byte(&self, c: u8) -> Node {
        if self.icase && c.is_ascii_alphabetic() {
            let mut set = Box::new([false; 256]);
            set[c.to_ascii_lowercase() as usize] = true;
            set[c.to_ascii_uppercase() as usize] = true;
            Node::Class(set, false)
        } else {
            Node::Byte(c)
        }
    }

    fn bracket(&mut self) -> Option<Node> {
        // after `[`
        let mut set = Box::new([false; 256]);
        let negated = self.peek() == Some(b'^');
        if negated {
            self.pos += 1;
        }
        let mut first = true;
        loop {
            let c = self.peek()?;
            self.pos += 1;
            if c == b']' && !first {
                break;
            }
            first = false;
            if c == b'[' {
                match self.peek() {
                    Some(b':') => {
                        let rest = &self.b[self.pos + 1..];
                        let end = rest.windows(2).position(|w| w == b":]")?;
                        let name = &rest[..end];
                        let f: fn(u8) -> bool = match name {
                            b"alpha" => |c| c.is_ascii_alphabetic(),
                            b"digit" => |c| c.is_ascii_digit(),
                            b"alnum" => |c| c.is_ascii_alphanumeric(),
                            b"upper" => |c| c.is_ascii_uppercase(),
                            b"lower" => |c| c.is_ascii_lowercase(),
                            b"space" => |c| matches!(c, b' ' | 9..=13),
                            b"blank" => |c| c == b' ' || c == b'\t',
                            b"punct" => |c| c.is_ascii_punctuation(),
                            b"xdigit" => |c| c.is_ascii_hexdigit(),
                            _ => return None,
                        };
                        for k in 0..128u8 {
                            if f(k) {
                                set[k as usize] = true;
                            }
                        }
                        self.pos += 1 + end + 2;
                        continue;
                    }
                    Some(b'.') | Some(b'=') => return None,
                    _ => {}
                }
            }
            // a range `a-b`; `-` before `]` is a literal
            if self.peek() == Some(b'-') && self.b.get(self.pos + 1).map_or(false, |n| *n != b']') {
                let hi = self.b[self.pos + 1];
                if hi < c || hi == b'[' {
                    return None;
                }
                self.pos += 2;
                for k in c..=hi {
                    set[k as usize] = true;
                }
            } else {
                set[c as usize] = true;
            }
        }
        if self.icase {
            for k in b'a'..=b'z' {
                let u = k.to_ascii_uppercase();
                if set[k as usize] || set[u as usize] {
                    set[k as usize] = true;
                    set[u as usize] = true;
                }
            }
        }
        if negated {
            for v in set.iter_mut() {
                *v = !*v;
            }
        }
        Some(Node::Class(set, negated))
    }

    fn escape(&mut self) -> Option<Node> {
        // after `\`
        let c = self.peek()?;
        self.pos += 1;
        if !is_punct(c) {
            return None; // \w, \b, \1, \n and others: not the same everywhere
        }
        if !self.ere && b"(){}|+?<>'`".contains(&c) {
            return None;
        }
        if self.ere && b"<>'`".contains(&c) {
            return None;
        }
        Some(self.byte(c))
    }

    // ----- extended syntax -----

    fn ere_alt(&mut self, depth: u32) -> Option<Node> {
        let mut branches = vec![self.ere_cat(depth)?];
        while self.peek() == Some(b'|') {
            self.pos += 1;
            branches.push(self.ere_cat(depth)?);
        }
        Some(if branches.len() == 1 { branches.pop().unwrap() } else { Node::Alt(branches) })
    }

    fn ere_cat(&mut self, depth: u32) -> Option<Node> {
        let mut items = Vec::new();
        loop {
            let c = match self.peek() {
                None => break,
                Some(b'|') => break,
                Some(b')') if depth > 0 => break,
                Some(c) => c,
            };
            self.pos += 1;
            let atom = match c {
                b'(' => {
                    if depth > 20 {
                        return None;
                    }
                    let inner = self.ere_alt(depth + 1)?;
                    if self.peek() != Some(b')') {
                        return None;
                    }
                    self.pos += 1;
                    inner
                }
                b')' | b'*' | b'+' | b'?' | b'{' => return None,
                b'[' => self.bracket()?,
                b'.' => Node::Any,
                b'^' => Node::Bol,
                b'$' => Node::Eol,
                b'\\' => self.escape()?,
                c => self.byte(c),
            };
            let atom = match self.peek() {
                Some(q @ (b'*' | b'+' | b'?' | b'{')) => {
                    if matches!(atom, Node::Bol | Node::Eol) {
                        return None;
                    }
                    self.pos += 1;
                    let (min, max) = match q {
                        b'*' => (0, None),
                        b'+' => (1, None),
                        b'?' => (0, Some(1)),
                        _ => self.interval()?,
                    };
                    if matches!(self.peek(), Some(b'*' | b'+' | b'?' | b'{')) {
                        return None;
                    }
                    Node::Rep(Box::new(atom), min, max)
                }
                _ => atom,
            };
            items.push(atom);
        }
        if items.is_empty() {
            return None; // an empty branch
        }
        Some(if items.len() == 1 { items.pop().unwrap() } else { Node::Cat(items) })
    }

    /// `n}`, `n,}` or `n,m}` after `{`.
    fn interval(&mut self) -> Option<(u32, Option<u32>)> {
        let num = |p: &mut Self| -> Option<u32> {
            let start = p.pos;
            while p.peek().map_or(false, |c| c.is_ascii_digit()) {
                p.pos += 1;
            }
            if p.pos == start || p.pos - start > 3 {
                return None;
            }
            std::str::from_utf8(&p.b[start..p.pos]).ok()?.parse().ok()
        };
        let min = num(self)?;
        let max = match self.peek()? {
            b'}' => Some(min),
            b',' => {
                self.pos += 1;
                if self.peek()? == b'}' {
                    None
                } else {
                    Some(num(self)?)
                }
            }
            _ => return None,
        };
        if self.peek()? != b'}' {
            return None;
        }
        self.pos += 1;
        if min > 60 || max.map_or(false, |m| m > 60 || m < min) {
            return None;
        }
        Some((min, max))
    }

    // ----- basic syntax -----

    fn bre(&mut self) -> Option<Node> {
        let mut items: Vec<Node> = Vec::new();
        while let Some(c) = self.peek() {
            self.pos += 1;
            let atom = match c {
                b'^' => {
                    if self.pos != 1 {
                        return None;
                    }
                    items.push(Node::Bol);
                    continue;
                }
                b'$' => {
                    if self.pos != self.b.len() {
                        return None;
                    }
                    items.push(Node::Eol);
                    continue;
                }
                b'*' => {
                    match items.pop() {
                        Some(Node::Bol) | Some(Node::Rep(..)) | None => return None,
                        Some(prev) => items.push(Node::Rep(Box::new(prev), 0, None)),
                    }
                    continue;
                }
                b'[' => self.bracket()?,
                b'.' => Node::Any,
                b'\\' => self.escape()?,
                c => self.byte(c),
            };
            items.push(atom);
        }
        if items.is_empty() {
            return None;
        }
        Some(Node::Cat(items))
    }
}

fn nullable(n: &Node) -> bool {
    match n {
        Node::Byte(_) | Node::Any | Node::Class(..) => false,
        Node::Bol | Node::Eol => true,
        Node::Cat(items) => items.iter().all(nullable),
        Node::Alt(items) => items.iter().any(nullable),
        Node::Rep(inner, min, _) => *min == 0 || nullable(inner),
    }
}

/// Add to `set` the bytes that a match of `n` can start with. Returns false if the
/// set is not known (the node can match with no byte, or with any byte).
fn first_bytes(n: &Node, set: &mut [bool; 256]) -> bool {
    match n {
        Node::Byte(c) => {
            set[*c as usize] = true;
            true
        }
        Node::Class(s, _) => {
            for (k, v) in s.iter().enumerate() {
                if *v {
                    set[k] = true;
                }
            }
            true
        }
        Node::Any | Node::Bol | Node::Eol => false,
        Node::Cat(items) => match items.first() {
            Some(f) if !nullable(f) => first_bytes(f, set),
            _ => false,
        },
        Node::Alt(items) => items.iter().all(|i| !nullable(i) && first_bytes(i, set)),
        Node::Rep(inner, min, _) => *min > 0 && !nullable(inner) && first_bytes(inner, set),
    }
}

fn emit(n: &Node, prog: &mut Vec<Inst>) {
    match n {
        Node::Byte(c) => prog.push(Inst::Byte(*c)),
        Node::Any => prog.push(Inst::Any),
        Node::Class(s, neg) => prog.push(Inst::Class(s.clone(), *neg)),
        Node::Bol => prog.push(Inst::Bol),
        Node::Eol => prog.push(Inst::Eol),
        Node::Cat(items) => {
            for i in items {
                emit(i, prog);
            }
        }
        Node::Alt(items) => {
            let mut jumps = Vec::new();
            for (k, i) in items.iter().enumerate() {
                if k + 1 < items.len() {
                    let split = prog.len();
                    prog.push(Inst::Split(split + 1, 0));
                    emit(i, prog);
                    jumps.push(prog.len());
                    prog.push(Inst::Jmp(0));
                    let next = prog.len();
                    prog[split] = Inst::Split(split + 1, next);
                } else {
                    emit(i, prog);
                }
            }
            let end = prog.len();
            for j in jumps {
                prog[j] = Inst::Jmp(end);
            }
        }
        Node::Rep(inner, min, max) => {
            for _ in 0..*min {
                emit(inner, prog);
            }
            match max {
                None => {
                    let split = prog.len();
                    prog.push(Inst::Split(split + 1, 0));
                    emit(inner, prog);
                    prog.push(Inst::Jmp(split));
                    let end = prog.len();
                    prog[split] = Inst::Split(split + 1, end);
                }
                Some(max) => {
                    let mut splits = Vec::new();
                    for _ in *min..*max {
                        splits.push(prog.len());
                        prog.push(Inst::Split(prog.len() + 1, 0));
                        emit(inner, prog);
                    }
                    let end = prog.len();
                    for s in splits {
                        prog[s] = Inst::Split(s + 1, end);
                    }
                }
            }
        }
    }
}

/// Compile a pattern. `None`: the pattern is outside the part that rush supports.
pub fn compile(pat: &str, ere: bool, icase: bool, utf8: bool) -> Option<Regex> {
    if pat.is_empty() || !pat.is_ascii() || pat.bytes().any(|c| c == b'\n' || c == 0) {
        return None;
    }
    let mut p = Parser { b: pat.as_bytes(), pos: 0, ere, icase };
    let node = if ere { p.ere_alt(0)? } else { p.bre()? };
    if p.pos != p.b.len() {
        return None;
    }
    let mut prog = Vec::new();
    emit(&node, &mut prog);
    prog.push(Inst::Match);
    if prog.len() > 4000 {
        return None;
    }
    let nullable = nullable(&node);
    let mut set = Box::new([false; 256]);
    let first = if !nullable && first_bytes(&node, &mut set) { Some(set) } else { None };
    Some(Regex { prog, nullable, utf8, first })
}

/// A set of threads: (instruction, bytes of the current character still to skip).
struct Threads {
    list: Vec<(usize, u8)>,
    seen: Vec<u32>,
    stamp: u32,
}

impl Threads {
    fn new(n: usize) -> Threads {
        Threads { list: Vec::with_capacity(n), seen: vec![0; n * 4], stamp: 0 }
    }
    fn clear(&mut self) {
        self.list.clear();
        self.stamp += 1;
    }
}

fn char_len(text: &[u8], at: usize) -> u8 {
    let b = text[at];
    let want = if b < 0xC0 {
        1
    } else if b < 0xE0 {
        2
    } else if b < 0xF0 {
        3
    } else {
        4
    };
    if at + want <= text.len() && text[at + 1..at + want].iter().all(|c| c & 0xC0 == 0x80) {
        want as u8
    } else {
        1
    }
}

impl Regex {
    fn add(&self, t: &mut Threads, pc: usize, skip: u8, text: &[u8], at: usize) {
        let key = pc * 4 + skip as usize;
        if t.seen[key] == t.stamp {
            return;
        }
        t.seen[key] = t.stamp;
        if skip > 0 {
            t.list.push((pc, skip));
            return;
        }
        match &self.prog[pc] {
            Inst::Jmp(x) => self.add(t, *x, 0, text, at),
            Inst::Split(x, y) => {
                self.add(t, *x, 0, text, at);
                self.add(t, *y, 0, text, at);
            }
            Inst::Bol => {
                if at == 0 {
                    self.add(t, pc + 1, 0, text, at);
                }
            }
            Inst::Eol => {
                if at == text.len() {
                    self.add(t, pc + 1, 0, text, at);
                }
            }
            _ => t.list.push((pc, 0)),
        }
    }

    /// The end of the longest match that starts at `start` (or of the first match found
    /// if `any`).
    fn match_at(&self, text: &[u8], start: usize, any: bool, cur: &mut Threads, next: &mut Threads) -> Option<usize> {
        cur.clear();
        self.add(cur, 0, 0, text, start);
        let mut best = None;
        let mut at = start;
        loop {
            if cur.list.is_empty() {
                break;
            }
            next.clear();
            let byte = text.get(at).copied();
            for k in 0..cur.list.len() {
                let (pc, skip) = cur.list[k];
                if skip > 0 {
                    // inside a multi-byte character
                    if byte.is_some() {
                        if skip == 1 {
                            self.add(next, pc + 1, 0, text, at + 1);
                        } else {
                            self.add(next, pc, skip - 1, text, at + 1);
                        }
                    }
                    continue;
                }
                match &self.prog[pc] {
                    Inst::Match => {
                        best = Some(at);
                        if any {
                            return best;
                        }
                    }
                    Inst::Byte(c) => {
                        if byte == Some(*c) {
                            self.add(next, pc + 1, 0, text, at + 1);
                        }
                    }
                    inst @ (Inst::Any | Inst::Class(..)) => {
                        if let Some(b) = byte {
                            let (ok, whole) = match inst {
                                Inst::Class(set, neg) => (set[b as usize], *neg),
                                _ => (true, true),
                            };
                            if ok {
                                let len = if self.utf8 && whole && b >= 0xC0 { char_len(text, at) } else { 1 };
                                if len > 1 {
                                    self.add(next, pc, len - 1, text, at + 1);
                                } else {
                                    self.add(next, pc + 1, 0, text, at + 1);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if byte.is_none() {
                break;
            }
            std::mem::swap(cur, next);
            at += 1;
        }
        best
    }

    fn search(&self, text: &[u8], from: usize, any: bool) -> Option<(usize, usize)> {
        let mut cur = Threads::new(self.prog.len());
        let mut next = Threads::new(self.prog.len());
        let mut s = from;
        loop {
            if let Some(first) = &self.first {
                match text[s.min(text.len())..].iter().position(|c| first[*c as usize]) {
                    Some(p) => s += p,
                    None => return None,
                }
            }
            if let Some(e) = self.match_at(text, s, any, &mut cur, &mut next) {
                return Some((s, e));
            }
            if s >= text.len() {
                return None;
            }
            // a match does not start inside a character
            s += if self.utf8 { char_len(text, s) as usize } else { 1 };
        }
    }

    /// True if the line has a match.
    pub fn is_match(&self, line: &[u8]) -> bool {
        self.search(line, 0, true).is_some()
    }

    /// The leftmost and longest match at or after `from`.
    pub fn find(&self, line: &[u8], from: usize) -> Option<(usize, usize)> {
        self.search(line, from, false)
    }
}

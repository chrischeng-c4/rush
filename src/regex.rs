//! A small regular expression engine for the in-process `grep` and `sed`.
//!
//! It accepts a part of POSIX basic and extended syntax that means the same in every
//! `grep` and `sed`: literals, `.`, bracket expressions, `^`, `$`, `*`, and in extended
//! syntax `+`, `?`, `{n,m}`, `|` and groups. For anything else `compile` returns `None`
//! and the caller starts the real program.
//!
//! The pattern becomes a small program for a set of threads (Thompson's construction).
//! A search gives the leftmost match and, of the matches that start there, the longest:
//! the POSIX rule. It tries one start after another, which is the fastest way for most
//! lines. When that has passed the line a few times, one pass in which each thread knows
//! where it started finishes the search, so the time is linear in the line. `Finder`
//! keeps that true for the matches of one line one after another.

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
    /// One start is enough for each search: after `^` no later start can match, and
    /// after `.*` the first start finds what a later one finds.
    anchored: bool,
    leading: bool,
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
            if self.peek() == Some(b'-') && self.b.get(self.pos + 1).is_some_and(|n| *n != b']') {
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
        Some(if branches.len() == 1 {
            branches.pop().unwrap()
        } else {
            Node::Alt(branches)
        })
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
        Some(if items.len() == 1 {
            items.pop().unwrap()
        } else {
            Node::Cat(items)
        })
    }

    /// `n}`, `n,}` or `n,m}` after `{`.
    fn interval(&mut self) -> Option<(u32, Option<u32>)> {
        let num = |p: &mut Self| -> Option<u32> {
            let start = p.pos;
            while p.peek().is_some_and(|c| c.is_ascii_digit()) {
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
        if min > 60 || max.is_some_and(|m| m > 60 || m < min) {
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
    let mut p = Parser {
        b: pat.as_bytes(),
        pos: 0,
        ere,
        icase,
    };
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
    let first = if !nullable && first_bytes(&node, &mut set) {
        Some(set)
    } else {
        None
    };
    let head = match &node {
        Node::Cat(items) => items.first(),
        Node::Alt(_) => None,
        one => Some(one),
    };
    let anchored = matches!(head, Some(Node::Bol));
    let leading = matches!(head, Some(Node::Rep(inner, 0, None)) if matches!(**inner, Node::Any));
    Some(Regex {
        prog,
        nullable,
        utf8,
        first,
        anchored,
        leading,
    })
}

/// A thread: the next instruction, the bytes of the current character still to skip,
/// and where its match started.
type Thread = (u32, u32, usize);

/// The threads at one place of the line, in the order of their starts.
struct Threads {
    list: Vec<Thread>,
    seen: Vec<u32>,
    stamp: u32,
}

impl Threads {
    fn new(n: usize) -> Threads {
        Threads {
            list: Vec::with_capacity(n),
            seen: vec![0; n * 4],
            stamp: 1,
        }
    }
    fn clear(&mut self) {
        self.list.clear();
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.seen.fill(0);
            self.stamp = 1;
        }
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
    /// From now on `.` and a negated set take one byte.
    pub fn match_bytes(&mut self) {
        self.utf8 = false;
    }

    /// Of two threads at the same state the first one stays: it started first.
    fn add(&self, t: &mut Threads, (pc, skip, start): Thread, len: usize, at: usize) {
        let key = pc as usize * 4 + skip as usize;
        if t.seen[key] == t.stamp {
            return;
        }
        t.seen[key] = t.stamp;
        if skip > 0 {
            t.list.push((pc, skip, start));
            return;
        }
        match &self.prog[pc as usize] {
            Inst::Jmp(x) => self.add(t, (*x as u32, 0, start), len, at),
            Inst::Split(x, y) => {
                self.add(t, (*x as u32, 0, start), len, at);
                self.add(t, (*y as u32, 0, start), len, at);
            }
            Inst::Bol => {
                if at == 0 {
                    self.add(t, (pc + 1, 0, start), len, at);
                }
            }
            Inst::Eol => {
                if at == len {
                    self.add(t, (pc + 1, 0, start), len, at);
                }
            }
            _ => t.list.push((pc, 0, start)),
        }
    }

    /// The bytes that `.` or a set takes at `at`, or `None` if it does not match there.
    fn takes(&self, pc: usize, text: &[u8], at: usize) -> Option<usize> {
        let b = *text.get(at)?;
        let (ok, whole) = match &self.prog[pc] {
            Inst::Byte(c) => (b == *c, false),
            Inst::Any => (true, true),
            Inst::Class(set, neg) => (set[b as usize], *neg),
            _ => (false, false),
        };
        if !ok {
            return None;
        }
        Some(if self.utf8 && whole && b >= 0xC0 {
            char_len(text, at) as usize
        } else {
            1
        })
    }

    /// The bytes from a start to the next one: a match does not start inside a character.
    fn step(&self, text: &[u8], at: usize) -> usize {
        if self.utf8 && at < text.len() {
            char_len(text, at) as usize
        } else {
            1
        }
    }

    /// One pass from `from`. `starts` and `ends` say where a match can start and end.
    /// The result is the leftmost and longest match (with `any`, the first that is seen),
    /// and the place where the pass stopped.
    fn scan(
        &self,
        text: &[u8],
        from: usize,
        any: bool,
        (cur, next): (&mut Threads, &mut Threads),
        starts: impl Fn(usize) -> bool,
        ends: impl Fn(usize) -> bool,
    ) -> (Option<(usize, usize)>, usize) {
        let len = text.len();
        let mut best: Option<(usize, usize)> = None;
        let mut at = from;
        // the next place where a match can start
        let mut boundary = from;
        cur.clear();
        loop {
            if best.is_none() && at == boundary {
                if cur.list.is_empty() {
                    if let Some(first) = &self.first {
                        match text[at.min(len)..].iter().position(|c| first[*c as usize]) {
                            Some(p) => at += p,
                            None => break,
                        }
                    }
                    cur.clear();
                }
                let can = self
                    .first
                    .as_ref()
                    .is_none_or(|first| text.get(at).is_some_and(|c| first[*c as usize]));
                if can && starts(at) {
                    self.add(cur, (0, 0, at), len, at);
                }
                boundary = at + self.step(text, at);
            }
            if cur.list.is_empty() {
                if best.is_some() || at >= len {
                    break;
                }
                at += 1;
                continue;
            }
            next.clear();
            let byte = text.get(at).copied();
            for &(pc, skip, start) in &cur.list {
                // a match that started before is better than all that follow
                if best.is_some_and(|b| start > b.0) {
                    break;
                }
                if skip > 0 {
                    // inside a multi-byte character
                    if byte.is_some() {
                        let to = if skip == 1 {
                            (pc + 1, 0, start)
                        } else {
                            (pc, skip - 1, start)
                        };
                        self.add(next, to, len, at + 1);
                    }
                    continue;
                }
                let inst = &self.prog[pc as usize];
                let (ok, whole) = match (inst, byte) {
                    (Inst::Match, _) => {
                        if ends(at) && best.is_none_or(|(s, e)| start < s || (start == s && at > e))
                        {
                            best = Some((start, at));
                            if any {
                                return (best, at);
                            }
                        }
                        continue;
                    }
                    (Inst::Byte(c), Some(b)) => (b == *c, false),
                    (Inst::Any, Some(_)) => (true, true),
                    (Inst::Class(set, neg), Some(b)) => (set[b as usize], *neg),
                    _ => continue,
                };
                if ok {
                    let n = if self.utf8 && whole && byte >= Some(0xC0) {
                        char_len(text, at) as u32
                    } else {
                        1
                    };
                    let to = if n > 1 {
                        (pc, n - 1, start)
                    } else {
                        (pc + 1, 0, start)
                    };
                    self.add(next, to, len, at + 1);
                }
            }
            if at >= len {
                break;
            }
            std::mem::swap(cur, next);
            at += 1;
        }
        (best, at)
    }

    fn threads(&self) -> (Threads, Threads) {
        (Threads::new(self.prog.len()), Threads::new(self.prog.len()))
    }

    /// The end of the longest match that starts at `start` (or of the first match found
    /// if `any`), and the place where the pass stopped.
    fn match_at(
        &self,
        text: &[u8],
        start: usize,
        any: bool,
        cur: &mut Threads,
        next: &mut Threads,
    ) -> (Option<usize>, usize) {
        let len = text.len();
        cur.clear();
        self.add(cur, (0, 0, start), len, start);
        let mut best = None;
        let mut at = start;
        while !cur.list.is_empty() {
            next.clear();
            let byte = text.get(at).copied();
            for &(pc, skip, _) in &cur.list {
                if skip > 0 {
                    // inside a multi-byte character
                    if byte.is_some() {
                        let to = if skip == 1 {
                            (pc + 1, 0, start)
                        } else {
                            (pc, skip - 1, start)
                        };
                        self.add(next, to, len, at + 1);
                    }
                    continue;
                }
                let (ok, whole) = match (&self.prog[pc as usize], byte) {
                    (Inst::Match, _) => {
                        best = Some(at);
                        if any {
                            return (best, at);
                        }
                        continue;
                    }
                    (Inst::Byte(c), Some(b)) => (b == *c, false),
                    (Inst::Any, Some(_)) => (true, true),
                    (Inst::Class(set, neg), Some(b)) => (set[b as usize], *neg),
                    _ => continue,
                };
                if ok {
                    let n = if self.utf8 && whole && byte >= Some(0xC0) {
                        char_len(text, at) as u32
                    } else {
                        1
                    };
                    let to = if n > 1 {
                        (pc, n - 1, start)
                    } else {
                        (pc + 1, 0, start)
                    };
                    self.add(next, to, len, at + 1);
                }
            }
            if at >= len {
                break;
            }
            std::mem::swap(cur, next);
            at += 1;
        }
        (best, at)
    }

    /// A search with no test for the starts and the ends. The second value is the
    /// number of bytes that were passed.
    fn search(
        &self,
        text: &[u8],
        from: usize,
        any: bool,
        (cur, next): (&mut Threads, &mut Threads),
    ) -> (Option<(usize, usize)>, usize) {
        // after `^` no later start can match, and after `.*` the first start finds
        // what a later one finds
        let one = self.anchored || self.leading;
        let mut s = from;
        let mut passed = 0;
        loop {
            if let Some(first) = &self.first {
                match text[s.min(text.len())..]
                    .iter()
                    .position(|c| first[*c as usize])
                {
                    Some(p) => s += p,
                    None => return (None, passed),
                }
            }
            let (end, stopped) = self.match_at(text, s, any, cur, next);
            passed += stopped - s + 1;
            if let Some(e) = end {
                return (Some((s, e)), passed);
            }
            if one || s >= text.len() {
                return (None, passed);
            }
            // a match does not start inside a character
            s += self.step(text, s);
            // many starts have passed the same bytes: one pass for all that are left
            if passed > 4 * text.len() + 256 && s <= text.len() {
                let (found, stopped) = self.scan(text, s, any, (cur, next), |_| true, |_| true);
                return (found, passed + stopped.saturating_sub(s));
            }
        }
    }

    /// True if the line has a match that starts and ends where the two tests allow.
    pub fn any_match(
        &self,
        line: &[u8],
        starts: impl Fn(usize) -> bool,
        ends: impl Fn(usize) -> bool,
    ) -> bool {
        let (mut cur, mut next) = self.threads();
        self.scan(line, 0, true, (&mut cur, &mut next), starts, ends)
            .0
            .is_some()
    }

    /// True if the line has a match.
    pub fn is_match(&self, line: &[u8]) -> bool {
        let (mut cur, mut next) = self.threads();
        self.search(line, 0, true, (&mut cur, &mut next))
            .0
            .is_some()
    }

    /// The leftmost and longest match at or after `from`. For the matches of a line one
    /// after another, use `finder`.
    pub fn find(&self, line: &[u8], from: usize) -> Option<(usize, usize)> {
        let (mut cur, mut next) = self.threads();
        self.search(line, from, false, (&mut cur, &mut next)).0
    }

    pub fn finder<'a>(&'a self, line: &'a [u8]) -> Finder<'a> {
        let (cur, next) = self.threads();
        Finder {
            re: self,
            line,
            cur,
            next,
            memo: Memo::default(),
            scanned: 0,
            table: None,
        }
    }

    /// For each place of the line, the end of the longest match that starts there, plus
    /// one; 0 if there is none. One pass from the end of the line.
    fn longest_ends(&self, text: &[u8]) -> Vec<u32> {
        let n = self.prog.len();
        // the states that a row has: the start, and the state after a byte is taken
        let entries: Vec<usize> = std::iter::once(0)
            .chain(
                (0..n)
                    .filter(|pc| {
                        matches!(self.prog[*pc], Inst::Byte(_) | Inst::Any | Inst::Class(..))
                    })
                    .map(|pc| pc + 1),
            )
            .collect();
        // the instructions that take a byte or end a match, from each of those states
        let closures = |at: usize| -> Vec<Vec<usize>> {
            let mut t = Threads::new(n);
            entries
                .iter()
                .map(|e| {
                    t.clear();
                    self.add(&mut t, (*e as u32, 0, 0), text.len(), at);
                    t.list.iter().map(|x| x.0 as usize).collect()
                })
                .collect()
        };
        let middle = closures(1.min(text.len().saturating_sub(1)));
        let (first, last) = (closures(0), closures(text.len()));
        // a character has at most 4 bytes: 5 rows are enough
        let mut rows = vec![vec![0u32; n + 1]; 5];
        let mut ends = vec![0u32; text.len() + 1];
        for at in (0..=text.len()).rev() {
            let closure = if at == 0 {
                &first
            } else if at == text.len() {
                &last
            } else {
                &middle
            };
            for (e, leaves) in entries.iter().zip(closure) {
                let mut best = 0;
                for pc in leaves {
                    best = best.max(if matches!(self.prog[*pc], Inst::Match) {
                        at as u32 + 1
                    } else {
                        self.takes(*pc, text, at)
                            .map_or(0, |len| rows[(at + len) % 5][pc + 1])
                    });
                }
                rows[at % 5][*e] = best;
            }
            ends[at] = rows[at % 5][0];
        }
        ends
    }
}

/// The last search of a line. It answers a later search too if no match starts between
/// the two places.
#[derive(Default)]
pub struct Memo(Option<(usize, Option<(usize, usize)>)>);

impl Memo {
    pub fn get(
        &mut self,
        from: usize,
        search: impl FnOnce() -> Option<(usize, usize)>,
    ) -> Option<(usize, usize)> {
        match self.0 {
            Some((asked, found)) if asked <= from && found.is_none_or(|(s, _)| from <= s) => found,
            _ => {
                let found = search();
                self.0 = Some((from, found));
                found
            }
        }
    }
}

/// The matches of one line one after another, in time that is linear in the line.
pub struct Finder<'a> {
    re: &'a Regex,
    line: &'a [u8],
    cur: Threads,
    next: Threads,
    memo: Memo,
    /// The bytes that the searches so far have passed.
    scanned: usize,
    /// Made when the searches pass the same bytes again and again: a pattern such as
    /// `a.*b|a` looks to the end of the line for each short match.
    table: Option<Vec<u32>>,
}

impl Finder<'_> {
    /// The same result as `Regex::find`.
    pub fn find(&mut self, from: usize) -> Option<(usize, usize)> {
        let Finder {
            re,
            line,
            cur,
            next,
            memo,
            scanned,
            table,
        } = self;
        memo.get(from, || {
            if table.is_none() && *scanned > 8 * line.len() + 1000 && line.len() < u32::MAX as usize
            {
                *table = Some(re.longest_ends(line));
            }
            if let Some(ends) = table {
                let mut at = from;
                while at <= line.len() {
                    if ends[at] > 0 {
                        return Some((at, ends[at] as usize - 1));
                    }
                    at += re.step(line, at);
                }
                return None;
            }
            let (found, passed) = re.search(line, from, false, (cur, next));
            *scanned += passed;
            found
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plain way, which starts again at each place: the rule that `find` keeps.
    fn plain(
        re: &Regex,
        text: &[u8],
        from: usize,
        ends: impl Fn(usize) -> bool + Copy,
    ) -> Option<(usize, usize)> {
        let mut s = from;
        loop {
            // one start only: each pass is the longest match from `s`
            let (mut cur, mut next) = re.threads();
            let found = re
                .scan(text, s, false, (&mut cur, &mut next), |at| at == s, ends)
                .0;
            if let Some((start, e)) = found {
                if start == s {
                    return Some((s, e));
                }
            }
            if s >= text.len() {
                return None;
            }
            s += re.step(text, s);
        }
    }

    #[test]
    fn one_pass_gives_the_matches_of_the_plain_way() {
        let patterns = [
            ".*a",
            ".*a.*b",
            "^a.*b",
            ".*",
            "a",
            "a*b",
            "a.*b|a",
            "a.*zz|a|c",
            "(a|ab)(c|bcd)",
            "x*",
            "^a",
            "b$",
            "^a*$",
            "a+b?",
            "(ab)*c",
            "[ab]+c",
            "[^a]b",
            ".é",
            "é+",
            "a{2,3}b",
            "(a*)*b",
            "a|",
            "ab|b|bc*d",
        ];
        let pieces: [&[u8]; 9] = [
            b"a",
            b"a",
            b"b",
            b"c",
            b"d",
            b"z",
            b" ",
            "é".as_bytes(),
            b"\xff",
        ];
        let mut seed = 7u64;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for pattern in patterns {
            for (ere, utf8) in [(true, true), (true, false), (false, true)] {
                let re = match compile(pattern, ere, false, utf8) {
                    Some(re) => re,
                    None => continue,
                };
                for round in 0..420 {
                    let longest = if round < 400 { 14 } else { 600 };
                    let line: Vec<u8> = (0..below(longest))
                        .flat_map(|_| pieces[below(pieces.len())].to_vec())
                        .collect();
                    let table = re.longest_ends(&line);
                    let mut from = 0;
                    let mut finder = re.finder(&line);
                    while from <= line.len() {
                        let want = plain(&re, &line, from, |_| true);
                        assert_eq!(re.find(&line, from), want, "{pattern:?} {line:?} {from}");
                        assert_eq!(
                            finder.find(from),
                            want,
                            "finder {pattern:?} {line:?} {from}"
                        );
                        let mut at = from;
                        while at <= line.len() && table[at] == 0 {
                            at += re.step(&line, at);
                        }
                        let tabled = (at <= line.len()).then(|| (at, table[at] as usize - 1));
                        assert_eq!(tabled, want, "table {pattern:?} {line:?} {from}");
                        from += re.step(&line, from);
                        // the long lines: some places only
                        if round >= 400 {
                            from += line[from.min(line.len())..].iter().take(20).count();
                            while from < line.len() && line[from] & 0xC0 == 0x80 {
                                from += 1;
                            }
                        }
                    }
                    let (mut cur, mut next) = re.threads();
                    let one_pass = re
                        .scan(&line, 0, false, (&mut cur, &mut next), |_| true, |_| true)
                        .0;
                    assert_eq!(
                        one_pass,
                        plain(&re, &line, 0, |_| true),
                        "scan {pattern:?} {line:?}"
                    );
                    assert_eq!(
                        re.is_match(&line),
                        plain(&re, &line, 0, |_| true).is_some(),
                        "{pattern:?} {line:?}"
                    );
                    let even = |at: usize| at.is_multiple_of(2);
                    let odd_end = plain(&re, &line, 0, even).is_some();
                    assert_eq!(
                        re.any_match(&line, |_| true, even),
                        odd_end,
                        "ends {pattern:?} {line:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn regex_classes_escapes_intervals_and_bre_errors() {
        // POSIX character classes + icase ASCII folding
        for cls in [
            "[[:digit:]]",
            "[[:alnum:]]",
            "[[:lower:]]",
            "[[:space:]]",
            "[[:blank:]]",
            "[[:punct:]]",
            "[[:xdigit:]]",
        ] {
            let r = compile(cls, true, true, true).unwrap();
            let _ = r.is_match(b"aA0 \t!f");
        }
        assert!(compile("[[:bogus:]]", true, false, true).is_none());
        assert!(compile("[[.a.]]", true, false, true).is_none());
        assert!(compile("[[=a=]]", true, false, true).is_none());
        assert!(compile("[z-a]", true, false, true).is_none());

        // Unsupported escapes, ERE errors, interval errors, BRE errors
        for (pat, ere) in [
            ("\\w", true),
            ("\\", true),
            ("()", true),
            ("(a", true),
            ("*a", true),
            ("a{2,1}", true),
            ("a{abc}", true),
            ("a{2,x}", true),
            ("a{999}", true),
            ("a{2", true),
            ("a+", true),
            ("a{2,}", true),
            ("^*", false),
            ("a**", false),
            ("a\\{2,1\\}", false),
            ("\\(a", false),
            ("a\\)", false),
            ("", true),
        ] {
            let _ = compile(pat, ere, false, true);
        }
    }
}

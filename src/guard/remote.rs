//! Remote deletion with `gh` and `glab`: `repo delete` without a confirmation, and
//! a delete mutation of `api graphql`. The words are judged; nothing is run.

use super::{literal, Verdict, Words};
use crate::ast::*;
use crate::ipc::Json;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

/// The largest file that is read to see a GraphQL document.
const MAX_FILE: usize = 1 << 20;
/// How much of a larger file is searched for a delete mutation: about 0.3 s in a release build.
const MAX_SCAN: usize = 16 << 20;
/// GitLab mutations that remove data for good and do not say `delete' or `destroy'.
const GITLAB_REMOVALS: &[&str] = &[
    "projectblobsremove",
    "projecttextreplace",
    "vulnerabilitiesremoveallfromproject",
];

/// GitLab mutations that say `destroy' and remove no data. Exact names only.
const GITLAB_KEEPS: &[&str] = &[
    // withdraws the own "request changes" of a review
    "mergerequestdestroyrequestedchanges",
];
/// How much one judgement reads from files; past it a file counts as not seen.
const MAX_TOTAL: u64 = 64 << 20;

thread_local! {
    static LEFT: std::cell::Cell<u64> = const { std::cell::Cell::new(MAX_TOTAL) };
}

/// A new judgement starts: it has the whole limit.
pub(super) fn new_judgement() {
    LEFT.set(MAX_TOTAL);
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Host {
    GitHub,
    GitLab,
}

impl Host {
    fn cli(self) -> &'static str {
        match self {
            Host::GitHub => "gh",
            Host::GitLab => "glab",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Host::GitHub => "GitHub",
            Host::GitLab => "GitLab",
        }
    }

    /// The name of a mutation that deletes.
    pub(super) fn deletes(self, field: &str) -> bool {
        let f = field.to_ascii_lowercase();
        match self {
            Host::GitHub => f.starts_with("delete"),
            Host::GitLab => {
                (f.contains("delete")
                    || f.contains("destroy")
                    || GITLAB_REMOVALS.contains(&f.as_str()))
                    && !GITLAB_KEEPS.contains(&f.as_str())
            }
        }
    }
}

pub(super) struct Judged {
    pub verdict: Verdict,
    /// A GraphQL document of the command cannot be seen before the run.
    pub unverified: bool,
}

/// `dir` is where a relative file name starts; `None` if that is not known.
pub(super) fn judge(host: Host, args: Words, dir: Option<&Path>) -> Judged {
    let mut judged = Judged {
        verdict: Verdict::Allow,
        unverified: false,
    };
    // the command words, with the global flags and their values left out
    let mut command: Vec<(usize, &str)> = Vec::new();
    let mut i = 0;
    while command.len() < 2 {
        let Some(Some(a)) = args.get(i) else { break };
        if matches!(a.as_str(), "-R" | "--repo" | "--hostname") {
            i += 1;
        } else if !a.starts_with('-') {
            command.push((i, a));
            if a == "api" {
                break;
            }
        }
        i += 1;
    }
    match command.as_slice() {
        [.., (at, "api")] if command.len() == 1 => api(host, &args[at + 1..], dir, &mut judged),
        [(_, repo), (_, "delete")]
            if (*repo == "repo" || (*repo == "project" && host == Host::GitLab))
                && skips_confirmation(args) =>
        {
            judged.verdict = Verdict::Deny(format!(
                "`{} repo delete --yes' deletes a {} repository; if it has to run, the user runs it",
                host.cli(),
                host.name()
            ));
        }
        _ => {}
    }
    judged
}

/// `--yes`, `--confirm` or `-y` that is not set to false.
fn skips_confirmation(args: Words) -> bool {
    let off = |v: &str| matches!(v, "0" | "f" | "F" | "false" | "FALSE" | "False");
    args.iter()
        .map(|a| a.as_deref())
        .take_while(|a| *a != Some("--"))
        .flatten()
        .any(|a| {
            if let Some(long) = a.strip_prefix("--") {
                let (name, value) = match long.split_once('=') {
                    Some((n, v)) => (n, Some(v)),
                    None => (long, None),
                };
                return matches!(name, "yes" | "confirm") && !value.is_some_and(off);
            }
            let Some(short) = a.strip_prefix('-') else {
                return false;
            };
            // `-R` takes the rest of the word as its value
            let flags = short.split(['R', '=']).next().unwrap_or("");
            flags.contains('y') && !short[flags.len()..].strip_prefix('=').is_some_and(off)
        })
}

/// The flags of `gh api` and `glab api` that the guard looks at.
#[derive(Default)]
struct ApiArgs {
    /// `-f`/`-F`/`--form`: the text, and whether `@name` in it reads a file.
    fields: Vec<(Option<String>, bool)>,
    input: Vec<Option<String>>,
    endpoint: Option<String>,
    /// A word that is not literal: it can be any flag or value.
    unknown: bool,
}

fn api_args(args: Words) -> ApiArgs {
    const LONG: &[&str] = &[
        "method", "header", "jq", "template", "cache", "hostname", "preview", "repo", "output",
    ];
    let mut out = ApiArgs::default();
    let mut words = args.iter();
    let mut flags = true;
    while let Some(word) = words.next() {
        let Some(a) = word.as_deref() else {
            out.unknown = true;
            continue;
        };
        if flags && a == "--" {
            flags = false;
        } else if flags && a.starts_with("--") {
            let (name, inline) = match a[2..].split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (&a[2..], None),
            };
            let takes = matches!(name, "field" | "raw-field" | "form" | "input");
            if !takes && !LONG.contains(&name) {
                continue;
            }
            let value = inline.or_else(|| words.next().cloned().flatten());
            match name {
                "field" | "form" => out.fields.push((value, true)),
                "raw-field" => out.fields.push((value, false)),
                "input" => out.input.push(value),
                _ => {}
            }
        } else if flags && a.len() > 1 && a.starts_with('-') {
            // shorthands can be joined: `-iF`
            for (k, c) in a.char_indices().skip(1) {
                if !"XHFfqtpR".contains(c) {
                    continue;
                }
                let rest = &a[k + c.len_utf8()..];
                let value = if rest.is_empty() {
                    words.next().cloned().flatten()
                } else {
                    Some(rest.strip_prefix('=').unwrap_or(rest).to_string())
                };
                if matches!(c, 'F' | 'f') {
                    out.fields.push((value, c == 'F'));
                }
                break;
            }
        } else if out.endpoint.is_none() && !out.unknown {
            out.endpoint = Some(a.to_string());
        }
    }
    out
}

/// The endpoint names the GraphQL API, as it is or as a server can read it: `gh` and
/// `glab` send `.`, `..`, `//` and `%xx` unchanged.
fn is_graphql(endpoint: &str) -> bool {
    let mut path = endpoint.split(['?', '#']).next().unwrap_or("");
    if let Some((_, rest)) = path.split_once("://") {
        path = rest.split_once('/').map_or("", |(_, p)| p);
    }
    let path = percent_decode(path).to_ascii_lowercase();
    let mut segments = Vec::new();
    for s in path.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            s => segments.push(s),
        }
    }
    matches!(segments.as_slice(), ["graphql"] | ["api", "graphql"])
}

fn percent_decode(text: &str) -> String {
    let mut parts = text.split('%');
    let mut out = parts.next().unwrap_or("").as_bytes().to_vec();
    for part in parts {
        match part
            .get(..2)
            .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            Some(byte) => {
                out.push(byte);
                out.extend_from_slice(&part.as_bytes()[2..]);
            }
            None => {
                out.push(b'%');
                out.extend_from_slice(part.as_bytes());
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn api(host: Host, args: Words, dir: Option<&Path>, judged: &mut Judged) {
    let api = api_args(args);
    let graphql = match &api.endpoint {
        Some(e) => is_graphql(e),
        None => api.unknown,
    };
    if !graphql {
        return;
    }
    let mut unverified = api.unknown;
    let mut queries: Vec<String> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut deletes = false;
    for (field, reads) in &api.fields {
        let Some(field) = field else {
            unverified = true;
            continue;
        };
        match field.split_once('=') {
            Some(("query", value)) => match value.strip_prefix('@').filter(|_| *reads) {
                Some(file) => match read(file, dir) {
                    Some(Content::Whole(text)) => queries.push(text),
                    Some(Content::Start(text)) => deletes |= names_a_delete(host, &text),
                    None => unverified = true,
                },
                None => queries.push(value.to_string()),
            },
            Some(("operationName", value)) => names.push(value.to_string()),
            _ => {}
        }
    }
    // one literal name picks the operation; if not sure, all of them count
    names.dedup();
    let name = match names.as_slice() {
        [n] if !api.unknown => Some(n.as_str()),
        _ => None,
    };
    deletes |= queries.iter().any(|q| document_deletes(host, q, name));
    for input in &api.input {
        match input.as_deref().and_then(|f| read(f, dir)) {
            Some(Content::Whole(body)) => deletes |= body_deletes(host, &body),
            Some(Content::Start(body)) => deletes |= names_a_delete(host, &body),
            None => unverified = true,
        }
    }
    if deletes {
        judged.verdict = denial(host);
    }
    judged.unverified = unverified;
}

fn denial(host: Host) -> Verdict {
    Verdict::Deny(format!(
        "`{} api graphql' with a delete mutation deletes a {} resource; if it has to run, the user runs it",
        host.cli(),
        host.name()
    ))
}

enum Content {
    Whole(String),
    /// The start of a file that is too large to parse.
    Start(String),
}

/// A regular file. Standard input and devices are never read: that would take the
/// input of the command.
fn read(file: &str, dir: Option<&Path>) -> Option<Content> {
    use std::os::unix::fs::OpenOptionsExt;
    if file == "-" || file.is_empty() {
        return None;
    }
    let file = crate::raw::os(file);
    let path = Path::new(&*file);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        dir?.join(path)
    };
    let path = std::fs::canonicalize(path).ok()?;
    if path.starts_with("/dev") || path.starts_with("/proc") {
        return None;
    }
    // no wait for the writer of a FIFO
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = f.metadata().ok()?;
    let want = meta.len().min(MAX_SCAN as u64);
    if !meta.is_file() || want > LEFT.get() {
        return None;
    }
    LEFT.set(LEFT.get() - want);
    let mut bytes = Vec::new();
    f.take(MAX_SCAN as u64).read_to_end(&mut bytes).ok()?;
    let large = bytes.len() > MAX_FILE;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Some(if large {
        Content::Start(text)
    } else {
        Content::Whole(text)
    })
}

/// The `(query, operationName)` pairs of a request body; a list is a batch.
fn requests(json: &Json, out: &mut Vec<(String, Option<String>)>) {
    match json {
        Json::Array(list) => list.iter().for_each(|j| requests(j, out)),
        Json::Object(members) => {
            let strings = |key: &'static str| {
                members.iter().filter_map(move |(k, v)| match v {
                    Json::Str(s) if k == key => Some(s.clone()),
                    _ => None,
                })
            };
            let mut names: Vec<String> = strings("operationName").collect();
            names.dedup();
            let name = (names.len() == 1).then(|| names.remove(0));
            out.extend(strings("query").map(|q| (q, name.clone())));
        }
        _ => {}
    }
}

fn body_deletes(host: Host, body: &str) -> bool {
    let body = body.trim_start_matches('\u{feff}');
    match Json::parse(body) {
        Ok(json) => {
            let mut found = Vec::new();
            requests(&json, &mut found);
            found
                .iter()
                .any(|(q, name)| document_deletes(host, q, name.as_deref()))
        }
        Err(_) => names_a_delete(host, body),
    }
}

/// The rule for a text that cannot be parsed: a mutation and a name that deletes, as
/// written or with the escapes of a JSON string taken out.
fn names_a_delete(host: Host, text: &str) -> bool {
    let has = |text: &str| {
        let mut words = text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        text.contains("mutation") && words.any(|w| host.deletes(w))
    };
    has(text) || (text.contains('\\') && has(&unescape(text)))
}

/// The escapes of a JSON string, decoded. A control character becomes a space.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                let c = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32);
                out.push(c.filter(|c| !c.is_control()).unwrap_or(' '));
            }
            Some('n' | 'r' | 't' | 'b' | 'f') | None => out.push(' '),
            Some(other) => out.push(other),
        }
    }
    out
}

fn document_deletes(host: Host, doc: &str, operation: Option<&str>) -> bool {
    match mutation_fields(doc, operation) {
        Some(fields) => fields.iter().any(|f| host.deletes(f)),
        None => names_a_delete(host, doc),
    }
}

#[derive(PartialEq)]
enum Token<'a> {
    Name(&'a str),
    Punct(u8),
    Spread,
    /// A string or a number.
    Value,
}

fn tokens(doc: &str) -> Option<Vec<Token<'_>>> {
    let b = doc.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b' ' | b'\t' | b'\r' | b'\n' | b',' => i += 1,
            0xef if b[i..].starts_with(b"\xef\xbb\xbf") => i += 3,
            b'#' => {
                while i < b.len() && !matches!(b[i], b'\n' | b'\r') {
                    i += 1;
                }
            }
            b'"' if b[i..].starts_with(b"\"\"\"") => {
                i += 3;
                loop {
                    if b[i.min(b.len())..].starts_with(b"\\\"\"\"") {
                        i += 4;
                    } else if b[i.min(b.len())..].starts_with(b"\"\"\"") {
                        break;
                    } else if i >= b.len() {
                        return None;
                    } else {
                        i += 1;
                    }
                }
                i += 3;
                out.push(Token::Value);
            }
            b'"' => {
                i += 1;
                while i < b.len() && !matches!(b[i], b'"' | b'\n') {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                if b.get(i) != Some(&b'"') {
                    return None;
                }
                i += 1;
                out.push(Token::Value);
            }
            b'.' if b[i..].starts_with(b"...") => {
                i += 3;
                out.push(Token::Spread);
            }
            c @ (b'{' | b'}' | b'(' | b')' | b'[' | b']' | b':' | b'@' | b'!' | b'$' | b'='
            | b'|' | b'&') => {
                i += 1;
                out.push(Token::Punct(c));
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                out.push(Token::Name(&doc[start..i]));
            }
            c if c.is_ascii_digit() || c == b'-' => {
                i += 1;
                while i < b.len()
                    && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'.' | b'+' | b'-'))
                {
                    i += 1;
                }
                out.push(Token::Value);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// The index after the group that opens at `i`.
fn after_group(t: &[Token], mut i: usize) -> Option<usize> {
    let mut depth = 0u32;
    loop {
        match t.get(i)? {
            Token::Punct(b'{' | b'(' | b'[') => depth += 1,
            Token::Punct(b'}' | b')' | b']') => depth = depth.checked_sub(1)?,
            _ => {}
        }
        i += 1;
        if depth == 0 {
            return Some(i);
        }
    }
}

/// The index of the `{` of the selection set, from the head of a definition.
fn selection_start(t: &[Token], mut i: usize) -> Option<usize> {
    loop {
        match t.get(i)? {
            Token::Punct(b'{') => return Some(i),
            Token::Punct(b'(') => i = after_group(t, i)?,
            _ => i += 1,
        }
    }
}

/// The fields and fragment spreads at the top of the selection set at `open`. Inline
/// fragments are part of the top.
fn top_fields<'a>(
    t: &[Token<'a>],
    open: usize,
    fields: &mut Vec<&'a str>,
    spreads: &mut Vec<&'a str>,
) -> Option<()> {
    let mut i = open + 1;
    let mut depth = 1u32;
    while depth > 0 {
        match t.get(i)? {
            Token::Punct(b'}') => {
                depth -= 1;
                i += 1;
            }
            Token::Spread => match t.get(i + 1)? {
                Token::Name(n) if *n != "on" => {
                    spreads.push(n);
                    i += 2;
                }
                _ => {
                    i = selection_start(t, i + 1)? + 1;
                    depth += 1;
                }
            },
            Token::Name(n) => {
                let mut name = *n;
                i += 1;
                if t.get(i) == Some(&Token::Punct(b':')) {
                    let Token::Name(real) = t.get(i + 1)? else {
                        return None;
                    };
                    name = real;
                    i += 2;
                }
                fields.push(name);
            }
            // directives, then the arguments or the selection of the field
            Token::Punct(b'@') => i += 2,
            Token::Punct(b'(' | b'{') => i = after_group(t, i)?,
            _ => return None,
        }
    }
    Some(())
}

/// The names of the top fields of the mutations that the document runs. `None` if the
/// document cannot be read.
fn mutation_fields<'a>(doc: &'a str, operation: Option<&str>) -> Option<Vec<&'a str>> {
    let t = tokens(doc)?;
    // (is a mutation, name, selection set)
    let mut operations: Vec<(bool, Option<&str>, usize)> = Vec::new();
    let mut fragments: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut i = 0;
    while i < t.len() {
        let open = selection_start(&t, i)?;
        let name = match t.get(i + 1) {
            Some(Token::Name(n)) if i < open => Some(*n),
            _ => None,
        };
        match &t[i] {
            Token::Punct(b'{') => operations.push((false, None, open)),
            Token::Name("fragment") => fragments.entry(name?).or_default().push(open),
            Token::Name(kind @ ("query" | "mutation" | "subscription")) => {
                operations.push((*kind == "mutation", name, open))
            }
            _ => return None,
        }
        i = after_group(&t, open)?;
    }
    let picked = |o: &&(bool, Option<&str>, usize)| operation.is_some() && o.1 == operation;
    let one = operations.iter().filter(picked).count() == 1;
    let mut fields = Vec::new();
    let mut spreads = Vec::new();
    for o in &operations {
        if o.0 && (!one || picked(&o)) {
            top_fields(&t, o.2, &mut fields, &mut spreads)?;
        }
    }
    let mut seen = HashSet::new();
    while let Some(spread) = spreads.pop() {
        if !seen.insert(spread) {
            continue;
        }
        for open in fragments.get(spread).into_iter().flatten() {
            top_fields(&t, *open, &mut fields, &mut spreads)?;
        }
    }
    Some(fields)
}

/// The rule for a document that the words of `gh` do not show (standard input, a
/// variable, a file that is not there yet): deny if the command list has a delete
/// mutation written in it.
pub(super) fn written_in(host: Host, prog: &Program, dir: Option<&Path>) -> Verdict {
    let mut texts = Vec::new();
    program_texts(prog, dir, false, &mut texts);
    let found = texts.iter().any(|text| {
        if text.len() > MAX_FILE {
            return names_a_delete(host, text);
        }
        let query = text.find("query=").map(|at| &text[at + 6..]);
        [Some(text.as_str()), query].into_iter().flatten().any(|t| {
            let t = t.trim_start_matches('\u{feff}').trim();
            // a request body, not the `{ field }` form of a query
            let body = t.starts_with('[')
                || t.strip_prefix('{')
                    .is_some_and(|r| r.trim_start().starts_with('"'));
            if body {
                return body_deletes(host, t);
            }
            mutation_fields(t, None).is_some_and(|f| f.iter().any(|f| host.deletes(f)))
        })
    });
    if found {
        denial(host)
    } else {
        Verdict::Allow
    }
}

/// The word with a name in the place of each expansion.
fn skeleton(word: &[Part], dir: Option<&Path>, out: &mut String, texts: &mut Vec<String>) {
    for part in word {
        match part {
            Part::Lit(s) | Part::Quoted(s) => out.push_str(s),
            Part::DQ(inner) => skeleton(inner, dir, out, texts),
            Part::CmdSub(prog) => {
                program_texts(prog, dir, true, texts);
                out.push_str("_x");
            }
            _ => out.push_str("_x"),
        }
    }
}

fn word_text(word: &[Part], dir: Option<&Path>, texts: &mut Vec<String>) {
    let mut out = String::new();
    skeleton(word, dir, &mut out, texts);
    texts.push(out);
}

fn file_text(file: &str, dir: Option<&Path>, texts: &mut Vec<String>) {
    if let Some(Content::Whole(text) | Content::Start(text)) = read(file, dir) {
        texts.push(text);
    }
}

/// The text of each word, here-document and input file of the commands, and of the
/// files of a `cat` whose output goes to another command (`feeds`, or a pipe).
fn program_texts(prog: &Program, dir: Option<&Path>, feeds: bool, texts: &mut Vec<String>) {
    for item in &prog.items {
        for pl in std::iter::once(&item.andor.first).chain(item.andor.rest.iter().map(|r| &r.1)) {
            for c in &pl.cmds {
                command_texts(c, dir, feeds || pl.cmds.len() > 1, texts);
            }
        }
    }
}

fn redirect_texts(redirs: &[Redirect], dir: Option<&Path>, texts: &mut Vec<String>) {
    for r in redirs {
        word_text(&r.word, dir, texts);
        if let Some(here) = &r.here {
            word_text(&here.borrow(), dir, texts);
        }
        if matches!(r.op, RedirOp::In | RedirOp::ReadWrite) {
            if let Some(file) = literal(&r.word) {
                file_text(&file, dir, texts);
            }
        }
    }
}

fn command_texts(c: &Command, dir: Option<&Path>, feeds: bool, texts: &mut Vec<String>) {
    match c {
        Command::Simple(sc) => {
            for w in sc.assigns.iter().map(|a| &a.1).chain(&sc.words) {
                word_text(w, dir, texts);
            }
            redirect_texts(&sc.redirs, dir, texts);
            let name = sc.words.first().and_then(literal);
            if feeds && name.is_some_and(|n| super::base(&n) == "cat") {
                for file in sc.words[1..].iter().filter_map(literal) {
                    if !file.starts_with('-') {
                        file_text(&file, dir, texts);
                    }
                }
            }
        }
        Command::FuncDef(_, body, _) => command_texts(body, dir, feeds, texts),
        Command::Compound(comp, redirs) => {
            redirect_texts(redirs, dir, texts);
            match comp {
                Compound::Brace(p) | Compound::Subshell(p) => program_texts(p, dir, feeds, texts),
                Compound::If { conds, els } => {
                    for (c, b) in conds {
                        program_texts(c, dir, feeds, texts);
                        program_texts(b, dir, feeds, texts);
                    }
                    if let Some(p) = els {
                        program_texts(p, dir, feeds, texts);
                    }
                }
                Compound::While { cond, body, .. } => {
                    program_texts(cond, dir, feeds, texts);
                    program_texts(body, dir, feeds, texts);
                }
                Compound::For { words, body, .. } => {
                    for w in words.iter().flatten() {
                        word_text(w, dir, texts);
                    }
                    program_texts(body, dir, feeds, texts);
                }
                Compound::Case { arms, .. } => {
                    for (_, body) in arms {
                        program_texts(body, dir, feeds, texts);
                    }
                }
                Compound::Cond { .. } => {}
            }
        }
    }
}

/// The sequence of directories that each `env -C`/`--chdir` among `words` changes to.
/// Each item is one `env` invocation's effective `-C` target (`None` if not literal).
/// Empty if no `env` in `words` changes the directory.
pub(super) fn env_chdirs(words: Words) -> Vec<Option<String>> {
    let mut dirs = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let Some(w) = words[i].as_deref() else {
            i += 1;
            continue;
        };
        if super::base(w) != "env" {
            i += 1;
            continue;
        }
        i += 1;
        let mut found: Option<Option<String>> = None;
        while let Some(word) = words.get(i) {
            let Some(a) = word.as_deref() else {
                // Unknown word before the wrapped program could be `-C` or `--chdir=...`.
                found = Some(None);
                i += 1;
                continue;
            };
            if a == "--" {
                i += 1;
                break;
            }
            if !a.starts_with('-') || a == "-" {
                if super::is_assignment(a) {
                    i += 1;
                    continue;
                }
                break;
            }
            i += 1;
            if a == "--chdir" {
                found = Some(words.get(i).cloned().flatten());
                i += 1;
            } else if let Some(dir) = a.strip_prefix("--chdir=") {
                found = Some(Some(dir.to_string()));
            } else if matches!(a, "--unset" | "--argv0" | "--split-string") {
                i += 1;
            } else if !a.starts_with("--") {
                let short = &a[1..];
                // `-C`, `-u`, `-P`, `-S`, `-a` take the rest of the word or the next word.
                if let Some(at) = short.find(['C', 'u', 'P', 'S', 'a']) {
                    let rest = &short[at + 1..];
                    if short.as_bytes()[at] == b'C' {
                        found = Some(if rest.is_empty() {
                            let val = words.get(i).cloned().flatten();
                            i += 1;
                            val
                        } else {
                            Some(rest.to_string())
                        });
                    } else if rest.is_empty() {
                        i += 1;
                    }
                }
            }
        }
        if let Some(dir) = found {
            dirs.push(dir);
        }
    }
    dirs
}

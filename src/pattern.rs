//! Shell pattern matching and pathname expansion.

use crate::raw;
use std::os::unix::ffi::OsStrExt;

pub fn has_glob(s: &str) -> bool {
    s.bytes().any(|c| c == b'*' || c == b'?' || c == b'[')
}

/// The same question for a complete word: a `[` counts only if a `]` can close it.
/// This keeps the `[` command and a lone bracket away from the file system.
pub fn word_has_glob(s: &str) -> bool {
    let b = s.as_bytes();
    b.iter().enumerate().any(|(i, &c)| {
        c == b'*' || c == b'?' || (c == b'[' && b.len() > i + 2 && b[i + 2..].contains(&b']'))
    })
}

/// Escape pattern characters so the text matches itself.
pub fn escape_into(s: &str, out: &mut String) {
    for c in s.chars() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
}

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    escape_into(s, &mut o);
    o
}

fn unescape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            if let Some(n) = it.next() {
                o.push(n);
            }
        } else {
            o.push(c);
        }
    }
    o
}

fn class_match(name: &str, c: char) -> bool {
    match name {
        "alpha" => c.is_alphabetic(),
        "digit" => c.is_ascii_digit(),
        "alnum" => c.is_alphanumeric(),
        "upper" => c.is_uppercase(),
        "lower" => c.is_lowercase(),
        "space" => c.is_whitespace(),
        "blank" => c == ' ' || c == '\t',
        "punct" => c.is_ascii_punctuation(),
        "xdigit" => c.is_ascii_hexdigit(),
        "cntrl" => c.is_control(),
        "print" => !c.is_control(),
        "graph" => !c.is_control() && c != ' ',
        _ => false,
    }
}

/// Match a bracket expression that starts at `p[i] == '['`.
/// Returns `(matched, index after ']')`, or `None` if there is no closing bracket.
fn bracket(p: &[char], i: usize, c: char) -> Option<(bool, usize)> {
    let mut j = i + 1;
    let mut neg = false;
    if j < p.len() && (p[j] == '!' || p[j] == '^') {
        neg = true;
        j += 1;
    }
    let mut matched = false;
    let mut first = true;
    loop {
        if j >= p.len() {
            return None;
        }
        if p[j] == ']' && !first {
            j += 1;
            break;
        }
        first = false;
        if p[j] == '[' && j + 1 < p.len() && p[j + 1] == ':' {
            if let Some(end) =
                (j + 2..p.len().saturating_sub(1)).find(|k| p[*k] == ':' && p[*k + 1] == ']')
            {
                let name: String = p[j + 2..end].iter().collect();
                if class_match(&name, c) {
                    matched = true;
                }
                j = end + 2;
                continue;
            }
        }
        let mut lo = p[j];
        if lo == '\\' && j + 1 < p.len() {
            j += 1;
            lo = p[j];
        }
        j += 1;
        if j + 1 < p.len() && p[j] == '-' && p[j + 1] != ']' {
            let mut hi = p[j + 1];
            j += 2;
            if hi == '\\' && j < p.len() {
                hi = p[j];
                j += 1;
            }
            if lo <= c && c <= hi {
                matched = true;
            }
        } else if lo == c {
            matched = true;
        }
    }
    Some((matched != neg, j))
}

fn match_chars(p: &[char], s: &[char], nocase: bool) -> bool {
    // NO_CASE_GLOB folds literal characters, including quoted ones. Bracket
    // expressions still compare the original characters. The C locale has
    // already mapped non-ASCII bytes to private-use characters.
    let same = |a: char, b: char| {
        a == b
            || nocase
                && if a.is_ascii() && b.is_ascii() {
                    a.eq_ignore_ascii_case(&b)
                } else {
                    a.to_lowercase().next() == b.to_lowercase().next()
                }
    };
    let (mut pi, mut si) = (0usize, 0usize);
    let mut star_p = usize::MAX;
    let mut star_s = 0usize;
    while si < s.len() {
        if pi < p.len() {
            match p[pi] {
                '*' => {
                    star_p = pi;
                    star_s = si;
                    pi += 1;
                    continue;
                }
                '?' => {
                    pi += 1;
                    si += 1;
                    continue;
                }
                '[' => match bracket(p, pi, s[si]) {
                    Some((true, next)) => {
                        pi = next;
                        si += 1;
                        continue;
                    }
                    Some((false, _)) => {}
                    None => {
                        if s[si] == '[' {
                            pi += 1;
                            si += 1;
                            continue;
                        }
                    }
                },
                '\\' if pi + 1 < p.len() => {
                    if same(p[pi + 1], s[si]) {
                        pi += 2;
                        si += 1;
                        continue;
                    }
                }
                c => {
                    if same(c, s[si]) {
                        pi += 1;
                        si += 1;
                        continue;
                    }
                }
            }
        }
        if star_p != usize::MAX {
            pi = star_p + 1;
            star_s += 1;
            si = star_s;
            continue;
        }
        return false;
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn fnmatch(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = s.chars().collect();
    match_chars(&p, &t, false)
}

pub struct Pat(Vec<char>);

impl Pat {
    pub fn new(pat: &str) -> Pat {
        Pat(pat.chars().collect())
    }
    pub fn matches(&self, s: &[char]) -> bool {
        match_chars(&self.0, s, false)
    }
}

fn comp_has_meta(c: &str) -> bool {
    let b = c.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'*' | b'?' | b'[' => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

fn exists(path: &str) -> bool {
    std::fs::symlink_metadata(raw::os(path)).is_ok()
}

/// How the names of a folder are read and ordered.
#[derive(Clone, Copy)]
pub struct Read {
    /// Keep the order of the folder: the caller sorts the complete paths, as zsh does.
    pub as_found: bool,
    /// The locale has one character for each byte.
    pub bytes: bool,
    /// Enable zsh recursive `**/` pathname expansion (does not follow symlinks).
    pub globstar: bool,
    /// NO_CASE_GLOB applies to all components of a globbed path.
    pub nocase: bool,
}

/// One character for each byte. A byte above ASCII becomes a character for private use,
/// which is in no class such as `[[:alpha:]]`, as in the C locale.
fn widen(s: &[u8]) -> impl Iterator<Item = char> + '_ {
    s.iter().map(|b| match b {
        0..=0x7f => *b as char,
        _ => char::from_u32(0xf700 + u32::from(*b)).unwrap_or('?'),
    })
}

/// The order of the bytes of the names.
fn sort(names: &mut [String]) {
    if names.iter().any(|n| raw::has(n)) {
        names.sort_by(|a, b| raw::bytes(a).cmp(&raw::bytes(b)));
    } else {
        names.sort();
    }
}

fn glob_rec(prefix: &str, comps: &[&str], read: Read, out: &mut Vec<String>) {
    let comp = comps[0];
    let last = comps.len() == 1;
    if comp.is_empty() {
        // a trailing slash, or a doubled slash
        if last {
            if std::fs::metadata(raw::os(if prefix.is_empty() { "." } else { prefix }))
                .map(|m| m.is_dir())
                .unwrap_or(false)
            {
                out.push(prefix.to_string());
            }
        } else {
            glob_rec(prefix, &comps[1..], read, out);
        }
        return;
    }
    // Under NO_CASE_GLOB even a literal directory name needs its actual
    // spelling from readdir. Dot and dot-dot are never directory entries.
    if matches!(comp, "." | "..") || (!read.nocase && !comp_has_meta(comp)) {
        let path = format!("{prefix}{}", unescape(comp));
        if last {
            if exists(&path) {
                out.push(path);
            }
        } else {
            glob_rec(&format!("{path}/"), &comps[1..], read, out);
        }
        return;
    }
    if read.globstar && comp == "**" && !last {
        // Collapse consecutive `**` segments so `a/**/**/b` never duplicates matches.
        let mut next = 1;
        while next + 1 < comps.len() && comps[next] == "**" {
            next += 1;
        }
        // Match zero directories
        glob_rec(prefix, &comps[next..], read, out);
        // Match one or more real (non-symlink, non-hidden) directories
        let dir = if prefix.is_empty() { "." } else { prefix };
        let rd = match std::fs::read_dir(raw::os(dir)) {
            Ok(r) => r,
            Err(_) => return,
        };
        let mut subdirs: Vec<String> = Vec::new();
        for e in rd.flatten() {
            let name = e.file_name();
            let bytes = name.as_bytes();
            if bytes.first() == Some(&b'.') {
                continue;
            }
            if e.file_type().is_ok_and(|ft| ft.is_dir()) {
                subdirs.push(raw::text(bytes).into_owned());
            }
        }
        if !read.as_found {
            sort(&mut subdirs);
        }
        for n in subdirs {
            glob_rec(&format!("{prefix}{n}/"), &comps[next - 1..], read, out);
        }
        return;
    }
    let dir = if prefix.is_empty() { "." } else { prefix };
    let rd = match std::fs::read_dir(raw::os(dir)) {
        Ok(r) => r,
        Err(_) => return,
    };
    let pat: Vec<char> = if read.bytes {
        widen(&raw::bytes(comp)).collect()
    } else {
        comp.chars().collect()
    };
    let dot_ok = comp.starts_with('.');
    let mut names: Vec<String> = Vec::new();
    let mut chars = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name();
        let bytes = name.as_bytes();
        if bytes.first() == Some(&b'.') && !dot_ok {
            continue;
        }
        let name = raw::text(bytes);
        chars.clear();
        if read.bytes && !bytes.is_ascii() {
            chars.extend(widen(bytes));
        } else {
            chars.extend(name.chars());
        }
        if match_chars(&pat, &chars, read.nocase) {
            names.push(name.into_owned());
        }
    }
    if !read.as_found {
        sort(&mut names);
    }
    for n in names {
        let path = format!("{prefix}{n}");
        if last {
            out.push(path);
        } else {
            glob_rec(&format!("{path}/"), &comps[1..], read, out);
        }
    }
}

/// Expand a pathname pattern. An empty result means no file matched.
pub fn glob(pat: &str, read: Read) -> Vec<String> {
    let mut out = Vec::new();
    let (prefix, rest) = if let Some(r) = pat.strip_prefix('/') {
        ("/", r)
    } else {
        ("", pat)
    };
    let comps: Vec<&str> = rest.split('/').collect();
    if comps.is_empty() {
        return out;
    }
    glob_rec(prefix, &comps, read, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rush-unit-pattern-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pattern_classes_escapes_and_glob_rec() {
        for (cls, ch) in [
            ("digit", '5'),
            ("alnum", 'a'),
            ("upper", 'Z'),
            ("lower", 'm'),
            ("space", ' '),
            ("blank", '\t'),
            ("punct", '!'),
            ("xdigit", 'f'),
            ("cntrl", '\x01'),
            ("print", 'x'),
            ("graph", 'x'),
        ] {
            assert!(class_match(cls, ch));
        }
        assert!(!class_match("bogus", 'a'));
        assert_eq!(unescape("a\\*b\\?"), "a*b?");
        assert!(fnmatch("[\\a-\\z]", "m"));
        assert!(fnmatch("a\\*b", "a*b"));
        assert!(fnmatch("[unclosed", "[unclosed"));
        assert!(!comp_has_meta("a\\*b"));

        let dir = temp_dir("glob");
        std::fs::create_dir_all(dir.join("sub/deep")).unwrap();
        std::fs::write(dir.join("sub/deep/f.txt"), "hi").unwrap();
        let read = Read {
            as_found: false,
            bytes: false,
            globstar: true,
            nocase: false,
        };
        let pat = format!("{}/**/f.txt", dir.display());
        let found = glob(&pat, read);
        assert_eq!(found.len(), 1);
        let missing_pat = format!("{}/no_dir/*/f.txt", dir.display());
        assert!(glob(&missing_pat, read).is_empty());

        // Close split gaps in `pattern.rs`: bracket ranges, negation `[!a-z]`, literal `]` first,
        // `?` / `*` / backslash escapes, directory-only trailing `/` glob, hidden dotfile glob.
        assert!(fnmatch("[a-z]?", "m9"));
        assert!(fnmatch("[!0-9]*", "abc"));
        assert!(!fnmatch("[!a-z]", "m"));
        assert!(fnmatch("[]a]", "]"));
        assert!(fnmatch("a\\*b", "a*b"));
        std::fs::write(dir.join(".hidden"), "h").unwrap();
        assert!(!glob(&format!("{}/sub/", dir.display()), read).is_empty());
        assert!(!glob(&format!("{}/.*", dir.display()), read).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

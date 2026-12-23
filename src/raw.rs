//! Bytes that are not UTF-8, inside a `String` (docs/issues/029-non-utf8-bytes.md).
//!
//! Arguments, the environment, file names and output are bytes, but the shell works
//! on `String`. Each byte that is not part of a valid character is held as one
//! character of `U+10FE80..=U+10FEFF`, the byte plus `0x10FE00`. A character of that
//! range in the input is held as its four bytes, so the way back is always exact.
//!
//! Every string of the shell is held so: words, variables, the text of a command. Data and
//! names that a tool reads for itself, and the values of `std::env`, are not.
//!
//! [`text`] and [`string`] are for what comes in. [`bytes`] and [`os`] are for what goes
//! out. A native tool does not know these characters: with one in an argument
//! ([`has`]), the program in `PATH` runs.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

const BASE: u32 = 0x10_FE00;
/// The first byte of the UTF-8 form of each character of the range. It is rare in text,
/// so one search for it is the whole cost for almost every string.
const LEAD: u8 = 0xF4;

/// The byte that `c` stands for.
pub fn byte(c: char) -> Option<u8> {
    match c as u32 {
        n @ 0x10_FE80..=0x10_FEFF => Some((n - BASE) as u8),
        _ => None,
    }
}

/// The byte that the UTF-8 form at the start of `b` stands for. The form has 4 bytes.
pub fn byte_at(b: &[u8]) -> Option<u8> {
    match b {
        [LEAD, 0x8F, high @ (0xBA | 0xBB), low @ 0x80..=0xBF, ..] => {
            Some(((high - 0xB8) << 6) | (low & 0x3F))
        }
        _ => None,
    }
}

/// True if a character of `s` stands for a byte.
pub fn has(s: &str) -> bool {
    holds(s.as_bytes())
}

fn holds(mut b: &[u8]) -> bool {
    loop {
        // `memchr` of the system is much faster than a loop on a long text
        let p = unsafe { libc::memchr(b.as_ptr().cast(), LEAD.into(), b.len()) };
        if p.is_null() {
            return false;
        }
        b = &b[p as usize - b.as_ptr() as usize..];
        if byte_at(b).is_some() {
            return true;
        }
        b = &b[1..];
    }
}

#[cold]
fn encode(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len() + 16);
    let push = |out: &mut String, b: u8| {
        out.extend(char::from_u32(BASE + u32::from(b)));
    };
    for chunk in b.utf8_chunks() {
        for c in chunk.valid().chars() {
            if byte(c).is_some() {
                for b in c.encode_utf8(&mut [0; 4]).bytes() {
                    push(&mut out, b);
                }
            } else {
                out.push(c);
            }
        }
        for b in chunk.invalid() {
            push(&mut out, *b);
        }
    }
    out
}

/// The text of bytes from outside.
pub fn text(b: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(b) {
        Ok(s) if !has(s) => Cow::Borrowed(s),
        _ => Cow::Owned(encode(b)),
    }
}

/// `text` for bytes that the caller no longer needs.
pub fn string(b: Vec<u8>) -> String {
    match String::from_utf8(b) {
        Ok(s) if !has(&s) => s,
        Ok(s) => encode(s.as_bytes()),
        Err(e) => encode(e.as_bytes()),
    }
}

/// The text of a path or another string of the system.
pub fn os_string(s: impl AsRef<OsStr>) -> String {
    text(s.as_ref().as_bytes()).into_owned()
}

/// The value of a variable of the process, as text of the shell.
pub fn var(name: &str) -> Option<String> {
    std::env::var_os(name).map(os_string)
}

/// The bytes that `s` stands for.
pub fn bytes(s: &str) -> Cow<'_, [u8]> {
    let b = s.as_bytes();
    if !holds(b) {
        return Cow::Borrowed(b);
    }
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match byte_at(&b[i..]) {
            Some(one) => {
                out.push(one);
                i += 4;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    Cow::Owned(out)
}

/// `bytes` as a path, an argument or a value for the system.
pub fn os(s: &str) -> Cow<'_, OsStr> {
    match bytes(s) {
        Cow::Borrowed(b) => Cow::Borrowed(OsStr::from_bytes(b)),
        Cow::Owned(b) => Cow::Owned(std::os::unix::ffi::OsStringExt::from_vec(b)),
    }
}

/// Joined parts can make a valid character from bytes that were not valid alone.
pub fn settle(s: String) -> String {
    if has(&s) {
        string(bytes(&s).into_owned())
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_input_comes_back() {
        let all: Vec<u8> = (0..=255).collect();
        let cases: [&[u8]; 9] = [
            b"",
            b"plain",
            "é中😀\u{10ffff}\u{10fdff}".as_bytes(),
            b"\xe9t",
            b"\xe4\xbd",
            b"\xf4\x8f\xbb",
            "\u{10fe80}x\u{10feff}".as_bytes(),
            b"\xed\xa0\x80",
            &all,
        ];
        for b in cases {
            assert_eq!(*bytes(&text(b)), *b);
            assert_eq!(*bytes(&string(b.to_vec())), *b);
            assert_eq!(os(&text(b)).as_bytes(), b);
        }
        // every pair: also the ones that cut a character
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                assert_eq!(*bytes(&text(&[a, b])), [a, b]);
            }
        }
    }

    #[test]
    fn only_what_needs_it_changes() {
        assert!(matches!(text("é中".as_bytes()), Cow::Borrowed("é中")));
        assert!(!has("é中😀\u{10ffff}"));
        assert_eq!(text(b"\xe9t").chars().count(), 2);
        assert_eq!(byte(text(b"\x80").chars().next().unwrap()), Some(0x80));
        assert_eq!(byte_at(text(b"\xff").as_bytes()), Some(0xff));
        assert_eq!(byte('é'), None);
        // two parts make one character
        let joined = format!("{}{}", text(b"\xc3"), text(b"\xa9"));
        assert_eq!(settle(joined), "é");
    }
}

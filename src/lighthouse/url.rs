//! URLs as JavaScript's `URL` has them: https://url.spec.whatwg.org/ (027 section 7.3).

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Url {
    scheme: String,
    username: String,
    password: String,
    /// As it is written, with the brackets of an IPv6 address.
    host: Option<String>,
    port: Option<u16>,
    path: Path,
    query: Option<String>,
    fragment: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum Path {
    /// `mailto:someone`: text that no relative URL changes.
    Opaque(String),
    List(Vec<String>),
}

impl Url {
    /// `new URL(input)`; `None` when that throws.
    pub fn parse(input: &str) -> Option<Url> {
        parse(input, None)
    }

    /// `new URL(input, base)`.
    pub fn join(input: &str, base: &str) -> Option<Url> {
        let base = Url::parse(base)?;
        parse(input, Some(&base))
    }

    pub fn href(&self) -> String {
        let mut out = self.protocol();
        if self.host.is_some() {
            out.push_str("//");
            if !self.username.is_empty() || !self.password.is_empty() {
                out.push_str(&self.username);
                if !self.password.is_empty() {
                    out.push(':');
                    out.push_str(&self.password);
                }
                out.push('@');
            }
            out.push_str(&self.host());
        } else if matches!(&self.path, Path::List(p) if p.len() > 1 && p[0].is_empty()) {
            // Without this the path would read as a host.
            out.push_str("/.");
        }
        out.push_str(&self.pathname());
        for (mark, part) in [('?', &self.query), ('#', &self.fragment)] {
            if let Some(part) = part {
                out.push(mark);
                out.push_str(part);
            }
        }
        out
    }

    pub fn without_fragment(&self) -> Url {
        Url {
            fragment: None,
            ..self.clone()
        }
    }

    pub fn origin(&self) -> String {
        match self.scheme.as_str() {
            "blob" => match Url::parse(&self.pathname()) {
                Some(url) if matches!(url.scheme.as_str(), "http" | "https") => url.origin(),
                _ => "null".into(),
            },
            "http" | "https" | "ws" | "wss" | "ftp" => {
                format!("{}//{}", self.protocol(), self.host())
            }
            _ => "null".into(),
        }
    }

    /// With the colon.
    pub fn protocol(&self) -> String {
        format!("{}:", self.scheme)
    }

    #[cfg_attr(not(test), allow(dead_code))] // Only the tests compare it with Node.
    pub fn username(&self) -> &str {
        &self.username
    }

    #[cfg_attr(not(test), allow(dead_code))] // Only the tests compare it with Node.
    pub fn password(&self) -> &str {
        &self.password
    }

    /// With the port, if it is not the default one.
    pub fn host(&self) -> String {
        match self.port {
            Some(port) => format!("{}:{port}", self.hostname()),
            None => self.hostname().into(),
        }
    }

    pub fn hostname(&self) -> &str {
        self.host.as_deref().unwrap_or_default()
    }

    #[cfg_attr(not(test), allow(dead_code))] // Only the tests compare it with Node.
    pub fn port(&self) -> String {
        self.port.map(|p| p.to_string()).unwrap_or_default()
    }

    pub fn pathname(&self) -> String {
        match &self.path {
            Path::Opaque(path) => path.clone(),
            Path::List(parts) => {
                let mut out = String::new();
                for part in parts {
                    out.push('/');
                    out.push_str(part);
                }
                out
            }
        }
    }

    /// With the question mark, or empty.
    pub fn search(&self) -> String {
        marked('?', &self.query)
    }

    #[cfg_attr(not(test), allow(dead_code))] // Only the tests compare it with Node.
    /// With the number sign, or empty.
    pub fn hash(&self) -> String {
        marked('#', &self.fragment)
    }
}

fn marked(mark: char, part: &Option<String>) -> String {
    match part.as_deref() {
        None | Some("") => String::new(),
        Some(part) => format!("{mark}{part}"),
    }
}

/// The default port of a scheme; `None` when the scheme is not special.
fn special(scheme: &str) -> Option<Option<u16>> {
    match scheme {
        "http" | "ws" => Some(Some(80)),
        "https" | "wss" => Some(Some(443)),
        "ftp" => Some(Some(21)),
        "file" => Some(None),
        _ => None,
    }
}

// The percent-encode sets, for ASCII above the control characters.
const FRAGMENT: &str = " \"<>`";
const QUERY: &str = " \"#<>";
const SPECIAL_QUERY: &str = " \"#<>'";
const PATH: &str = " \"#<>?^`{}";
const USERINFO: &str = " \"#<>?^`{}/:;=@[\\]|";

fn encode(text: &[char], set: &str, out: &mut String) {
    for &c in text {
        if c.is_ascii() && !c.is_ascii_control() && !set.contains(c) {
            out.push(c);
            continue;
        }
        for byte in c.encode_utf8(&mut [0; 4]).bytes() {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
}

fn encoded(text: &[char], set: &str) -> String {
    let mut out = String::with_capacity(text.len());
    encode(text, set, &mut out);
    out
}

/// The basic URL parser. The states of the standard are here the parts of the input, one
/// after the other.
fn parse(input: &str, base: Option<&Url>) -> Option<Url> {
    let input: Vec<char> = input
        .trim_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    // The fragment and the query end every other part, except for an opaque path.
    let (rest, fragment) = cut(&input, '#');
    let fragment = fragment.map(|f| encoded(f, FRAGMENT));

    let Some(colon) = scheme_end(rest) else {
        return relative(rest, fragment, base?);
    };
    let scheme: String = rest[..colon]
        .iter()
        .collect::<String>()
        .to_ascii_lowercase();
    let rest = &rest[colon + 1..];
    let is_special = special(&scheme).is_some();
    if scheme == "file" {
        return file(rest, fragment, base.filter(|b| b.scheme == "file"));
    }
    if is_special {
        // `http:x` is relative to a base of the same scheme.
        let slashes = rest.iter().take_while(|c| is_slash(**c, true)).count();
        if let Some(base) = base.filter(|b| b.scheme == scheme) {
            if !(rest.starts_with(&['/', '/'])) {
                return relative(rest, fragment, base);
            }
        }
        return authority(scheme, &rest[slashes..], fragment);
    }
    if rest.starts_with(&['/', '/']) {
        return authority(scheme, &rest[2..], fragment);
    }
    let (path, query) = cut(rest, '?');
    let query = query.map(|q| encoded(q, QUERY));
    let path = if path.first() == Some(&'/') {
        let mut list = Vec::new();
        segments(&path[1..], &scheme, &mut list);
        Path::List(list)
    } else {
        // A space at the end would be lost when the URL is read again.
        let spaces = path.iter().rev().take_while(|c| **c == ' ').count();
        let mut text = encoded(path, "");
        if spaces > 0 && (query.is_some() || fragment.is_some()) {
            text.truncate(text.len() - 1);
            text.push_str("%20");
        }
        Path::Opaque(text)
    };
    Some(Url {
        scheme,
        username: String::new(),
        password: String::new(),
        host: None,
        port: None,
        path,
        query,
        fragment,
    })
}

fn is_slash(c: char, special: bool) -> bool {
    c == '/' || (special && c == '\\')
}

/// The text before the first `mark`, and the text after it.
fn cut(text: &[char], mark: char) -> (&[char], Option<&[char]>) {
    match text.iter().position(|c| *c == mark) {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    }
}

fn scheme_end(text: &[char]) -> Option<usize> {
    if !text.first()?.is_ascii_alphabetic() {
        return None;
    }
    let end = text
        .iter()
        .position(|c| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))?;
    (text[end] == ':').then_some(end)
}

fn query_of(text: Option<&[char]>, scheme: &str) -> Option<String> {
    let set = match special(scheme) {
        Some(_) => SPECIAL_QUERY,
        None => QUERY,
    };
    text.map(|q| encoded(q, set))
}

/// A URL without a scheme.
fn relative(rest: &[char], fragment: Option<String>, base: &Url) -> Option<Url> {
    let Path::List(base_path) = &base.path else {
        // Only the fragment of an opaque URL can change.
        return (rest.is_empty() && fragment.is_some()).then(|| Url {
            fragment,
            ..base.clone()
        });
    };
    if base.scheme == "file" {
        return file(rest, fragment, Some(base));
    }
    let is_special = special(&base.scheme).is_some();
    let slash = |at: usize| rest.get(at).is_some_and(|c| is_slash(*c, is_special));
    if slash(0) && slash(1) {
        let extra = match is_special {
            true => rest.iter().take_while(|c| is_slash(**c, true)).count(),
            false => 2,
        };
        return authority(base.scheme.clone(), &rest[extra..], fragment);
    }
    let (path, query) = cut(rest, '?');
    let mut url = Url {
        query: query_of(query, &base.scheme),
        fragment,
        ..base.clone()
    };
    if path.is_empty() {
        if query.is_none() {
            url.query.clone_from(&base.query);
        }
        return Some(url);
    }
    let mut list = Vec::new();
    let mut path = path;
    if slash(0) {
        path = &path[1..];
    } else {
        list.clone_from(base_path);
        list.pop();
    }
    segments(path, &base.scheme, &mut list);
    url.path = Path::List(list);
    Some(url)
}

/// `user:password@host:port/path?query`, after the slashes.
fn authority(scheme: String, rest: &[char], fragment: Option<String>) -> Option<Url> {
    let is_special = special(&scheme).is_some();
    let end = rest
        .iter()
        .position(|c| *c == '?' || is_slash(*c, is_special))
        .unwrap_or(rest.len());
    let (server, rest) = rest.split_at(end);
    let (mut username, mut password) = (String::new(), String::new());
    let mut place = server;
    if let Some(at) = server.iter().rposition(|c| *c == '@') {
        let (user, secret) = cut(&server[..at], ':');
        username = encoded(user, USERINFO);
        password = secret.map(|s| encoded(s, USERINFO)).unwrap_or_default();
        place = &server[at + 1..];
        if place.is_empty() {
            return None;
        }
    }
    // The colons of an IPv6 address are not that of the port.
    let bracket = place.iter().position(|c| *c == '[');
    let close = place.iter().position(|c| *c == ']');
    let mut inside = false;
    let colon = place.iter().position(|c| {
        match c {
            '[' => inside = true,
            ']' => inside = false,
            _ => {}
        }
        *c == ':' && !inside
    });
    if bracket.is_some() && close.is_none() {
        return None;
    }
    let (name, port) = match colon {
        Some(at) => (&place[..at], &place[at + 1..]),
        None => (place, &[][..]),
    };
    if name.is_empty() && (is_special || colon.is_some() || server.contains(&'@')) {
        return None;
    }
    let host = if name.is_empty() {
        String::new()
    } else {
        host(name, is_special)?
    };
    let port = match port {
        [] => None,
        digits => {
            let mut number = 0u32;
            for digit in digits {
                number = number * 10 + digit.to_digit(10)?;
                if number > 0xffff {
                    return None;
                }
            }
            Some(number as u16).filter(|p| special(&scheme) != Some(Some(*p)))
        }
    };
    let (path, query) = cut(rest, '?');
    let mut list = Vec::new();
    if is_special || !path.is_empty() {
        segments(path.get(1..).unwrap_or_default(), &scheme, &mut list);
    }
    Some(Url {
        query: query_of(query, &scheme),
        path: Path::List(list),
        scheme,
        username,
        password,
        host: Some(host),
        port,
        fragment,
    })
}

/// The path state: `path` is after its first slash, and goes on `list`.
fn segments(path: &[char], scheme: &str, list: &mut Vec<String>) {
    let is_special = special(scheme).is_some();
    let mut parts = path.split(|c| is_slash(*c, is_special)).peekable();
    while let Some(part) = parts.next() {
        let last = parts.peek().is_none();
        let text = encoded(part, PATH);
        let dots = match text.len() <= 6 {
            true => text.to_ascii_lowercase().replace("%2e", "."),
            false => String::new(),
        };
        match dots.as_str() {
            ".." => {
                // A drive letter stays.
                if !(scheme == "file" && list.len() == 1 && is_drive(&list[0], true)) {
                    list.pop();
                }
                if last {
                    list.push(String::new());
                }
            }
            "." => {
                if last {
                    list.push(String::new());
                }
            }
            _ if scheme == "file" && list.is_empty() && is_drive(&text, false) => {
                list.push(format!("{}:", &text[..1]));
            }
            _ => list.push(text),
        }
    }
}

/// `C:` or, if not `normal`, also `C|`.
fn is_drive(text: &str, normal: bool) -> bool {
    match text.as_bytes() {
        [letter, b':'] => letter.is_ascii_alphabetic(),
        [letter, b'|'] => !normal && letter.is_ascii_alphabetic(),
        _ => false,
    }
}

/// Does the text start with a drive letter that ends there?
fn starts_with_drive(text: &[char]) -> bool {
    matches!(text, [letter, ':' | '|', rest @ ..] if letter.is_ascii_alphabetic()
        && rest.first().is_none_or(|c| matches!(c, '/' | '\\' | '?')))
}

/// The file states: `rest` is after the scheme, if there was one.
fn file(rest: &[char], fragment: Option<String>, base: Option<&Url>) -> Option<Url> {
    let slash = |at: usize| rest.get(at).is_some_and(|c| is_slash(*c, true));
    let base_path = match base.map(|b| &b.path) {
        Some(Path::List(list)) => list.as_slice(),
        _ => &[],
    };
    let mut url = Url {
        scheme: "file".into(),
        username: String::new(),
        password: String::new(),
        host: Some(String::new()),
        port: None,
        path: Path::List(Vec::new()),
        query: None,
        fragment,
    };
    let mut list = Vec::new();
    let mut rest = rest;
    if slash(0) && slash(1) {
        let end = rest[2..]
            .iter()
            .position(|c| matches!(c, '/' | '\\' | '?'))
            .map_or(rest.len(), |at| at + 2);
        let name = &rest[2..end];
        if starts_with_drive(name) {
            rest = &rest[2..];
        } else {
            if !name.is_empty() {
                let name = host(name, true)?;
                if name != "localhost" {
                    url.host = Some(name);
                }
            }
            rest = &rest[end..];
            if rest.first().is_some_and(|c| is_slash(*c, true)) {
                rest = &rest[1..];
            }
        }
    } else if slash(0) {
        rest = &rest[1..];
        if let Some(base) = base {
            url.host.clone_from(&base.host);
            if !starts_with_drive(rest) {
                list.extend(base_path.first().filter(|p| is_drive(p, true)).cloned());
            }
        }
    } else if let Some(base) = base {
        url.host.clone_from(&base.host);
        let (path, query) = cut(rest, '?');
        if path.is_empty() {
            url.path = base.path.clone();
            url.query = match query {
                Some(_) => query_of(query, "file"),
                None => base.query.clone(),
            };
            return Some(url);
        }
        if !starts_with_drive(rest) {
            list.extend_from_slice(base_path);
            if !(list.len() == 1 && is_drive(&list[0], true)) {
                list.pop();
            }
        }
    }
    let (path, query) = cut(rest, '?');
    segments(path, "file", &mut list);
    url.path = Path::List(list);
    url.query = query_of(query, "file");
    Some(url)
}

fn forbidden_in_host(c: char) -> bool {
    matches!(
        c,
        '\0' | '\t'
            | '\n'
            | '\r'
            | ' '
            | '#'
            | '/'
            | ':'
            | '<'
            | '>'
            | '?'
            | '@'
            | '['
            | '\\'
            | ']'
            | '^'
            | '|'
    )
}

/// The host parser: a name, or an address in its usual form.
fn host(text: &[char], is_special: bool) -> Option<String> {
    if text.first() == Some(&'[') {
        let inside = text.strip_prefix(&['['])?.strip_suffix(&[']'])?;
        let inside: String = inside.iter().collect();
        return Some(format!("[{}]", ipv6(&inside)?));
    }
    if !is_special {
        if text.iter().any(|c| forbidden_in_host(*c)) {
            return None;
        }
        return Some(encoded(text, ""));
    }
    let name = percent_decoded(text);
    let name = match name.is_ascii() {
        true => name.to_ascii_lowercase(),
        false if name.len() > MAX_IDNA => return None,
        false => idna(&name)?,
    };
    if name.is_empty()
        || name
            .chars()
            .any(|c| forbidden_in_host(c) || c == '%' || c.is_ascii_control())
    {
        return None;
    }
    ipv4(&name)
}

/// The longest name that is not ASCII, in bytes. It is the limit of Node, and it matters: the
/// time of the system ICU grows with the square of the length.
const MAX_IDNA: usize = 16384;

fn percent_decoded(text: &[char]) -> String {
    let text: String = text.iter().collect();
    let bytes = text.as_bytes();
    let hex = |at: usize| (*bytes.get(at)? as char).to_digit(16);
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match (bytes[at], hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                at += 3;
            }
            (byte, ..) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A name whose last part is a number must be an IPv4 address; any other name stays.
fn ipv4(name: &str) -> Option<String> {
    let mut parts: Vec<&str> = name.split('.').collect();
    if parts.len() > 1 && parts.last() == Some(&"") {
        parts.pop();
    }
    let last = parts.last()?;
    let numeric = !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit());
    if !numeric && ipv4_number(last).is_none() {
        return Some(name.into());
    }
    if parts.len() > 4 {
        return None;
    }
    let mut numbers = Vec::new();
    for part in &parts {
        numbers.push(ipv4_number(part)?);
    }
    let end = numbers.pop()?;
    if numbers.iter().any(|n| *n > 255) || end >= 256u64.pow(4 - numbers.len() as u32) {
        return None;
    }
    let mut address = end;
    for (i, n) in numbers.iter().enumerate() {
        address += n << (8 * (3 - i));
    }
    let b = (address as u32).to_be_bytes();
    Some(format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]))
}

/// A number in base 8, 10 or 16. One that is too large for an address is still a number.
fn ipv4_number(text: &str) -> Option<u64> {
    let (digits, radix) = match text.as_bytes() {
        [] => return None,
        [b'0', b'x' | b'X', ..] => (&text[2..], 16),
        [b'0', _, ..] => (&text[1..], 8),
        _ => (text, 10),
    };
    digits.chars().try_fold(0u64, |n, c| {
        Some((n * u64::from(radix) + u64::from(c.to_digit(radix)?)).min(1 << 40))
    })
}

/// The address between the brackets, in its short form.
fn ipv6(text: &str) -> Option<String> {
    // `Ipv6Addr` reads the same forms as the standard, and no zone.
    let pieces = text.parse::<std::net::Ipv6Addr>().ok()?.segments();
    let (mut best, mut best_len) = (0, 1);
    let mut at = 0;
    while at < 8 {
        let len = pieces[at..].iter().take_while(|p| **p == 0).count();
        if len > best_len {
            (best, best_len) = (at, len);
        }
        at += len.max(1);
    }
    let join = |pieces: &[u16]| {
        let pieces: Vec<String> = pieces.iter().map(|p| format!("{p:x}")).collect();
        pieces.join(":")
    };
    Some(match best_len {
        1 => join(&pieces),
        _ => format!(
            "{}::{}",
            join(&pieces[..best]),
            join(&pieces[best + best_len..])
        ),
    })
}

/// A name that is not ASCII, as DNS has it, by the ICU of macOS (`<unicode/uidna.h>`).
fn idna(name: &str) -> Option<String> {
    use std::ffi::{c_char, c_int, c_void};

    #[repr(C)]
    struct Info {
        size: i16,
        transitional_different: i8,
        reserved: i8,
        errors: u32,
        reserved2: i32,
        reserved3: i32,
    }
    type Open = unsafe extern "C" fn(u32, *mut c_int) -> *mut c_void;
    type Close = unsafe extern "C" fn(*mut c_void);
    type ToAscii = unsafe extern "C" fn(
        *const c_void,
        *const c_char,
        i32,
        *mut c_char,
        i32,
        *mut Info,
        *mut c_int,
    ) -> i32;
    // CHECK_BIDI | CHECK_CONTEXTJ | NONTRANSITIONAL_TO_ASCII
    const OPTIONS: u32 = 0x4 | 0x8 | 0x10;
    // Lengths, empty labels and hyphens are no errors in a URL.
    const ALLOWED: u32 = 0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20;

    // The library stays loaded.
    let library = unsafe {
        libc::dlopen(
            c"/usr/lib/libicucore.A.dylib".as_ptr(),
            libc::RTLD_LAZY | libc::RTLD_LOCAL,
        )
    };
    if library.is_null() {
        return None;
    }
    let symbol = |name: &std::ffi::CStr| {
        let found = unsafe { libc::dlsym(library, name.as_ptr()) };
        (!found.is_null()).then_some(found)
    };
    let open = symbol(c"uidna_openUTS46")?;
    let close = symbol(c"uidna_close")?;
    let convert = symbol(c"uidna_nameToASCII_UTF8")?;
    // Four bytes for each byte: punycode is not longer than that.
    let mut out = vec![0u8; name.len().checked_mul(4)?.checked_add(64)?];
    let length = i32::try_from(name.len()).ok()?;
    let capacity = i32::try_from(out.len()).ok()?;
    let mut info = Info {
        size: std::mem::size_of::<Info>() as i16,
        transitional_different: 0,
        reserved: 0,
        errors: 0,
        reserved2: 0,
        reserved3: 0,
    };
    let mut status: c_int = 0;
    let written = unsafe {
        let open: Open = std::mem::transmute(open);
        let close: Close = std::mem::transmute(close);
        let convert: ToAscii = std::mem::transmute(convert);
        let idna = open(OPTIONS, &mut status);
        if status > 0 || idna.is_null() {
            return None;
        }
        let written = convert(
            idna,
            name.as_ptr().cast(),
            length,
            out.as_mut_ptr().cast(),
            capacity,
            &mut info,
            &mut status,
        );
        close(idna);
        written
    };
    if status > 0 || info.errors & !ALLOWED != 0 {
        return None;
    }
    out.truncate(usize::try_from(written).ok()?);
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighthouse::tests::unit_cases;

    #[test]
    fn urls_are_those_of_node() {
        let mut failures = Vec::new();
        for case in unit_cases("urls.json") {
            let input = case.get_str("input").unwrap();
            let got = match case.get_str("base") {
                Some(base) => Url::join(input, base),
                None => Url::parse(input),
            };
            let want = case.get("url").and_then(|u| u.as_object());
            let (Some(got), Some(want)) = (&got, want) else {
                if got.is_some() != want.is_some() {
                    failures.push(format!("{case:?}: {got:?}"));
                }
                continue;
            };
            for (part, value) in want {
                let got = match part.as_str() {
                    "href" => got.href(),
                    "origin" => got.origin(),
                    "protocol" => got.protocol(),
                    "username" => got.username().into(),
                    "password" => got.password().into(),
                    "host" => got.host(),
                    "hostname" => got.hostname().into(),
                    "port" => got.port(),
                    "pathname" => got.pathname(),
                    "search" => got.search(),
                    "hash" => got.hash(),
                    _ => panic!("{part}"),
                };
                if Some(got.as_str()) != value.as_str() {
                    failures.push(format!("{input:?}: {part} {got:?}, want {value:?}"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// A page chooses its links, so their length must not matter much.
    #[test]
    fn a_long_url_does_not_take_long() {
        let start = std::time::Instant::now();
        let long = "../a%zz é/".repeat(200_000);
        assert!(Url::join(&long, "http://example.com/").is_some());
        assert!(Url::parse(&format!("http://{}/", "a.".repeat(500_000))).is_some());
        // The time of the system ICU grows with the square of the length.
        let labels = format!("http://{}/", "ü.".repeat(400_000));
        assert_eq!(Url::parse(&labels), None);
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    }

    /// Node refuses more than 16,384 bytes, counted after percent-decoding, but only when
    /// they are not all ASCII.
    #[test]
    fn a_host_that_is_not_ascii_has_a_limit() {
        let ok = |label: &str, bytes: usize| {
            let end = bytes - label.len() * (bytes / label.len());
            let host = label.repeat(bytes / label.len()) + &"a".repeat(end);
            Url::parse(&format!("http://{host}/")).is_some()
        };
        assert!(ok("ü.", 16384));
        assert!(!ok("ü.", 16385));
        assert!(ok("a.", 100_000));
        assert!(Url::parse(&format!("http://{}/", "%C3%BC.".repeat(5461))).is_some());
        assert!(Url::parse(&format!("http://{}/", "%C3%BC.".repeat(5462))).is_none());
    }
}

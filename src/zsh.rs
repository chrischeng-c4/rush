//! What agent prefix mode does as zsh does: the place that a message names, the text of
//! the messages, the names that only zsh knows, and the order of the files of a glob.

use crate::raw;
use crate::sys;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::ffi::{CStr, CString};

/// Where the shell is, as a message of zsh names it.
#[derive(Clone, Default)]
pub struct Place {
    /// The function that runs, and the line of its definition.
    pub func: Option<(String, u32)>,
    /// The line of the command in the text of `eval`.
    pub line: u32,
    /// The action of the `EXIT` trap runs.
    pub trap: bool,
    /// The line does not change: the body of a here-document.
    pub pinned: bool,
}

thread_local! {
    /// `None`: rush gives its own messages.
    static PLACE: RefCell<Option<Place>> = const { RefCell::new(None) };
}

pub fn start() {
    crate::signal::start_zsh();
    PLACE.with(|p| {
        *p.borrow_mut() = Some(Place {
            line: 1,
            ..Default::default()
        })
    });
}

pub fn get() -> Option<Place> {
    PLACE.with(|p| p.borrow().clone())
}

pub fn put(place: Option<Place>) {
    PLACE.with(|p| *p.borrow_mut() = place);
}

/// The command on `line` runs now.
pub fn at_line(line: u32) {
    PLACE.with(|p| {
        if let Some(p) = p.borrow_mut().as_mut() {
            if !p.pinned && !p.trap {
                p.line = line;
            }
        }
    });
}

/// `(eval):1: `, `(eval):cd:1: `, `f: ` or `zsh:1: `.
fn prefix(p: &Place, builtin: Option<&str>) -> String {
    let (name, line) = match &p.func {
        // the line in the function; zsh leaves out a line 0
        Some((name, at)) => (name.as_str(), p.line.saturating_sub(*at)),
        None if p.trap => ("zsh", 1),
        None => ("(eval)", p.line),
    };
    let mut s = format!("{name}:");
    if let Some(b) = builtin {
        s.push_str(b);
        s.push(':');
    }
    if line > 0 {
        s.push_str(&format!("{line}:"));
    }
    s.push(' ');
    s
}

/// The text as zsh writes it in a message: a control character is shown as `^x`, and
/// in the C locale some bytes of the upper half as `\M-x`.
fn visible(text: &str) -> Vec<u8> {
    let get = |name: &str| std::env::var(name).ok();
    let bytes = !text.is_ascii() && c_ctype(&get);
    let odd = raw::has(text);
    if !bytes && !odd && !text.bytes().any(|b| b.is_ascii_control()) {
        return text.as_bytes().to_vec();
    }
    let mut out = Vec::with_capacity(text.len());
    let real = raw::bytes(text);
    // in a locale with UTF-8 zsh shows each byte that is not in a character
    let mut invalid = vec![false; if odd && !bytes { real.len() } else { 0 }];
    if !invalid.is_empty() {
        let mut at = 0;
        for c in text.chars() {
            match raw::byte(c) {
                Some(_) => {
                    invalid[at] = true;
                    at += 1;
                }
                None => at += c.len_utf8(),
            }
        }
    }
    for (i, &b) in real.iter().enumerate() {
        // zsh on macOS shows these bytes of the upper half so, and no other
        let high =
            bytes && (matches!(b, 0x80..=0x9f) || b == 0xad) || invalid.get(i).is_some_and(|x| *x);
        if !high && !b.is_ascii_control() {
            out.push(b);
            continue;
        }
        if high {
            out.extend_from_slice(b"\\M-");
        }
        match b & 0x7f {
            0x7f => out.extend_from_slice(b"^?"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\t' => out.extend_from_slice(b"\\t"),
            c @ 0..=0x1f => out.extend_from_slice(&[b'^', c + 0x40]),
            c => out.push(c),
        }
    }
    out
}

/// A message of zsh, if the shell gives the messages of zsh. `builtin`: the command
/// that zsh names in the message.
pub fn say(builtin: Option<&str>, message: &str) -> bool {
    match get() {
        Some(p) => {
            let mut line = visible(&format!("{}{message}", prefix(&p, builtin)));
            line.push(b'\n');
            sys::write_all(2, &line);
            true
        }
        None => false,
    }
}

/// The message of zsh, or the message of rush.
pub fn err(builtin: Option<&str>, zsh: &str, rush: &str) {
    if !say(builtin, zsh) {
        sys::err(rush);
    }
}

/// The text of an error of the system, as zsh writes it.
pub fn errno_text(e: i32) -> String {
    let s = sys::strerror(e);
    let mut c = s.chars();
    match c.next() {
        // zsh writes the first letter as a small one, but not in `I/O error`
        Some(first) if !s.starts_with("I/O") => {
            first.to_lowercase().collect::<String>() + c.as_str()
        }
        _ => s,
    }
}

/// An error of the system for a file or a program.
pub fn file_err(builtin: Option<&str>, path: &str, e: i32) {
    if !say(builtin, &format!("{}: {path}", errno_text(e))) {
        sys::err(&format!("{path}: {}", sys::strerror(e)));
    }
}

/// The builtins of zsh 5.9. A glob with no match in the words of one of these stops the
/// command list; in the words of another program it fails that command only.
pub const BUILTINS: &[&str] = &[
    "-",
    ".",
    ":",
    "[",
    "alias",
    "autoload",
    "bg",
    "bindkey",
    "break",
    "builtin",
    "bye",
    "cd",
    "chdir",
    "command",
    "compadd",
    "comparguments",
    "compcall",
    "compctl",
    "compdescribe",
    "compfiles",
    "compgroups",
    "compquote",
    "compset",
    "comptags",
    "comptry",
    "compvalues",
    "continue",
    "declare",
    "dirs",
    "disable",
    "disown",
    "echo",
    "echotc",
    "echoti",
    "emulate",
    "enable",
    "eval",
    "exec",
    "exit",
    "export",
    "false",
    "fc",
    "fg",
    "float",
    "functions",
    "getln",
    "getopts",
    "hash",
    "history",
    "integer",
    "jobs",
    "kill",
    "let",
    "limit",
    "local",
    "log",
    "logout",
    "noglob",
    "popd",
    "print",
    "printf",
    "private",
    "pushd",
    "pushln",
    "pwd",
    "r",
    "read",
    "readonly",
    "rehash",
    "return",
    "sched",
    "set",
    "setopt",
    "shift",
    "source",
    "suspend",
    "test",
    "times",
    "trap",
    "true",
    "ttyctl",
    "type",
    "typeset",
    "ulimit",
    "umask",
    "unalias",
    "unfunction",
    "unhash",
    "unlimit",
    "unset",
    "unsetopt",
    "vared",
    "wait",
    "whence",
    "where",
    "which",
    "zcompile",
    "zformat",
    "zle",
    "zmodload",
    "zparseopts",
    "zregexparse",
    "zstyle",
];

/// The builtins that rush runs in agent mode. zsh runs a command with another builtin.
pub const RUSH_BUILTINS: &[&str] = &[
    ".", ":", "[", "break", "cd", "command", "continue", "echo", "exec", "exit", "export", "false",
    "kill", "local", "printf", "pwd", "read", "return", "set", "setopt", "shift", "source", "test",
    "trap", "true", "type", "typeset", "umask", "unset", "wait", "which",
];

/// Reserved words reported by zsh `which` as `<word>: shell reserved word`.
pub const ZSH_RESERVED_WORDS: &[&str] = &[
    "!",
    "[[",
    "case",
    "coproc",
    "declare",
    "do",
    "done",
    "elif",
    "else",
    "end",
    "esac",
    "export",
    "fi",
    "float",
    "for",
    "foreach",
    "function",
    "if",
    "integer",
    "local",
    "nocorrect",
    "readonly",
    "repeat",
    "select",
    "then",
    "time",
    "typeset",
    "until",
    "while",
    "{",
    "}",
];

/// The reserved words of zsh that rush does not read as words of its own.
pub const WORDS: &[&str] = &[
    "-",
    "[[",
    "coproc",
    "declare",
    "end",
    "export_",
    "float",
    "foreach",
    "function",
    "integer",
    "nocorrect",
    "readonly",
    "repeat",
    "select",
    "time",
    "typeset",
    "always",
];

/// Parameters of zsh with rules of their own: a command that sets one of these has
/// another effect in zsh.
pub const SPECIAL: &[&str] = &[
    "0",
    "ARGC",
    "CDPATH",
    "COLUMNS",
    "EGID",
    "EUID",
    "FIGNORE",
    "FPATH",
    "FUNCNEST",
    "GID",
    "HISTCHARS",
    "HISTCMD",
    "HISTSIZE",
    "KEYBOARD_HACK",
    "LINENO",
    "LINES",
    "MAILPATH",
    "MANPATH",
    "MODULE_PATH",
    "NULLCMD",
    "OLDPWD",
    "OPTARG",
    "OPTIND",
    "PPID",
    "PROMPT",
    "PROMPT2",
    "PROMPT3",
    "PROMPT4",
    "PS1",
    "PS2",
    "PS3",
    "PS4",
    "PSVAR",
    "PWD",
    "RANDOM",
    "READNULLCMD",
    "SAVEHIST",
    "SECONDS",
    "SHLVL",
    "SPROMPT",
    "TRY_BLOCK_ERROR",
    "TRY_BLOCK_INTERRUPT",
    "TTYIDLE",
    "UID",
    "USERNAME",
    "WORDCHARS",
    "ZSH_EVAL_CONTEXT",
    "ZSH_SUBSHELL",
    "_",
    "aliases",
    "argv",
    "builtins",
    "cdpath",
    "commands",
    "dirstack",
    "dis_aliases",
    "dis_builtins",
    "dis_functions",
    "dis_functions_source",
    "dis_galiases",
    "dis_patchars",
    "dis_reswords",
    "dis_saliases",
    "errnos",
    "fignore",
    "fpath",
    "funcfiletrace",
    "funcsourcetrace",
    "funcstack",
    "functions",
    "functions_source",
    "functrace",
    "galiases",
    "histchars",
    "history",
    "historywords",
    "jobdirs",
    "jobstates",
    "jobtexts",
    "keymaps",
    "langinfo",
    "mailpath",
    "manpath",
    "mapfile",
    "module_path",
    "modules",
    "nameddirs",
    "options",
    "parameters",
    "patchars",
    "path",
    "pipestatus",
    "prompt",
    "psvar",
    "reswords",
    "saliases",
    "signals",
    "status",
    "sysparams",
    "termcap",
    "terminfo",
    "userdirs",
    "usergroups",
    "watch",
    "widgets",
    "zsh_eval_context",
    "zsh_scheduled_events",
    "epochtime",
    "EPOCHSECONDS",
    "EPOCHREALTIME",
    "ERRNO",
];

/// The locale that zsh has for a category: the parameters of the shell, not the
/// environment of the process.
fn locale(get: &dyn Fn(&str) -> Option<String>, category: &str) -> String {
    ["LC_ALL", category, "LANG"]
        .iter()
        .find_map(|k| get(k).filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "C".into())
}

pub fn c_ctype(get: &dyn Fn(&str) -> Option<String>) -> bool {
    matches!(locale(get, "LC_CTYPE").as_str(), "C" | "POSIX")
}

/// NUMERIC_GLOB_SORT compares the digit runs at the first byte difference.
/// An equal numeric value (e.g. 002 and 2) keeps the original collation.
/// Compare lengths and then significant digits, without a machine integer limit.
fn numeric_order(a: &[u8], b: &[u8]) -> Ordering {
    let mut i = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    if !a.get(i).is_some_and(u8::is_ascii_digit) && !b.get(i).is_some_and(u8::is_ascii_digit) {
        return Ordering::Equal;
    }
    while i > 0 && a[i - 1].is_ascii_digit() {
        i -= 1;
    }
    if !a.get(i).is_some_and(u8::is_ascii_digit) || !b.get(i).is_some_and(u8::is_ascii_digit) {
        return Ordering::Equal;
    }
    fn significant(digits: &[u8]) -> &[u8] {
        let start = digits.iter().take_while(|&&d| d == b'0').count();
        let rest = &digits[start..];
        &rest[..rest.iter().take_while(|d| d.is_ascii_digit()).count()]
    }
    let (x, y) = (significant(&a[i..]), significant(&b[i..]));
    x.len().cmp(&y.len()).then_with(|| x.cmp(y))
}

/// Sort the names of a glob as zsh does, using `strcoll` except when
/// NUMERIC_GLOB_SORT orders a pair by its digits. zsh sorts from
/// the largest to the smallest and then takes the list from its end; names that are
/// equal in the locale stay in the order that this gives, so rush does the same.
pub fn sort_glob(names: &mut Vec<String>, get: &dyn Fn(&str) -> Option<String>, numeric: bool) {
    if names.len() < 2 {
        return;
    }
    let collate = locale(get, "LC_COLLATE");
    if matches!(collate.as_str(), "C" | "POSIX") {
        if numeric {
            names.sort_by(|a, b| numeric_order(a.as_bytes(), b.as_bytes()).then_with(|| a.cmp(b)));
        } else {
            names.sort();
        }
        return;
    }
    let ctype = locale(get, "LC_CTYPE");
    extern "C" fn descending<const NUMERIC: bool>(
        a: *const libc::c_void,
        b: *const libc::c_void,
    ) -> libc::c_int {
        // each element is a pointer to a string that ends with NUL
        unsafe {
            let a = *(a as *const *const libc::c_char);
            let b = *(b as *const *const libc::c_char);
            if NUMERIC {
                let ord = numeric_order(CStr::from_ptr(b).to_bytes(), CStr::from_ptr(a).to_bytes());
                if ord != Ordering::Equal {
                    return ord as libc::c_int;
                }
            }
            libc::strcoll(b, a)
        }
    }
    let owned: Vec<CString> = names.iter().map(|n| sys::cstr(n)).collect();
    let mut keys: Vec<*const libc::c_char> = owned.iter().map(|c| c.as_ptr()).collect();
    let set = |category: i32, value: &str| {
        let v = CString::new(value).unwrap_or_default();
        unsafe {
            let old = libc::setlocale(category, std::ptr::null());
            let old = (!old.is_null()).then(|| CStr::from_ptr(old).to_owned());
            if libc::setlocale(category, v.as_ptr()).is_null() {
                libc::setlocale(category, c"C".as_ptr());
            }
            old
        }
    };
    let old_ctype = set(libc::LC_CTYPE, &ctype);
    let old_collate = set(libc::LC_COLLATE, &collate);
    unsafe {
        libc::qsort(
            keys.as_mut_ptr() as *mut libc::c_void,
            keys.len(),
            std::mem::size_of::<*const libc::c_char>(),
            Some(if numeric {
                descending::<true>
            } else {
                descending::<false>
            }),
        );
        for (category, old) in [(libc::LC_CTYPE, old_ctype), (libc::LC_COLLATE, old_collate)] {
            if let Some(old) = old {
                libc::setlocale(category, old.as_ptr());
            }
        }
    }
    *names = keys
        .iter()
        .rev()
        .map(|k| unsafe { CStr::from_ptr(*k) }.to_bytes())
        .map(|b| raw::text(b).into_owned())
        .collect();
}

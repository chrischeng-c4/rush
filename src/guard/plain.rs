//! Whether each `.` and `-` of a command is an argument of a program, for the rule of the
//! control characters in `$'...'` (issue 370). Only a command of simple parts is read:
//! words, quotes, `;`, `&`, `|`, newlines and redirections of files. Everything that the
//! reading does not know gives `false`, so the rule stays as it is for it.

use std::iter::Peekable;
use std::str::Chars;

/// Words after which the next one can be a command too, or shell builtins that define
/// aliases, code arrays or evaluate strings.
const BEFORE_A_COMMAND: &[&str] = &[
    "alias",
    "always",
    "autoload",
    "bind",
    "bindkey",
    "builtin",
    "case",
    "command",
    "compgen",
    "complete",
    "coproc",
    "declare",
    "do",
    "done",
    "elif",
    "else",
    "enable",
    "end",
    "esac",
    "exec",
    "export",
    "fi",
    "for",
    "foreach",
    "function",
    "hash",
    "if",
    "let",
    "local",
    "mapfile",
    "nocorrect",
    "noglob",
    "print",
    "printf",
    "read",
    "readarray",
    "readonly",
    "repeat",
    "select",
    "set",
    "setopt",
    "shopt",
    "then",
    "time",
    "typeset",
    "until",
    "vared",
    "while",
    "zformat",
    "zparseopts",
    "zregexparse",
    "zstyle",
];

/// The characters between the names that the rule looks for.
pub(super) fn parts(c: char) -> bool {
    c.is_whitespace() || "'\"`\\$;|&()<>{}=/".contains(c)
}

fn has_dot(text: &str) -> bool {
    text.split(parts).any(|w| w == "." || w == "-")
}

/// True if no `.` or `-` of `text` can be a command: each one is a whole argument, or a
/// part of one, of a program whose name is written out.
pub(super) fn dots_are_arguments(text: &str) -> bool {
    let mut chars = text.chars().peekable();
    // the name of the program has been read
    let mut named = false;
    // the next word is the file of a redirection
    let mut target = false;
    while let Some(&c) = chars.peek() {
        match c {
            ' ' | '\t' => {
                chars.next();
            }
            '\n' | ';' | '&' | '|' => {
                if target {
                    return false;
                }
                chars.next();
                named = false;
            }
            '<' | '>' => {
                chars.next();
                // no here-document
                if target || c == '<' && matches!(chars.peek(), Some('<' | '>')) {
                    return false;
                }
                let append = chars.next_if(|n| c == '>' && *n == '>').is_some();
                // after `>&` or `<&`, only a number is read here
                if chars.next_if_eq(&'&').is_some() {
                    let mut digits = false;
                    while chars.next_if(char::is_ascii_digit).is_some() {
                        digits = true;
                    }
                    if append || !digits || chars.peek().is_some_and(|c| !" \t\n;&|<>".contains(*c))
                    {
                        return false;
                    }
                } else {
                    target = true;
                }
            }
            _ => {
                let Some((word, quoted)) = word(&mut chars) else {
                    return false;
                };
                if target {
                    target = false;
                    continue;
                }
                // `2>file`
                let number = !quoted && word.bytes().all(|b| b.is_ascii_digit());
                if number && matches!(chars.peek(), Some('<' | '>')) {
                    continue;
                }
                if !named {
                    let plain = |c: char| c.is_alphanumeric() || "_-./".contains(c);
                    if quoted
                        || !word.chars().all(plain)
                        || has_dot(&word)
                        || BEFORE_A_COMMAND.contains(&word.as_str())
                    {
                        return false;
                    }
                    named = true;
                }
            }
        }
    }
    !target
}

/// The programs that such text can name.
const HARMLESS: &[&str] = &[
    "/usr/sbin/diskutil",
    "cat",
    "column",
    "cut",
    "diskutil",
    "echo",
    "egrep",
    "false",
    "fgrep",
    "grep",
    "head",
    "jq",
    "ls",
    "nl",
    "plutil",
    "pwd",
    "sort",
    "tail",
    "tr",
    "true",
    "uniq",
    "wc",
];

/// True if `text` is only simple commands of [`HARMLESS`] programs, with plain words and
/// quotes, `;`, `&`, `|`, newlines and redirections to files: the text that another shell
/// may read when it has `diskutil` in it. Whatever this does not know gives `false`.
pub(super) fn diskutil_is_plain(text: &str) -> bool {
    let mut chars = text.chars().peekable();
    let mut named = false;
    let mut target = false;
    let ends = |c: &char| " \t\n;&|>".contains(*c);
    while let Some(&c) = chars.peek() {
        match c {
            ' ' | '\t' => {
                chars.next();
            }
            '\n' | ';' | '&' | '|' => {
                chars.next();
                if target || c == '&' && chars.peek() == Some(&'>') {
                    return false;
                }
                named = false;
            }
            '>' => {
                chars.next();
                if target {
                    return false;
                }
                let append = chars.next_if_eq(&'>').is_some();
                if chars.next_if_eq(&'&').is_some() {
                    let mut digits = false;
                    while chars.next_if(char::is_ascii_digit).is_some() {
                        digits = true;
                    }
                    if append || !digits || chars.peek().is_some_and(|c| !ends(c)) {
                        return false;
                    }
                } else {
                    target = true;
                }
            }
            _ => {
                let mut word = String::new();
                let mut quoted = false;
                while let Some(c) = chars.next_if(|c| !ends(c)) {
                    match c {
                        '\'' | '"' => {
                            quoted = true;
                            loop {
                                match chars.next() {
                                    None | Some('\\') => return false,
                                    Some(end) if end == c => break,
                                    Some('$' | '`' | '!') if c == '"' => return false,
                                    Some(inside) => word.push(inside),
                                }
                            }
                        }
                        '=' if !word.is_empty() || quoted => word.push(c),
                        c if c.is_alphanumeric() || "_.,/:+@%-".contains(c) => word.push(c),
                        _ => return false,
                    }
                }
                let number = !quoted && word.bytes().all(|b| b.is_ascii_digit());
                if target {
                    target = false;
                } else if number && chars.peek() == Some(&'>') {
                } else if !named {
                    if quoted || !HARMLESS.contains(&word.as_str()) {
                        return false;
                    }
                    named = true;
                }
            }
        }
    }
    !target
}

/// The next word as it is written without its quotes, and whether it has quotes. `None`
/// for a character that can do more than stand for itself, and for quotes that hold a
/// `.` or `-` of their own: another command can run that text.
fn word(chars: &mut Peekable<Chars>) -> Option<(String, bool)> {
    let mut out = String::new();
    let mut quoted = false;
    while let Some(&c) = chars.peek() {
        if " \t\n;&|<>".contains(c) {
            break;
        }
        chars.next();
        match c {
            '\'' | '"' => {
                let mut text = String::new();
                loop {
                    match chars.next()? {
                        end if end == c => break,
                        '\\' | '$' | '`' if c == '"' => return None,
                        inside => text.push(inside),
                    }
                }
                if has_dot(&text) {
                    return None;
                }
                out.push_str(&text);
                quoted = true;
            }
            // `$'...'` with no escape that the shells read in different ways
            '$' => {
                chars.next_if_eq(&'\'')?;
                let mut text = String::new();
                loop {
                    match chars.next()? {
                        '\'' => break,
                        '\\' => match chars.next()? {
                            escaped @ ('\\' | '\'' | '"' | 'n' | 't' | 'r') => {
                                text.push('\\');
                                text.push(escaped);
                            }
                            _ => return None,
                        },
                        inside => text.push(inside),
                    }
                }
                if has_dot(&text) {
                    return None;
                }
                out.push_str(&text);
                quoted = true;
            }
            c if c.is_alphanumeric() || "_.,/:+@%-*?=~[]".contains(c) => out.push(c),
            _ => return None,
        }
    }
    Some((out, quoted))
}

#[cfg(test)]
mod tests {
    use super::{diskutil_is_plain, dots_are_arguments};

    #[test]
    fn only_simple_text_with_diskutil_is_plain() {
        for text in [
            "diskutil list",
            "diskutil list | grep x",
            "diskutil info -plist / | plutil -p -",
            "diskutil info /; diskutil apfs list 2>&1 | head -50",
            "diskutil apfs listSnapshots /System/Volumes/Data 2>/dev/null | wc -l",
            "diskutil list > 'a b' && echo \"ok\" &",
            "/usr/sbin/diskutil list >>f",
        ] {
            assert!(diskutil_is_plain(text), "{text}");
        }
        for text in [
            "eval x",
            "a=1 diskutil list",
            "diskutil list; . f",
            "diskutil list $x",
            "diskutil list *",
            "diskutil li\\st",
            "diskutil $'list'",
            "diskutil list >&f",
            "diskutil list <f",
            "diskutil list &>f",
            "diskutil list >| f",
            "diskutil list >",
            "diskutil list # x",
            "diskutil list (x)",
            "'diskutil' list",
            "DISKUTIL list",
            "sh -c 'diskutil list'",
        ] {
            assert!(!diskutil_is_plain(text), "{text}");
        }
    }

    #[test]
    fn only_a_whole_reading_says_yes() {
        for text in [
            "ls . | grep -c x",
            "echo - x; grep y ./z 2>/dev/null",
            "a > . && b . >> f 2>&1",
        ] {
            assert!(dots_are_arguments(text), "{text}");
        }
        for text in [
            ". f",
            "a; . f",
            "a\n. f",
            "a & - f",
            "x=1 . f",
            "> a . f",
            "2> a . f",
            "a && ./b",
            "do . f",
            "a $(. f)",
            "a '.' b",
            "a <<e",
            "a <(. f)",
            "a 'b",
            "a >",
            "a # b",
            "a >&b . f",
            "a <&b . f",
            "a 2>&1foo . f",
            "a 2>>&1 . f",
            "a 0<&1foo . f",
            "alias x=.; x f",
            "set -A aliases x .; x f",
            "zstyle -e :x y 'echo 1'; echo .",
        ] {
            assert!(!dots_are_arguments(text), "{text}");
        }
    }
}

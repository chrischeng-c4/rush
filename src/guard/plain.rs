//! Whether each `.` and `-` of a command is an argument of a program, for the rule of the
//! control characters in `$'...'` (issue 370). Only a command of simple parts is read:
//! words, quotes, `;`, `&`, `|`, newlines and redirections of files. Everything that the
//! reading does not know gives `false`, so the rule stays as it is for it.

use std::iter::Peekable;
use std::str::Chars;

/// Words after which the next one can be a command too.
const BEFORE_A_COMMAND: &[&str] = &[
    "always",
    "builtin",
    "case",
    "command",
    "coproc",
    "do",
    "done",
    "elif",
    "else",
    "end",
    "esac",
    "exec",
    "fi",
    "for",
    "foreach",
    "function",
    "if",
    "nocorrect",
    "noglob",
    "repeat",
    "select",
    "then",
    "time",
    "until",
    "while",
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
                chars.next_if(|n| c == '>' && *n == '>');
                // after `>&`, only a number is read in the same way by each shell
                if chars.next_if_eq(&'&').is_some()
                    && !chars.peek().is_some_and(char::is_ascii_digit)
                {
                    return false;
                }
                target = true;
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
    use super::dots_are_arguments;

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
        ] {
            assert!(!dots_are_arguments(text), "{text}");
        }
    }
}

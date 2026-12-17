//! Cloud SDK YAML uses single-quoted typed strings. Reuse the same
//! deterministic block layout as Kubernetes, with separate scalar rules.
use super::Json;
use crate::google::render_yaml_with;

fn date(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[0..4]
            .iter()
            .chain(&bytes[5..7])
            .chain(&bytes[8..10])
            .all(u8::is_ascii_digit)
        && (bytes.len() == 10 || matches!(bytes[10], b'T' | b't' | b' '))
}

fn string(s: &str, out: &mut String) -> Option<()> {
    // Defer line folding, binary data, non-decimal tags and control escapes.
    if s.chars().any(char::is_control)
        || (s.len() > 64 && s.contains(' '))
        || s.starts_with("0x")
        || s.starts_with("0b")
        || s.starts_with("0o")
        || s.starts_with(".inf")
        || s.starts_with(".nan")
    {
        return None;
    }
    let quoted = s.is_empty()
        || matches!(
            s,
            "true"
                | "True"
                | "TRUE"
                | "false"
                | "False"
                | "FALSE"
                | "null"
                | "Null"
                | "NULL"
                | "~"
                | "-"
                | "?"
                | "="
        )
        || s.trim() != s
        || date(s)
        || s.parse::<f64>().is_ok()
        || s.starts_with([
            '#', '*', '!', '&', '{', '[', '@', '%', ']', '}', ',', '|', '>', '"', '\'', '\x60',
        ])
        || s.starts_with("- ")
        || s.starts_with("? ")
        || s.starts_with("---")
        || s.starts_with("...")
        || s.ends_with(':')
        || s.contains(": ")
        || s.contains(" #");
    if quoted {
        out.push('\'');
        out.push_str(&s.replace('\'', "''"));
        out.push('\'');
    } else {
        out.push_str(s)
    }
    Some(())
}

pub(super) fn render(doc: &Json, out: &mut String) -> Option<()> {
    render_yaml_with(doc, out, string)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sdk_quoting_of_ambiguous_strings() {
        for raw in [
            "0",
            "0123",
            "1.2e3",
            "True",
            "false",
            "NULL",
            "~",
            "?",
            "#abc",
            "- foo",
            "a: b",
            "x:",
            "2026-01-02",
            "2026-01-02T09:13:02Z",
            " abc",
            "",
        ] {
            let mut s = String::new();
            string(raw, &mut s).unwrap();
            assert_eq!(s, format!("'{raw}'"));
        }
        for raw in [
            "-abc",
            "abc'hi",
            "yes",
            "no",
            "off",
            "測試",
            "https://example.invalid",
            "?a",
            "1.2.3",
            "2026-06",
        ] {
            let mut s = String::new();
            string(raw, &mut s).unwrap();
            assert_eq!(s, raw);
        }
        for bad in ["0xf0","two\nlines","line\t","a text that crosses normal wrap width, with many spaces and more than sixty-four bytes"] {
            assert!(string(bad,&mut String::new()).is_none());
        }
        assert!(render(&Json::Float(1.5), &mut String::new()).is_none());
    }
}

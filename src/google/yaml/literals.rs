//! Literal blocks in local Kustomize input. Do this before stripping comments
//! or recognizing document boundaries, so the block contents stay opaque.
//! Kubeconfig continues to use the smaller, single-line scalar grammar.
use super::{mapping, uncomment, write_json_str};
use std::borrow::Cow;

fn without_eol(raw: &str) -> Option<&str> {
    let line = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .unwrap_or(raw);
    (!line.contains(['\r', '\t', '\0'])).then_some(line)
}

/// Returns the enclosing indent, the marker's starting position and chomping style.
fn marker(line: &str) -> Option<(usize, usize, &str)> {
    let text = uncomment(line)?.trim_end();
    let value = text.trim_start_matches(' ');
    if value.starts_with('#') {
        return None;
    }
    let after_dash = value.strip_prefix("- ").map(|s| s.trim_start_matches(' '));
    let (key, style) = if let Some(seq @ ("|" | "|-" | "|+")) = after_dash {
        (value, seq)
    } else {
        let key = after_dash.unwrap_or(value);
        let (_, style) = mapping(key)?;
        if !matches!(style, "|" | "|-" | "|+") {
            return None;
        }
        (key, style)
    };
    Some((text.len() - key.len(), text.len() - style.len(), style))
}

pub(super) fn expand(input: &str) -> Option<Cow<'_, str>> {
    if !input.contains('|') {
        return Some(Cow::Borrowed(input));
    }
    let mut lines = input.split_inclusive('\n').peekable();
    let mut text = String::with_capacity(input.len());
    while let Some(raw) = lines.next() {
        let line = without_eol(raw)?;
        let Some((level, prefix, style)) = marker(line) else {
            text.push_str(raw);
            continue;
        };
        let mut body = String::new();
        let mut indent = None;
        while let Some(&next) = lines.peek() {
            let payload = without_eol(next)?;
            if !payload.is_empty() {
                let spaces = payload.len() - payload.trim_start_matches(' ').len();
                if spaces == payload.len() {
                    return None;
                }
                if spaces <= level {
                    break;
                }
                let start = *indent.get_or_insert(spaces);
                if spaces < start || start > 512 {
                    return None;
                }
                body.push_str(&payload[start..]);
            }
            if next.ends_with('\n') {
                body.push('\n');
            }
            lines.next();
        }
        if style != "|+" {
            let len = body.trim_end_matches('\n').len();
            let clip = style == "|" && len > 0 && len < body.len();
            body.truncate(len + usize::from(clip));
        }
        text.push_str(&line[..prefix]);
        write_json_str(&body, &mut text);
        text.push('\n');
        if text.len() > 16 * 1024 * 1024 {
            return None;
        }
    }
    Some(Cow::Owned(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chomping_preserves_contents_and_real_line_endings() {
        let input="data:\r\n  a: | # note\r\n    # keep\r\n    ---\r\n    \"x\": z\r\n\r\n  b: |-\n    one\n\n    two\n\n  c: |+\n    end\n\n  d: |\n    no-final-newline";
        let value = super::super::local_single(input).unwrap();
        let data = value.get("data").unwrap();
        assert_eq!(data.get_str("a"), Some("# keep\n---\n\"x\": z\n"));
        assert_eq!(data.get_str("b"), Some("one\n\ntwo"));
        assert_eq!(data.get_str("c"), Some("end\n\n"));
        assert_eq!(data.get_str("d"), Some("no-final-newline"));
        let blocks = super::super::local_documents(
            "args:\n- |-\n  run 'dev\n  read\n- item: |\n    first\n    second\n---\nbody: '|'\n",
        )
        .unwrap();
        let seq = blocks[0].get("args").unwrap().as_array().unwrap();
        assert_eq!(seq[0].as_str(), Some("run 'dev\nread"));
        assert_eq!(seq[1].get_str("item"), Some("first\nsecond\n"));
        assert_eq!(blocks[1].get_str("body"), Some("|"));
        assert_eq!(
            super::super::local_single("a: |\nb: |\n\nc: |-\n")
                .unwrap()
                .get_str("b"),
            Some("")
        );
    }

    #[test]
    fn unsupported_block_syntax_and_bad_indentation_defer() {
        for bad in [
            "a: |\n    a\n   b\n",
            "a: |\n  \n   b\n",
            "a: |\n  bad\tindent",
            "a: |\n  one\rtwo",
            "a: |\n  one\0two",
            "a: |\n  ok\n  ok\na: other",
            "a: |2-\n  explicit\n",
            "a: >\n  folded\n",
            "a: !foo |\n  custom\n",
        ] {
            assert!(super::super::local_single(bad).is_none(), "{bad:?}");
        }
        assert!(expand(&format!("a: |\n{}text", " ".repeat(513))).is_none());
        assert!(matches!(expand("a: 1"), Some(Cow::Borrowed(_))));
        assert!(super::super::single("a: |\n  test\n").is_none());
    }
}

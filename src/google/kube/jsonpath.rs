//! Small non-executable kubectl JSONPath grammar. Support field traversal,
//! integer and wildcard array selectors, and one range over list items.
//! Unrecognized templates, filters and recursive descent use kubectl.
use crate::ipc::Json;
#[cfg(target_os = "macos")]
use crate::ipc::RPC_LIMIT;

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum Part<'a> {
    Field(&'a str),
    Text(String),
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) struct Template<'a> {
    parts: Vec<Part<'a>>,
    each: bool,
    array: bool,
}

fn field(input: &str) -> Option<(&str, Option<&str>)> {
    let (name, sub) = match input.split_once('[') {
        Some((name, rest)) => {
            let i = rest.strip_suffix(']')?;
            if i != "*"
                && (i.is_empty()
                    || !i.bytes().all(|b| b.is_ascii_digit())
                    || i.parse::<usize>().is_err())
            {
                return None;
            }
            (name, Some(i))
        }
        None => (input, None),
    };
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    Some((name, sub))
}

pub(super) fn parse(format: &str) -> Option<Template<'_>> {
    let (mode, raw) = format.split_once('=')?;
    if !matches!(mode, "jsonpath" | "jsonpath-as-json") || raw.len() > 2048 {
        return None;
    }
    let array = mode == "jsonpath-as-json";
    let (each, mut rest) = match raw.strip_prefix("{range .items[*]}") {
        Some(body) if !array => (true, body.strip_suffix("{end}")?),
        _ => (false, raw),
    };
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let (part, tail) = rest.strip_prefix('{')?.split_once('}')?;
        if let Some(key) = part.strip_prefix('.') {
            if key.split('.').count() > 16 || !key.split('.').all(|k| field(k).is_some()) {
                return None;
            }
            parts.push(Part::Field(key))
        } else if !array && part.starts_with('"') {
            parts.push(Part::Text(Json::parse(part).ok()?.as_str()?.to_owned()))
        } else {
            return None;
        }
        if parts.len() > 32 {
            return None;
        }
        rest = tail;
    }
    if parts.is_empty() || array && parts.len() != 1 {
        return None;
    }
    Some(Template { parts, each, array })
}

#[cfg(any(test, target_os = "macos"))]
fn select<'a>(root: &'a Json, path: &str) -> Option<Vec<&'a Json>> {
    let mut values = vec![root];
    for key in path.split('.') {
        let (name, index) = field(key)?;
        let mut next = Vec::new();
        for value in values {
            let Some(item) = value.get(name) else {
                continue;
            };
            match index {
                Some("*") => next.extend(item.as_array()?),
                Some(i) => next.push(item.as_array()?.get(i.parse::<usize>().ok()?)?),
                None => next.push(item),
            }
        }
        values = next;
    }
    Some(values)
}

#[cfg(target_os = "macos")]
impl Template<'_> {
    pub(super) fn render(&self, data: &Json) -> Option<String> {
        let rows = if self.each {
            data.get("items")?.as_array()?
        } else {
            std::slice::from_ref(data)
        };
        let mut out = String::new();
        for row in rows {
            for part in &self.parts {
                match part {
                    Part::Text(text) => out.push_str(text),
                    Part::Field(key) => {
                        let values = select(row, key)?;
                        if self.array {
                            let array = Json::Array(values.into_iter().cloned().collect());
                            return Some(super::daemon::pretty(array));
                        }
                        for (i, value) in values.into_iter().enumerate() {
                            if i > 0 {
                                out.push(' ')
                            }
                            match value {
                                Json::Str(s) => out.push_str(s),
                                Json::Bool(_) | Json::Int(_) => value.write_to(&mut out),
                                _ => return None,
                            }
                            if out.len() > RPC_LIMIT {
                                return None;
                            }
                        }
                    }
                }
                if out.len() > RPC_LIMIT {
                    return None;
                }
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_unverified_jsonpath_expressions() {
        for raw in [
            "",
            "jsonpath=foo",
            "jsonpath={..name}",
            "jsonpath={.a[0]}unknown",
            "jsonpath={.a[-1]}",
            "jsonpath={.a[?(@.x)]}",
            "jsonpath={.items.}",
            "jsonpath={range .items[*]}{.name}",
            "jsonpath-as-json={.a}{.b}",
            "jsonpath={.items[]}",
            "jsonpath={.a[0]",
            "jsonpath={.a[*][0]}",
        ] {
            assert!(parse(raw).is_none(), "{raw}");
        }
        assert!(parse(&format!("jsonpath={}", "{.name}".repeat(33))).is_none());
        assert!(parse(&format!("jsonpath={{.{}}}", "k.".repeat(17))).is_none());
        let raw = Json::parse(r#"{"items":[{"name":"first"},{"name":"second"}]}"#).unwrap();
        assert_eq!(select(&raw, "items[*].name").unwrap().len(), 2);
        assert!(select(&raw, "items[2]").is_none());
        assert!(select(&raw, "absent").unwrap().is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn missing_values_nested_arrays_and_newlines() {
        let data=Json::parse(r#"{"items":[{"name":"web","parts":[{"id":1},{"id":2}]},{"name":"jobs","parts":[{"id":3}]}]}"#).unwrap();
        for (expr, expected) in [
            ("{.items[*].name}", "web jobs"),
            ("{.items[1].name}", "jobs"),
            ("{.items[*].parts[*].id}", "1 2 3"),
            ("{.items[*].missing}", ""),
            (
                r#"{range .items[*]}{.name}{"\t"}{.parts[0].id}{"\n"}{end}"#,
                "web\t1\njobs\t3\n",
            ),
        ] {
            let cmd = format!("jsonpath={expr}");
            assert_eq!(parse(&cmd).unwrap().render(&data).unwrap(), expected);
        }
        assert_eq!(
            parse("jsonpath-as-json={.items[*].name}")
                .unwrap()
                .render(&data)
                .unwrap(),
            "[\n    \"web\",\n    \"jobs\"\n]\n"
        );
        assert!(parse("jsonpath={.items}").unwrap().render(&data).is_none());
        assert!(parse("jsonpath={.items[5].name}")
            .unwrap()
            .render(&data)
            .is_none());
    }
}

//! Bounded kubectl JSONPath templates. Compile the paths once before
//! walking any rows. Recursive descent, scripting and compound predicates
//! remain with kubectl.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
use crate::ipc::Json;
#[cfg(target_os = "macos")]
use crate::ipc::RPC_LIMIT;
use std::borrow::Cow;

enum Part<'a> {
    Field(Path<'a>),
    Text(String),
}

pub(super) struct Template<'a> {
    parts: Vec<Part<'a>>,
    each: Option<Path<'a>>,
    array: bool,
}

struct Path<'a>(Vec<Step<'a>>);

struct Step<'a> {
    name: Cow<'a, str>,
    selector: Selector<'a>,
}

enum Selector<'a> {
    Field,
    All,
    Index(isize),
    Slice(Option<isize>, Option<isize>, usize),
    Filter(Predicate<'a>),
}

#[derive(Copy, Clone)]
enum Comparison {
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

fn string_token(token: &str) -> Option<String> {
    if let Some(single) = token.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        if single.contains(['\'', '"']) {
            return None;
        }
        return Json::parse_exact(&format!("\"{single}\""))
            .ok()?
            .as_str()
            .map(str::to_owned);
    }
    Json::parse_exact(token).ok()?.as_str().map(str::to_owned)
}

struct Predicate<'a> {
    keys: Vec<Cow<'a, str>>,
    // None tests presence, including false or empty values.
    expected: Option<(Comparison, Json)>,
}

fn name(input: &str) -> Option<(Cow<'_, str>, &str)> {
    let mut end = 0;
    let mut escaped = false;
    while let Some(b) = input.as_bytes().get(end) {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/') {
            end += 1;
        } else if input[end..].starts_with("\\.") {
            escaped = true;
            end += 2;
        } else {
            break;
        }
    }
    if end == 0 {
        return None;
    }
    let (key, rest) = input.split_at(end);
    Some((
        if escaped {
            Cow::Owned(key.replace("\\.", "."))
        } else {
            Cow::Borrowed(key)
        },
        rest,
    ))
}

impl<'a> Predicate<'a> {
    fn parse(mut text: &'a str) -> Option<Self> {
        let mut keys = Vec::new();
        loop {
            if keys.len() >= 8 {
                return None;
            }
            let (key, tail) = name(text)?;
            keys.push(key);
            if let Some(more) = tail.strip_prefix('.') {
                text = more;
            } else {
                text = tail;
                break;
            }
        }
        if text.is_empty() {
            return Some(Self {
                keys,
                expected: None,
            });
        }
        use Comparison::*;
        let (op, raw) = [
            ("==", Equal),
            ("!=", NotEqual),
            ("<=", LessOrEqual),
            (">=", GreaterOrEqual),
            ("<", Less),
            (">", Greater),
        ]
        .into_iter()
        .find_map(|(symbol, cmp)| Some((cmp, text.strip_prefix(symbol)?)))?;
        let value = if raw.starts_with(['\'', '"']) {
            let s = string_token(raw)?;
            if s.chars().any(char::is_control) || raw.contains('\\') {
                return None;
            }
            Json::Str(s)
        } else {
            let v = Json::parse_exact(raw).ok()?;
            if !matches!(v, Json::Bool(_) | Json::Int(_)) {
                return None;
            }
            v
        };
        if !matches!(op, Equal | NotEqual) && !matches!(value, Json::Int(_)) {
            return None;
        }
        Some(Self {
            keys,
            expected: Some((op, value)),
        })
    }

    fn matches(&self, mut row: &Json) -> Option<bool> {
        for key in &self.keys {
            let Some(child) = row.get(key) else {
                return Some(false);
            };
            row = child;
        }
        let Some((op, want)) = &self.expected else {
            return Some(true);
        };
        use Comparison::*;
        match (row, want) {
            (Json::Int(left), Json::Int(right)) => Some(match op {
                Equal => left == right,
                NotEqual => left != right,
                Less => left < right,
                LessOrEqual => left <= right,
                Greater => left > right,
                GreaterOrEqual => left >= right,
            }),
            (Json::Str(_), Json::Str(_)) | (Json::Bool(_), Json::Bool(_)) => {
                Some((row == want) == matches!(op, Equal))
            }
            _ => None,
        }
    }
}

fn offset(text: &str) -> Option<isize> {
    let n = text.parse::<isize>().ok()?;
    (n.to_string() == text).then_some(n)
}

impl<'a> Selector<'a> {
    fn parse(s: &'a str) -> Option<Self> {
        if s == "*" {
            return Some(Self::All);
        }
        if let Some(expr) = s.strip_prefix("?(@.") {
            return Some(Self::Filter(Predicate::parse(expr.strip_suffix(')')?)?));
        }
        if let Some((start, end)) = s.split_once(':') {
            let (end, step) = match end.split_once(':') {
                Some((last, raw)) => {
                    let n = usize::try_from(offset(raw)?).ok()?;
                    if n == 0 || n > 100_000 {
                        return None;
                    }
                    (last, n)
                }
                None => (end, 1),
            };
            let start = if start.is_empty() {
                None
            } else {
                Some(offset(start)?)
            };
            let end = if end.is_empty() {
                None
            } else {
                Some(offset(end)?)
            };
            return Some(Self::Slice(start, end, step));
        }
        Some(Self::Index(offset(s)?))
    }

    fn visit<'b>(&self, value: &'b Json, out: &mut Vec<&'b Json>) -> Option<()> {
        const MAX_ROWS: usize = 100_000;
        if out.len() >= MAX_ROWS {
            return None;
        }
        if matches!(self, Self::Field) {
            out.push(value);
            return Some(());
        }
        let items = value.as_array()?;
        let at = |index: isize| {
            if index < 0 {
                items.len().checked_add_signed(index)
            } else {
                Some(index as usize)
            }
        };
        let mut stride = 1;
        let selected = match self {
            Self::Field => return None,
            Self::All => items,
            Self::Index(index) => std::slice::from_ref(items.get(at(*index)?)?),
            Self::Slice(a, b, step) => {
                stride = *step;
                let first = a.map_or(Some(0), at)?;
                let last = b.map_or(Some(items.len()), at)?;
                items.get(first..last)?
            }
            Self::Filter(filter) => {
                if items.len() > MAX_ROWS {
                    return None;
                }
                for row in items {
                    if filter.matches(row)? {
                        if out.len() >= MAX_ROWS {
                            return None;
                        }
                        out.push(row);
                    }
                }
                return Some(());
            }
        };
        if selected.len().div_ceil(stride) > MAX_ROWS - out.len() {
            return None;
        }
        out.extend(selected.iter().step_by(stride));
        Some(())
    }
}

impl<'a> Path<'a> {
    fn parse(mut input: &'a str) -> Option<Self> {
        let mut steps = Vec::new();
        loop {
            if steps.len() >= 16 {
                return None;
            }
            let (name, mut tail) = name(input)?;
            let selector = if let Some(index) = tail.strip_prefix('[') {
                let (s, rest) = index.split_once(']')?;
                tail = rest;
                Selector::parse(s)?
            } else {
                Selector::Field
            };
            steps.push(Step { name, selector });
            if tail.is_empty() {
                break;
            }
            input = tail.strip_prefix('.')?;
        }
        Some(Self(steps))
    }

    fn select<'b>(&self, root: &'b Json) -> Option<Vec<&'b Json>> {
        let mut values = vec![root];
        let mut next = Vec::new();
        for step in &self.0 {
            for item in values.drain(..) {
                if let Some(value) = item.get(&step.name) {
                    step.selector.visit(value, &mut next)?;
                }
            }
            std::mem::swap(&mut values, &mut next);
        }
        Some(values)
    }
}

pub(super) fn parse(format: &str) -> Option<Template<'_>> {
    let (mode, raw) = format.split_once('=')?;
    if !matches!(mode, "jsonpath" | "jsonpath-as-json") || raw.len() > 2048 {
        return None;
    }
    let array = mode == "jsonpath-as-json";
    let (each, mut rest) = match raw.strip_prefix("{range .") {
        Some(body) if !array => {
            let (path, parts) = body.split_once('}')?;
            let each = Path::parse(path)?;
            if !matches!(
                each.0.last()?.selector,
                Selector::All | Selector::Slice(..) | Selector::Filter(_)
            ) {
                return None;
            }
            (Some(each), parts.strip_suffix("{end}")?)
        }
        _ => (None, raw),
    };
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let (part, tail) = rest.strip_prefix('{')?.split_once('}')?;
        if let Some(key) = part.strip_prefix('.') {
            parts.push(Part::Field(Path::parse(key)?));
        } else if !array && part.starts_with(['"', '\'']) {
            parts.push(Part::Text(string_token(part)?));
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

#[cfg(target_os = "macos")]
impl Template<'_> {
    pub(super) fn render(&self, data: &Json) -> Option<String> {
        let rows = if let Some(each) = &self.each {
            each.select(data)?
        } else {
            vec![data]
        };
        let mut out = String::new();
        for row in rows {
            for part in &self.parts {
                match part {
                    Part::Text(text) => out.push_str(text),
                    Part::Field(path) => {
                        let values = path.select(row)?;
                        if self.array {
                            let array = Json::Array(values.into_iter().cloned().collect());
                            return Some(super::daemon::pretty(array));
                        }
                        for (i, value) in values.into_iter().enumerate() {
                            if i > 0 {
                                out.push(' ');
                            }
                            match value {
                                Json::Str(s) => out.push_str(s),
                                Json::Bool(_) | Json::Int(_) => value.write_to(&mut out),
                                Json::Object(_) | Json::Array(_) => {
                                    let mut body = value.clone();
                                    crate::google::sort_keys(&mut body);
                                    let printed =
                                        super::daemon::escape_json(&body.to_json_string());
                                    if printed.len() > RPC_LIMIT.checked_sub(out.len())? {
                                        return None;
                                    }
                                    out.push_str(&printed);
                                }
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
    fn select<'b>(v: &'b Json, key: &str) -> Option<Vec<&'b Json>> {
        Path::parse(key)?.select(v)
    }
    #[test]
    fn reject_unverified_jsonpath_expressions() {
        for raw in [
            "",
            "jsonpath=foo",
            "jsonpath={..name}",
            "jsonpath={.a[0]}unknown",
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
        assert_eq!(
            parse("jsonpath={.items}").unwrap().render(&data).unwrap(),
            r#"[{"name":"web","parts":[{"id":1},{"id":2}]},{"name":"jobs","parts":[{"id":3}]}]"#
        );
        assert!(parse("jsonpath={.items[5].name}")
            .unwrap()
            .render(&data)
            .is_none());
    }

    #[test]
    fn only_bounded_non_executable_selectors() {
        for invalid in [
            "jsonpath={.items[-0]}",
            "jsonpath={.items[1:2:3:4]}",
            "jsonpath={.items[?(@..bad)]}",
            "jsonpath={.items[?(@.a==\"\") && @.x)]}",
            "jsonpath={.items[?(@.a=5)]}",
            "jsonpath={.items[?(@.a>=true)]}",
            "jsonpath={.items[?(@.a==null)]}",
            "jsonpath={.items[?(@.k==[1])]}",
            "jsonpath={.items[?(@.a==1.5)]}",
            "jsonpath={.items[?(@.a=='bad'quote')]}",
            "jsonpath={.items[::0]}",
            "jsonpath={.items[::-1]}",
            "jsonpath={.items[::100001]}",
            "jsonpath={.items[?(@.a==\"x\\n\")]}",
            "jsonpath={.items[?(@.a.b.c.d.e.f.g.h.i)]}",
            r"jsonpath={.items[*].status.condition\bad}",
            "jsonpath={range .items}{.name}{end}",
            "jsonpath={range .items[0]}{.name}{end}",
            "jsonpath={range .items[*]}{range .rows[*]}{.key}{end}{end}",
            "jsonpath-as-json={range .items[*]}{.name}{end}",
        ] {
            assert!(parse(invalid).is_none(), "{invalid}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn slices_filters_presence_and_dotted_label_keys() {
        let data = Json::parse(
            r#"{"items":[
            {"name":"web","spec":{"ready":true,"n":4},"labels":{"example.io/app":"api"}},
            {"name":"worker","spec":{"ready":false,"n":0}},
            {"name":"idle"}]}"#,
        )
        .unwrap();
        let render = |expr: &str| parse(&format!("jsonpath={expr}"))?.render(&data);
        for (expr, want) in [
            ("{.items[-1].name}", "idle"),
            ("{.items[-2:].name}", "worker idle"),
            ("{.items[:-1].name}", "web worker"),
            ("{.items[:].name}", "web worker idle"),
            ("{.items[1:1].name}", ""),
            ("{.items[::2].name}", "web idle"),
            ("{.items[0:3:2].name}", "web idle"),
            ("{.items[?(@.spec.n>0)].name}", "web"),
            ("{.items[?(@.spec.n>=4)].name}", "web"),
            ("{.items[?(@.spec.n<4)].name}", "worker"),
            ("{.items[?(@.spec.n<=0)].name}", "worker"),
            ("{.items[?(@.name=='idle')].name}", "idle"),
            (r"{range .items[-2:]}{.name}{'\n'}{end}", "worker\nidle\n"),
            ("{.items[0].spec}", r#"{"n":4,"ready":true}"#),
            ("{.items[?(@.spec.ready)].name}", "web worker"),
            ("{.items[?(@.spec.ready==true)].name}", "web"),
            ("{.items[?(@.spec.n==0)].name}", "worker"),
            (r#"{.items[?(@.name!="idle")].name}"#, "web worker"),
            (r"{.items[*].labels.example\.io/app}", "api"),
            (
                r#"{range .items[?(@.spec.ready)]}{.name}{"\t"}{.spec.ready}{"\n"}{end}"#,
                "web\ttrue\nworker\tfalse\n",
            ),
        ] {
            assert_eq!(render(expr).as_deref(), Some(want), "{expr}");
        }
        for unsupported in [
            "{.items[-4].name}",
            "{.items[1:4].name}",
            "{.items[2:1].name}",
            "{.items[?(@.name==true)]}",
            "{.items[0].spec[*]}",
            "{.items[?(@.spec==1)]}",
        ] {
            assert!(render(unsupported).is_none(), "{unsupported}");
        }
    }

    #[test]
    fn selector_fanout_is_limited() {
        let many = Json::Array(vec![Json::Int(1); 100001]);
        for raw in ["*", ":", "?(@.name)"] {
            assert!(Selector::parse(raw)
                .unwrap()
                .visit(&many, &mut vec![])
                .is_none());
        }
        let mut out = vec![&many; 100_000];
        assert!(Selector::Field.visit(&many, &mut out).is_none());
    }
}

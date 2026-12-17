//! Verified, non-executable projection subset. Filtering and sorting are
//! local only for commands whose upstream implementations use those stages.
//! Unsupported shapes are rejected before any stdout reaches the pipeline.
mod filter;
mod table;
mod yaml;
use super::{reads, write_json_pretty};
use crate::google::Args;
use crate::ipc::{Json, RPC_LIMIT};
pub(super) use filter::projects as project_filter;
pub(super) use filter::Filter;

#[cfg(target_os = "macos")]
pub(super) fn render_details(value: &Json, out: &mut String) -> Option<()> {
    yaml::render(value, out)
}

#[derive(PartialEq)]
enum Style {
    Json,
    Select,
    Value,
    Csv(bool),
    Table(table::Spec),
    Yaml,
}

pub(super) struct Display {
    style: Style,
    columns: Vec<String>,
    sort: Vec<(String, bool)>,
    filter: Option<Filter>,
    flatten: bool,
    limit: Option<usize>,
}

fn simple(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn path(s: &str, index: bool) -> bool {
    s.len() <= 256
        && s.split('.').count() <= 12
        && s.split('.').all(|k| {
            if index {
                if let Some((name, i)) = k.strip_suffix(']').and_then(|v| v.split_once('[')) {
                    return simple(name)
                        && !i.is_empty()
                        && i.bytes().all(|b| b.is_ascii_digit())
                        && i.parse::<usize>().is_ok();
                }
            }
            simple(k)
        })
}

impl Display {
    pub(super) fn parse(fmt: &str, words: &[&str], a: &mut Args<'_>) -> Option<Self> {
        let (style, columns) = if fmt.is_empty() {
            match words {
                ["projects", "describe", _]
                | ["container", "clusters", "describe", _]
                | ["compute", "instances", "describe", _] => (Style::Yaml, Vec::new()),
                _ => (Style::Table(table::Spec::implicit(words)?), Vec::new()),
            }
        } else if fmt == "yaml" {
            (Style::Yaml, Vec::new())
        } else if fmt == "json" {
            (Style::Json, Vec::new())
        } else {
            let (kind, fields) = fmt.strip_suffix(')')?.split_once('(')?;
            let style = match kind {
                "value" => Style::Value,
                "json" => Style::Select,
                "yaml" => Style::Yaml,
                "table" | "table[no-heading]" => {
                    Style::Table(table::Spec::explicit(words, kind == "table"))
                }
                "csv" => Style::Csv(true),
                "csv[no-heading]" => Style::Csv(false),
                _ => return None,
            };
            let fields = fields.split(',').map(str::trim).collect::<Vec<_>>();
            if fields.len() > 24
                || !fields.iter().all(|f| match style {
                    Style::Value => path(f.strip_suffix(".basename()").unwrap_or(f), true),
                    Style::Select | Style::Yaml => path(f, false),
                    Style::Table(_) => table::column(f).is_some(),
                    Style::Csv(_) => simple(f),
                    _ => false,
                })
            {
                return None;
            }
            (style, fields.into_iter().map(str::to_owned).collect())
        };

        let compute = words == ["compute", "instances", "list"];
        let can_filter = compute
            || words == ["iam", "service-accounts", "list"]
            || words == ["run", "services", "list"];
        let mut sort = Vec::new();
        if can_filter || words == ["projects", "list"] {
            if let Some(raw) = a.take(&["--sort-by"]) {
                for column in raw.split(',') {
                    let key = column.strip_prefix('~').unwrap_or(column);
                    if sort.len() >= 8
                        || !path(key, false)
                        || sort.iter().any(|(prev, _)| prev == key)
                    {
                        return None;
                    }
                    sort.push((key.to_string(), key != column));
                }
            }
        }
        let filter = if can_filter {
            match a.take(&["--filter"]) {
                Some(s) => Some(Filter::local(s)?),
                None => None,
            }
        } else {
            None
        };
        let flatten = compute
            && match a.take(&["--flatten"]) {
                None => false,
                Some("networkInterfaces[]") => true,
                _ => return None,
            };
        // Projects and IAM enforce the API limit before client-side
        // processing. Run and transformed Compute lists limit their result.
        let limit = if words == ["run", "services", "list"]
            || (compute && (!sort.is_empty() || filter.is_some() || flatten))
        {
            match a.take(&["--limit"]) {
                Some(v) => Some(usize::try_from(reads::limit(v)?).ok()?),
                None => None,
            }
        } else {
            None
        };
        if flatten && matches!(style,Style::Table(spec) if spec.implicit) {
            return None;
        }
        Some(Self {
            style,
            columns,
            sort,
            filter,
            flatten,
            limit,
        })
    }

    // A small Compute page size can coexist with client-side filtering.
    // The page size and the number of matching rows are independent.
    pub(super) fn compute_page_size(&self) -> Option<i64> {
        if !self.sort.is_empty()
            || self
                .filter
                .as_ref()
                .is_some_and(|f| !f.compute_limit_page())
        {
            return None;
        }
        Some(self.limit?.min(500) as i64)
    }

    pub(super) fn compute_match_limit(&self) -> Option<i64> {
        if self.filter.is_none() || !self.sort.is_empty() || self.flatten {
            return None;
        }
        i64::try_from(self.limit?).ok()
    }

    pub(super) fn sorted(&self) -> bool {
        !self.sort.is_empty()
    }
    pub(super) fn empty_warning(&self) -> Option<String> {
        self.filter.as_ref().map(Filter::empty_warning)
    }

    pub(super) fn default_table(&self) -> bool {
        matches!(self.style,Style::Table(spec) if spec.implicit)
    }

    pub(super) fn needed(&self) -> bool {
        self.style != Style::Json
            || !self.sort.is_empty()
            || self.filter.is_some()
            || self.flatten
            || self.limit.is_some()
    }

    pub(super) fn render(&self, input: &[u8]) -> Option<Vec<u8>> {
        let value = Json::parse_exact(std::str::from_utf8(input).ok()?).ok()?;
        let list = value.as_array().is_some();
        let mut rows = match value {
            Json::Array(v) => v,
            Json::Object(_) => vec![value],
            _ => return None,
        };
        if self.flatten {
            rows = flatten(rows)?;
        }
        if !self.sort.is_empty() {
            for (key, _) in &self.sort {
                if !rows
                    .iter()
                    .all(|row| lookup(row, key).and_then(Json::as_str).is_some())
                {
                    return None;
                }
            }
            rows.sort_by(|a, b| {
                for (key, desc) in &self.sort {
                    let get = |row| lookup(row, key).and_then(Json::as_str);
                    let order = get(a).cmp(&get(b));
                    if !order.is_eq() {
                        return if *desc { order.reverse() } else { order };
                    }
                }
                std::cmp::Ordering::Equal
            });
        }
        if let Some(filter) = &self.filter {
            filter.apply(&mut rows)?;
        }
        if let Some(limit) = self.limit {
            rows.truncate(limit)
        }
        let mut out = String::new();
        match self.style {
            Style::Table(spec) => {
                spec.render(&self.columns, &mut rows, self.sort.is_empty(), &mut out)?
            }
            Style::Json | Style::Select | Style::Yaml => {
                if !self.columns.is_empty() {
                    for row in &mut rows {
                        let mut selected = Json::Object(Vec::new());
                        for column in &self.columns {
                            if let Some(value) = lookup(row, column) {
                                insert(&mut selected, column, value)?;
                            }
                        }
                        *row = selected;
                    }
                }
                if self.style == Style::Yaml {
                    for row in &rows {
                        if list {
                            out.push_str("---\n");
                        }
                        yaml::render(row, &mut out)?;
                    }
                    return (out.len() <= RPC_LIMIT).then(|| out.into_bytes());
                }
                // Daemon rows are already sorted. Selected object keys are
                // maintained in order by insert().
                let value = if list { Json::Array(rows) } else { rows.pop()? };
                write_json_pretty(&value, 0, &mut out);
                out.push('\n');
            }
            Style::Value | Style::Csv(_) => {
                if self.style == Style::Csv(true) && !rows.is_empty() {
                    out.push_str(
                        &self
                            .columns
                            .iter()
                            .map(|name| heading(name))
                            .collect::<Vec<_>>()
                            .join(","),
                    );
                    out.push('\n');
                }
                let csv = matches!(self.style, Style::Csv(_));
                for row in rows {
                    for (i, col) in self.columns.iter().enumerate() {
                        if i > 0 {
                            out.push(if csv { ',' } else { '\t' })
                        }
                        let key = col.strip_suffix(".basename()").unwrap_or(col);
                        let Some(v) = lookup(&row, key) else { continue };
                        let text = scalar(v)?;
                        let val = if key != col {
                            text.rsplit('/').next()?
                        } else {
                            &text
                        };
                        if csv && val.contains([',', '"', '\n', '\r']) {
                            out.push('"');
                            out.push_str(&val.replace('"', "\"\""));
                            out.push('"')
                        } else {
                            out.push_str(val)
                        }
                        if out.len() > RPC_LIMIT {
                            return None;
                        }
                    }
                    out.push('\n')
                }
            }
        }
        (out.len() <= RPC_LIMIT).then(|| out.into_bytes())
    }
}

fn heading(key: &str) -> String {
    let mut out = String::new();
    for c in key.chars() {
        if c.is_ascii_uppercase() && !out.is_empty() {
            out.push('_')
        }
        out.push(c.to_ascii_lowercase())
    }
    out
}

fn lookup<'a>(mut value: &'a Json, key: &str) -> Option<&'a Json> {
    for k in key.split('.') {
        value = if let Some((field, index)) = k.strip_suffix(']').and_then(|v| v.split_once('[')) {
            value
                .get(field)?
                .as_array()?
                .get(index.parse::<usize>().ok()?)?
        } else {
            value.get(k)?
        };
    }
    Some(value)
}

fn scalar(value: &Json) -> Option<String> {
    match value {
        Json::Null => Some(String::new()),
        Json::Str(s) => Some(s.clone()),
        Json::Bool(true) => Some("True".into()),
        Json::Bool(false) => Some("False".into()),
        Json::Int(i) => Some(i.to_string()),
        _ => None,
    }
}

fn insert(dest: &mut Json, key: &str, value: &Json) -> Option<()> {
    let Json::Object(obj) = dest else { return None };
    let (head, tail) = key
        .split_once('.')
        .map_or((key, None), |(h, t)| (h, Some(t)));
    let i = obj.binary_search_by(|(k, _)| k.as_str().cmp(head));
    if let Some(rest) = tail {
        let idx = match i {
            Ok(i) => i,
            Err(i) => {
                obj.insert(i, (head.to_owned(), Json::Object(Vec::new())));
                i
            }
        };
        insert(&mut obj[idx].1, rest, value)
    } else {
        if i.is_ok() {
            return None;
        }
        obj.insert(i.unwrap_err(), (head.into(), value.clone()));
        Some(())
    }
}

fn flatten(rows: Vec<Json>) -> Option<Vec<Json>> {
    let mut out = Vec::new();
    let mut remaining = RPC_LIMIT;
    for mut row in rows {
        let Json::Object(ref mut fields) = row else {
            return None;
        };
        let pos = fields.iter().position(|(k, _)| k == "networkInterfaces")?;
        let Json::Array(interfaces) = fields.remove(pos).1 else {
            return None;
        };
        if interfaces.is_empty() {
            return None;
        }
        // Bound repeated copies of large metadata before cloning the row.
        let n = row.to_json_string().len().checked_mul(interfaces.len())?;
        remaining = remaining.checked_sub(n)?;
        for interface in interfaces {
            let Json::Object(mut one) = row.clone() else {
                return None;
            };
            one.insert(pos, ("networkInterfaces".into(), interface));
            out.push(Json::Object(one));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    const COMPUTE: &[&str] = &["compute", "instances", "list"];
    fn projection(fmt: &str, words: &[&str], args: &[&str]) -> Option<Display> {
        let tokens = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut a = Args::parse(
            &tokens,
            &["--limit", "--filter", "--sort-by", "--flatten"],
            &[],
        )?;
        let projection = Display::parse(fmt, words, &mut a)?;
        a.done().then_some(projection)
    }
    fn run(fmt: &str, args: &[&str], input: &str) -> Option<String> {
        String::from_utf8(projection(fmt, COMPUTE, args)?.render(input.as_bytes())?).ok()
    }

    #[test]
    fn projections_keep_order_and_empty_columns() {
        let data = r#"[{"name":"z","enabled":false,"id":1,"zone":"projects/p/zones/a","labels":{"team":"west","role":"app"}},{"name":"a","enabled":true,"id":2,"zone":"projects/p/zones/b","labels":{"team":"east","role":"db"}}]"#;
        assert_eq!(
            run("value(name,zone.basename(),id,enabled,missing)", &[], data).unwrap(),
            "z\ta\t1\tFalse\t\na\tb\t2\tTrue\t\n"
        );
        assert_eq!(
            run("value(name)", &["--sort-by=name", "--limit=1"], data).unwrap(),
            "a\n"
        );
        assert_eq!(
            run("value(name)", &["--sort-by=~name"], data).unwrap(),
            "z\na\n"
        );
        assert_eq!(
            run("value(name)", &["--filter=labels.team=east"], data).unwrap(),
            "a\n"
        );
        assert_eq!(
            run("value(name)", &["--filter=enabled=false"], data).unwrap(),
            "z\n"
        );
        assert_eq!(
            run("json", &["--filter=enabled=bad"], data).unwrap(),
            "[]\n"
        );
        let one = r#"{"metadata":{"name":"web","namespace":"prod","user":"not-included"},"status":"Ready"}"#;
        assert_eq!(run("json(status,metadata.namespace,metadata.name,unknown)",&[],one).unwrap(),"{\n  \"metadata\": {\n    \"name\": \"web\",\n    \"namespace\": \"prod\"\n  },\n  \"status\": \"Ready\"\n}\n");
        assert_eq!(run("value(none)", &[], r#"{"none":null}"#).unwrap(), "\n");
        assert_eq!(run("value(name)", &[], "[]").unwrap(), "");
    }

    #[test]
    fn multi_column_sort_is_stable_before_local_limit() {
        let rows = r#"[{"name":"n","team":"b","id":"3"},{"name":"a","team":"a","id":"1"},{"name":"b","team":"a","id":"2"},{"name":"b","team":"a","id":"4"}]"#;
        assert_eq!(
            run("value(id)", &["--sort-by=team,~name"], rows).unwrap(),
            "2\n4\n1\n3\n"
        );
        assert_eq!(
            run(
                "value(name)",
                &["--sort-by=team,~name", "--limit=1", "--filter=name!=b"],
                rows
            )
            .unwrap(),
            "a\n"
        );
        assert!(run("value(name)", &["--sort-by=team,absent"], rows).is_none());
        for raw in [
            "--sort-by=team,~team",
            "--sort-by=x,y,z,a,b,c,d,e,f",
            "--sort-by=team,",
        ] {
            assert!(projection("json", COMPUTE, &[raw]).is_none());
        }
        let page = |args: &[&str]| {
            projection("json", COMPUTE, args)
                .unwrap()
                .compute_page_size()
        };
        assert_eq!(page(&["--limit=2", "--filter=status=running"]), Some(2));
        assert_eq!(page(&["--limit=501", "--filter=name=example"]), Some(500));
        assert_eq!(page(&["--limit=1", "--sort-by=name"]), None);
        assert_eq!(page(&["--limit=1", "--filter=labels.env=dev"]), None);
    }

    #[test]
    fn csv_escaping_and_bounded_flatten() {
        let row = r#"[{"projectId":"foo","name":"a, \"b\"","networkInterfaces":[{"networkIP":"a"},{"networkIP":"b"}]}]"#;
        assert_eq!(
            run("csv(projectId,name)", &[], row).unwrap(),
            "project_id,name\nfoo,\"a, \"\"b\"\"\"\n"
        );
        assert_eq!(
            run("csv[no-heading](projectId)", &[], row).unwrap(),
            "foo\n"
        );
        assert_eq!(
            run("value(networkInterfaces[1].networkIP)", &[], row).unwrap(),
            "b\n"
        );
        assert_eq!(
            run(
                "value(projectId,networkInterfaces.networkIP)",
                &["--flatten=networkInterfaces[]"],
                row
            )
            .unwrap(),
            "foo\ta\nfoo\tb\n"
        );
        for bad in [
            "{}",
            "null",
            r#"{"networkInterfaces":{}}"#,
            r#"[{"networkInterfaces":[]}]"#,
            "[null]",
        ] {
            assert!(run("json", &["--flatten=networkInterfaces[]"], bad).is_none());
        }
        let many = Json::Object(vec![
            ("metadata".into(), Json::Str("x".repeat(64 * 1024))),
            (
                "networkInterfaces".into(),
                Json::Array(vec![Json::Null; 300]),
            ),
        ]);
        assert!(flatten(vec![many]).is_none());
    }

    #[test]
    fn unsupported_shapes_and_transforms_are_not_guessed() {
        for fmt in [
            "table(name.len())",
            "json()",
            "value()",
            "value(field[-1])",
            "value(a[].b)",
            "json(a[0])",
            "value(a:label=NAME)",
            "value(name.len())",
            "json(abc",
            "csv(x.name)",
        ] {
            assert!(projection(fmt, COMPUTE, &[]).is_none(), "{fmt}");
        }
        for arg in [
            "--sort-by=~",
            "--filter=enabled",
            "--filter=enabled==false",
            "--filter=name:a",
            "--flatten=labels[]",
        ] {
            assert!(projection("json", COMPUTE, &[arg]).is_none(), "{arg}");
        }
        assert!(projection("json", &["builds", "list"], &["--sort-by=name"]).is_none());
        assert!(projection(
            "json",
            &["container", "clusters", "list"],
            &["--filter=status=RUNNING"]
        )
        .is_none());
        for (fmt, flags, doc) in [
            ("value(name)", &[][..], r#"{"name":{}}"#),
            ("json(name,name)", &[][..], r#"{"name":"x"}"#),
            ("json(name,name.n)", &[][..], r#"{"name":{"n":1}}"#),
            ("json", &["--sort-by=name"][..], "[{}]"),
            ("json", &["--filter=name=x"][..], "[{}]"),
            ("json", &[][..], "true"),
        ] {
            assert!(run(fmt, flags, doc).is_none(), "{fmt} {doc}");
        }
    }
}

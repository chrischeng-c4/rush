//! Workspace-specific presentation rules, including the CLI's final
//! newline and the first-page-only headers. Tested against gws 0.22.5.
use crate::ipc::{Json, RPC_LIMIT};
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Format {
    Json,
    Csv,
    Yaml,
    Table,
}

impl Format {
    pub(super) fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "json" => Self::Json,
            "csv" => Self::Csv,
            "yaml" => Self::Yaml,
            "table" => Self::Table,
            _ => return None,
        })
    }
    pub(super) fn render(self, page: &Json, first: Option<bool>) -> Option<Vec<u8>> {
        let mut out = String::new();
        match self {
            Self::Json => page.write_to(&mut out),
            Self::Yaml => {
                if first.is_some() {
                    out.push_str("---\n")
                }
                yaml(page, 0, &mut out)?;
            }
            Self::Csv => csv(page, first.unwrap_or(true), &mut out)?,
            Self::Table => table(page, first.unwrap_or(true), &mut out)?,
        }
        out.push('\n');
        (out.len() <= RPC_LIMIT).then(|| out.into_bytes())
    }
}

fn items(page: &Json) -> Option<&[Json]> {
    page.as_object()?
        .iter()
        .filter(|(key, _)| {
            !matches!(key.as_str(), "kind" | "nextPageToken") && !key.starts_with('_')
        })
        .find_map(|(_, v)| v.as_array().filter(|a| !a.is_empty()))
}

fn cell(v: &Json) -> String {
    match v {
        Json::Str(s) => s.clone(),
        Json::Null => String::new(),
        Json::Array(a) => a.iter().map(cell).collect::<Vec<_>>().join(", "),
        _ => v.to_json_string(),
    }
}

fn csv_cell(s: &str, out: &mut String) {
    if s.contains([',', '"', '\n']) {
        out.push('"');
        out.push_str(&s.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(s)
    }
}

fn csv(page: &Json, header: bool, out: &mut String) -> Option<()> {
    let Some(rows) = items(page) else {
        page.write_to(out);
        return Some(());
    };
    if !rows.iter().any(|v| v.as_object().is_some()) {
        for row in rows {
            let fields = row.as_array().unwrap_or(std::slice::from_ref(row));
            for (i, v) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',')
                }
                csv_cell(&cell(v), out);
            }
            out.push('\n');
            if out.len() > RPC_LIMIT {
                return None;
            }
        }
        return Some(());
    }
    let mut columns = Vec::new();
    for row in rows {
        for (key, _) in row.as_object()? {
            if !columns.contains(&key.as_str()) {
                columns.push(key);
                if columns.len() > 256 {
                    return None;
                }
            }
        }
    }
    if columns.len().checked_mul(rows.len())? > 1_000_000 {
        return None;
    }
    if header {
        out.push_str(&columns.join(","));
        out.push('\n')
    }
    for row in rows {
        for (i, k) in columns.iter().enumerate() {
            if i > 0 {
                out.push(',')
            }
            if let Some(v) = row.get(k) {
                csv_cell(&cell(v), out)
            }
        }
        out.push('\n');
        if out.len() > RPC_LIMIT {
            return None;
        }
    }
    Some(())
}

fn yaml(v: &Json, depth: usize, out: &mut String) -> Option<()> {
    let spaces = depth * 2;
    match v {
        Json::Object(fields) if !fields.is_empty() => {
            for (k, value) in fields {
                let _ = write!(out, "\n{:spaces$}{k}:", "");
                let nested = matches!(value, Json::Object(_) | Json::Array(_));
                if !nested {
                    out.push(' ')
                }
                yaml(value, depth + usize::from(nested), out)?;
            }
        }
        Json::Array(a) if !a.is_empty() => {
            for item in a {
                let _ = write!(out, "\n{:spaces$}- ", "");
                yaml(item, depth + 1, out)?;
            }
        }
        Json::Str(s) if s.contains('\n') => {
            out.push('|');
            for line in s.lines() {
                let _ = write!(out, "\n{:spaces$}  {line}", "");
                if out.len() > RPC_LIMIT {
                    return None;
                }
            }
        }
        Json::Str(s) => {
            out.push('"');
            out.push_str(&s.replace('\\', "\\\\").replace('"', "\\\""));
            out.push('"');
        }
        _ => v.write_to(out),
    }
    (out.len() <= RPC_LIMIT).then_some(())
}

fn row(v: &Json, prefix: &str, fields: &mut Vec<(String, String)>) -> Option<()> {
    for (k, item) in v.as_object()? {
        let key = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        if key.len() > 1024 || fields.len() >= 256 {
            return None;
        }
        if item.as_object().is_some() {
            row(item, &key, fields)?;
        } else {
            fields.push((key, cell(item)));
        }
    }
    Some(())
}

fn table(page: &Json, header: bool, out: &mut String) -> Option<()> {
    let Some(items) = items(page) else {
        let mut pairs = Vec::new();
        row(page, "", &mut pairs)?;
        let width = pairs.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
        for (key, v) in pairs {
            let _ = writeln!(out, "{key:<width$}  {v}");
        }
        return Some(());
    };
    let mut columns: Vec<(String, usize)> = Vec::new();
    let mut rows = Vec::new();
    for item in items {
        let mut values = Vec::new();
        if item.as_object().is_some() {
            row(item, "", &mut values)?
        } else {
            values.push((String::new(), cell(item)))
        }
        if values.is_empty() {
            return None;
        }
        let mut cells = Vec::new();
        for (key, text) in values {
            let idx = columns
                .iter()
                .position(|(name, _)| *name == key)
                .unwrap_or_else(|| {
                    let width = key.chars().count();
                    columns.push((key, width));
                    columns.len() - 1
                });
            if columns.len() > 256 || columns.len().checked_mul(items.len())? > 1_000_000 {
                return None;
            }
            let width = &mut columns[idx].1;
            *width = (*width).max(text.chars().count()).min(60);
            if cells.len() <= idx {
                cells.resize(idx + 1, None)
            }
            if cells[idx].replace(text).is_some() {
                return None;
            }
        }
        rows.push(cells);
    }
    if header {
        for (i, (key, width)) in columns.iter().enumerate() {
            if i > 0 {
                out.push_str("  ")
            }
            let _ = write!(out, "{key:<width$}");
        }
        out.push('\n');
        for (i, (_, width)) in columns.iter().enumerate() {
            if i > 0 {
                out.push_str("  ")
            }
            out.push_str(&"─".repeat(*width));
        }
        out.push('\n');
    }
    for row in rows {
        for (i, (_, width)) in columns.iter().enumerate() {
            if i > 0 {
                out.push_str("  ")
            }
            let text = row.get(i).and_then(|x| x.as_deref()).unwrap_or("");
            if text.chars().count() > *width {
                out.extend(text.chars().take(width.saturating_sub(1)));
                out.push('…')
            } else {
                let _ = write!(out, "{text:<width$}");
            }
        }
        out.push('\n');
        if out.len() > RPC_LIMIT {
            return None;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(style: Format, raw: &str, first: Option<bool>) -> String {
        let page = Json::parse_exact(raw).unwrap();
        String::from_utf8(style.render(&page, first).unwrap()).unwrap()
    }
    #[test]
    fn paginated_formats_distinguish_rows_columns_and_header() {
        let records = r#"{"files":[{"id":"one","name":"測試, 一"},{"id":"two","more":true}]}"#;
        assert_eq!(
            format(Format::Csv, records, Some(true)),
            "id,name,more\none,\"測試, 一\",\ntwo,,true\n\n"
        );
        assert_eq!(
            format(Format::Csv, records, Some(false)),
            "one,\"測試, 一\",\ntwo,,true\n\n"
        );
        let rows = r#"{"values":[["abc","a\"b",5,null],["line\nbreak",false]]}"#;
        assert_eq!(
            format(Format::Csv, rows, None),
            "abc,\"a\"\"b\",5,\n\"line\nbreak\",false\n\n"
        );
        assert_eq!(
            format(Format::Csv, r#"{"items":[]}"#, None),
            "{\"items\":[]}\n"
        );
        assert_eq!(format(Format::Json, rows, Some(true)), format!("{rows}\n"));
        assert_eq!(
            format(
                Format::Yaml,
                r#"{"a":[{"n":1}],"empty":{},"v":"quote:\""}"#,
                Some(false)
            ),
            "---\n\na:\n  - \n    n: 1\nempty:{}\nv: \"quote:\\\"\"\n"
        );
        assert_eq!(
            format(Format::Yaml, r#"{"text":"first\nsecond\n"}"#, None),
            "\ntext: |\n  first\n  second\n"
        );
    }

    #[test]
    fn table_uses_character_width_and_avoids_unbounded_cells() {
        let page =
            r#"{"items":[{"meta":{"id":"1"},"text":"中文"},{"meta":{"id":"22"},"text":"abc"}]}"#;
        let data = "1        中文  \n22       abc \n\n";
        assert_eq!(format(Format::Table, page, Some(false)), data);
        assert_eq!(
            format(Format::Table, page, Some(true)),
            format!("meta.id  text\n───────  ────\n{data}")
        );
        assert_eq!(
            format(Format::Table, r#"{"name":"x","nested":{"label":42}}"#, None),
            "name          x\nnested.label  42\n\n"
        );
        assert_eq!(
            format(Format::Table, r#"{"values":[["abc",1]]}"#, Some(false)),
            "abc, 1\n\n"
        );
        let raw = format!(r#"{{"items":[{{"name":"{}"}}]}}"#, "文".repeat(80));
        assert_eq!(
            format(Format::Table, &raw, Some(false)),
            format!("{}…\n\n", "文".repeat(59))
        );
        let cols = Json::Object(
            (0..257)
                .map(|i| (format!("col{i}"), Json::Int(i)))
                .collect(),
        );
        let wide = Json::Object(vec![("items".into(), Json::Array(vec![cols]))]);
        assert!(Format::Table.render(&wide, None).is_none());
        assert!(Format::Csv.render(&wide, None).is_none());
        for bad in [
            r#"{"rows":[{}]}"#,
            r#"{"rows":[{"a":{"b":"1"},"a.b":"2"}]}"#,
        ] {
            assert!(Format::Table
                .render(&Json::parse(bad).unwrap(), None)
                .is_none());
        }
        assert_eq!(
            cell(&Json::parse(r#"{"nested":true}"#).unwrap()),
            r#"{"nested":true}"#
        );
    }
}

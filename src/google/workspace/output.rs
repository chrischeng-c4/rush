//! The four formats of gws 0.22.5, as its printers write them (a newline
//! follows each). Ported from gws (Apache-2.0, Copyright 2026 Google LLC):
//! crates/google-workspace-cli/src/formatter.rs.
use super::value::Value;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Format {
    Json,
    Csv,
    Yaml,
    Table,
}

/// A rendering wider or longer than this is not one anyone reads; the
/// original prints it anyway, so it is left to do that.
const CELLS: usize = 4_000_000;

impl Format {
    pub(super) fn parse(value: &str) -> Option<Self> {
        Some(match value.to_lowercase().as_str() {
            "json" => Self::Json,
            "table" => Self::Table,
            "yaml" | "yml" => Self::Yaml,
            "csv" => Self::Csv,
            _ => return None,
        })
    }

    /// One document. `first` is set for the pages of `--page-all`.
    pub(super) fn render(self, page: &Value, first: Option<bool>) -> Option<String> {
        let header = first.unwrap_or(true);
        let mut out = match self {
            Self::Json if first.is_some() => page.compact(),
            Self::Json => page.pretty(),
            Self::Yaml if first.is_some() => format!("---\n{}", yaml(page, 0)),
            Self::Yaml => yaml(page, 0),
            Self::Csv => csv(page, header)?,
            Self::Table => table(page, header)?,
        };
        out.push('\n');
        Some(out)
    }
}

fn items(page: &Value) -> Option<&[Value]> {
    page.as_object()?
        .iter()
        .filter(|(key, _)| {
            !matches!(key.as_str(), "kind" | "nextPageToken") && !key.starts_with('_')
        })
        .find_map(|(_, v)| v.as_array().filter(|a| !a.is_empty()))
}

fn cell(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Str(s) => s.clone(),
        Value::Array(a) => a.iter().map(cell).collect::<Vec<_>>().join(", "),
        _ => value.compact(),
    }
}

fn flatten(fields: &BTreeMap<String, Value>, prefix: &str, out: &mut Vec<(String, String)>) {
    for (key, value) in fields {
        let key = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match value {
            Value::Object(nested) => flatten(nested, &key, out),
            _ => out.push((key, cell(value))),
        }
    }
}

fn table(value: &Value, header: bool) -> Option<String> {
    if let Some(rows) = items(value).or_else(|| value.as_array()) {
        return grid(rows, header);
    }
    let Some(fields) = value.as_object() else {
        return Some(value.compact());
    };
    let mut pairs = Vec::new();
    flatten(fields, "", &mut pairs);
    let width = pairs.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    let mut out = String::new();
    for (key, text) in pairs {
        let _ = writeln!(out, "{key:width$}  {text}");
    }
    Some(out)
}

fn grid(items: &[Value], header: bool) -> Option<String> {
    if items.is_empty() {
        return Some("(empty)\n".into());
    }
    let rows: Vec<Vec<(String, String)>> = items
        .iter()
        .map(|item| match item {
            Value::Object(fields) => {
                let mut out = Vec::new();
                flatten(fields, "", &mut out);
                out
            }
            _ => vec![(String::new(), cell(item))],
        })
        .collect();
    let mut index = HashMap::new();
    let mut columns: Vec<&str> = Vec::new();
    for (key, _) in rows.iter().flatten() {
        index.entry(key.as_str()).or_insert_with(|| {
            columns.push(key);
            columns.len() - 1
        });
    }
    let mut out = String::new();
    if columns.is_empty() {
        for item in items {
            let _ = writeln!(out, "{}", cell(item));
        }
        return Some(out);
    }
    if columns.len().checked_mul(rows.len())? > CELLS {
        return None;
    }
    let cells: Vec<Vec<&str>> = rows
        .iter()
        .map(|pairs| {
            let mut line = vec![""; columns.len()];
            for (key, text) in pairs {
                line[index[key.as_str()]] = text;
            }
            line
        })
        .collect();
    let mut widths: Vec<usize> = columns.iter().map(|c| c.chars().count()).collect();
    for line in &cells {
        for (width, text) in widths.iter_mut().zip(line) {
            *width = (*width).max(text.chars().count()).min(60);
        }
    }
    if header {
        let line: Vec<String> = columns
            .iter()
            .zip(&widths)
            .map(|(c, &w)| format!("{c:w$}"))
            .collect();
        let _ = writeln!(out, "{}", line.join("  "));
        let line: Vec<String> = widths.iter().map(|&w| "─".repeat(w)).collect();
        let _ = writeln!(out, "{}", line.join("  "));
    }
    for line in cells {
        let line: Vec<String> = line
            .iter()
            .zip(&widths)
            .map(|(text, &width)| {
                let text = if text.chars().count() > width {
                    let head: String = text.chars().take(width.saturating_sub(1)).collect();
                    format!("{head}…")
                } else {
                    text.to_string()
                };
                let pad = width.saturating_sub(text.chars().count());
                format!("{text}{}", " ".repeat(pad))
            })
            .collect();
        let _ = writeln!(out, "{}", line.join("  "));
    }
    Some(out)
}

fn yaml(value: &Value, indent: usize) -> String {
    let prefix = "  ".repeat(indent);
    match value {
        Value::Str(s) if s.contains('\n') => {
            let lines: Vec<String> = s.lines().map(|l| format!("{prefix}  {l}")).collect();
            format!("|\n{}", lines.join("\n"))
        }
        Value::Str(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")),
        Value::Array(items) if !items.is_empty() => {
            let mut out = String::new();
            for item in items {
                let _ = write!(out, "\n{prefix}- {}", yaml(item, indent + 1));
            }
            out
        }
        Value::Object(fields) if !fields.is_empty() => {
            let mut out = String::new();
            for (key, item) in fields {
                let _ = match item {
                    Value::Object(_) | Value::Array(_) => {
                        write!(out, "\n{prefix}{key}:{}", yaml(item, indent + 1))
                    }
                    _ => write!(out, "\n{prefix}{key}: {}", yaml(item, indent)),
                };
            }
            out
        }
        _ => value.compact(),
    }
}

fn quoted(text: &str) -> String {
    if text.contains([',', '"', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

fn csv(value: &Value, header: bool) -> Option<String> {
    let Some(rows) = items(value).or_else(|| value.as_array()) else {
        return Some(cell(value));
    };
    let mut out = String::new();
    if !rows.iter().any(|v| v.as_object().is_some()) {
        for row in rows {
            let fields = row.as_array().unwrap_or(std::slice::from_ref(row));
            let line: Vec<String> = fields.iter().map(|v| quoted(&cell(v))).collect();
            let _ = writeln!(out, "{}", line.join(","));
        }
        return Some(out);
    }
    let mut seen = std::collections::HashSet::new();
    let mut columns: Vec<&str> = Vec::new();
    for key in rows
        .iter()
        .filter_map(Value::as_object)
        .flat_map(|f| f.keys())
    {
        if seen.insert(key.as_str()) {
            columns.push(key);
        }
    }
    if columns.len().checked_mul(rows.len())? > CELLS {
        return None;
    }
    if header {
        let _ = writeln!(out, "{}", columns.join(","));
    }
    for row in rows {
        let line: Vec<String> = columns
            .iter()
            .map(|column| match row.as_object() {
                Some(fields) => quoted(&fields.get(*column).map(cell).unwrap_or_default()),
                None => String::new(),
            })
            .collect();
        let _ = writeln!(out, "{}", line.join(","));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::google::workspace::value::parse;

    fn format(style: Format, raw: &str, first: Option<bool>) -> String {
        style.render(&parse(raw).unwrap(), first).unwrap()
    }

    #[test]
    fn paginated_formats_distinguish_rows_columns_and_header() {
        let records = r#"{"files":[{"id":"one","name":"測試, 一"},{"id":"two","more":true}]}"#;
        assert_eq!(
            format(Format::Csv, records, Some(false)),
            "one,\"測試, 一\",\ntwo,,true\n\n"
        );
        assert_eq!(format(Format::Csv, r#"{"a":[]}"#, None), "{\"a\":[]}\n");
        assert_eq!(format(Format::Csv, "[]", None), "\n");
        assert_eq!(format(Format::Table, "[]", None), "(empty)\n\n");
        assert_eq!(format(Format::Table, "[{}]", None), "{}\n\n");
        assert_eq!(format(Format::Table, "7", None), "7\n");
        assert_eq!(format(Format::Csv, r#"[{"a":1},2]"#, None), "a\n1\n\n\n");
        let long = format!(r#"{{"items":[{{"name":"{}"}}]}}"#, "文".repeat(80));
        assert_eq!(
            format(Format::Table, &long, Some(false)),
            format!("{}…\n\n", "文".repeat(59))
        );
        assert!(Format::parse("Yml").is_some() && Format::parse("xml").is_none());
    }

    #[test]
    fn a_rendering_too_large_to_hold_is_refused() {
        let columns: Vec<String> = (0..2001).map(|i| format!("\"c{i}\":1")).collect();
        let mut rows = vec![format!("{{{}}}", columns.join(","))];
        rows.extend(std::iter::repeat_n("{}".to_string(), 2000));
        let page = parse(&format!("[{}]", rows.join(","))).unwrap();
        assert!(Format::Table.render(&page, None).is_none());
        assert!(Format::Csv.render(&page, None).is_none());
    }
}

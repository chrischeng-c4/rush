//! Kubernetes server-side printing. The server supplies the cell values
//! (including age/status) and priorities, so kubectl can show new columns
//! without baking in any particular cluster version.
use crate::google::http::{self, Api, Error, Response};
use crate::ipc::{Json, RPC_LIMIT};
use std::fmt::Write;

pub(super) fn request(api: &mut Api<'_>, base: &str, params: &str, single: bool) -> Response<Json> {
    api.accept_table();
    let mut columns = None;
    let mut rows = Vec::new();
    let mut cursor = String::new();
    loop {
        let url = if single {
            base.to_owned()
        } else {
            super::daemon::list_url(base, &cursor, params)
        };
        let page = if single {
            api.get(&url)?
        } else {
            api.page_with(&url, || {
                document(
                    columns.take().unwrap_or(Json::Null),
                    std::mem::take(&mut rows),
                )
            })?
        };
        if page.get_str("kind") != Some("Table")
            || !matches!(
                page.get_str("apiVersion"),
                Some("meta.k8s.io/v1" | "meta.k8s.io/v1beta1")
            )
        {
            return Err(Error::invalid());
        }
        if let Some(cols) = page.get("columnDefinitions").filter(|v| **v != Json::Null) {
            if columns.as_ref().is_some_and(|prev| prev != cols) {
                return Err(Error::invalid());
            }
            columns = Some(cols.clone());
        }
        if let Some(values) = page.get("rows").filter(|v| **v != Json::Null) {
            rows.extend_from_slice(values.as_array().ok_or_else(Error::invalid)?);
        }
        let Some(next) = page.get("metadata").and_then(|m| m.get("continue")) else {
            break;
        };
        let next = next.as_str().ok_or_else(Error::invalid)?;
        if next.is_empty() {
            break;
        }
        if single {
            return Err(Error::invalid());
        }
        api.remember(next)?;
        cursor = next.to_owned();
    }
    Ok(document(columns.ok_or_else(Error::invalid)?, rows))
}

fn document(columns: Json, rows: Vec<Json>) -> Json {
    Json::Object(vec![
        ("columns".into(), columns),
        ("rows".into(), Json::Array(rows)),
    ])
}

fn text(s: &str) -> Option<String> {
    // kubectl escapes control characters. Leave such cells to its printer.
    (s.is_ascii() && !s.bytes().any(|b| b.is_ascii_control()) && s.len() <= 4096)
        .then(|| s.to_owned())
}

pub(super) fn render(response: &Json, req: &Json) -> Option<Json> {
    let columns = response.get("columns")?.as_array()?;
    if columns.is_empty() || columns.len() > 64 {
        return None;
    }
    let wide = req.get_str("format") == Some("wide");
    let namespaced = super::resource(req.get_str("resource")?)?.namespaced;
    let ns = namespaced && req.get_str("namespace").is_none();
    let mut indexes = Vec::new();
    let mut header = Vec::new();
    if ns {
        header.push("NAMESPACE".into())
    }
    for (i, col) in columns.iter().enumerate() {
        if wide || col.get_i64("priority").unwrap_or(0) == 0 {
            indexes.push(i);
            header.push(text(col.get_str("name")?)?.to_ascii_uppercase());
        }
    }
    if indexes.is_empty() {
        return None;
    }
    let data = response.get("rows")?.as_array()?;
    if data.is_empty() {
        let message = match req.get_str("namespace") {
            Some(n) => format!("No resources found in {n} namespace.\n"),
            None => "No resources found\n".into(),
        };
        return Some(http::result(0, String::new(), message));
    }
    let mut rows = Vec::new();
    if req.get_bool("no_headers") != Some(true) {
        rows.push(header)
    }
    for row in data {
        let cells = row.get("cells")?.as_array()?;
        if cells.len() != columns.len() {
            return None;
        }
        let mut line = Vec::new();
        if ns {
            line.push(text(
                row.get("object")?.get("metadata")?.get_str("namespace")?,
            )?)
        }
        for i in &indexes {
            line.push(match &cells[*i] {
                Json::Int(n) => n.to_string(),
                Json::Str(v) => text(v)?,
                Json::Bool(v) => v.to_string(),
                _ => return None,
            })
        }
        rows.push(line);
    }
    Some(http::result(0, layout(rows, false)?, String::new()))
}

// tabwriter defaults used by the kubectl printers. 'top' terminates
// its last field with a tab, so the last column is padded as well.
pub(super) fn layout(rows: Vec<Vec<String>>, pad_last: bool) -> Option<String> {
    let mut widths = vec![6; rows.first().map_or(0, Vec::len)];
    for row in &rows {
        if row.len() != widths.len()
            || row
                .iter()
                .any(|s| s.len() > 4096 || !s.is_ascii() || s.bytes().any(|b| b.is_ascii_control()))
        {
            return None;
        }
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.len() + 3);
        }
    }
    let mut out = String::new();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if !pad_last && i + 1 == row.len() {
                out += cell;
            } else {
                let _ = write!(out, "{cell:<width$}", width = widths[i]);
            }
        }
        out.push('\n');
        if out.len() > RPC_LIMIT {
            return None;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn reply(data: &str, request: &str) -> Option<Json> {
        render(&Json::parse(data).unwrap(), &Json::parse(request).unwrap())
    }

    #[test]
    fn layout_uses_cluster_priorities_and_qualified_names() {
        let body = r#"{"columns":[{"name":"Name"},{"name":"count"},{"name":"enabled","priority":1}],"rows":[{"cells":["x",3,true],"object":{"metadata":{"namespace":"team"}}}]}"#;
        let local = reply(body, r#"{"resource":"pods","namespace":"team"}"#).unwrap();
        assert_eq!(local.get_str("stdout"), Some("NAME   COUNT\nx      3\n"));
        let all = reply(body, r#"{"resource":"pods","format":"wide"}"#).unwrap();
        assert_eq!(
            all.get_str("stdout"),
            Some("NAMESPACE   NAME   COUNT   ENABLED\nteam        x      3       true\n")
        );
        let cluster = reply(
            body,
            r#"{"resource":"namespaces","no_headers":true,"format":"wide"}"#,
        )
        .unwrap();
        assert_eq!(cluster.get_str("stdout"), Some("x     3     true\n"));
        let empty = r#"{"columns":[{"name":"Name"}],"rows":[]}"#;
        assert_eq!(
            reply(empty, r#"{"resource":"pods","namespace":"demo"}"#)
                .unwrap()
                .get_str("stderr"),
            Some("No resources found in demo namespace.\n")
        );
        assert_eq!(
            reply(empty, r#"{"resource":"namespaces"}"#)
                .unwrap()
                .get_str("stderr"),
            Some("No resources found\n")
        );
    }

    #[test]
    fn ambiguous_columns_and_control_characters_defer() {
        for bad in [
            r#"{"columns":[],"rows":[]}"#,
            r#"{"columns":[{"name":"Status","priority":1}],"rows":[]}"#,
            r#"{"columns":[{"name":"Name"}],"rows":[{"cells":[]}]}"#,
            r#"{"columns":[{"name":"Name"}],"rows":[{"cells":[{"complex":"object"}]}]}"#,
            r#"{"columns":[{"name":"Name"}],"rows":[{"cells":["abc\tdef"]}]}"#,
            r#"{"columns":[{"name":"Unverified"}],"rows":[{"cells":["測試"]}]}"#,
            r#"{"columns":[{"name":"Name\n"}],"rows":[]}"#,
        ] {
            assert!(
                reply(bad, r#"{"resource":"pods","namespace":"demo"}"#).is_none(),
                "{bad}"
            );
        }
        assert!(text(&"x".repeat(4097)).is_none());
    }
}

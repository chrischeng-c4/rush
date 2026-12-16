//! Local Kustomize replacements. Only literal selectors and scalar values
//! are accepted. Lookup spans the resource names before and after this layer.
use super::{identity, object_mut, set, valid_fields, yaml, Identity, Json, Loader};
use std::path::Path;

#[derive(Debug, Copy, Clone)]
enum Part<'a> {
    Key(&'a str),
    Entry(&'a str, &'a str),
    All,
}

fn literal(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn path(mut raw: &str) -> Option<Vec<Part<'_>>> {
    if raw.len() > 4096 {
        return None;
    }
    let mut parts = Vec::new();
    loop {
        if parts.len() == 48 {
            return None;
        }
        let tail = if let Some(s) = raw.strip_prefix('[') {
            let (inside, tail) = s.split_once(']')?;
            if let Some((key, value)) = inside.split_once('=') {
                if !literal(key) || !literal(value) {
                    return None;
                }
                parts.push(Part::Entry(key, value));
            } else {
                if inside.is_empty()
                    || !inside.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/')
                    })
                {
                    return None;
                }
                parts.push(Part::Key(inside));
            }
            tail
        } else {
            let n = raw.find('.').unwrap_or(raw.len());
            match &raw[..n] {
                "*" => parts.push(Part::All),
                k if literal(k) => parts.push(Part::Key(k)),
                _ => return None,
            }
            &raw[n..]
        };
        if tail.is_empty() {
            return Some(parts);
        }
        raw = tail.strip_prefix('.')?;
    }
}

fn visit(
    doc: &mut Json,
    parts: &[Part<'_>],
    create: bool,
    apply: &mut impl FnMut(&mut Json) -> Option<()>,
) -> Option<()> {
    let Some((part, tail)) = parts.split_first() else {
        return apply(doc);
    };
    match (doc, part) {
        (v @ Json::Object(_), Part::Key(key)) => {
            if create && v.get(key).is_none() {
                // Only synthesize missing map keys, never an array or an
                // implicitly selected item.
                if !key.starts_with(|c: char| c.is_ascii_alphabetic()) {
                    return None;
                }
                let initial = if tail.is_empty() {
                    Json::Null
                } else {
                    Json::Object(Vec::new())
                };
                set(v, key, initial)?;
            }
            let next = &mut object_mut(v)?.iter_mut().find(|(k, _)| k == key)?.1;
            visit(next, tail, create, apply)
        }
        (Json::Array(a), Part::Key(i)) => {
            let idx = i.parse::<usize>().ok()?;
            if idx.to_string() != *i {
                return None;
            }
            visit(a.get_mut(idx)?, tail, create, apply)
        }
        (Json::Array(a), Part::Entry(key, value)) => {
            let mut matches = a.iter_mut().filter(|v| v.get_str(key) == Some(value));
            let next = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            visit(next, tail, create, apply)
        }
        (Json::Array(a), Part::All) if !a.is_empty() => {
            for item in a {
                visit(item, tail, create, apply)?;
            }
            Some(())
        }
        _ => None,
    }
}

fn select(sel: &Json, docs: &[Json], before: &[Identity]) -> Option<usize> {
    let kind = sel.get_str("kind")?;
    let name = sel.get_str("name")?;
    if !literal(kind) || !literal(name) {
        return None;
    }
    let mut found = None;
    for (i, doc) in docs.iter().enumerate() {
        let now = identity(doc)?;
        let version = doc.get_str("apiVersion")?.rsplit('/').next()?;
        for (group, k, ns, n) in [&now, &before[i]] {
            if name == n
                && kind == k
                && sel.get("version").map_or(Some(version), Json::as_str)? == version
                && sel
                    .get("group")
                    .map_or(Some(group.as_str()), Json::as_str)?
                    == group
                && sel
                    .get("namespace")
                    .map_or(Some(ns.as_str()), Json::as_str)?
                    == ns
            {
                if found.replace(i).is_some() {
                    return None;
                }
                break;
            }
        }
    }
    found
}

#[derive(Default)]
struct Options<'a> {
    delimiter: Option<&'a str>,
    index: i64,
    create: bool,
}

impl<'a> Options<'a> {
    fn parse(spec: &'a Json, source: bool) -> Option<Self> {
        let Some(opts) = spec.get("options") else {
            return Some(Self::default());
        };
        valid_fields(opts, &["create", "delimiter", "index"])?;
        let create = opts.get("create").map_or(Some(false), Json::as_bool)?;
        let index = opts.get("index").map_or(Some(0), Json::as_i64)?;
        let delimiter = match opts.get("delimiter") {
            Some(v) => Some(v.as_str().filter(|d| !d.is_empty() && d.len() <= 128)?),
            None => None,
        };
        if (source && (create || index < 0))
            || (delimiter.is_none() && index != 0)
            || (create && delimiter.is_some())
        {
            return None;
        }
        Some(Self {
            delimiter,
            index,
            create,
        })
    }
    fn extract(&self, value: &Json) -> Option<String> {
        let text = match value {
            Json::Str(s) => s.clone(),
            Json::Bool(_) | Json::Int(_) => value.to_json_string(),
            _ => return None,
        };
        match self.delimiter {
            Some(d) => Some(
                text.split(d)
                    .nth(usize::try_from(self.index).ok()?)?
                    .to_owned(),
            ),
            None => Some(text),
        }
    }
    fn write(&self, value: &mut Json, source: &str, budget: &mut usize) -> Option<()> {
        *budget = budget.checked_sub(source.len().checked_add(1)?)?;
        if let Some(d) = self.delimiter {
            let old = value.as_str()?;
            if old.len() > 1024 * 1024 {
                return None;
            }
            let mut pieces = old.split(d).collect::<Vec<_>>();
            if self.index < 0 {
                pieces.insert(0, source);
            } else if let Some(slot) = pieces.get_mut(usize::try_from(self.index).ok()?) {
                *slot = source;
            } else {
                pieces.push(source);
            }
            *budget = budget.checked_sub(d.len())?;
            *value = Json::Str(pieces.join(d));
            return Some(());
        }
        *value = match value {
            Json::Str(_) => Json::Str(source.into()),
            Json::Int(_) => {
                let n = source.parse::<i64>().ok()?;
                if n.to_string() != source {
                    return None;
                }
                Json::Int(n)
            }
            Json::Bool(_) => Json::Bool(source.parse().ok()?),
            Json::Null
                if self.create
                    && !source.is_empty()
                    && source.parse::<f64>().is_err()
                    && !matches!(
                        source.to_ascii_lowercase().as_str(),
                        "true" | "false" | "yes" | "no" | "null" | "~"
                    ) =>
            {
                Json::Str(source.into())
            }
            _ => return None,
        };
        Some(())
    }
}

fn apply(entry: &Json, docs: &mut [Json], before: &[Identity], budget: &mut usize) -> Option<()> {
    valid_fields(entry, &["source", "targets"])?;
    let src = entry.get("source")?;
    valid_fields(
        src,
        &[
            "kind",
            "group",
            "version",
            "namespace",
            "name",
            "fieldPath",
            "options",
        ],
    )?;
    let idx = select(src, docs, before)?;
    let src_path = path(
        src.get("fieldPath")
            .map_or(Some("metadata.name"), Json::as_str)?,
    )?;
    let options = Options::parse(src, true)?;
    let mut source = None;
    visit(&mut docs[idx], &src_path, false, &mut |v| {
        if source.is_some() {
            return None;
        }
        source = Some(options.extract(v)?);
        Some(())
    })?;
    let text = source?;
    let targets = entry.get("targets")?.as_array()?;
    if targets.is_empty() || targets.len() > 64 {
        return None;
    }
    for target in targets {
        valid_fields(target, &["select", "fieldPaths", "options"])?;
        let sel = target.get("select")?;
        valid_fields(sel, &["kind", "group", "version", "namespace", "name"])?;
        let i = select(sel, docs, before)?;
        let options = Options::parse(target, false)?;
        let paths = target.get("fieldPaths")?.as_array()?;
        if paths.is_empty() || paths.len() > 64 {
            return None;
        }
        for field in paths {
            let parts = path(field.as_str()?)?;
            if options.create && parts.iter().any(|p| matches!(p, Part::All)) {
                return None;
            }
            // Never make an untracked change to a resource identity.
            if !matches!(
                parts.as_slice(),
                [Part::Key("spec" | "data"), _, ..]
                    | [
                        Part::Key("metadata"),
                        Part::Key("labels" | "annotations"),
                        _,
                        ..
                    ]
            ) {
                return None;
            }
            visit(&mut docs[i], &parts, options.create, &mut |v| {
                options.write(v, &text, budget)
            })?;
        }
    }
    Some(())
}

pub(super) fn run(
    loader: &mut Loader,
    dir: &Path,
    config: &Json,
    docs: &mut [Json],
    before: &[Identity],
) -> Option<()> {
    let Some(entries) = config.get("replacements") else {
        return Some(());
    };
    let entries = entries.as_array()?;
    if entries.len() > 64 || docs.len() > 4096 {
        return None;
    }
    for item in entries {
        if let Some(file) = item.get("path") {
            valid_fields(item, &["path"])?;
            let def = yaml::single(&loader.local_file(dir, file.as_str()?)?)?;
            apply(&def, docs, before, &mut loader.copy_budget)?;
        } else {
            apply(item, docs, before, &mut loader.copy_budget)?;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn json(raw: &str) -> Json {
        Json::parse_exact(raw).unwrap()
    }

    #[test]
    fn reject_unbounded_or_ambiguous_selection() {
        for bad in [
            "",
            "spec.",
            "spec..field",
            "spec.[bad]tail",
            "spec.[]",
            "[a=b=c]",
            "[.name=abc]",
            "[name=x$]",
            "[x?]",
            "items.[name=bad",
        ] {
            assert!(path(bad).is_none(), "{bad}");
        }
        assert!(path(&"k.".repeat(49)).is_none());
        assert!(path(&"x".repeat(4097)).is_none());
        let mut items = json(r#"[{"name":"same","n":0},{"name":"same","n":1}]"#);
        assert!(visit(
            &mut items,
            &path("[name=same]").unwrap(),
            false,
            &mut |_| Some(())
        )
        .is_none());
        let item = json(
            r#"{"kind":"Pod","apiVersion":"v1","metadata":{"name":"same"},"spec":{"args":["a","b"]}}"#,
        );
        let id = identity(&item).unwrap();
        let sel = json(r#"{"kind":"Pod","name":"same"}"#);
        let mut docs = vec![item.clone(), item];
        let ids = vec![id.clone(), id];
        assert!(select(&sel, &docs, &ids).is_none());
        for raw in [
            r#"{"source":{"kind":"Pod","name":"same","fieldPath":"spec.args.*"},"targets":[]}"#,
            r#"{"source":{"kind":"Pod","name":"same"},"targets":[]}"#,
            r#"{"source":{"kind":"Pod","name":"same"},"targets":[{"select":{"kind":"Pod","name":"same"},"fieldPaths":[]}]}"#,
            r#"{"source":{"kind":"Pod","name":"same"},"targets":[{"select":{"kind":"Pod","name":"same"},"fieldPaths":["spec.args.*"],"options":{"create":true}}]}"#,
        ] {
            assert!(apply(&json(raw), &mut docs[..1], &ids[..1], &mut 100).is_none());
        }
    }

    #[test]
    fn delimiters_and_scalar_tags_do_not_change_target_types() {
        for (i, expected) in [
            (-1, "two:first:last"),
            (0, "two:last"),
            (1, "first:two"),
            (2, "first:last:two"),
        ] {
            let options = Options {
                index: i,
                delimiter: Some(":"),
                create: false,
            };
            let mut v = Json::Str("first:last".into());
            options.write(&mut v, "two", &mut 100).unwrap();
            assert_eq!(v.as_str(), Some(expected));
        }
        for bad in [
            r#"{"options":{"create":true}}"#,
            r#"{"options":{"index":1}}"#,
            r#"{"options":{"index":-1,"delimiter":":"}}"#,
            r#"{"options":{"delimiter":""}}"#,
        ] {
            assert!(Options::parse(&json(bad), true).is_none());
        }
        let opts = Options::default();
        assert_eq!(opts.extract(&Json::Int(2)).as_deref(), Some("2"));
        assert!(opts.extract(&Json::Null).is_none());
        let mut b = Json::Bool(true);
        opts.write(&mut b, "false", &mut 20).unwrap();
        assert_eq!(b, Json::Bool(false));
        assert!(opts.write(&mut b, "1", &mut 20).is_none());
        assert!(opts.write(&mut Json::Int(0), "01", &mut 20).is_none());
        assert!(opts
            .write(&mut Json::Str(String::new()), "a large annotation", &mut 8)
            .is_none());
        let mut obj = json(r#"{"spec":{}}"#);
        assert!(visit(
            &mut obj,
            &path("spec.0.item").unwrap(),
            true,
            &mut |_| Some(())
        )
        .is_none());
    }
}

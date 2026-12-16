//! Modern kustomization patches. Only literal resource selectors are
//! accepted. A failed test, ambiguous patch or unsupported schema defers the
//! whole build. No partially patched resource is written to the output.
use super::{identity, object_mut, valid_fields, yaml, Json, Loader};
use crate::ipc::write_json_str;
use std::collections::HashSet;
use std::path::Path;

// Block scalars stay unsupported for arbitrary manifests. These two literal
// forms occur specifically in patches. The body must parse again as a patch.
pub(super) fn config(input: &str) -> Option<Json> {
    if !input.contains("patch: |") {
        return yaml::single(input);
    }
    let mut lines = input.lines().peekable();
    let mut text = String::new();
    while let Some(line) = lines.next() {
        let mapping = line.trim_start_matches(' ').trim_start_matches("- ");
        if !matches!(mapping.trim_end(), "patch: |" | "patch: |-") {
            text.push_str(line);
            text.push('\n');
            continue;
        }
        let level = line.len() - mapping.len();
        let mut indent = None;
        let mut body = String::new();
        while let Some(next) = lines.peek() {
            if !next.trim().is_empty() {
                let spaces = next.len() - next.trim_start_matches(' ').len();
                if spaces <= level {
                    break;
                }
                let start = *indent.get_or_insert(spaces);
                if spaces < start {
                    return None;
                }
                body.push_str(&next[start..]);
            }
            body.push('\n');
            lines.next();
        }
        text.push_str(&line[..level]);
        text.push_str("patch: ");
        write_json_str(body.trim_end(), &mut text);
        text.push('\n');
    }
    yaml::single(&text)
}

fn pointer(path: &str) -> Option<Vec<String>> {
    if path.len() > 4096 {
        return None;
    }
    let mut keys = Vec::new();
    for key in path.strip_prefix('/')?.split('/') {
        if key.is_empty() || keys.len() >= 48 {
            return None;
        }
        let mut decoded = String::new();
        let mut chars = key.chars();
        while let Some(c) = chars.next() {
            decoded.push(if c == '~' {
                match chars.next()? {
                    '0' => '~',
                    '1' => '/',
                    _ => return None,
                }
            } else {
                c
            });
        }
        keys.push(decoded)
    }
    match keys[0].as_str() {
        "spec" | "data" | "stringData" | "binaryData" => {}
        "metadata"
            if keys
                .get(1)
                .is_some_and(|k| matches!(k.as_str(), "annotations" | "labels")) => {}
        _ => return None,
    }
    Some(keys)
}

fn index(raw: &str) -> Option<usize> {
    let n = raw.parse::<usize>().ok()?;
    (n.to_string() == raw).then_some(n)
}

fn descend<'a>(mut doc: &'a mut Json, path: &[String]) -> Option<&'a mut Json> {
    for part in path {
        doc = match doc {
            Json::Array(a) => a.get_mut(index(part)?)?,
            Json::Object(m) => &mut m.iter_mut().find(|(k, _)| k == part)?.1,
            _ => return None,
        };
    }
    Some(doc)
}

fn remove(doc: &mut Json, path: &[String]) -> Option<Json> {
    let (last, parents) = path.split_last()?;
    match descend(doc, parents)? {
        Json::Array(a) => {
            let i = index(last)?;
            (i < a.len()).then(|| a.remove(i))
        }
        Json::Object(m) => {
            let i = m.iter().position(|(k, _)| k == last)?;
            Some(m.remove(i).1)
        }
        _ => None,
    }
}

fn add(doc: &mut Json, path: &[String], value: Json) -> Option<()> {
    let (last, parents) = path.split_last()?;
    match descend(doc, parents)? {
        Json::Array(a) => {
            let i = if last == "-" { a.len() } else { index(last)? };
            if i > a.len() {
                return None;
            }
            a.insert(i, value);
        }
        obj @ Json::Object(_) => super::set(obj, last, value)?,
        _ => return None,
    }
    Some(())
}

fn operations(doc: &mut Json, ops: &[Json], budget: &mut usize) -> Option<()> {
    if ops.is_empty() || ops.len() > 256 {
        return None;
    }
    for item in ops {
        let op = item.get_str("op")?;
        let path = pointer(item.get_str("path")?)?;
        let fields = match op {
            "add" | "replace" | "test" => &["op", "path", "value"][..],
            "copy" | "move" => &["op", "path", "from"],
            "remove" => &["op", "path"],
            _ => return None,
        };
        valid_fields(item, fields)?;
        match op {
            "add" => add(doc, &path, item.get("value")?.clone())?,
            "replace" => *descend(doc, &path)? = item.get("value")?.clone(),
            "test" => {
                if descend(doc, &path)? != item.get("value")? {
                    return None;
                }
            }
            "remove" => {
                remove(doc, &path)?;
            }
            "copy" | "move" => {
                let from = pointer(item.get_str("from")?)?;
                // Keep copies between leaf fields. Recursive subtree copies
                // can amplify memory use and exceed the renderer depth.
                if path.starts_with(&from) || from.starts_with(&path) {
                    return None;
                }
                let source = descend(doc, &from)?;
                if matches!(source, Json::Array(_) | Json::Object(_)) {
                    return None;
                }
                if let Some(s) = source.as_str() {
                    *budget = budget.checked_sub(s.len())?
                }
                let value = source.clone();
                if op == "move" {
                    remove(doc, &from)?;
                }
                add(doc, &path, value)?;
            }
            _ => return None,
        }
    }
    Some(())
}

fn target_matches(target: &Json, doc: &Json) -> Option<bool> {
    valid_fields(target, &["kind", "group", "version", "name", "namespace"])?;
    let (_, kind, namespace, name) = identity(doc)?;
    let version = doc.get_str("apiVersion")?;
    let (group, version) = version.split_once('/').unwrap_or(("", version));
    // Names are regexes in Kustomize. A literal DNS label is unambiguous.
    target.get_str("kind")?;
    target.get_str("name")?;
    for (key, actual) in [
        ("kind", kind.as_str()),
        ("name", &name),
        ("namespace", &namespace),
        ("group", group),
        ("version", version),
    ] {
        if let Some(input) = target.get(key) {
            let s = input.as_str()?;
            if s.is_empty() || !s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
                return None;
            }
            if s != actual {
                return Some(false);
            }
        }
    }
    Some(true)
}

fn merge_list(key: &str, base: &mut Vec<Json>, patch: &[Json]) -> Option<()> {
    let identity = match key {
        "containers" | "initContainers" | "env" | "volumes" | "imagePullSecrets" => "name",
        "volumeMounts" => "mountPath",
        "args" | "command" if patch.iter().all(|v| v.as_str().is_some()) => {
            *base = patch.to_vec();
            return Some(());
        }
        _ => return None,
    };
    if base.len() + patch.len() > 1024 {
        return None;
    }
    let mut seen = HashSet::new();
    for item in base.iter() {
        if !seen.insert(item.get_str(identity)?) {
            return None;
        }
    }
    drop(seen);
    let mut merged = Vec::new();
    let mut names = HashSet::new();
    for item in patch {
        let name = item.get_str(identity)?;
        if !names.insert(name) {
            return None;
        }
        if let Some(i) = base.iter().position(|v| v.get_str(identity) == Some(name)) {
            let mut prev = base.remove(i);
            merge(&mut prev, item)?;
            merged.push(prev)
        } else {
            merged.push(item.clone())
        }
    }
    merged.append(base);
    *base = merged;
    Some(())
}

fn merge(base: &mut Json, patch: &Json) -> Option<()> {
    let fields = object_mut(base)?;
    for (key, value) in patch.as_object()? {
        if let Some((_, existing)) = fields.iter_mut().find(|(k, _)| k == key) {
            match (existing, value) {
                (obj @ Json::Object(_), Json::Object(_)) => merge(obj, value)?,
                (Json::Array(a), Json::Array(p)) => merge_list(key, a, p)?,
                (_, Json::Array(_) | Json::Object(_)) => return None,
                (old, new) => *old = new.clone(),
            }
        } else {
            fields.push((key.clone(), value.clone()))
        }
    }
    Some(())
}

fn ordinary(value: &Json) -> bool {
    match value {
        Json::Object(m) => m.iter().all(|(k, v)| !k.starts_with('$') && ordinary(v)),
        Json::Array(a) => a.iter().all(ordinary),
        Json::Null => false,
        _ => true,
    }
}

fn apply(patch: &Json, target: Option<&Json>, docs: &mut [Json], budget: &mut usize) -> Option<()> {
    let mut selected = None;
    for (i, doc) in docs.iter().enumerate() {
        let matched = if let Some(target) = target {
            target_matches(target, doc)?
        } else {
            identity(patch)? == identity(doc)?
        };
        if matched && selected.replace(i).is_some() {
            return None;
        }
    }
    let doc = &mut docs[selected?];
    let before = identity(doc)?;
    match patch {
        Json::Array(ops) if target.is_some() => operations(doc, ops, budget)?,
        Json::Object(_) if ordinary(patch) => {
            if before != identity(patch)?
                || doc.get_str("apiVersion") != patch.get_str("apiVersion")
            {
                return None;
            }
            merge(doc, patch)?
        }
        _ => return None,
    }
    (identity(doc)? == before).then_some(())
}

pub(super) fn run(loader: &mut Loader, dir: &Path, config: &Json, docs: &mut [Json]) -> Option<()> {
    let Some(patches) = config.get("patches") else {
        return Some(());
    };
    let patches = patches.as_array()?;
    if patches.len() > 64 {
        return None;
    }
    for entry in patches {
        valid_fields(entry, &["target", "path", "patch"])?;
        let input = match (entry.get("path"), entry.get("patch")) {
            (Some(value), None) => {
                let path = value.as_str()?;
                if path.is_empty()
                    || Path::new(path).is_absolute()
                    || path.contains([':', '?', '#'])
                {
                    return None;
                }
                let file = dir.join(path).canonicalize().ok()?;
                if !file.starts_with(dir) {
                    return None;
                }
                loader.read(&file)?
            }
            (None, Some(value)) => value.as_str()?.to_owned(),
            _ => return None,
        };
        let patch = if input.trim_start().starts_with('[') {
            Json::parse_exact(&input).ok()?
        } else {
            yaml::single(&input)?
        };
        apply(&patch, entry.get("target"), docs, &mut loader.copy_budget)?;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn json(s: &str) -> Json {
        Json::parse_exact(s).unwrap()
    }
    fn document() -> Json {
        json(
            r#"{"apiVersion":"apps/v1","kind":"Deployment","metadata":{"name":"web","labels":{"x":"one"}},"spec":{"replicas":2,"args":["a","b"]}}"#,
        )
    }
    fn target() -> Json {
        json(r#"{"kind":"Deployment","name":"web"}"#)
    }

    #[test]
    fn pointer_rules_for_indexed_changes() {
        assert_eq!(
            pointer("/metadata/labels/test~0x~1k").unwrap()[2],
            "test~x/k"
        );
        for bad in [
            "",
            "/",
            "spec/a",
            "/metadata",
            "/metadata/name",
            "/status/ready",
            "/spec/a~2",
            "/spec/~",
            "/spec//value",
        ] {
            assert!(pointer(bad).is_none(), "{bad}");
        }
        assert!(pointer(&format!("/spec{}", "/k".repeat(50))).is_none());
        assert!(pointer(&format!("/spec/{}", "k".repeat(4096))).is_none());
        let mut docs = [document()];
        let ops = json(
            r#"[
            {"op":"test","path":"/spec/args/1","value":"b"},
            {"op":"remove","path":"/spec/args/0"},
            {"op":"add","path":"/spec/args/0","value":"A"},
            {"op":"replace","path":"/spec/args/1","value":"B"},
            {"op":"copy","from":"/metadata/labels/x","path":"/spec/args/-"},
            {"op":"move","from":"/metadata/labels/x","path":"/metadata/labels/team~1app"}
        ]"#,
        );
        let mut budget = 6;
        apply(&ops, Some(&target()), &mut docs, &mut budget).unwrap();
        assert_eq!(budget, 0);
        let spec = docs[0].get("spec").unwrap();
        assert_eq!(
            spec.get("args").unwrap().to_json_string(),
            r#"["A","B","one"]"#
        );
        assert_eq!(
            docs[0]
                .get("metadata")
                .unwrap()
                .get("labels")
                .unwrap()
                .get_str("team/app"),
            Some("one")
        );
    }

    #[test]
    fn reject_partial_or_unbounded_json_patches() {
        for raw in [
            r#"{"op":"replace","path":"/metadata/name","value":"changed"}"#,
            r#"{"op":"replace","path":"/spec/unknown","value":42}"#,
            r#"{"op":"test","path":"/spec/replicas","value":3}"#,
            r#"{"op":"add","path":"/spec/args/6","value":"bad"}"#,
            r#"{"op":"add","path":"/spec/args/01","value":"bad"}"#,
            r#"{"op":"add","path":"/spec/replicas/other","value":42}"#,
            r#"{"op":"replace","path":"/spec/replicas/child","value":42}"#,
            r#"{"op":"remove","path":"/spec/args/3"}"#,
            r#"{"op":"remove","path":"/spec/replicas/key"}"#,
            r#"{"op":"remove","path":"/spec/replicas","custom":1}"#,
            r#"{"op":"copy","path":"/spec/args/self","from":"/spec/args"}"#,
            r#"{"op":"copy","path":"/spec/other","from":"/spec/args"}"#,
            r#"{"op":"copy","path":"/spec/value","from":"/metadata/labels/x"}"#,
            r#"{"op":"unsupported","path":"/spec/args"}"#,
        ] {
            assert!(
                operations(&mut document(), &[json(raw)], &mut 0).is_none(),
                "{raw}"
            );
        }
        assert!(operations(&mut document(), &[], &mut 0).is_none());
        let ops = json(r#"[{"op":"remove","path":"/spec/args"}]"#);
        assert!(apply(&ops, None, &mut [document()], &mut 10).is_none());
        assert!(apply(
            &ops,
            Some(&target()),
            &mut [document(), document()],
            &mut 10
        )
        .is_none());
        for selector in [
            r#"{"name":"web"}"#,
            r#"{"name":"web.*","kind":"Deployment"}"#,
            r#"{"name":"web","kind":"Deployment","version":"v2"}"#,
            r#"{"kind":"Deployment","labelSelector":"app=web"}"#,
            r#"{"name":"absent","kind":"Deployment"}"#,
        ] {
            assert!(apply(&ops, Some(&json(selector)), &mut [document()], &mut 8).is_none());
        }
    }

    #[test]
    fn strategic_lists_use_known_merge_keys_only() {
        let mut base = json(
            r#"{"args":["old"],"volumeMounts":[{"mountPath":"/data","name":"existing"},{"mountPath":"/other","name":"other"}]}"#,
        );
        let patch =
            json(r#"{"args":["new"],"volumeMounts":[{"mountPath":"/data","name":"replacement"}]}"#);
        merge(&mut base, &patch).unwrap();
        assert!(base.to_json_string().contains("replacement"));
        assert!(base.to_json_string().contains("other"));
        assert_eq!(base.get("args"), Some(&json(r#"["new"]"#)));
        for bad in [
            r#"{"$patch":"delete"}"#,
            r#"{"data":null}"#,
            r#"{"a":[{"$patch":"replace"}]}"#,
        ] {
            assert!(!ordinary(&json(bad)));
        }
        for bad in [
            r#"{"args":[1]}"#,
            r#"{"args":{}}"#,
            r#"{"volumeMounts":[{"other":"x"}]}"#,
        ] {
            assert!(merge(&mut base.clone(), &json(bad)).is_none());
        }
        let repeated = vec![json(r#"{"name":"x"}"#); 2];
        assert!(merge_list("env", &mut repeated.clone(), &[]).is_none());
        assert!(merge_list("env", &mut Vec::new(), &repeated).is_none());
        assert!(merge_list("env", &mut vec![Json::Null; 1025], &[]).is_none());
        assert!(merge_list("unknown", &mut vec![], &[]).is_none());
        let mut different = document();
        super::super::set(&mut different, "apiVersion", Json::Str("apps/v2".into())).unwrap();
        assert!(apply(&different, None, &mut [document()], &mut 0).is_none());
        assert!(config("patches:\n- patch: |\n    a: b\n   c: d").is_none());
    }
}

//! Kustomize generators for explicit literals, env files and local file bytes.
//! Never read an implicit environment value, run a plugin, or persist a key.
use super::{identity, overlay, set, valid_fields, Json, Loader};
use crate::google::{field, Fields};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

fn entries<'a>(spec: &'a Json, key: &str) -> Option<&'a [Json]> {
    spec.get(key).map_or(Some(&[][..]), Json::as_array)
}

fn insert(out: &mut BTreeMap<String, Vec<u8>>, key: &str, value: Vec<u8>) -> Option<()> {
    if key.is_empty()
        || key.len() > 253
        || key == "."
        || key.starts_with("..")
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return None;
    }
    out.insert(key.into(), value).is_none().then_some(())
}

fn encoded(bytes: &[u8]) -> Option<String> {
    let mut b = crate::tools::base64_encode(bytes);
    b.pop();
    String::from_utf8(b).ok()
}

fn data(loader: &mut Loader, dir: &Path, spec: &Json, secret: bool) -> Option<Fields> {
    let mut fields = BTreeMap::new();
    for item in entries(spec, "literals")? {
        let (key, value) = item.as_str()?.split_once('=')?;
        let value = match value.as_bytes().first() {
            Some(b'"') => value.strip_prefix('"')?.strip_suffix('"')?,
            Some(b'\'') => value.strip_prefix('\'')?.strip_suffix('\'')?,
            _ => value,
        };
        insert(&mut fields, key, value.as_bytes().to_vec())?;
    }
    for file in entries(spec, "envs")? {
        let input = loader.local_file(dir, file.as_str()?)?;
        for line in input.lines().map(str::trim_start) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line.split_once('=')?;
            if !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || key.starts_with(|c: char| c.is_ascii_digit())
            {
                return None;
            }
            insert(&mut fields, key, value.as_bytes().to_vec())?;
        }
    }
    for file in entries(spec, "files")? {
        let file = file.as_str()?;
        let (key, path) = match file.split_once('=') {
            Some(pair) => pair,
            None => (Path::new(file).file_name()?.to_str()?, file),
        };
        let bytes = loader.bytes(&Loader::local_path(dir, path)?)?;
        insert(&mut fields, key, bytes)?;
    }
    if fields.is_empty() {
        return None;
    }
    let (mut text, mut binary) = (Fields::new(), Fields::new());
    for (key, bytes) in fields {
        if secret {
            text.push((key, Json::Str(encoded(&bytes)?)));
        } else {
            match String::from_utf8(bytes) {
                Ok(s) if !s.contains('\0') => text.push((key, Json::Str(s))),
                // A NUL in otherwise valid UTF-8 remains text upstream and
                // needs YAML escapes outside the supported subset.
                Ok(_) => return None,
                Err(e) => binary.push((key, Json::Str(encoded(e.as_bytes())?))),
            }
        }
    }
    let mut doc = Fields::new();
    for (key, values) in [("data", text), ("binaryData", binary)] {
        if !values.is_empty() {
            doc.push((key.into(), Json::Object(values)));
        }
    }
    Some(doc)
}

fn options(value: Option<&Json>) -> Option<()> {
    if let Some(opts) = value {
        valid_fields(
            opts,
            &[
                "disableNameSuffixHash",
                "immutable",
                "labels",
                "annotations",
            ],
        )?;
        for key in ["disableNameSuffixHash", "immutable"] {
            if let Some(b) = opts.get(key) {
                b.as_bool()?;
            }
        }
        for key in ["labels", "annotations"] {
            if let Some(m) = opts.get(key) {
                if !m.as_object()?.iter().all(|(_, v)| v.as_str().is_some()) {
                    return None;
                }
            }
        }
    }
    Some(())
}

// The overlay overrides individual keys. Metadata is combined for both
// merge and replace; only merge inherits the earlier data entries.
fn combined(key: &str, old: Option<&Json>, new: Option<&Json>) -> Option<Fields> {
    let mut out = BTreeMap::new();
    for map in [old, new].into_iter().flatten().filter_map(|v| v.get(key)) {
        for (k, v) in map.as_object()? {
            v.as_str()?;
            out.insert(k, v);
        }
    }
    Some(
        out.into_iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
}

fn absorb(old: &Json, doc: &mut Json, merge: bool) -> Option<()> {
    valid_fields(
        old,
        &[
            "apiVersion",
            "kind",
            "metadata",
            "data",
            "immutable",
            "type",
        ],
    )?;
    if old.get_str("apiVersion")? != "v1" || doc.get("binaryData").is_some() {
        return None;
    }
    let prev = old.get("metadata")?;
    valid_fields(prev, &["name", "namespace", "labels", "annotations"])?;
    let meta = overlay::object(doc, &["metadata"])?;
    for key in ["labels", "annotations"] {
        let values = combined(key, Some(prev), Some(meta))?;
        if !values.is_empty() {
            set(meta, key, Json::Object(values))?;
        }
    }
    if merge {
        let values = combined("data", Some(old), Some(doc))?;
        set(doc, "data", Json::Object(values))?;
    }
    Some(())
}

pub(super) fn generate(
    loader: &mut Loader,
    dir: &Path,
    cfg: &Json,
    docs: &mut Vec<Json>,
    generated: &mut Vec<usize>,
) -> Option<()> {
    let defaults = cfg.get("generatorOptions");
    options(defaults)?;
    let repeated = defaults.map_or(0, |v| v.to_json_string().len());
    let mut suppress = HashSet::new();
    for (key, kind) in [
        ("configMapGenerator", "ConfigMap"),
        ("secretGenerator", "Secret"),
    ] {
        let specs = entries(cfg, key)?;
        // Construct the lookup only for overlays. A large base must not
        // be rescanned for each generated resource.
        let indexed = specs.iter().any(|s| s.get("behavior").is_some());
        let mut targets = BTreeMap::new();
        if indexed {
            for (index, doc) in docs
                .iter()
                .enumerate()
                .filter(|(_, doc)| doc.get_str("kind") == Some(kind))
            {
                if targets.insert(identity(doc)?, index).is_some() {
                    return None;
                }
            }
        }
        for spec in specs {
            let secret = kind == "Secret";
            valid_fields(
                spec,
                &[
                    "name",
                    "namespace",
                    "literals",
                    "files",
                    "envs",
                    "type",
                    "behavior",
                    "options",
                ],
            )?;
            if !secret && spec.get("type").is_some() {
                return None;
            }
            let name = spec.get_str("name")?;
            if name.is_empty() || name.len() > 240 {
                return None;
            }
            let behavior = spec.get("behavior").map_or(Some("create"), Json::as_str)?;
            if !matches!(behavior, "merge" | "replace" | "create") {
                return None;
            }
            let local = spec.get("options");
            options(local)?;
            let enabled = |k: &str| {
                [defaults, local]
                    .into_iter()
                    .flatten()
                    .any(|opts| opts.get_bool(k) == Some(true))
            };
            let disabled = enabled("disableNameSuffixHash");
            loader.copy_budget = loader.copy_budget.checked_sub(repeated)?;
            let mut metadata = Fields::new();
            field(&mut metadata, "name", name);
            if let Some(namespace) = spec.get("namespace") {
                field(&mut metadata, "namespace", namespace.as_str()?);
            }
            for k in ["labels", "annotations"] {
                let values = combined(k, defaults, local)?;
                if !values.is_empty() {
                    metadata.push((k.to_owned(), Json::Object(values)));
                }
            }
            let mut doc = data(loader, dir, spec, secret)?;
            doc.push(("metadata".into(), Json::Object(metadata)));
            field(&mut doc, "apiVersion", "v1");
            field(&mut doc, "kind", kind);
            if enabled("immutable") {
                doc.push(("immutable".into(), Json::Bool(true)));
            }
            if secret {
                let ty = spec.get("type").map_or(Some("Opaque"), Json::as_str)?;
                if ty.is_empty() {
                    return None;
                }
                field(&mut doc, "type", ty);
            }
            let mut doc = Json::Object(doc);
            if behavior == "create" {
                if indexed && targets.insert(identity(&doc)?, docs.len()).is_some() {
                    return None;
                }
                if !disabled {
                    generated.push(docs.len());
                }
                docs.push(doc);
            } else {
                let i = *targets.get(&identity(&doc)?)?;
                loader.copy_budget = loader
                    .copy_budget
                    .checked_sub(docs[i].to_json_string().len())?;
                absorb(&docs[i], &mut doc, behavior == "merge")?;
                docs[i] = doc;
                // Both versions must opt into hashing. A regular manifest
                // (or a hash-disabled base) stays unhashed across a merge.
                if disabled {
                    suppress.insert(i);
                }
            }
        }
    }
    if !suppress.is_empty() {
        generated.retain(|index| !suppress.contains(index));
    }
    Some(())
}

// The 5.8.x name suffix uses SHA-256 of sorted Go JSON. The hasher reads a
// literal "metadata/name" key, absent on ordinary nested resources, so its
// name input is "". Prefixes/suffixes affect the output name only.
fn suffix(doc: &Json) -> Option<String> {
    fn sorted(data: &Json) -> Option<Json> {
        let mut pairs = data.as_object()?.to_vec();
        if pairs.is_empty() || !pairs.iter().all(|(_, v)| v.as_str().is_some()) {
            return None;
        }
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        Some(Json::Object(pairs))
    }
    let kind = doc.get_str("kind")?;
    if doc.get("stringData").is_some() || !matches!(kind, "ConfigMap" | "Secret") {
        return None;
    }
    let mut fields = Fields::new();
    if let Some(bytes) = doc.get("binaryData") {
        if kind != "ConfigMap" {
            return None;
        }
        fields.push(("binaryData".into(), sorted(bytes)?));
    }
    // With only binary input, 5.8.x hashes the absent data field as "".
    let data = match doc.get("data") {
        Some(values) => sorted(values)?,
        None if !fields.is_empty() => Json::Str(String::new()),
        None => return None,
    };
    fields.push(("data".into(), data));
    field(&mut fields, "kind", kind);
    field(&mut fields, "name", "");
    if kind == "Secret" {
        field(&mut fields, "type", doc.get_str("type")?)
    }
    let encoded = Json::Object(fields)
        .to_json_string()
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let digest = crate::tools::sha256_hex(encoded.as_bytes());
    Some(
        digest[..10]
            .chars()
            .map(|c| match c {
                '0' => 'g',
                '1' => 'h',
                '3' => 'k',
                'a' => 'm',
                'e' => 't',
                _ => c,
            })
            .collect(),
    )
}

pub(super) fn finalize(docs: &mut [Json], generated: Vec<usize>) -> Option<()> {
    if generated.is_empty() {
        return Some(());
    }
    let mut names = overlay::Names::new();
    for i in generated {
        let doc = docs.get_mut(i)?;
        let (_, kind, _, name) = identity(doc)?;
        let next = format!("{name}-{}", suffix(doc)?);
        if names.insert((kind, name), next.clone()).is_some() {
            return None;
        }
        set(
            overlay::object(doc, &["metadata"])?,
            "name",
            Json::Str(next),
        )?;
    }
    let mut seen = HashSet::new();
    let mut namespace = None;
    for doc in docs.iter() {
        let id = identity(doc)?;
        if !matches!(
            id.1.as_str(),
            "Deployment"
                | "StatefulSet"
                | "DaemonSet"
                | "Pod"
                | "Service"
                | "ConfigMap"
                | "ServiceAccount"
                | "Secret"
                | "PersistentVolumeClaim"
        ) || namespace.replace(id.2.clone()).is_some_and(|ns| ns != id.2)
            || !seen.insert(id)
        {
            return None;
        }
    }
    overlay::resolve(docs, &names)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(s: &str) -> Json {
        Json::parse_exact(s).unwrap()
    }
    fn loader() -> Loader {
        Loader {
            remaining: 1024 * 1024,
            copy_budget: 1024 * 1024,
            dirs: HashSet::new(),
            files: 0,
        }
    }

    #[test]
    fn name_hash_depends_on_data_type_and_encoding() {
        for name in ["foo", "prefix-foo-suffix"] {
            let cm = parse(&format!(
                r#"{{"kind":"ConfigMap","metadata":{{"name":"{name}"}},"data":{{"abc":"xyz"}}}}"#
            ));
            assert_eq!(suffix(&cm).as_deref(), Some("m44bbmkgtt"));
        }
        let sec = parse(r#"{"kind":"Secret","data":{"abc":"eHl6"},"type":"Opaque"}"#);
        assert_eq!(suffix(&sec).as_deref(), Some("5dh82b94mg"));
        for doc in [
            r#"{"kind":"Secret","data":{"abc":2}}"#,
            r#"{"kind":"ConfigMap","data":{},"binaryData":{}}"#,
        ] {
            assert!(suffix(&parse(doc)).is_none());
        }
        let src = parse(r#"{"literals":["quoted='true'","extraCase=a=b=c","tag=value"]}"#);
        let map = Json::Object(data(&mut loader(), Path::new("."), &src, false).unwrap());
        let values = map.get("data").unwrap();
        assert_eq!(values.get_str("quoted"), Some("true"));
        assert_eq!(values.get_str("extraCase"), Some("a=b=c"));
        let mut obj = BTreeMap::new();
        for invalid in ["", "..", ".", "../unsafe", "spaces here", "λ", "a:b"] {
            assert!(insert(&mut obj, invalid, b"value".to_vec()).is_none());
        }
    }

    #[test]
    fn ambiguous_or_unsupported_generators_defer() {
        for cfg in [
            r#"{"configMapGenerator":[{"name":"no-data"}]}"#,
            r#"{"configMapGenerator":[{"name":"","literals":["ABC=test"]}]}"#,
            r#"{"secretGenerator":[{"name":"s","literals":["abc=x"],"type":""}]}"#,
            r#"{"secretGenerator":[{"name":"s","literals":["a=x","a=z"]}]}"#,
            r#"{"generatorOptions":{"labels":{"bad":42}}}"#,
            r#"{"generatorOptions":{"unknown":true}}"#,
        ] {
            assert!(
                generate(
                    &mut loader(),
                    Path::new("."),
                    &parse(cfg),
                    &mut Vec::new(),
                    &mut Vec::new()
                )
                .is_none(),
                "{cfg}"
            );
        }
        let cm = parse(
            r#"{"kind":"ConfigMap","apiVersion":"v1","metadata":{"name":"config"},"data":{"a":"v"}}"#,
        );
        let ns = parse(r#"{"kind":"Namespace","apiVersion":"v1","metadata":{"name":"other"}}"#);
        assert!(finalize(&mut [cm.clone(), ns], vec![0]).is_none());
        assert!(finalize(&mut [cm.clone(), cm], vec![0, 1]).is_none());
    }
}

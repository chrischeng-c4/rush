//! Kustomize generators for explicit literals and local UTF-8 files.
//! Never read an implicit environment value, run a plugin, or persist a key.
use super::{identity, overlay, set, valid_fields, Json, Loader};
use crate::google::field;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

fn entries<'a>(spec: &'a Json, key: &str) -> Option<&'a [Json]> {
    spec.get(key).map_or(Some(&[][..]), Json::as_array)
}

fn insert(out: &mut BTreeMap<String, String>, key: &str, value: &str) -> Option<()> {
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
    out.insert(key.into(), value.into()).is_none().then_some(())
}

fn data(loader: &mut Loader, dir: &Path, spec: &Json, secret: bool) -> Option<Json> {
    let mut fields = BTreeMap::new();
    for item in entries(spec, "literals")? {
        let (key, value) = item.as_str()?.split_once('=')?;
        let value = match value.as_bytes().first() {
            Some(b'"') => value.strip_prefix('"')?.strip_suffix('"')?,
            Some(b'\'') => value.strip_prefix('\'')?.strip_suffix('\'')?,
            _ => value,
        };
        insert(&mut fields, key, value)?;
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
            insert(&mut fields, key, value)?;
        }
    }
    for file in entries(spec, "files")? {
        let file = file.as_str()?;
        let (key, path) = match file.split_once('=') {
            Some(pair) => pair,
            None => (Path::new(file).file_name()?.to_str()?, file),
        };
        insert(&mut fields, key, &loader.local_file(dir, path)?)?;
    }
    if fields.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for (k, v) in fields {
        let value = if secret {
            let mut b = crate::tools::base64_encode(v.as_bytes());
            b.pop();
            String::from_utf8(b).ok()?
        } else {
            v
        };
        out.push((k, Json::Str(value)));
    }
    Some(Json::Object(out))
}

pub(super) fn generate(
    loader: &mut Loader,
    dir: &Path,
    cfg: &Json,
    docs: &mut Vec<Json>,
    generated: &mut Vec<usize>,
) -> Option<()> {
    let options = cfg.get("generatorOptions");
    let mut defaults = Vec::new();
    let mut disabled = false;
    if let Some(opts) = options {
        valid_fields(opts, &["disableNameSuffixHash", "labels", "annotations"])?;
        disabled = opts
            .get("disableNameSuffixHash")
            .map_or(Some(false), Json::as_bool)?;
        for key in ["labels", "annotations"] {
            if let Some(v) = opts.get(key) {
                if !v.as_object()?.iter().all(|(_, val)| val.as_str().is_some()) {
                    return None;
                }
                defaults.push((key.to_owned(), v.clone()));
            }
        }
    }
    let repeated = Json::Object(defaults.clone()).to_json_string().len();
    for (key, kind) in [
        ("configMapGenerator", "ConfigMap"),
        ("secretGenerator", "Secret"),
    ] {
        for spec in entries(cfg, key)? {
            let secret = kind == "Secret";
            valid_fields(
                spec,
                &["name", "namespace", "literals", "files", "envs", "type"],
            )?;
            if !secret && spec.get("type").is_some() {
                return None;
            }
            let name = spec.get_str("name")?;
            if name.is_empty() || name.len() > 240 {
                return None;
            }
            loader.copy_budget = loader.copy_budget.checked_sub(repeated)?;
            let mut metadata = defaults.clone();
            field(&mut metadata, "name", name);
            if let Some(namespace) = spec.get("namespace") {
                field(&mut metadata, "namespace", namespace.as_str()?);
            }
            let mut doc = vec![
                ("metadata".into(), Json::Object(metadata)),
                ("data".into(), data(loader, dir, spec, secret)?),
            ];
            field(&mut doc, "apiVersion", "v1");
            field(&mut doc, "kind", kind);
            if secret {
                let ty = spec.get("type").map_or(Some("Opaque"), Json::as_str)?;
                if ty.is_empty() {
                    return None;
                }
                field(&mut doc, "type", ty);
            }
            if !disabled {
                generated.push(docs.len())
            }
            docs.push(Json::Object(doc));
        }
    }
    Some(())
}

// The 5.8.x name suffix uses SHA-256 of sorted Go JSON. The hasher reads a
// literal "metadata/name" key, absent on ordinary nested resources, so its
// name input is "". Prefixes/suffixes affect the output name only.
fn suffix(doc: &Json) -> Option<String> {
    let kind = doc.get_str("kind")?;
    let mut pairs = doc.get("data")?.as_object()?.to_vec();
    if !pairs.iter().all(|(_, v)| v.as_str().is_some())
        || doc.get("binaryData").is_some()
        || doc.get("stringData").is_some()
    {
        return None;
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut fields = vec![("data".into(), Json::Object(pairs))];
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
        let values = data(&mut loader(), Path::new("."), &src, false).unwrap();
        assert_eq!(values.get_str("quoted"), Some("true"));
        assert_eq!(values.get_str("extraCase"), Some("a=b=c"));
        let mut obj = BTreeMap::new();
        for invalid in ["", "..", ".", "../unsafe", "spaces here", "λ", "a:b"] {
            assert!(insert(&mut obj, invalid, "value").is_none());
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

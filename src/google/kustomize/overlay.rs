//! Kustomize's built-in transforms for a set of local core/apps/v1 resources.
//! References are resolved against the resources in this build; a reference
//! to an externally managed object must retain its original name.
use super::{identity, object_mut, set, valid_fields, Json};
use std::collections::BTreeMap;

pub(super) fn object<'a>(v: &'a mut Json, path: &[&str]) -> Option<&'a mut Json> {
    let mut cur = v;
    for segment in path {
        if cur.get(segment).is_none() {
            set(cur, segment, Json::Object(Vec::new()))?
        }
        cur = &mut object_mut(cur)?.iter_mut().find(|(k, _)| k == segment)?.1;
    }
    cur.as_object()?;
    Some(cur)
}

fn merge(v: &mut Json, pairs: &Json) -> Option<()> {
    for (key, value) in pairs.as_object()? {
        if key.is_empty() || value.as_str().is_none() {
            return None;
        }
        set(v, key, value.clone())?;
    }
    Some(())
}

fn selectors(v: &mut Json, pairs: &Json) -> Option<()> {
    match v {
        Json::Array(entries) => {
            for value in entries {
                selectors(value, pairs)?
            }
        }
        Json::Object(fields) => {
            for (k, value) in fields {
                if k == "labelSelector" {
                    merge(object(value, &["matchLabels"])?, pairs)?
                } else {
                    selectors(value, pairs)?
                }
            }
        }
        _ => {}
    }
    Some(())
}

fn boolean(v: &Json, k: &str) -> Option<bool> {
    v.get(k).map_or(Some(false), Json::as_bool)
}

fn metadata(doc: &mut Json, config: &Json, kind: &str) -> Option<()> {
    let workload = matches!(kind, "Deployment" | "StatefulSet" | "DaemonSet");
    if let Some(annotations) = config.get("commonAnnotations") {
        merge(object(doc, &["metadata", "annotations"])?, annotations)?;
        if workload {
            merge(
                object(doc, &["spec", "template", "metadata", "annotations"])?,
                annotations,
            )?
        }
    }
    if let Some(labels) = config.get("labels") {
        for label in labels.as_array()? {
            valid_fields(label, &["pairs", "includeSelectors", "includeTemplates"])?;
            let pairs = label.get("pairs")?;
            merge(object(doc, &["metadata", "labels"])?, pairs)?;
            let include = boolean(label, "includeSelectors")?;
            let templates = boolean(label, "includeTemplates")?;
            if workload && (include || templates) {
                merge(
                    object(doc, &["spec", "template", "metadata", "labels"])?,
                    pairs,
                )?;
            }
            if include {
                if workload {
                    merge(object(doc, &["spec", "selector", "matchLabels"])?, pairs)?;
                    selectors(object(doc, &["spec", "template", "spec"])?, pairs)?;
                } else if kind == "Service"
                    && doc.get("spec").and_then(|s| s.get("selector")).is_some()
                {
                    merge(object(doc, &["spec", "selector"])?, pairs)?;
                }
            }
        }
    }
    Some(())
}

pub(super) type Names = BTreeMap<(String, String), String>;

fn rename_ref(v: &mut Json, key: &str, kind: &str, names: &Names) -> Option<()> {
    if let Some((_, value)) = object_mut(v)?.iter_mut().find(|(k, _)| k == key) {
        let Json::Str(current) = value else {
            return None;
        };
        if let Some(new_name) = names.get(&(kind.into(), current.clone())) {
            current.clone_from(new_name);
        }
    }
    Some(())
}

fn references(v: &mut Json, names: &Names) -> Option<()> {
    match v {
        Json::Object(_) => {
            rename_ref(v, "serviceAccountName", "ServiceAccount", names)?;

            for (k, value) in object_mut(v)? {
                match k.as_str() {
                    "imagePullSecrets" => {
                        let Json::Array(list) = value else {
                            return None;
                        };
                        for entry in list {
                            rename_ref(entry, "name", "Secret", names)?
                        }
                    }
                    "secretKeyRef" | "secretRef" => rename_ref(value, "name", "Secret", names)?,
                    "secret" => {
                        rename_ref(value, "name", "Secret", names)?;
                        rename_ref(value, "secretName", "Secret", names)?;
                    }
                    "configMapKeyRef" | "configMapRef" | "configMap" => {
                        rename_ref(value, "name", "ConfigMap", names)?
                    }
                    "persistentVolumeClaim" => {
                        rename_ref(value, "claimName", "PersistentVolumeClaim", names)?
                    }
                    "labels" | "annotations" => {}
                    _ => references(value, names)?,
                }
            }
        }
        Json::Array(items) => {
            for item in items {
                references(item, names)?
            }
        }
        _ => {}
    }
    Some(())
}

pub(super) fn apply(config: &Json, docs: &mut [Json]) -> Option<()> {
    if ![
        "namePrefix",
        "nameSuffix",
        "replicas",
        "labels",
        "commonAnnotations",
    ]
    .iter()
    .any(|k| config.get(k).is_some())
    {
        return Some(());
    }
    let prefix = config.get("namePrefix").map_or(Some(""), Json::as_str)?;
    let suffix = config.get("nameSuffix").map_or(Some(""), Json::as_str)?;
    if !prefix
        .bytes()
        .chain(suffix.bytes())
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    let rename = !prefix.is_empty() || !suffix.is_empty();
    let mut replicas = BTreeMap::new();
    if let Some(r) = config.get("replicas") {
        for item in r.as_array()? {
            valid_fields(item, &["name", "count"])?;
            let Json::Int(count) = item.get("count")? else {
                return None;
            };
            if *count < 0 || replicas.insert(item.get_str("name")?, *count).is_some() {
                return None;
            }
        }
    }
    let mut names = Names::new();
    let mut namespace = None;
    for doc in docs.iter_mut() {
        let (_, kind, ns, name) = identity(doc)?;
        if rename && namespace.replace(ns.clone()).is_some_and(|prev| prev != ns) {
            return None;
        }
        if !matches!(
            kind.as_str(),
            "Deployment"
                | "StatefulSet"
                | "DaemonSet"
                | "Pod"
                | "Service"
                | "ConfigMap"
                | "ServiceAccount"
                | "Secret"
                | "PersistentVolumeClaim"
        ) {
            return None;
        }
        if matches!(kind.as_str(), "Deployment" | "StatefulSet") {
            if let Some(count) = replicas.remove(name.as_str()) {
                set(object(doc, &["spec"])?, "replicas", Json::Int(count))?;
            }
        }
        metadata(doc, config, &kind)?;
        if rename {
            let next = format!("{prefix}{name}{suffix}");
            if next.len() > 253 {
                return None;
            }
            if names.insert((kind, name), next.clone()).is_some() {
                return None;
            }
            set(object(doc, &["metadata"])?, "name", Json::Str(next))?;
        }
    }
    if !replicas.is_empty() {
        return None;
    }
    if rename {
        resolve(docs, &names)?;
    }
    Some(())
}

pub(super) fn resolve(docs: &mut [Json], names: &Names) -> Option<()> {
    for doc in docs {
        let kind = doc.get_str("kind")?;
        if kind == "ServiceAccount" {
            // Kustomize updates imagePullSecrets here but leaves the
            // independently managed token list in "secrets" untouched.
            references(doc, names)?;
        } else if matches!(kind, "Deployment" | "StatefulSet" | "DaemonSet" | "Pod") {
            if kind == "StatefulSet" {
                rename_ref(object(doc, &["spec"])?, "serviceName", "Service", names)?
            }
            references(object(doc, &["spec"])?, names)?;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(s: &str) -> Json {
        Json::parse(s).unwrap()
    }

    #[test]
    fn overlay_rejects_unverified_fields_and_ambiguous_names() {
        let doc = obj(r#"{"apiVersion":"apps/v1","kind":"Deployment","metadata":{"name":"demo"}}"#);
        for invalid in [
            r#"{"namePrefix":"bad."}"#,
            r#"{"nameSuffix":10}"#,
            r#"{"labels":[{"pairs":{"a":1}}]}"#,
            r#"{"labels":[{"pairs":{"":"bad"}}]}"#,
            r#"{"labels":[{"pairs":{},"custom":true}]}"#,
            r#"{"labels":[{"pairs":{},"includeTemplates":"true"}]}"#,
            r#"{"commonAnnotations":{"owner":false}}"#,
            r#"{"replicas":[{"name":"demo","count":"0"}]}"#,
            r#"{"replicas":[{"name":"demo","count":-1}]}"#,
            r#"{"replicas":[{"name":"absent","count":5}]}"#,
            r#"{"replicas":[{"name":"demo","count":1},{"name":"demo","count":2}]}"#,
        ] {
            assert!(
                apply(&obj(invalid), &mut [doc.clone()]).is_none(),
                "{invalid}"
            );
        }
        let prefix = obj(r#"{"namePrefix":"stage-"}"#);
        assert!(apply(&prefix, &mut [doc.clone(), doc.clone()]).is_none());
        for bad in [
            r#"{"apiVersion":"v1","kind":"Secret","metadata":{"namespace":"other","name":"demo"}}"#,
            r#"{"apiVersion":"v1","kind":"Namespace","metadata":{"name":"demo"}}"#,
            r#"{"apiVersion":"v1","kind":"Pod","metadata":{"name":"p"},"spec":{"imagePullSecrets":true}}"#,
            r#"{"apiVersion":"v1","kind":"Pod","metadata":{"name":"p"},"spec":{"serviceAccountName":3}}"#,
        ] {
            assert!(
                apply(&prefix, &mut [doc.clone(), obj(bad)]).is_none(),
                "{bad}"
            );
        }
    }

    #[test]
    fn references_match_kind_and_only_local_objects() {
        let prefix = obj(r#"{"namePrefix":"prod-"}"#);
        let mut docs = [
            obj(r#"{"apiVersion":"v1","kind":"Secret","metadata":{"name":"private"}}"#),
            obj(
                r#"{"apiVersion":"v1","kind":"ServiceAccount","metadata":{"name":"sa"},"imagePullSecrets":[{"name":"private"}],"secrets":[{"name":"private"}]}"#,
            ),
            obj(r#"{"apiVersion":"v1","kind":"PersistentVolumeClaim","metadata":{"name":"vol"}}"#),
            obj(
                r#"{"apiVersion":"v1","kind":"Pod","metadata":{"name":"app"},"spec":{
                "volumes":[{"persistentVolumeClaim":{"claimName":"vol"}},{"projected":{"sources":[{"secret":{"name":"private"}},{"configMap":{"name":"private"}}]}}],
                "serviceAccountName":"sa","imagePullSecrets":[{"name":"external"}],
                "containers":[{"env":[{"valueFrom":{"secretKeyRef":{"name":"private"}}}]}]
            }}"#,
            ),
        ];
        apply(&prefix, &mut docs).unwrap();
        let sa = docs[1].to_json_string();
        assert!(sa.contains(r#""imagePullSecrets":[{"name":"prod-private"}]"#));
        assert!(sa.contains(r#""secrets":[{"name":"private"}]"#));
        let spec = docs[3].get("spec").unwrap();
        assert_eq!(spec.get_str("serviceAccountName"), Some("prod-sa"));
        let text = spec.to_json_string();
        assert!(text.contains(r#""claimName":"prod-vol""#));
        assert!(text.contains(r#""configMap":{"name":"private"}"#));
        assert!(text.contains(r#""name":"external""#));
        assert_eq!(text.matches("prod-private").count(), 2);
    }
}

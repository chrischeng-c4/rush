//! One-shot wait and descriptions whose related collections are known
//! to be empty. Rich events and quota displays remain with kubectl.
use super::{daemon, inspect, Json, Resource};
use crate::google::http::{self, Api, Error, Response};
use std::fmt::Write;

fn condition(value: &Json, predicate: &str) -> Option<bool> {
    if !inspect::condition(predicate) {
        return None;
    }
    let Some(status) = value.get("status") else {
        return Some(false);
    };
    if let Some(path) = predicate.strip_prefix("jsonpath={.status.") {
        let (field, wanted) = path.split_once("}=")?;
        return Some(match status.get(field) {
            Some(Json::Str(actual)) => actual == wanted,
            Some(Json::Int(n)) => n.to_string() == wanted,
            Some(_) => return None,
            None => false,
        });
    }
    let text = predicate.strip_prefix("condition=")?;
    let (key, desired) = text.split_once('=').unwrap_or((text, "True"));
    let Some(items) = status.get("conditions") else {
        return Some(false);
    };
    for item in items.as_array()? {
        if !key.eq_ignore_ascii_case(item.get_str("type")?) {
            continue;
        }
        let generation = value.get("metadata")?.get_i64("generation");
        let observed = item
            .get_i64("observedGeneration")
            .or_else(|| status.get_i64("observedGeneration"));
        if let (Some(target), Some(seen)) = (generation, observed) {
            if seen < target {
                return Some(false);
            }
        }
        return Some(desired.eq_ignore_ascii_case(item.get_str("status")?));
    }
    Some(false)
}

fn wait(req: &Json, res: &Resource, doc: &Json, name: &str) -> Option<Json> {
    if !condition(doc, req.get_str("condition")?)? {
        return Some(http::result(
            1,
            String::new(),
            format!("error: condition not met for {}/{name}\n", res.plural),
        ));
    }
    let mut kind = res.kind.to_ascii_lowercase();
    if let Some(group) = res.group() {
        kind.push('.');
        kind += group;
    }
    let body = match req.get_str("output") {
        Some("json") => daemon::pretty(doc.clone()),
        Some("name") => format!("{kind}/{name}\n"),
        None => format!("{kind}/{name} condition met\n"),
        _ => return None,
    };
    Some(http::result(0, body, String::new()))
}

fn pairs<'a>(doc: &'a Json, key: &str) -> Option<Vec<(&'a str, &'a str)>> {
    let mut pairs = Vec::new();
    if let Some(map) = doc.get(key) {
        for (k, v) in map.as_object()? {
            if k.is_empty() || k.chars().any(char::is_control) {
                return None;
            }
            pairs.push((k.as_str(), v.as_str()?));
        }
        pairs.sort_unstable();
    }
    Some(pairs)
}
fn header(meta: &Json, ns: Option<&str>) -> Option<String> {
    let mut out = format!("Name:         {}\n", meta.get_str("name")?);
    if let Some(namespace) = ns {
        let _ = writeln!(out, "Namespace:    {namespace}");
    }
    for (key, title, sep) in [
        ("labels", "Labels:       ", "="),
        ("annotations", "Annotations:  ", ": "),
    ] {
        out += title;
        let entries = pairs(meta, key)?;
        if entries.is_empty() {
            out += "<none>\n";
        }
        for (i, (k, val)) in entries.into_iter().enumerate() {
            if val.chars().any(char::is_control)
                || val.len() + k.len() > 100
                || k == "kubectl.kubernetes.io/last-applied-configuration"
            {
                return None;
            }
            if i > 0 {
                out += "              ";
            }
            let _ = writeln!(out, "{k}{sep}{val}");
        }
    }
    Some(out)
}

fn config_data(doc: &Json, out: &mut String) -> Option<()> {
    *out += "\nData\n====\n";
    for (key, v) in pairs(doc, "data")? {
        if v.chars().any(|c| c.is_control() && c != '\n') {
            return None;
        }
        let _ = writeln!(out, "{key}:\n----\n{v}\n");
    }
    *out += "\nBinaryData\n====\n";
    for (key, raw) in pairs(doc, "binaryData")? {
        let size = crate::tools::base64_decode(raw.as_bytes())?.len();
        let _ = writeln!(out, "{key}: {size} bytes");
    }
    out.push('\n');
    Some(())
}

fn empty_list(doc: &Json) -> bool {
    doc.get("items")
        .and_then(Json::as_array)
        .is_some_and(|a| a.is_empty())
        && super::complete_list(doc)
}

pub(super) fn request(
    api: &mut Api<'_>,
    req: &Json,
    res: &Resource,
    server: &str,
    doc: &Json,
) -> Response<Json> {
    let meta = doc.get("metadata").ok_or_else(Error::invalid)?;
    let name = req.get_str("name").ok_or_else(Error::invalid)?;
    let ns = req.get_str("namespace");
    if meta.get_str("name") != Some(name) || meta.get_str("namespace") != ns {
        return Err(Error::invalid());
    }
    if req.get_str("format") == Some("wait") {
        return wait(req, res, doc, name).ok_or_else(Error::invalid);
    }
    let mut out = header(meta, ns).ok_or_else(Error::invalid)?;
    match (res.kind, ns) {
        ("Namespace", None) => {
            for related in ["resourcequotas", "limitranges"] {
                let data = api.get(&format!(
                    "{server}/api/v1/namespaces/{name}/{related}?limit=500"
                ))?;
                if !empty_list(&data) {
                    return Err(Error::invalid());
                }
            }
            let phase = doc
                .get("status")
                .and_then(|s| s.get_str("phase"))
                .filter(|p| *p == "Active")
                .ok_or_else(Error::invalid)?;
            let _ = writeln!(
                out,
                "Status:       {phase}\n\nNo resource quota.\n\nNo LimitRange resource."
            );
        }
        ("ConfigMap", Some(ns)) => {
            config_data(doc, &mut out).ok_or_else(Error::invalid)?;
            if req.get_bool("hide_events") != Some(true) {
                let mut selector = format!(
                    "involvedObject.name={name},involvedObject.namespace={ns},involvedObject.kind=ConfigMap"
                );
                if let Some(uid) = meta.get_str("uid").filter(|v| !v.is_empty()) {
                    if !uid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                        return Err(Error::invalid());
                    }
                    selector += ",involvedObject.uid=";
                    selector += uid;
                }
                let url = format!(
                    "{server}/api/v1/namespaces/{ns}/events?fieldSelector={}&limit=500",
                    http::encode(&selector)
                );
                if !empty_list(&api.get(&url)?) {
                    return Err(Error::invalid());
                }
                out += "Events:  <none>\n";
            }
        }
        _ => return Err(Error::invalid()),
    }
    Ok(http::result(0, out, String::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_checks_observed_generation_and_typed_status_fields() {
        let raw = r#"{"metadata":{"generation":2},"status":{"replicas":3,"phase":"Running","observedGeneration":1,"conditions":[{"type":"Ready","status":"True","observedGeneration":2}]}}"#;
        let value = Json::parse(raw).unwrap();
        assert_eq!(condition(&value, "condition=ready"), Some(true));
        assert_eq!(condition(&value, "condition=Available"), Some(false));
        assert_eq!(condition(&value, "condition=Ready=False"), Some(false));
        assert_eq!(
            condition(&value, "jsonpath={.status.replicas}=3"),
            Some(true)
        );
        assert_eq!(
            condition(&value, "jsonpath={.status.phase}=running"),
            Some(false)
        );
        assert_eq!(
            condition(&value, "jsonpath={.status.absent}=1"),
            Some(false)
        );
        assert_eq!(condition(&value, "jsonpath={.status.conditions}=1"), None);
        assert_eq!(condition(&value, "delete"), None);
        let stale = Json::parse(&raw.replace(r#","observedGeneration":2"#, "")).unwrap();
        assert_eq!(condition(&stale, "condition=Ready"), Some(false));
        let req = Json::parse(r#"{"condition":"condition=Ready"}"#).unwrap();
        let deployment = super::super::resource("deploy").unwrap();
        assert_eq!(
            wait(&req, deployment, &value, "demo")
                .unwrap()
                .get_str("stdout"),
            Some("deployment.apps/demo condition met\n")
        );
        let bad = Json::parse(r#"{"condition":"condition=Ready","output":"yaml"}"#).unwrap();
        assert!(wait(&bad, deployment, &value, "demo").is_none());
    }

    #[test]
    fn unknown_descriptions_and_incomplete_lists_defer() {
        for bad in [
            r#"{"items":[{}]}"#,
            r#"{"items":[],"metadata":{"continue":"more"}}"#,
            r#"{"items":[],"metadata":{"continue":false}}"#,
            r#"{"items":[],"metadata":[]}"#,
        ] {
            assert!(!empty_list(&Json::parse(bad).unwrap()));
        }
        assert!(empty_list(
            &Json::parse(r#"{"items":[],"metadata":{"continue":""}}"#).unwrap()
        ));
        for invalid in [
            r#"{"name":"cm","labels":{"key":"line\nbreak"}}"#,
            r#"{"name":"cm","annotations":{"kubectl.kubernetes.io/last-applied-configuration":"json"}}"#,
            r#"{"name":"cm","annotations":{"":"value"}}"#,
            r#"{"name":"cm","annotations":{"a":42}}"#,
        ] {
            assert!(header(&Json::parse(invalid).unwrap(), Some("team")).is_none());
        }
        for bad in [
            r#"{"data":{"key":"\u0000"}}"#,
            r#"{"binaryData":{"key":"!"}}"#,
        ] {
            assert!(config_data(&Json::parse(bad).unwrap(), &mut String::new()).is_none());
        }
    }
}

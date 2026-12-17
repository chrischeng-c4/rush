//! Discovery output and cluster service URLs. Group/version pairs are
//! reconstructed from validated DNS names. Discovery cannot change the origin.
use super::{dns, table, Json};
use crate::google::http::{self, Api, Error, Response};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;

fn items<'a>(v: &'a Json, key: &str) -> Option<&'a [Json]> {
    v.get(key).map_or(Some(&[][..]), Json::as_array)
}

fn words(v: &Json, key: &str) -> Option<String> {
    let mut out = Vec::new();
    for item in items(v, key)? {
        let name = item.as_str()?;
        if !dns(name) {
            return None;
        }
        out.push(name);
    }
    Some(out.join(","))
}

fn selected(list: &str, requested: Option<&str>) -> bool {
    requested.is_none_or(|s| {
        s.split(',')
            .all(|wanted| list.split(',').any(|v| v == wanted))
    })
}

#[derive(Debug)]
struct Entry {
    group: String,
    version: String,
    name: String,
    kind: String,
    short: String,
    namespaced: bool,
    verbs: String,
    categories: String,
}

fn collect(group: &str, version: &str, doc: &Json) -> Option<Vec<Entry>> {
    if doc.get_str("groupVersion") != Some(version) {
        return None;
    }
    let mut result = Vec::new();
    for item in doc.get("resources")?.as_array()? {
        let name = item.get_str("name")?;
        if name.contains('/') || matches!(item.get("verbs"), None | Some(Json::Null)) {
            continue;
        }
        let verbs = words(item, "verbs")?;
        if verbs.is_empty() {
            continue;
        }
        let kind = item.get_str("kind")?;
        if !dns(name) || kind.is_empty() || !kind.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        result.push(Entry {
            group: group.to_owned(),
            version: version.to_owned(),
            name: name.into(),
            kind: kind.into(),
            short: words(item, "shortNames")?,
            namespaced: item.get_bool("namespaced")?,
            verbs,
            categories: words(item, "categories")?,
        });
    }
    Some(result)
}

fn render(req: &Json, mut entries: Vec<Entry>) -> Option<String> {
    entries.retain(|e| {
        req.get_str("group").is_none_or(|g| g == e.group)
            && req.get_bool("namespaced").is_none_or(|b| b == e.namespaced)
            && selected(&e.verbs, req.get_str("verbs"))
            && selected(&e.categories, req.get_str("categories"))
    });
    match req.get_str("sort") {
        None => entries.sort_by(|a, b| (&a.group, &a.name).cmp(&(&b.group, &b.name))),
        Some("kind") => entries.sort_by(|a, b| a.kind.cmp(&b.kind)),
        Some("name") => entries.sort_by(|a, b| a.name.cmp(&b.name)),
        _ => return None,
    }
    let wide = match req.get_str("output") {
        Some("name") => {
            let mut out = String::new();
            for e in entries {
                out += &e.name;
                if !e.group.is_empty() {
                    out.push('.');
                    out += &e.group;
                }
                out.push('\n');
            }
            return Some(out);
        }
        None => false,
        Some("wide") => true,
        _ => return None,
    };
    let mut rows = Vec::new();
    if req.get_bool("no_headers") != Some(true) {
        let cols = [
            "NAME",
            "SHORTNAMES",
            "APIVERSION",
            "NAMESPACED",
            "KIND",
            "VERBS",
            "CATEGORIES",
        ];
        rows.push(
            cols[..if wide { 7 } else { 5 }]
                .iter()
                .map(|v| v.to_string())
                .collect(),
        );
    }
    for e in entries {
        let mut cols = vec![e.name, e.short, e.version, e.namespaced.to_string(), e.kind];
        if wide {
            cols.extend([e.verbs, e.categories]);
        }
        rows.push(cols);
    }
    table::layout(rows, false)
}

fn versions(group: &Json) -> Option<(&str, &str, Vec<&str>)> {
    let name = group.get_str("name").filter(|n| dns(n))?;
    let preferred = group.get("preferredVersion")?.get_str("groupVersion")?;
    let mut result = Vec::new();
    for item in group.get("versions")?.as_array()? {
        let short = item.get_str("version")?;
        let full = item.get_str("groupVersion")?;
        if !dns(short)
            || short.contains('.')
            || full != format!("{name}/{short}")
            || result.contains(&full)
        {
            return None;
        }
        result.push(full);
        if result.len() > 16 {
            return None;
        }
    }
    result
        .contains(&preferred)
        .then_some((name, preferred, result))
}

pub(super) fn resources(api: &mut Api<'_>, server: &str, req: &Json) -> Response<Json> {
    let core = api.get(&format!("{server}/api"))?;
    let groups = api.get(&format!("{server}/apis"))?;
    if !matches!(core.get("versions").and_then(Json::as_array),Some([Json::Str(v)]) if v=="v1") {
        return Err(Error::invalid());
    }
    let mut rows =
        collect("", "v1", &api.get(&format!("{server}/api/v1"))?).ok_or_else(Error::invalid)?;
    let mut seen = HashSet::new();
    let mut remaining = 128usize;
    for group in groups
        .get("groups")
        .and_then(Json::as_array)
        .ok_or_else(Error::invalid)?
    {
        let (name, preferred, versions) = versions(group).ok_or_else(Error::invalid)?;
        if !seen.insert(name) {
            return Err(Error::invalid());
        }
        let mut by_name = BTreeMap::new();
        for version in versions {
            remaining = remaining.checked_sub(1).ok_or_else(Error::invalid)?;
            let response = api.get(&format!("{server}/apis/{version}"))?;
            for entry in collect(name, version, &response).ok_or_else(Error::invalid)? {
                if !by_name.contains_key(&entry.name) || version == preferred {
                    by_name.insert(entry.name.clone(), entry);
                }
            }
        }
        rows.extend(by_name.into_values());
    }
    let out = render(req, rows).ok_or_else(Error::invalid)?;
    Ok(http::result(0, out, String::new()))
}

fn service_url(server: &str, ns: &str, item: &Json) -> Option<String> {
    let meta = item.get("metadata")?;
    let name = meta.get_str("name").filter(|s| dns(s))?;
    if meta.get_str("namespace")? != ns
        || item
            .get("status")
            .and_then(|s| s.get("loadBalancer"))
            .and_then(|s| s.get("ingress"))
            .is_some()
    {
        return None;
    }
    let display = meta
        .get("labels")
        .and_then(|v| v.get_str("kubernetes.io/name"))
        .unwrap_or(name);
    if display.is_empty() || display.chars().any(char::is_control) {
        return None;
    }
    let mut target = name.to_string();
    if let Some(ports) = item.get("spec").and_then(|v| v.get("ports")) {
        let [port] = ports.as_array()? else {
            return None;
        };
        let label = port.get_str("name").unwrap_or_default();
        if !label.is_empty() && !dns(label) {
            return None;
        }
        if port.get_i64("port") == Some(443) || label == "https" {
            target = format!("https:{name}:{label}");
        } else if !label.is_empty() {
            target = format!("{name}:{label}");
        }
    }
    Some(format!(
        "{display} is running at {server}/api/v1/namespaces/{ns}/services/{target}/proxy"
    ))
}

pub(super) const FOOTER: &str =
    "\nTo further debug and diagnose cluster problems, use 'kubectl cluster-info dump'.\n";

pub(super) fn cluster(api: &mut Api<'_>, server: &str, ns: &str) -> Response<Json> {
    let query = "labelSelector=kubernetes.io%2Fcluster-service%3Dtrue";
    let data = api.get(&format!("{server}/api/v1/namespaces/{ns}/services?{query}"))?;
    if !super::complete_list(&data) {
        return Err(Error::invalid());
    }
    let mut out = format!("Kubernetes control plane is running at {server}\n");
    for item in data
        .get("items")
        .and_then(Json::as_array)
        .ok_or_else(Error::invalid)?
    {
        let line = service_url(server, ns, item).ok_or_else(Error::invalid)?;
        let _ = writeln!(out, "{line}");
        if out.len() > http::MAX_BYTES {
            return Err(Error::invalid());
        }
    }
    out += FOOTER;
    Ok(http::result(0, out, String::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_paths_must_belong_to_the_exact_group() {
        let raw = r#"{"name":"apps","versions":[{"version":"v1","groupVersion":"apps/v1"}],"preferredVersion":{"groupVersion":"apps/v1"}}"#;
        let group = Json::parse(raw).unwrap();
        assert_eq!(versions(&group), Some(("apps", "apps/v1", vec!["apps/v1"])));
        for invalid in [
            raw.replace("apps", "../apps"),
            raw.replace("apps/v1", "other/v1"),
            raw.replace("v1", ".."),
            raw.replace("v1", "v1.alpha"),
            raw.replacen("apps/v1", "apps/v2", 1),
            raw.replace("}],", r#"},{"version":"v1","groupVersion":"apps/v1"}],"#),
            raw.replace(
                r#""preferredVersion":{"groupVersion":"apps/v1"}"#,
                r#""preferredVersion":{"groupVersion":"apps/v3"}"#,
            ),
        ] {
            assert!(
                versions(&Json::parse(&invalid).unwrap()).is_none(),
                "{invalid}"
            );
        }
        let mut long = group;
        let all = (0..17)
            .map(|v| {
                Json::parse(&raw.replace("v1", &format!("v{v}")))
                    .unwrap()
                    .get("versions")
                    .unwrap()
                    .as_array()
                    .unwrap()[0]
                    .clone()
            })
            .collect();
        if let Json::Object(g) = &mut long {
            g.iter_mut().find(|(s, _)| s == "versions").unwrap().1 = Json::Array(all);
        }
        assert!(versions(&long).is_none());
    }

    #[test]
    fn skip_unusable_subresources_and_reject_inconsistent_metadata() {
        let raw = r#"{"groupVersion":"v1","resources":[{"name":"pods/log"},{"name":"none","verbs":null},{"name":"old","verbs":[]},{"name":"pods","verbs":["get","list"],"kind":"Pod","namespaced":true}]}"#;
        let doc = Json::parse(raw).unwrap();
        assert!(collect("", "v2", &doc).is_none());
        let rows = collect("", "v1", &doc).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "pods");
        assert!(render(&Json::parse(r#"{"sort":"invalid"}"#).unwrap(), rows).is_none());
        assert!(render(&Json::parse(r#"{"output":"invalid"}"#).unwrap(), Vec::new()).is_none());
        for bad in [
            raw.replace("Pod", "Bad Kind"),
            raw.replace("pods", ".."),
            raw.replace("list", "list bad"),
            raw.replace("true", "42"),
        ] {
            assert!(
                collect("", "v1", &Json::parse(&bad).unwrap()).is_none(),
                "{bad}"
            );
        }
    }

    #[test]
    fn proxy_urls_follow_kubectl_tls_port_rules() {
        let raw = r#"{"metadata":{"name":"web","namespace":"team"},"spec":{"ports":[{"name":"PORT","port":8443}]}}"#;
        let target = |s: &str| service_url("https://local", "team", &Json::parse(s).unwrap());
        for (label, port, name) in [
            ("https", 8443, "https:web:https"),
            ("https-admin", 8443, "web:https-admin"),
            ("http", 443, "https:web:http"),
            ("", 443, "https:web:"),
            ("", 8080, "web"),
        ] {
            let item = raw
                .replace("PORT", label)
                .replace("8443", &port.to_string());
            assert_eq!(
                target(&item),
                Some(format!(
                    "web is running at https://local/api/v1/namespaces/team/services/{name}/proxy"
                ))
            );
        }
        for bad in [
            raw.replace("PORT", "bad/name"),
            raw.replace("team", "other"),
            raw.replace(
                r#""spec""#,
                r#""status":{"loadBalancer":{"ingress":[{"hostname":"frontend"}]}},"spec""#,
            ),
            raw.replace("8443}]", "8443},{}]"),
            raw.replace(
                r#""namespace":"team""#,
                r#""namespace":"team","labels":{"kubernetes.io/name":"bad\nlabel"}"#,
            ),
        ] {
            assert!(target(&bad).is_none(), "{bad}");
        }
    }
}

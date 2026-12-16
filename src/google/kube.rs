//! Kubeconfig and read-only Kubernetes REST requests. The command examples
//! are adapted from faberline/core 39a463a (cli-std and e2e-support).
mod jsonpath;
#[cfg(target_os = "macos")]
mod table;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{field, local, read_text, yaml, Args, Env};
use super::{rpc, CliOutput};
use crate::ipc::Json;

enum Action<'a> {
    Current,
    Contexts {
        names: bool,
        headers: bool,
        filter: Option<&'a str>,
    },
    Get {
        resource: &'static Resource,
        name: Option<&'a str>,
        all: bool,
        selector: Option<&'a str>,
        format: &'a str,
        no_headers: bool,
    },
}

pub(super) struct Query<'a> {
    file: Option<&'a str>,
    context: Option<&'a str>,
    namespace: Option<&'a str>,
    action: Action<'a>,
}

impl Query<'_> {
    pub fn status(&self) -> &'static str {
        if matches!(self.action, Action::Get { .. }) {
            "daemon"
        } else {
            "in-process"
        }
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Resource {
    plural: &'static str,
    singular: &'static str,
    short: &'static str,
    kind: &'static str,
    api: &'static str,
}
const RESOURCES: &[Resource] = &[
    Resource {
        plural: "pods",
        singular: "pod",
        short: "po",
        kind: "Pod",
        api: "api/v1",
    },
    Resource {
        plural: "services",
        singular: "service",
        short: "svc",
        kind: "Service",
        api: "api/v1",
    },
    Resource {
        plural: "namespaces",
        singular: "namespace",
        short: "ns",
        kind: "Namespace",
        api: "api/v1",
    },
    Resource {
        plural: "deployments",
        singular: "deployment",
        short: "deploy",
        kind: "Deployment",
        api: "apis/apps/v1",
    },
];

fn resource(s: &str) -> Option<&'static Resource> {
    RESOURCES
        .iter()
        .find(|r| [r.plural, r.singular, r.short].contains(&s))
}

fn dns(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.split('.').all(|part| {
            !part.is_empty()
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

pub(super) fn parse(args: &[String]) -> Option<Query<'_>> {
    let mut a = Args::parse(
        args,
        &[
            "--kubeconfig",
            "--context",
            "--namespace",
            "-n",
            "--output",
            "-o",
            "--selector",
            "-l",
        ],
        &["--all-namespaces", "-A", "--no-headers"],
    )?;
    let file = a.take(&["--kubeconfig"]);
    let context = a.take(&["--context"]);
    let namespace = a.take(&["--namespace", "-n"]);
    let words = std::mem::take(&mut a.words);
    let action = match words.as_slice() {
        ["config", "current-context"] => Action::Current,
        ["config", "get-contexts", rest @ ..] if rest.len() <= 1 => {
            let names = match a.take(&["--output", "-o"]) {
                None => false,
                Some("name") => true,
                _ => return None,
            };
            Action::Contexts {
                names,
                headers: a.take(&["--no-headers"]).is_none(),
                filter: rest.first().copied(),
            }
        }
        ["get", what, rest @ ..] if rest.len() <= 1 => {
            let (kind, name) = match what.split_once('/') {
                Some((kind, id)) if rest.is_empty() => (kind, Some(id)),
                None => (*what, rest.first().copied()),
                _ => return None,
            };
            let res = resource(kind)?;
            let format = match a.take(&["-o", "--output"]) {
                None => "table",
                Some(f)
                    if matches!(f, "wide" | "name" | "json" | "yaml")
                        || jsonpath::parse(f).is_some() =>
                {
                    f
                }
                _ => return None,
            };
            let no_headers =
                matches!(format, "table" | "wide") && a.take(&["--no-headers"]).is_some();
            let all = a.take(&["--all-namespaces", "-A"]).is_some();
            let selector = a.take(&["-l", "--selector"]);
            if name.is_some_and(|s| !dns(s) || all || selector.is_some())
                || namespace.is_some_and(|s| !dns(s) || all)
            {
                return None;
            }
            Action::Get {
                resource: res,
                name,
                all,
                selector,
                format,
                no_headers,
            }
        }
        _ => return None,
    };
    a.done().then_some(Query {
        file,
        context,
        namespace,
        action,
    })
}

#[derive(Default)]
struct Config {
    current: String,
    contexts: BTreeMap<String, Json>,
    users: BTreeMap<String, Json>,
    clusters: BTreeMap<String, Json>,
}

impl Config {
    fn load(file: Option<&str>, env: &Env<'_>) -> Option<Self> {
        let paths = if let Some(p) = file {
            vec![PathBuf::from(p)]
        } else if let Some(paths) = env.nonempty("KUBECONFIG") {
            std::env::split_paths(paths).collect()
        } else {
            vec![Path::new(env.nonempty("HOME")?).join(".kube/config")]
        };
        if paths.len() > 32 {
            return None;
        }
        let mut out = Self::default();
        let mut remaining = 8 * 1024 * 1024;
        for path in paths {
            if file.is_none() && !path.try_exists().ok()? {
                continue;
            }
            let text = read_text(&path, remaining)?;
            remaining -= text.len() as u64;
            if text.trim().is_empty() {
                continue;
            }
            let doc = yaml::single(&text)?;
            if doc.get_str("apiVersion") != Some("v1") || doc.get_str("kind") != Some("Config") {
                return None;
            }
            if out.current.is_empty() {
                out.current = doc
                    .get_str("current-context")
                    .unwrap_or_default()
                    .to_string();
            }
            for (key, child, dest) in [
                ("contexts", "context", &mut out.contexts),
                ("clusters", "cluster", &mut out.clusters),
                ("users", "user", &mut out.users),
            ] {
                let Some(items) = doc.get(key).filter(|v| **v != Json::Null) else {
                    continue;
                };
                let mut seen = std::collections::HashSet::new();
                for item in items.as_array()? {
                    let name = item.get_str("name")?;
                    if !seen.insert(name) || name.chars().any(char::is_control) {
                        return None;
                    }
                    let obj = item.get(child)?;
                    obj.as_object()?;
                    if child == "context"
                        && ["user", "namespace", "cluster"].iter().any(|k| {
                            obj.get(k).is_some_and(|v| {
                                v.as_str().is_none_or(|s| s.chars().any(char::is_control))
                            })
                        })
                    {
                        return None;
                    }
                    dest.entry(name.into()).or_insert_with(|| obj.clone());
                }
            }
        }
        Some(out)
    }

    fn table(&self, names: bool, headers: bool, filter: Option<&str>) -> CliOutput {
        let mut rows = Vec::new();
        if headers && !names {
            rows.push(["CURRENT", "NAME", "CLUSTER", "AUTHINFO", "NAMESPACE"])
        }
        let mut out = String::new();
        for (name, c) in &self.contexts {
            if filter.is_some_and(|s| s != name) {
                continue;
            }
            if names {
                out.push_str(name);
                out.push('\n');
                continue;
            }
            let get = |k| c.get_str(k).unwrap_or_default();
            rows.push([
                if name == &self.current { "*" } else { "" },
                name,
                get("cluster"),
                get("user"),
                get("namespace"),
            ]);
        }
        let mut widths = [6; 4];
        for row in &rows {
            for (w, v) in widths.iter_mut().zip(row) {
                *w = (*w).max(v.chars().count() + 3);
            }
        }
        for row in rows {
            for (w, v) in widths.iter().zip(row) {
                out.push_str(v);
                out.push_str(&" ".repeat(w - v.chars().count()));
            }
            out.push_str(row[4]);
            out.push('\n');
        }
        if let Some(missing) = filter.filter(|k| !self.contexts.contains_key(*k)) {
            return local(1, out, format!("error: context {missing} not found\n"));
        }
        local(0, out, String::new())
    }
}

fn valid_ca(pem: &str) -> bool {
    pem.len() <= 128 * 1024
        && pem.trim().starts_with("-----BEGIN CERTIFICATE-----")
        && pem.trim().ends_with("-----END CERTIFICATE-----")
        && !pem.contains("PRIVATE KEY")
        && !pem.contains('\0')
}

fn valid_server(url: &str) -> bool {
    // No plaintext remote server, embedded credentials, path, or query.
    if let Some(s) = url.strip_prefix("http://") {
        return s
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|a| a.ip().is_loopback());
    }
    let Some(host) = url.strip_prefix("https://") else {
        return false;
    };
    if host.parse::<std::net::SocketAddr>().is_ok() {
        return true;
    }
    match host.split_once(':') {
        None => dns(host),
        Some((s, p)) => dns(s) && p.parse::<u16>().is_ok(),
    }
}

pub(super) fn run(query: Query<'_>, env: &Env<'_>) -> Option<CliOutput> {
    let cfg = Config::load(query.file, env)?;
    match query.action {
        Action::Current if cfg.current.is_empty() => Some(local(
            1,
            String::new(),
            "error: current-context is not set\n".into(),
        )),
        Action::Current => Some(local(0, format!("{}\n", cfg.current), String::new())),
        Action::Contexts {
            names,
            headers,
            filter,
        } => Some(cfg.table(names, headers, filter)),
        Action::Get {
            resource,
            name,
            all,
            selector,
            format,
            no_headers,
        } => {
            if crate::sys::isatty(1) {
                return None;
            }
            let context = cfg.contexts.get(query.context.unwrap_or(&cfg.current))?;
            let cluster = cfg.clusters.get(context.get_str("cluster")?)?;
            if cluster
                .as_object()?
                .iter()
                .any(|(k, _)| !matches!(k.as_str(), "server" | "certificate-authority-data"))
            {
                return None;
            }
            let server = cluster.get_str("server")?.trim_end_matches('/');
            if !valid_server(server) {
                return None;
            }
            let mut fields = Vec::new();
            field(&mut fields, "op", "kubectl_read");
            field(&mut fields, "server", server);
            field(&mut fields, "resource", resource.plural);
            if let Some(data) = cluster.get("certificate-authority-data") {
                let pem =
                    String::from_utf8(crate::tools::base64_decode(data.as_str()?.as_bytes())?)
                        .ok()?;
                if !server.starts_with("https://") || !valid_ca(&pem) {
                    return None;
                }
                field(&mut fields, "ca", &pem);
            }
            if !all && resource.plural != "namespaces" {
                let ns = query
                    .namespace
                    .or_else(|| context.get_str("namespace").filter(|s| !s.is_empty()))
                    .unwrap_or("default");
                if !dns(ns) {
                    return None;
                }
                field(&mut fields, "namespace", ns);
            }
            if let Some(n) = name {
                field(&mut fields, "name", n);
            }
            if let Some(expr) = selector {
                field(&mut fields, "selector", expr);
            }
            field(&mut fields, "format", format);
            if no_headers {
                fields.push(("no_headers".into(), Json::Bool(true)))
            }
            if let Some(user) = context.get_str("user").filter(|u| !u.is_empty()) {
                let auth = cfg.users.get(user)?;
                let entries = auth.as_object()?;
                if entries.is_empty() {
                    return rpc(fields);
                }
                if entries.len() != 1 || !server.starts_with("https://") {
                    return None;
                }
                if let Some(token) = auth.get_str("token").filter(|t| !t.is_empty()) {
                    field(&mut fields, "token", token);
                } else {
                    #[cfg(not(target_os = "macos"))]
                    return None;
                    #[cfg(target_os = "macos")]
                    {
                        let dir = crate::ipc::daemon_dir(None);
                        if !dir.join("rpc.sock").exists() && !dir.join("rpc.fifo").exists() {
                            return None;
                        }
                        let token = super::credentials::gke(auth.get("exec")?, cluster, env)?;
                        field(&mut fields, "token", &token);
                        let mut result = rpc(fields)?;
                        result.route = "rush_daemon_auth";
                        return Some(result);
                    }
                }
            }
            rpc(fields)
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) use daemon::request;

#[cfg(target_os = "macos")]
mod daemon {
    use super::*;
    use crate::curl_ffi::CurlClient;
    use crate::google::http::{self, encode, Api, Error, Response};

    fn prepare(mut item: Json, res: &Resource, keep_managed: bool) -> Response<Json> {
        let Json::Object(ref mut fields) = item else {
            return Err(Error::invalid());
        };
        let version = res
            .api
            .strip_prefix("api/")
            .or_else(|| res.api.strip_prefix("apis/"))
            .unwrap();
        for (k, v) in [("kind", res.kind), ("apiVersion", version)] {
            if !fields.iter().any(|(key, _)| key == k) {
                field(fields, k, v);
            }
        }
        if let Some((_, Json::Object(m))) = fields.iter_mut().find(|(key, _)| key == "metadata") {
            m.retain(|(k, _)| {
                (keep_managed || k != "managedFields")
                    && !(res.kind == "Namespace" && k == "namespace")
            });
        }
        Ok(item)
    }

    fn read(api: &mut Api<'_>, req: &Json, res: &Resource, server: &str) -> Response<Json> {
        // Only accept the namespaced/group mapping and verbs advertised by
        // this cluster. No cached discovery across servers or identities.
        let mut url = format!("{server}/{}", res.api);
        let discovery = api.get(&url)?;
        let expected = if res.api == "api/v1" { "v1" } else { "apps/v1" };
        let verb = if req.get_str("name").is_some() {
            "get"
        } else {
            "list"
        };
        if discovery.get_str("groupVersion") != Some(expected)
            || !discovery
                .get("resources")
                .and_then(Json::as_array)
                .is_some_and(|resources| {
                    resources.iter().any(|r| {
                        r.get_str("name") == Some(res.plural)
                            && r.get_str("kind") == Some(res.kind)
                            && r.get_bool("namespaced") == Some(res.kind != "Namespace")
                            && r.get("verbs")
                                .and_then(Json::as_array)
                                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(verb)))
                    })
                })
        {
            return Err(Error::invalid());
        }
        if let Some(ns) = req.get_str("namespace") {
            url += &format!("/namespaces/{ns}");
        }
        url.push('/');
        url += res.plural;
        let table = matches!(req.get_str("format"), Some("table" | "wide"));
        let keep_managed = req
            .get_str("format")
            .is_some_and(|s| s.starts_with("jsonpath"));
        if let Some(name) = req.get_str("name") {
            if table {
                return table::request(api, &format!("{url}/{name}"), "", true);
            }
            return prepare(api.get(&format!("{url}/{name}"))?, res, keep_managed);
        }
        let mut out = Vec::new();
        let selector = req
            .get_str("selector")
            .map(|s| format!("labelSelector={}&", encode(s)))
            .unwrap_or_default();
        if table {
            return table::request(api, &url, &selector, false);
        }
        let mut cursor = String::new();
        loop {
            let page = api.get(&format!("{url}?{cursor}{selector}limit=500"))?;
            for item in page
                .get("items")
                .and_then(Json::as_array)
                .ok_or_else(Error::invalid)?
            {
                out.push(prepare(item.clone(), res, keep_managed)?);
            }
            let Some(next) = page
                .get("metadata")
                .and_then(|v| v.get_str("continue"))
                .filter(|s| !s.is_empty())
            else {
                break;
            };
            api.remember(next)?;
            cursor = format!("continue={}&", encode(next));
        }
        let mut list =
            Json::parse(r#"{"apiVersion":"v1","kind":"List","metadata":{"resourceVersion":""}}"#)
                .unwrap();
        if let Json::Object(ref mut fields) = list {
            fields.push(("items".into(), Json::Array(out)))
        }
        Ok(list)
    }

    pub(in crate::google) fn request(req: &Json, client: &mut CurlClient) -> Option<Json> {
        let res = resource(req.get_str("resource")?)?;
        let format = req.get_str("format").unwrap_or("json");
        if !matches!(format, "name" | "json" | "yaml" | "table" | "wide")
            && jsonpath::parse(format).is_none()
        {
            return None;
        }
        if req
            .get_str("namespace")
            .is_some_and(|n| !dns(n) || res.kind == "Namespace")
            || req.get_str("name").is_some_and(|n| !dns(n))
        {
            return None;
        }
        let server = req.get_str("server").filter(|s| valid_server(s))?;
        let mut headers = vec!["Accept: application/json".into()];
        if let Some(token) = req.get_str("token") {
            if !server.starts_with("https://") {
                return None;
            }
            headers.push(format!("Authorization: Bearer {token}"));
        }
        let ca = req.get_str("ca");
        if ca.is_some_and(|pem| !valid_ca(pem) || !server.starts_with("https://")) {
            return None;
        }
        // Never pool TLS connections across user-selected trust roots.
        let mut isolated;
        let scoped_client = if ca.is_some() {
            isolated = CurlClient::new().ok()?;
            &mut isolated
        } else {
            client
        };
        let mut api = Api::new(scoped_client, headers).with_ca(ca);
        let value = match read(&mut api, req, res, server) {
            Ok(v) => v,
            Err(e) if e.status == 0 && e.body == Json::Null => return None,
            Err(e) => {
                let msg = e.message();
                let reason = e.body.get_str("reason").unwrap_or("Unknown");
                return Some(http::result(
                    1,
                    String::new(),
                    format!("Error from server ({reason}): {msg}\n"),
                ));
            }
        };
        let mut out = String::new();
        if matches!(format, "table" | "wide") {
            return table::render(&value, req);
        }
        if format == "yaml" {
            if !yaml::printable(&value) {
                return None;
            }
            yaml::render(&value, &mut out)?;
        } else if format == "name" {
            let group = if res.api == "apis/apps/v1" {
                ".apps"
            } else {
                ""
            };
            for item in value
                .get("items")
                .and_then(Json::as_array)
                .unwrap_or(std::slice::from_ref(&value))
            {
                let name = item.get("metadata")?.get_str("name")?;
                out += &format!("{}{group}/{name}\n", res.singular);
            }
        } else if format == "json" {
            out = pretty(value);
        } else {
            out = jsonpath::parse(format)?.render(&value)?;
        }
        Some(http::result(0, out, String::new()))
    }

    pub(super) fn pretty(value: Json) -> String {
        let mut out = String::new();
        // kubectl uses Go encoding/json with four spaces and HTML escaping.
        for line in http::pretty(value).lines() {
            out.push_str(&line[..line.len() - line.trim_start().len()]);
            out.push_str(line);
            out.push('\n');
        }
        out = out
            .replace('&', "\\u0026")
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_trusted_tls_origin_or_anonymous_loopback() {
        for good in [
            "https://api.cluster.example",
            "https://10.23.0.1:443",
            "https://[::1]:443",
            "http://127.0.0.1:8123",
        ] {
            assert!(valid_server(good), "{good}");
        }
        for bad in [
            "http://10.23.0.1:80",
            "http://localhost.example:1",
            "https://user@host",
            "https://host/path",
            "file:///tmp",
            "https://host:99999",
            "https://host?query",
            "https://host#frag",
            "https://.host",
            "https://-a",
            "https://host\n",
            "https://host:443@elsewhere",
        ] {
            assert!(!valid_server(bad), "{bad}");
        }
        assert!(valid_ca(
            "-----BEGIN CERTIFICATE-----\nZmFrZQ==\n-----END CERTIFICATE-----\n"
        ));
        for bad in [
            "not pem",
            "-----BEGIN CERTIFICATE-----\n-----BEGIN PRIVATE KEY-----\n-----END CERTIFICATE-----",
            "-----BEGIN CERTIFICATE-----\n\0\n-----END CERTIFICATE-----",
        ] {
            assert!(!valid_ca(bad));
        }
    }

    #[test]
    fn kubeconfig_precedence_and_invalid_shape() {
        let dir = std::env::temp_dir().join(format!("rush-config-022-{}", std::process::id()));
        let file = dir.join(".kube/config");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let vars = std::collections::HashMap::new();
        let temp = [("HOME".to_string(), dir.display().to_string())];
        let env = Env {
            vars: &vars,
            temp: &temp,
        };
        assert!(Config::load(None, &env).unwrap().contexts.is_empty());
        let bad=[
            "kind: Config\napiVersion: v2",
            "kind: Config\napiVersion: v1\ncontexts:\n- name: a\n  context: {}\n- name: a\n  context: {}",
            "kind: Config\napiVersion: v1\ncontexts:\n- name: a\n  context: {cluster: 123}",
            "kind: Config\napiVersion: v1\nusers:\n- name: x\n  user: true",
            "kind: Config\napiVersion: v1\nclusters: wrong",
        ];
        for input in bad {
            std::fs::write(&file, input).unwrap();
            assert!(Config::load(None, &env).is_none(), "{input}");
        }
        for (cluster, user) in [
            ("{server: http://untrusted:8443}", "{}"),
            (
                "{server: https://host, insecure-skip-tls-verify: true}",
                "{}",
            ),
            (
                "{server: https://host, certificate-authority-data: ZmFrZQ==}",
                "{}",
            ),
            ("{server: http://127.0.0.1:9}", "{token: abc}"),
            (
                "{server: https://host}",
                "{token: abc, client-certificate: private}",
            ),
        ] {
            std::fs::write(&file,format!("kind: Config\napiVersion: v1\ncurrent-context: first\ncontexts:\n- name: first\n  context: {{cluster: dev, user: test}}\nclusters:\n- name: dev\n  cluster: {cluster}\nusers:\n- name: test\n  user: {user}\n")).unwrap();
            let args = ["get".to_string(), "pod".into(), "-o".into(), "json".into()];
            assert!(Config::load(None, &env).is_some());
            assert!(
                run(parse(&args).unwrap(), &env).is_none(),
                "{cluster} {user}"
            );
        }
        let temp = [("KUBECONFIG".to_string(), "path:".repeat(33))];
        assert!(Config::load(
            None,
            &Env {
                vars: &vars,
                temp: &temp
            }
        )
        .is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

//! Kubeconfig and read-only Kubernetes REST requests. The command examples
//! are adapted from faberline/core 39a463a (cli-std and e2e-support).
#[cfg(target_os = "macos")]
mod detail;
#[cfg(target_os = "macos")]
mod discovery;
mod inspect;
mod jsonpath;
mod logs;
#[cfg(target_os = "macos")]
mod metrics;
#[cfg(target_os = "macos")]
mod table;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{field, local, read_text, yaml, Args, Env};
use super::{rpc, CliOutput};
use crate::ipc::Json;

enum Action<'a> {
    Current,
    Extra(inspect::Extra),
    Logs(crate::google::Fields),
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
        field_selector: Option<&'a str>,
        chunk: u32,
        show_managed: bool,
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
        if matches!(
            self.action,
            Action::Get { .. } | Action::Logs(_) | Action::Extra(_)
        ) {
            "daemon"
        } else {
            "in-process"
        }
    }
}

struct Resource {
    kind: &'static str,
    plural: &'static str,
    short: &'static str,
    api: &'static str,
    namespaced: bool,
}

impl Resource {
    const fn new(
        kind: &'static str,
        plural: &'static str,
        short: &'static str,
        api: &'static str,
        namespaced: bool,
    ) -> Self {
        Self {
            kind,
            plural,
            short,
            api,
            namespaced,
        }
    }
    fn group_version(&self) -> &str {
        self.api.split_once('/').unwrap().1
    }
    fn group(&self) -> Option<&str> {
        self.group_version().split_once('/').map(|(group, _)| group)
    }
}

// Only server-advertised versions and the checked resource scopes below.
// Deliberately no Secrets, arbitrary CRDs, or authentication subresources.
const RESOURCES: &[Resource] = &[
    Resource::new("Pod", "pods", "po", "api/v1", true),
    Resource::new("Service", "services", "svc", "api/v1", true),
    Resource::new("Namespace", "namespaces", "ns", "api/v1", false),
    Resource::new("Deployment", "deployments", "deploy", "apis/apps/v1", true),
    Resource::new("Node", "nodes", "no", "api/v1", false),
    Resource::new("ConfigMap", "configmaps", "cm", "api/v1", true),
    Resource::new(
        "PersistentVolume",
        "persistentvolumes",
        "pv",
        "api/v1",
        false,
    ),
    Resource::new(
        "PersistentVolumeClaim",
        "persistentvolumeclaims",
        "pvc",
        "api/v1",
        true,
    ),
    Resource::new("ServiceAccount", "serviceaccounts", "sa", "api/v1", true),
    Resource::new("StatefulSet", "statefulsets", "sts", "apis/apps/v1", true),
    Resource::new("DaemonSet", "daemonsets", "ds", "apis/apps/v1", true),
    Resource::new("ReplicaSet", "replicasets", "rs", "apis/apps/v1", true),
    Resource::new("Job", "jobs", "", "apis/batch/v1", true),
    Resource::new("CronJob", "cronjobs", "cj", "apis/batch/v1", true),
    Resource::new(
        "Ingress",
        "ingresses",
        "ing",
        "apis/networking.k8s.io/v1",
        true,
    ),
    Resource::new(
        "NetworkPolicy",
        "networkpolicies",
        "netpol",
        "apis/networking.k8s.io/v1",
        true,
    ),
    Resource::new(
        "PodDisruptionBudget",
        "poddisruptionbudgets",
        "pdb",
        "apis/policy/v1",
        true,
    ),
    Resource::new(
        "HorizontalPodAutoscaler",
        "horizontalpodautoscalers",
        "hpa",
        "apis/autoscaling/v2",
        true,
    ),
    Resource::new(
        "StorageClass",
        "storageclasses",
        "sc",
        "apis/storage.k8s.io/v1",
        false,
    ),
    Resource::new("ResourceQuota", "resourcequotas", "quota", "api/v1", true),
    Resource::new("LimitRange", "limitranges", "limits", "api/v1", true),
    Resource::new(
        "ReplicationController",
        "replicationcontrollers",
        "rc",
        "api/v1",
        true,
    ),
];

fn resource(s: &str) -> Option<&'static Resource> {
    let (name, group) = s.split_once('.').map_or((s, None), |(n, g)| (n, Some(g)));
    if name.is_empty() {
        return None;
    }
    RESOURCES.iter().find(|r| {
        (group.is_none() || group == r.group())
            && (r.plural == name
                || r.kind.eq_ignore_ascii_case(name)
                || (group.is_none() && r.short == name))
    })
}

pub(crate) fn known_resource(word: &str) -> bool {
    resource(word).is_some() && word.bytes().all(|b| !b.is_ascii_uppercase())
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
    let mut a = Args::parse_bools(
        args,
        &[
            "--kubeconfig",
            "--context",
            "--namespace",
            "-n",
            "--output",
            "-o",
            "--selector",
            "--field-selector",
            "--sort-by",
            "--api-group",
            "--verbs",
            "--categories",
            "--for",
            "--timeout",
            "--chunk-size",
            "-c",
            "--container",
            "--tail",
            "--since",
            "--limit-bytes",
            "-l",
        ],
        &[
            "--all-namespaces",
            "-A",
            "--no-headers",
            "--show-managed-fields",
            "--prefix",
            "--timestamps",
            "-p",
            "--previous",
            "--containers",
            "--sum",
            "--show-capacity",
        ],
        &["--namespaced", "--show-events"],
    )?;
    let file = a.take(&["--kubeconfig"]);
    let context = a.take(&["--context"]);
    let namespace = a.take(&["--namespace", "-n"]);
    let words = std::mem::take(&mut a.words);
    let action = match words.as_slice() {
        ["logs", rest @ ..] if namespace.is_none_or(dns) => {
            Action::Logs(logs::parse(rest, &mut a)?)
        }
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
            let field_selector = a.take(&["--field-selector"]);
            let chunk = match a.take(&["--chunk-size"]) {
                None => 500,
                Some(s) if !s.starts_with(['+', '0']) || s == "0" => s.parse::<u32>().ok()?,
                _ => return None,
            };
            let show_managed =
                matches!(format, "json" | "yaml") && a.take(&["--show-managed-fields"]).is_some();
            if name
                .is_some_and(|s| !dns(s) || all || selector.is_some() || field_selector.is_some())
                || namespace.is_some_and(|s| !dns(s) || all)
            {
                return None;
            }
            Action::Get {
                resource: res,
                name,
                all,
                selector,
                field_selector,
                chunk,
                show_managed,
                format,
                no_headers,
            }
        }
        _ => Action::Extra(inspect::parse(&words, &mut a, namespace)?),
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

#[cfg(target_os = "macos")]
fn complete_list(doc: &Json) -> bool {
    doc.get("metadata").is_none_or(|meta| {
        meta.as_object().is_some() && meta.get("continue").is_none_or(|v| v.as_str() == Some(""))
    })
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
    let (resource, all, mut fields) = match query.action {
        Action::Current if cfg.current.is_empty() => {
            return Some(local(
                1,
                String::new(),
                "error: current-context is not set\n".into(),
            ))
        }
        Action::Current => return Some(local(0, format!("{}\n", cfg.current), String::new())),
        Action::Contexts {
            names,
            headers,
            filter,
        } => return Some(cfg.table(names, headers, filter)),
        Action::Logs(fields) => (Some(resource("pods")?), false, fields),
        Action::Extra(extra) => (extra.resource, extra.all, extra.fields),
        Action::Get {
            resource,
            name,
            all,
            selector,
            field_selector,
            chunk,
            show_managed,
            format,
            no_headers,
        } => {
            let mut fields = Vec::new();
            if let Some(n) = name {
                field(&mut fields, "name", n);
            }
            if let Some(expr) = selector {
                field(&mut fields, "selector", expr);
            }
            if let Some(expr) = field_selector {
                field(&mut fields, "field_selector", expr);
            }
            if chunk != 500 {
                fields.push(("chunk".into(), Json::Int(chunk.into())));
            }
            if show_managed {
                fields.push(("show_managed".into(), Json::Bool(true)));
            }
            field(&mut fields, "format", format);
            if no_headers {
                fields.push(("no_headers".into(), Json::Bool(true)))
            }
            (Some(resource), all, fields)
        }
    };
    if crate::sys::isatty(1) || !env.standard_transport() {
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
    field(&mut fields, "op", "kubectl_read");
    field(&mut fields, "server", server);
    if let Some(resource) = resource {
        field(&mut fields, "resource", resource.plural);
    }
    if let Some(data) = cluster.get("certificate-authority-data") {
        let pem =
            String::from_utf8(crate::tools::base64_decode(data.as_str()?.as_bytes())?).ok()?;
        if !server.starts_with("https://") || !valid_ca(&pem) {
            return None;
        }
        field(&mut fields, "ca", &pem);
    }
    if !all && resource.is_some_and(|r| r.namespaced) {
        let ns = query
            .namespace
            .or_else(|| context.get_str("namespace").filter(|s| !s.is_empty()))
            .unwrap_or("default");
        if !dns(ns) {
            return None;
        }
        field(&mut fields, "namespace", ns);
    }
    if let Some(user) = context.get_str("user").filter(|u| !u.is_empty()) {
        let auth = cfg.users.get(user)?;
        let entries = auth.as_object()?;
        if entries.is_empty() {
            return rpc(fields, env);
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
                let dir = env.daemon_dir();
                if !dir.join("rpc.sock").exists() && !dir.join("rpc.fifo").exists() {
                    return None;
                }
                let token = super::credentials::gke(auth.get("exec")?, cluster, env)?;
                field(&mut fields, "token", &token);
                let mut result = rpc(fields, env)?;
                result.route = "rush_daemon_auth";
                return Some(result);
            }
        }
    }
    rpc(fields, env)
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
        let version = res.group_version();
        for (k, v) in [("kind", res.kind), ("apiVersion", version)] {
            if let Some((_, current)) = fields.iter().find(|(key, _)| key == k) {
                if current.as_str() != Some(v) {
                    return Err(Error::invalid());
                }
            } else {
                field(fields, k, v);
            }
        }
        if let Some((_, Json::Object(m))) = fields.iter_mut().find(|(key, _)| key == "metadata") {
            m.retain(|(k, _)| {
                (keep_managed || k != "managedFields") && !(!res.namespaced && k == "namespace")
            });
        }
        Ok(item)
    }

    pub(super) fn list_url(base: &str, cursor: &str, params: &str) -> String {
        let mut url = base.to_owned();
        if !cursor.is_empty() {
            url += "?continue=";
            url += &encode(cursor);
        }
        if !params.is_empty() {
            url.push(if cursor.is_empty() { '?' } else { '&' });
            url += params;
        }
        url
    }

    fn read(api: &mut Api<'_>, req: &Json, res: &Resource, server: &str) -> Response<Json> {
        // Only accept the namespaced/group mapping and verbs advertised by
        // this cluster. No cached discovery across servers or identities.
        let mut url = format!("{server}/{}", res.api);
        let discovery = api.get(&url)?;
        let expected = res.group_version();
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
                            && r.get_bool("namespaced") == Some(res.namespaced)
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
            .is_some_and(|s| s.starts_with("jsonpath"))
            || req.get_bool("show_managed") == Some(true);
        if let Some(name) = req.get_str("name") {
            let target = format!("{url}/{name}");
            let fetched = if table {
                table::request(api, &target, "", true)
            } else {
                api.get(&target)
            };
            // Like kubectl's resource builder, distinguish a missing object
            // from a missing non-default namespace. Other lookup errors
            // (including a denied namespace read) keep the original status.
            let fetched = fetched.map_err(|error| {
                if error.status == 404 {
                    if let Some(ns) = req.get_str("namespace").filter(|ns| *ns != "default") {
                        if let Err(ns_error) = api.get(&format!("{server}/api/v1/namespaces/{ns}"))
                        {
                            if ns_error.status == 404 {
                                return ns_error;
                            }
                        }
                    }
                }
                error
            });
            let object = match fetched {
                Err(e) if e.status == 404 && req.get_str("format") == Some("describe") => {
                    // The describer checks for matching name prefixes. A
                    // nonempty secondary list needs kubectl's full printer.
                    let list = api.page(&format!("{url}?limit=500"), &mut Vec::new())?;
                    if !complete_list(&list)
                        || !list
                            .get("items")
                            .and_then(Json::as_array)
                            .is_some_and(|items| items.is_empty())
                    {
                        return Err(Error::invalid());
                    }
                    return Err(e);
                }
                other if table => return other,
                other => other?,
            };
            return prepare(object, res, keep_managed);
        }
        let mut out = Vec::new();
        let mut params = Vec::new();
        for (key, arg) in [
            ("field_selector", "fieldSelector"),
            ("selector", "labelSelector"),
        ] {
            if let Some(expr) = req.get_str(key) {
                params.push(format!("{arg}={}", encode(expr).replace("%20", "+")));
            }
        }
        let chunk = req.get_i64("chunk").unwrap_or(500);
        if chunk > 0 {
            params.push(format!("limit={chunk}"));
        }
        let params = params.join("&");
        if table {
            return table::request(api, &url, &params, false);
        }
        let mut cursor = String::new();
        loop {
            let page = api.page(&list_url(&url, &cursor, &params), &mut out)?;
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
            cursor = next.to_owned();
        }
        Ok(list_document(out))
    }

    fn list_document(out: Vec<Json>) -> Json {
        let mut list =
            Json::parse(r#"{"apiVersion":"v1","kind":"List","metadata":{"resourceVersion":""}}"#)
                .unwrap();
        if let Json::Object(ref mut fields) = list {
            fields.push(("items".into(), Json::Array(out)))
        }
        list
    }

    pub(in crate::google) fn request(req: &Json, client: &mut CurlClient) -> Option<Json> {
        let format = match req.get("format") {
            Some(value) => value.as_str()?,
            None => "json", // Existing get RPCs predate the format field.
        };
        let res = if format == "api-resources" {
            if req.get("resource").is_some() {
                return None;
            }
            None
        } else {
            Some(resource(req.get_str("resource")?)?)
        };
        let name = req.get("name");
        let ns = req.get("namespace");
        let named = name.is_some();
        if name.is_some_and(|v| v.as_str().is_none_or(|n| !dns(n)))
            || ns.is_some_and(|v| {
                v.as_str().is_none_or(|n| !dns(n)) || res.is_none_or(|r| !r.namespaced)
            })
            || (named && res.is_none_or(|r| r.namespaced != ns.is_some()))
            || (named && (req.get("selector").is_some() || req.get("field_selector").is_some()))
            || req
                .get("chunk")
                .is_some_and(|n| n.as_i64().is_none_or(|v| u32::try_from(v).is_err()))
        {
            return None;
        }
        // Validate the RPC independently of the CLI parser, before discovery.
        let valid = match format {
            "api-resources" => !named && ns.is_none(),
            "cluster-info" => res?.kind == "Service" && !named && ns.is_some(),
            "top" => matches!(res?.kind, "Node" | "Pod"),
            "describe" => named && matches!(res?.kind, "ConfigMap" | "Namespace"),
            "wait" => {
                named
                    && inspect::condition(req.get_str("condition")?)
                    && req
                        .get("output")
                        .is_none_or(|v| matches!(v.as_str(), Some("json" | "name")))
            }
            "logs" => named && res?.kind == "Pod",
            "name" | "json" | "yaml" | "table" | "wide" => true,
            _ => jsonpath::parse(format).is_some(),
        };
        if !valid {
            return None;
        }
        let server = req.get_str("server").filter(|s| valid_server(s))?;
        let mut headers = vec!["Accept: application/json".into()];
        if let Some(token) = req.get("token") {
            let token = token.as_str()?;
            if !server.starts_with("https://")
                || token.is_empty()
                || token.chars().any(char::is_control)
            {
                return None;
            }
            headers.push(format!("Authorization: Bearer {token}"));
        }
        let ca = match req.get("ca") {
            Some(value) => Some(value.as_str()?),
            None => None,
        };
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
        let response = match format {
            "api-resources" => discovery::resources(&mut api, server, req),
            "cluster-info" => discovery::cluster(&mut api, server, req.get_str("namespace")?),
            "top" => metrics::request(&mut api, req, res?, server),
            "describe" | "wait" => {
                let resource = res?;
                read(&mut api, req, resource, server)
                    .and_then(|value| detail::request(&mut api, req, resource, server, &value))
            }
            "logs" => read(&mut api, req, res?, server)
                .and_then(|v| logs::request(&mut api, req, server, &v)),
            _ => read(&mut api, req, res?, server),
        };
        let value = match response {
            Ok(v)
                if matches!(
                    format,
                    "logs" | "top" | "cluster-info" | "api-resources" | "describe" | "wait"
                ) =>
            {
                return Some(v)
            }
            Ok(v) => v,
            Err(e) if e.status == 0 && e.body == Json::Null => return None,
            Err(e) => return failure(req, format, res, e, api.take_failed_page()),
        };
        render_get(req, format, res?, value)
    }

    fn failure(
        req: &Json,
        format: &str,
        res: Option<&Resource>,
        error: Error,
        failed_page: Option<Json>,
    ) -> Option<Json> {
        let msg = error.message();
        let reason = error.body.get_str("reason").unwrap_or("Unknown");
        let listed = failed_page.is_some();
        let diag = match (error.status, reason) {
            (401, "Unauthorized") => {
                format!("error: You must be logged in to the server ({msg})\n")
            }
            (404, "NotFound") if format == "logs" => format!(
                "error: error from server (NotFound): {msg} in namespace \"{}\"\n",
                req.get_str("namespace")?
            ),
            (404, "NotFound") if listed || format == "cluster-info" => {
                let resource = res?;
                let group = if resource.group().is_none() { "/" } else { "" };
                let path = format!(
                    "{group}{}, Resource={}",
                    resource.group_version(),
                    resource.plural
                );
                let label = if format == "cluster-info" {
                    "kubernetes.io/cluster-service=true"
                } else {
                    req.get_str("selector").unwrap_or_default()
                };
                let field = req.get_str("field_selector").unwrap_or_default();
                let query = if label.is_empty() && field.is_empty() {
                    format!("list \"{path}\"")
                } else {
                    format!("find \"{path}\" that match label selector \"{label}\", field selector \"{field}\"")
                };
                format!("Error from server (NotFound): Unable to {query}: {msg}\n")
            }
            _ => format!("Error from server ({reason}): {msg}\n"),
        };
        let out = if format == "cluster-info" {
            discovery::FOOTER.to_owned()
        } else if let Some(page) = failed_page.filter(|_| format != "describe") {
            let printed = match page {
                Json::Array(rows) => render_get(req, format, res?, list_document(rows))?,
                _ if page.get("rows")?.as_array()?.is_empty() => {
                    return Some(http::result(1, String::new(), diag))
                }
                _ => table::render(&page, req)?,
            };
            printed.get_str("stdout")?.to_owned()
        } else {
            String::new()
        };
        Some(http::result(1, out, diag))
    }

    fn render_get(req: &Json, format: &str, res: &Resource, value: Json) -> Option<Json> {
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
            let mut kind = res.kind.to_ascii_lowercase();
            if let Some(group) = res.group() {
                kind.push('.');
                kind.push_str(group);
            }
            for item in value
                .get("items")
                .and_then(Json::as_array)
                .unwrap_or(std::slice::from_ref(&value))
            {
                let name = item.get("metadata")?.get_str("name")?;
                out += &format!("{kind}/{name}\n");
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
        escape_json(&out)
    }

    pub(super) fn escape_json(input: &str) -> String {
        input
            .replace('&', "\\u0026")
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029")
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

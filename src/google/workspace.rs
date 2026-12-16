//! Workspace reads are selected by Discovery method, not by suffix alone.
//! Neither the cached document nor an RPC can supply an arbitrary API origin.
use super::{field, read_text, Args, Env};
use super::{rpc, CliOutput};
use crate::ipc::Json;
use std::path::{Path, PathBuf};

const TTL: std::time::Duration = std::time::Duration::from_secs(86400);

struct Method {
    id: &'static str,
    version: &'static str,
    origin: &'static str,
    path: &'static str,
}

const METHODS: &[Method] = &[
    Method {
        id: "drive.files.list",
        version: "v3",
        origin: "https://www.googleapis.com",
        path: "drive/v3/files",
    },
    Method {
        id: "drive.files.get",
        version: "v3",
        origin: "https://www.googleapis.com",
        path: "drive/v3/files/{fileId}",
    },
    Method {
        id: "sheets.spreadsheets.get",
        version: "v4",
        origin: "https://sheets.googleapis.com",
        path: "v4/spreadsheets/{spreadsheetId}",
    },
    Method {
        id: "sheets.spreadsheets.values.get",
        version: "v4",
        origin: "https://sheets.googleapis.com",
        path: "v4/spreadsheets/{spreadsheetId}/values/{range}",
    },
    Method {
        id: "gmail.users.messages.list",
        version: "v1",
        origin: "https://gmail.googleapis.com",
        path: "gmail/v1/users/{userId}/messages",
    },
    Method {
        id: "gmail.users.messages.get",
        version: "v1",
        origin: "https://gmail.googleapis.com",
        path: "gmail/v1/users/{userId}/messages/{id}",
    },
    Method {
        id: "calendar.events.list",
        version: "v3",
        origin: "https://www.googleapis.com",
        path: "calendar/v3/calendars/{calendarId}/events",
    },
];

impl Method {
    fn service(&self) -> &str {
        self.id.split('.').next().unwrap_or_default()
    }

    fn matches(&self, doc: &Json, params: &Json) -> Option<()> {
        if doc.get_str("name")? != self.service() || doc.get_str("version")? != self.version {
            return None;
        }
        let mut resource = doc;
        let mut parts = self.id.split('.');
        parts.next()?;
        let name = parts.next_back()?;
        for key in parts {
            resource = resource.get("resources")?.get(key)?;
        }
        let method = resource.get("methods")?.get(name)?;
        if method.get_str("httpMethod")? != "GET"
            || method.get_str("id").is_some_and(|id| id != self.id)
        {
            return None;
        }
        let path = method
            .get_str("flatPath")
            .unwrap_or(method.get_str("path")?);
        let base = doc
            .get_str("baseUrl")
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "{}{}",
                    doc.get_str("rootUrl").unwrap_or_default(),
                    doc.get_str("servicePath").unwrap_or_default()
                )
            });
        if format!("{base}{path}") != format!("{}/{}", self.origin, self.path) {
            return None;
        }
        if let Some(fields) = method.get("parameters") {
            for (k, v) in fields.as_object()? {
                if v.get_bool("required") == Some(true) && params.get(k).is_none() {
                    return None;
                }
                if params.get(k).and_then(Json::as_array).is_some()
                    && v.get_bool("repeated") != Some(true)
                {
                    return None;
                }
            }
        }
        Some(())
    }
    fn valid_params(&self, params: &Json) -> bool {
        let Some(fields) = params.as_object() else {
            return false;
        };
        let mut seen = std::collections::HashSet::new();
        let scalar = |v: &Json| matches!(v, Json::Str(_) | Json::Bool(_) | Json::Int(_));
        for (k, v) in fields {
            if !seen.insert(k)
                || matches!(
                    k.as_str(),
                    "alt" | "callback" | "access_token" | "oauth_token" | "key" | "uploadType"
                )
                || !(scalar(v)
                    || v.as_array().is_some_and(|a| {
                        matches!(
                            k.as_str(),
                            "ranges" | "labelIds" | "metadataHeaders" | "eventTypes"
                        ) && a.iter().all(scalar)
                    }))
            {
                return false;
            }
        }
        self.path
            .split('/')
            .filter_map(|s| s.strip_prefix('{')?.strip_suffix('}'))
            .all(|k| {
                params.get_str(k).is_some_and(|v| {
                    !v.is_empty() && !matches!(v, "." | "..") && !v.chars().any(char::is_control)
                })
            })
    }
}

pub(super) struct Read {
    method: &'static Method,
    params: Json,
    paging: Option<Paging>,
}

struct Paging {
    limit: usize,
    delay: std::time::Duration,
}

fn paging(a: &Args<'_>) -> Option<Option<Paging>> {
    let limit = a.get("--page-limit");
    let delay = a.get("--page-delay");
    if a.get("--page-all").is_none() {
        return (limit.is_none() && delay.is_none()).then_some(None);
    }
    let limit = limit.unwrap_or("10").parse::<usize>().ok()?;
    let delay = delay.unwrap_or("100").parse::<u64>().ok()?;
    if !(1..=1000).contains(&limit) || delay > 60000 {
        return None;
    }
    Some(Some(Paging {
        limit,
        delay: std::time::Duration::from_millis(delay),
    }))
}

pub(super) fn parse(args: &[String]) -> Option<Read> {
    let a = Args::parse(
        args,
        &[
            "--params",
            "--format",
            "--api-version",
            "--page-limit",
            "--page-delay",
        ],
        &["--page-all"],
    )?;
    let paging = paging(&a)?;
    let method = METHODS
        .iter()
        .find(|m| m.id.split('.').eq(a.words.iter().copied()))?;
    if a.get("--format").unwrap_or("json") != "json"
        || a.get("--api-version").is_some_and(|v| v != method.version)
    {
        return None;
    }
    let params = Json::parse(a.get("--params").unwrap_or("{}")).ok()?;
    if paging.is_some() && params.get("pageToken").is_some() {
        return None;
    }
    method.valid_params(&params).then_some(Read {
        method,
        params,
        paging,
    })
}

fn config_json(path: &Path) -> Option<Json> {
    Json::parse(&read_text(path, 1024 * 1024)?).ok()
}

fn quota(env: &Env<'_>, dir: &Path) -> Option<String> {
    if let Some(id) = env.nonempty("GOOGLE_WORKSPACE_PROJECT_ID") {
        return Some(id.to_string());
    }
    if let Some(config) = config_json(&dir.join("client_secret.json")) {
        if let Some(id) = config
            .get("installed")
            .and_then(|v| v.get_str("project_id"))
            .filter(|s| !s.is_empty())
        {
            return Some(id.to_string());
        }
    }
    let adc = env
        .get("GOOGLE_APPLICATION_CREDENTIALS")
        .map(PathBuf::from)
        .or_else(|| {
            Some(
                Path::new(env.get("HOME")?)
                    .join(".config/gcloud/application_default_credentials.json"),
            )
        })?;
    config_json(&adc)?
        .get_str("quota_project_id")
        .map(str::to_string)
}

pub(super) fn run(read: Read, env: &Env<'_>) -> Option<CliOutput> {
    if crate::sys::isatty(1)
        || [
            "GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE",
            "GOOGLE_WORKSPACE_CLI_SANITIZE_MODE",
            "GOOGLE_WORKSPACE_CLI_LOG",
            "GOOGLE_WORKSPACE_CLI_LOG_FILE",
        ]
        .iter()
        .any(|s| env.get(s).is_some())
    {
        return None;
    }
    let token = env.nonempty("GOOGLE_WORKSPACE_CLI_TOKEN")?;
    let dir = env
        .nonempty("GOOGLE_WORKSPACE_CLI_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| Some(Path::new(env.nonempty("HOME")?).join(".config/gws")))?;
    let m = read.method;
    let cache = dir
        .join("cache")
        .join(format!("{}_{}.json", m.service(), m.version));
    let fresh = cache
        .metadata()
        .ok()
        .and_then(|v| v.modified().ok())
        .is_some_and(|t| t.elapsed().unwrap_or_default() < TTL);
    if fresh {
        let doc = Json::parse(&read_text(&cache, 8 * 1024 * 1024)?).ok()?;
        m.matches(&doc, &read.params)?;
    }
    let mut fields = vec![
        ("params".into(), read.params),
        ("discovered".into(), Json::Bool(fresh)),
    ];
    field(&mut fields, "op", "gws_read");
    field(&mut fields, "method", m.id);
    field(&mut fields, "token", token);
    if let Some(project) = quota(env, &dir) {
        field(&mut fields, "quota", &project)
    }
    match read.paging {
        Some(paging) => pages(fields, paging),
        None => rpc(fields),
    }
}

/// Use one RPC per page. A slow consumer applies backpressure to this
/// client, never to a pooled daemon worker. The first output commits us
/// to this implementation even if the daemon subsequently disappears.
fn pages(mut fields: super::Fields, paging: Paging) -> Option<CliOutput> {
    let mut seen = std::collections::HashSet::new();
    for index in 0..paging.limit {
        let Some(mut output) = rpc(fields.clone()) else {
            if index == 0 {
                return None;
            }
            return Some(super::local(
                1,
                String::new(),
                "rush: Workspace pagination interrupted\n".into(),
            ));
        };
        if output.status != 0 {
            return Some(output);
        }
        let Ok(page) = std::str::from_utf8(&output.stdout)
            .map_err(|_| ())
            .and_then(|s| Json::parse(s).map_err(|_| ()))
        else {
            return Some(super::local(
                1,
                String::new(),
                "rush: invalid Workspace page\n".into(),
            ));
        };
        output.stdout = page.to_json_string().into_bytes();
        output.stdout.push(b'\n');
        let Some(next) = page
            .get_str("nextPageToken")
            .filter(|s| !s.is_empty() && index + 1 < paging.limit)
        else {
            return Some(output);
        };
        if !seen.insert(next.to_owned()) {
            return Some(super::local(
                1,
                String::new(),
                "rush: repeated Workspace page token\n".into(),
            ));
        }
        if !crate::sys::write_all(1, &output.stdout) {
            return Some(super::local(1, String::new(), "gws: write error\n".into()));
        }
        fields.retain(|(k, _)| k != "page");
        field(&mut fields, "page", next);
        std::thread::sleep(paging.delay);
    }
    unreachable!("nonzero page limit")
}

#[cfg(target_os = "macos")]
pub(super) use daemon::request;

#[cfg(target_os = "macos")]
mod daemon {
    use super::*;
    use crate::curl_ffi::CurlClient;
    use crate::google::http::{self, encode, Api};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Instant;

    // At most one public Discovery document per supported API. This cache
    // never holds tokens, params, response data or user-supplied documents.
    type Cache = Mutex<HashMap<&'static str, (Instant, Arc<Json>)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();

    fn discovery(
        method: &'static Method,
        client: &mut CurlClient,
        mock: Option<&str>,
    ) -> Option<Arc<Json>> {
        let cache = CACHE.get_or_init(Mutex::default);
        let svc = method.service();
        if let Some((_, doc)) = cache
            .lock()
            .ok()?
            .get(svc)
            .filter(|(t, _)| t.elapsed() < TTL)
        {
            return Some(doc.clone());
        }
        let mut api = Api::new(client, Vec::new());
        let url = format!(
            "{}/discovery/v1/apis/{svc}/{}/rest",
            mock.unwrap_or("https://www.googleapis.com"),
            method.version
        );
        let doc = Arc::new(
            api.get(&url)
                .or_else(|e| match mock {
                    Some(_) => Err(e),
                    None => api.get(&format!("https://{svc}.googleapis.com/$discovery/rest")),
                })
                .ok()?,
        );
        cache
            .lock()
            .ok()?
            .insert(svc, (Instant::now(), doc.clone()));
        Some(doc)
    }
    fn url(m: &Method, base: &str, params: &Json) -> Option<String> {
        let mut path = m.path.to_string();
        let mut query = Vec::new();
        for (key, v) in params.as_object()? {
            let marker = format!("{{{key}}}");
            if m.path.contains(&marker) {
                path = path.replace(&marker, &encode(v.as_str()?));
                continue;
            }
            for value in v.as_array().unwrap_or(std::slice::from_ref(v)) {
                let s = value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_json_string());
                query.push(format!(
                    "{}={}",
                    encode(key),
                    encode(&s).replace("%20", "+")
                ));
            }
        }
        query.sort_by(|a, b| {
            a.split_once('=')
                .map(|x| x.0)
                .cmp(&b.split_once('=').map(|x| x.0))
        });
        let mut full = format!("{}/{path}", base.trim_end_matches('/'));
        if !query.is_empty() {
            full.push('?');
            full.push_str(&query.join("&"));
        }
        Some(full)
    }

    pub(in crate::google) fn request(req: &Json, client: &mut CurlClient) -> Option<Json> {
        let id = req.get_str("method")?;
        let method = METHODS.iter().find(|m| m.id == id)?;
        let params = req.get("params")?;
        let token = req.get_str("token").filter(|t| !t.is_empty())?;
        if !method.valid_params(params) {
            return None;
        }
        let mock = std::env::var("RUSH_GWS_API_BASE").ok();
        if mock.as_deref().is_some_and(|s| !http::loopback(s)) {
            return None;
        }
        if req.get_bool("discovered") != Some(true) {
            method.matches(discovery(method, client, mock.as_deref())?.as_ref(), params)?;
        }
        let mut url = url(method, mock.as_deref().unwrap_or(method.origin), params)?;
        if let Some(token) = req.get_str("page") {
            url.push(if url.contains('?') { '&' } else { '?' });
            url.push_str("pageToken=");
            url.push_str(&encode(token));
        }
        let mut headers = vec![
            format!("Authorization: Bearer {token}"),
            "Accept: application/json".into(),
        ];
        if let Some(q) = req.get_str("quota") {
            headers.push(format!("X-Goog-User-Project: {q}"))
        }
        let mut api = Api::new(client, headers);
        Some(match api.get(&url) {
            Ok(v) => http::result(0, http::pretty(v), String::new()),
            Err(e) => {
                let error = e.body.get("error").unwrap_or(&e.body);
                let reason = error
                    .get("errors")
                    .and_then(Json::as_array)
                    .and_then(|a| a.first())
                    .and_then(|v| v.get_str("reason"))
                    .or_else(|| error.get_str("reason"))
                    .unwrap_or("unknown");
                let status = error.get_i64("code").unwrap_or(e.status as i64);
                let mut fields = vec![("code".into(), Json::Int(status))];
                field(
                    &mut fields,
                    "message",
                    &e.message().replace(token, "[REDACTED]"),
                );
                field(&mut fields, "reason", reason);
                http::result(
                    if status == 0 { 5 } else { 1 },
                    http::pretty(Json::Object(vec![("error".into(), Json::Object(fields))])),
                    String::new(),
                )
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn discovery_rejects_changed_methods_and_parameters() {
        let spec = r#"{"name":"drive","version":"v3","baseUrl":"https://www.googleapis.com/drive/v3/","resources":{"files":{"methods":{"get":{"id":"drive.files.get","httpMethod":"GET","path":"files/{fileId}","parameters":{"fileId":{"required":true},"ranges":{"repeated":false}}}}}}}"#;
        let method = &METHODS[1];
        let doc = Json::parse(spec).unwrap();
        let params = Json::parse(r#"{"fileId":"hello"}"#).unwrap();
        assert!(method.matches(&doc, &params).is_some());
        for args in ["{}", r#"{"fileId":"hello","ranges":["a"]}"#] {
            assert!(method.matches(&doc, &Json::parse(args).unwrap()).is_none());
        }
        for bad in [
            spec.replace("drive.files.get", "drive.files.delete"),
            spec.replace("files/{fileId}", "files/{fileId}/other"),
            spec.replace("www.googleapis.com", "example.invalid"),
            spec.replace("GET", "PUT"),
        ] {
            assert!(method
                .matches(&Json::parse(&bad).unwrap(), &params)
                .is_none());
        }
    }

    #[test]
    fn quota_project_priority_never_imports_an_adc_token() {
        let dir = std::env::temp_dir().join(format!("rush-gws-quota-{}", std::process::id()));
        let sdk = dir.join(".config/gcloud");
        fs::create_dir_all(&sdk).unwrap();
        let vars = std::collections::HashMap::new();
        let mut temp = vec![("HOME".to_string(), dir.display().to_string())];
        let get = |t: &[(String, String)]| {
            quota(
                &Env {
                    vars: &vars,
                    temp: t,
                },
                &dir,
            )
        };
        assert!(get(&temp).is_none());
        fs::write(
            sdk.join("application_default_credentials.json"),
            r#"{"quota_project_id":"adc","token":"not-a-project"}"#,
        )
        .unwrap();
        assert_eq!(get(&temp).as_deref(), Some("adc"));
        let other = dir.join("adc");
        fs::write(&other, r#"{"quota_project_id":"selected"}"#).unwrap();
        temp.push((
            "GOOGLE_APPLICATION_CREDENTIALS".into(),
            other.display().to_string(),
        ));
        assert_eq!(get(&temp).as_deref(), Some("selected"));
        fs::write(
            dir.join("client_secret.json"),
            r#"{"installed":{"project_id":"client"}}"#,
        )
        .unwrap();
        assert_eq!(get(&temp).as_deref(), Some("client"));
        temp.push(("GOOGLE_WORKSPACE_PROJECT_ID".into(), "explicit".into()));
        assert_eq!(get(&temp).as_deref(), Some("explicit"));
        fs::remove_dir_all(dir).unwrap();
    }
}

//! Workspace reads are selected by Discovery method, not by suffix alone.
//! Neither the cached document nor an RPC can supply an arbitrary API origin.
use super::{field, read_bytes, read_text, Args, Env, TRANSPORT};
use super::{rpc, CliOutput};
use crate::ipc::Json;
use std::path::{Path, PathBuf};

const TTL: std::time::Duration = std::time::Duration::from_secs(86400);

struct Method {
    id: &'static str,
    version: &'static str,
    origin: &'static str,
    path: &'static str,
    shape: &'static str,
}

#[cfg(target_os = "macos")]
mod account;
#[cfg(target_os = "macos")]
pub(crate) mod auth;
#[cfg(target_os = "macos")]
mod encoding;
#[cfg(target_os = "macos")]
mod keychain;
#[cfg(target_os = "macos")]
mod login;
mod methods;
mod output;
#[cfg(target_os = "macos")]
mod prompt;
#[cfg(target_os = "macos")]
mod setup;
#[cfg(target_os = "macos")]
mod store;
use output::Format;
pub(crate) mod schema;
use methods::METHODS;

pub(crate) fn known_word(word: &str) -> bool {
    matches!(
        word,
        "admin-reports"
            | "events"
            | "modelarmor"
            | "schema"
            | "+read"
            | "auth"
            | "status"
            | "export"
            | "logout"
            | "send"
            | "create"
            | "delete"
            | "update"
    ) || METHODS.iter().any(|m| m.id.split('.').any(|w| w == word))
}

impl Method {
    fn service(&self) -> &str {
        match self.id.split('.').next().unwrap_or_default() {
            "reports" => "admin",
            id => id,
        }
    }

    fn command(&self, words: &[&str]) -> bool {
        let Some((service, rest)) = words.split_first() else {
            return false;
        };
        self.accepts_service(service) && self.id.split('.').skip(1).eq(rest.iter().copied())
    }

    fn accepts_service(&self, service: &str) -> bool {
        match self.service() {
            "admin" => matches!(service, "reports" | "admin-reports"),
            "workspaceevents" => service == "events",
            other => service == other,
        }
    }

    fn valid_resource(&self, value: &str) -> bool {
        let mut segments = value.split('/');
        self.shape.split('/').all(|shape| {
            segments.next().is_some_and(|s| {
                if shape != "*" {
                    return s == shape;
                }
                !s.is_empty()
                    && !matches!(s, "." | "..")
                    && s.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
                    })
            })
        }) && segments.next().is_none()
    }

    fn cached(&self, dir: &Path) -> Option<Option<Json>> {
        let cache = dir
            .join("cache")
            .join(format!("{}_{}.json", self.service(), self.version));
        let fresh = cache
            .metadata()
            .ok()
            .and_then(|v| v.modified().ok())
            .is_some_and(|t| t.elapsed().unwrap_or_default() < TTL);
        if !fresh {
            return Some(None);
        }
        let doc = Json::parse_exact(&read_text(&cache, 8 * 1024 * 1024)?).ok()?;
        Some(Some(doc))
    }

    fn origin<'a>(&self, doc: &'a Json) -> Option<&'a str> {
        if doc.get_str("name")? != self.service() || doc.get_str("version")? != self.version {
            return None;
        }
        let root = doc.get_str("rootUrl")?;
        if root.strip_suffix('/')? != self.origin {
            return None;
        }
        Some(root)
    }

    fn definition<'a>(&self, doc: &'a Json) -> Option<&'a Json> {
        let root = self.origin(doc)?;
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
        // The CLI uses flatPath only if its placeholder names match
        // the declared parameters (e.g. presentationId vs presentationsId).
        let parameters = method
            .get("parameters")
            .map_or(Some(&[][..]), Json::as_object)?;
        let path = method
            .get_str("flatPath")
            .filter(|flat| {
                parameters
                    .iter()
                    .filter(|(_, p)| p.get_str("location") == Some("path"))
                    .all(|(k, _)| has_marker(flat, k))
            })
            .unwrap_or(method.get_str("path")?);
        let base = doc
            .get_str("baseUrl")
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!("{}{}", root, doc.get_str("servicePath").unwrap_or_default())
            });
        if format!("{base}{path}") != format!("{}/{}", self.origin, self.path) {
            return None;
        }
        Some(method)
    }

    /// The scope gws requests a token for: the method's first one.
    fn scope(&self, doc: &Json) -> Option<String> {
        let scopes = self.definition(doc)?.get("scopes")?.as_array()?;
        scopes.first()?.as_str().map(str::to_string)
    }

    fn matches(&self, doc: &Json, params: &Json) -> Option<()> {
        let method = self.definition(doc)?;
        let parameters = method
            .get("parameters")
            .map_or(Some(&[][..]), Json::as_object)?;
        for (k, def) in parameters {
            if def.get_bool("required") == Some(true) && params.get(k).is_none() {
                return None;
            }
            if def.get_str("location") == Some("path") && !has_marker(self.path, k) {
                return None;
            }
        }
        for (k, v) in params.as_object()? {
            if v.as_array().is_some()
                && !parameters
                    .iter()
                    .any(|(name, p)| name == k && p.get_bool("repeated") == Some(true))
            {
                return None;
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
            if k.is_empty()
                || !k
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
                || !seen.insert(k)
                || matches!(
                    k.as_str(),
                    "alt" | "callback" | "access_token" | "oauth_token" | "key" | "uploadType"
                )
                || !(scalar(v)
                    || v.as_array().is_some_and(|a| {
                        matches!(
                            k.as_str(),
                            "ranges"
                                | "labelIds"
                                | "metadataHeaders"
                                | "eventTypes"
                                | "privateExtendedProperty"
                                | "sharedExtendedProperty"
                                | "sources"
                                | "courseStates"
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
                if let Some(key) = k.strip_prefix('+') {
                    return params.get_str(key).is_some_and(|v| self.valid_resource(v));
                }
                params.get_str(k).is_some_and(|v| {
                    !v.is_empty() && !matches!(v, "." | "..") && !v.chars().any(char::is_control)
                })
            })
    }
}

fn has_marker(template: &str, k: &str) -> bool {
    template.contains(&format!("{{{k}}}")) || template.contains(&format!("{{+{k}}}"))
}

pub(super) struct Read {
    method: &'static Method,
    params: Json,
    paging: Option<Paging>,
    format: Format,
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
    if matches!(args,[service,helper,..] if service=="sheets" && helper=="+read") {
        let flags = Args::parse(&args[2..], &["--spreadsheet", "--range", "--format"], &[])?;
        if !flags.words.is_empty() {
            return None;
        }
        // gws 0.22.5's +read calls the values.get executor with the default
        // (JSON) printer, including when a valid global --format is supplied.
        Format::parse(flags.get("--format").unwrap_or("json"))?;
        let method = METHODS
            .iter()
            .find(|m| m.id == "sheets.spreadsheets.values.get")?;
        let mut fields = Vec::new();
        field(&mut fields, "spreadsheetId", flags.get("--spreadsheet")?);
        field(&mut fields, "range", flags.get("--range")?);
        let params = Json::Object(fields);
        return method.valid_params(&params).then_some(Read {
            method,
            params,
            paging: None,
            format: Format::Json,
        });
    }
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
    let method = METHODS.iter().find(|m| m.command(&a.words))?;
    let format = Format::parse(a.get("--format").unwrap_or("json"))?;
    if a.get("--api-version").is_some_and(|v| v != method.version) {
        return None;
    }
    let params = Json::parse_exact(a.get("--params").unwrap_or("{}")).ok()?;
    if paging.is_some() && params.get("pageToken").is_some() {
        return None;
    }
    method.valid_params(&params).then_some(Read {
        method,
        params,
        paging,
        format,
    })
}

fn config_json(path: &Path) -> Option<Json> {
    Json::parse_exact(&read_text(path, 1024 * 1024)?).ok()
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

fn config_dir(env: &Env<'_>) -> Option<PathBuf> {
    if let Some(dir) = env.get("GOOGLE_WORKSPACE_CLI_CONFIG_DIR") {
        return (!dir.is_empty()).then(|| PathBuf::from(dir));
    }
    let home = Path::new(env.nonempty("HOME")?);
    let dir = home.join(".config/gws");
    #[cfg(target_os = "macos")]
    if !dir.try_exists().ok()? {
        let legacy = home.join("Library/Application Support/gws");
        if legacy.try_exists().ok()? {
            return Some(legacy);
        }
    }
    Some(dir)
}

fn custom_output(env: &Env<'_>) -> bool {
    crate::sys::isatty(1)
        || [
            "GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE",
            "GWS_SANITIZE_TEMPLATE",
            "GOOGLE_WORKSPACE_CLI_SANITIZE_MODE",
            "GOOGLE_WORKSPACE_CLI_LOG",
            "GOOGLE_WORKSPACE_CLI_LOG_FILE",
        ]
        .iter()
        .any(|s| env.get(s).is_some())
        || dotenv_may_apply()
}

/// gws 0.22.5 loads the first `.env` file found from its current directory
/// upwards. Rush does not parse it: a file which may configure gws, or which
/// cannot be checked, stays with the original command.
fn dotenv_may_apply() -> bool {
    let Ok(cwd) = std::env::current_dir() else {
        return true;
    };
    for dir in cwd.ancestors() {
        let file = dir.join(".env");
        match file.metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return read_bytes(&file, 1024 * 1024).is_none_or(|d| names_gws_setting(&d)),
        }
    }
    false
}

/// A deliberately coarse text check, so comments and values also match.
fn names_gws_setting(data: &[u8]) -> bool {
    let text = data.to_ascii_lowercase();
    ["GOOGLE_", "GWS_"].iter().chain(TRANSPORT).any(|name| {
        let name = name.to_ascii_lowercase();
        text.windows(name.len()).any(|w| w == name.as_bytes())
    })
}

pub(super) fn run(read: Read, env: &Env<'_>) -> Option<CliOutput> {
    if custom_output(env) {
        return None;
    }
    let dir = config_dir(env)?;
    let m = read.method;
    let cached = m.cached(&dir)?;
    let fresh = cached.is_some();
    let mut scope = None;
    if let Some(doc) = cached {
        m.matches(&doc, &read.params)?;
        scope = m.scope(&doc);
    }
    let (token, notice) = match token(env, scope.as_deref()) {
        Ok(found) => found,
        Err(reported) => return reported,
    };
    let mut fields = vec![
        ("params".into(), read.params),
        ("discovered".into(), Json::Bool(fresh)),
    ];
    field(&mut fields, "op", "gws_read");
    field(&mut fields, "method", m.id);
    field(&mut fields, "token", &token);
    if let Some(project) = quota(env, &dir) {
        field(&mut fields, "quota", &project)
    }
    let mut output = match read.paging {
        Some(paging) => pages(fields, paging, read.format, env)?,
        None => {
            let mut output = rpc(fields, env)?;
            if output.status == 0 && read.format != Format::Json {
                let page = Json::parse_exact(std::str::from_utf8(&output.stdout).ok()?).ok()?;
                output.stdout = read.format.render(&page, None)?;
            }
            output
        }
    };
    output.stderr.splice(0..0, notice.into_bytes());
    Some(output)
}

/// The access token for a read, and what obtaining it printed. `Err` is the
/// outcome of the read: an error to report, or nothing to leave it to gws.
#[cfg(target_os = "macos")]
fn token(env: &Env<'_>, scope: Option<&str>) -> Result<(String, String), Option<CliOutput>> {
    account::access_token(env, scope).map_err(|failure| match failure {
        account::Failure::Fallback => None,
        account::Failure::Undecryptable(before, message) => {
            Some(auth::failure(env, before, 401, &message))
        }
    })
}

#[cfg(not(target_os = "macos"))]
fn token(env: &Env<'_>, _: Option<&str>) -> Result<(String, String), Option<CliOutput>> {
    let token = env.nonempty("GOOGLE_WORKSPACE_CLI_TOKEN").ok_or(None)?;
    Ok((token.to_string(), String::new()))
}

/// Use one RPC per page. A slow consumer applies backpressure to this
/// client, never to a pooled daemon worker. The first output commits us
/// to this implementation even if the daemon subsequently disappears.
fn pages(
    mut fields: super::Fields,
    paging: Paging,
    format: Format,
    env: &Env<'_>,
) -> Option<CliOutput> {
    let mut seen = std::collections::HashSet::new();
    for index in 0..paging.limit {
        let Some(mut output) = rpc(fields.clone(), env) else {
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
            .and_then(|s| Json::parse_exact(s).map_err(|_| ()))
        else {
            return Some(super::local(
                1,
                String::new(),
                "rush: invalid Workspace page\n".into(),
            ));
        };
        let Some(bytes) = format.render(&page, Some(index == 0)) else {
            if index == 0 {
                return None;
            }
            output.status = 1;
            output.stdout.clear();
            output.stderr = b"rush: unsupported Workspace page format\n".to_vec();
            return Some(output);
        };
        output.stdout = bytes;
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
    // gws escapes all non-alphanumerics in path segments. In reserved
    // expansions only the already validated separators survive.
    fn path_value(input: &str, reserved: bool) -> String {
        use std::fmt::Write;
        let mut out = String::with_capacity(input.len());
        for b in input.bytes() {
            if b.is_ascii_alphanumeric() || (reserved && b == b'/') {
                out.push(b as char)
            } else {
                let _ = write!(out, "%{b:02X}");
            }
        }
        out
    }

    fn query_value(input: &str) -> String {
        encode(input)
            .replace("%20", "+")
            .replace('~', "%7E")
            .replace("%2A", "*")
    }

    pub(super) fn url(m: &Method, base: &str, params: &Json) -> Option<String> {
        let mut path = m.path.to_string();
        let mut query = Vec::new();
        for (key, v) in params.as_object()? {
            if has_marker(m.path, key) {
                let plus = format!("{{+{key}}}");
                let reserved = m.path.contains(&plus);
                let marker = if reserved { plus } else { format!("{{{key}}}") };
                path = path.replace(&marker, &path_value(v.as_str()?, reserved));
                continue;
            }
            for value in v.as_array().unwrap_or(std::slice::from_ref(v)) {
                let s = value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_json_string());
                query.push(format!("{}={}", query_value(key), query_value(&s)));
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
            url.push_str(&query_value(token));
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
            Err(e) if e.status == 0 && e.body == Json::Null => return None,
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
                field(&mut fields, "message", &e.message());
                field(&mut fields, "reason", reason);
                http::result(
                    if status == 0 { 5 } else { 1 },
                    http::pretty(Json::Object(vec![("error".into(), Json::Object(fields))])),
                    if status == 0 {
                        String::new()
                    } else {
                        format!("error[api]: {}\n", e.message())
                    },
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
        let spec = r#"{"name":"drive","version":"v3","rootUrl":"https://www.googleapis.com/","baseUrl":"https://www.googleapis.com/drive/v3/","resources":{"files":{"methods":{"get":{"id":"drive.files.get","httpMethod":"GET","path":"files/{fileId}","parameters":{"fileId":{"required":true},"ranges":{"repeated":false}}}}}}}"#;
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
            spec.replace("rootUrl", "missingRoot"),
            spec.replacen("www.googleapis.com", "example.invalid", 1),
        ] {
            assert!(method
                .matches(&Json::parse(&bad).unwrap(), &params)
                .is_none());
        }
    }

    #[test]
    fn every_accepted_method_matches_a_discovery_fixture() {
        let cases = Json::parse(include_str!(
            "../../tests/fixtures/google/workspace/methods.json"
        ))
        .unwrap();
        let rows = cases.as_array().unwrap();
        assert_eq!(rows.len(), METHODS.len());
        let mut seen = std::collections::HashSet::new();
        for row in rows {
            let id = row.get_str("method").unwrap();
            assert!(seen.insert(id), "{id}");
            let mut argv = row
                .get_str("command")
                .unwrap()
                .split('.')
                .map(str::to_string)
                .collect::<Vec<_>>();
            let params = row.get("params").unwrap();
            argv.extend(["--params".into(), params.to_json_string()]);
            let read = parse(&argv).unwrap_or_else(|| panic!("{argv:?}"));
            let m = read.method;
            assert_eq!(m.id, id);
            assert_eq!(Some(m.version), row.get_str("version"));
            assert_eq!(Some(m.service()), row.get_str("service"));
            assert_eq!(
                format!("{}/{}", m.origin, m.path),
                format!(
                    "{}{}",
                    row.get_str("base").unwrap(),
                    row.get_str("path").unwrap()
                )
            );
            let mut names = id.split_once('.').unwrap().1.rsplit('.');
            let mut method = vec![
                ("id".into(), Json::Str(id.into())),
                ("httpMethod".into(), Json::Str("GET".into())),
            ];
            for key in ["path", "flatPath"] {
                if let Some(v) = row.get(key) {
                    method.push((key.into(), v.clone()))
                }
            }
            let mut parameters = Vec::new();
            for (k, _) in params.as_object().unwrap() {
                let location = if has_marker(m.path, k) {
                    "path"
                } else {
                    "query"
                };
                parameters.push((
                    k.clone(),
                    Json::Object(vec![
                        ("location".into(), Json::Str(location.into())),
                        ("required".into(), Json::Bool(location == "path")),
                    ]),
                ));
            }
            method.push(("parameters".into(), Json::Object(parameters)));
            let wrapper = |key: &str, name: &str, value| {
                vec![(key.into(), Json::Object(vec![(name.into(), value)]))]
            };
            let mut level = wrapper("methods", names.next().unwrap(), Json::Object(method));
            for name in names {
                level = wrapper("resources", name, Json::Object(level))
            }
            field(&mut level, "name", m.service());
            field(&mut level, "version", m.version);
            field(&mut level, "rootUrl", &format!("{}/", m.origin));
            field(&mut level, "baseUrl", row.get_str("base").unwrap());
            assert!(m.matches(&Json::Object(level), params).is_some(), "{id}");
            if !m.shape.is_empty() {
                assert!(!m.valid_resource(".."));
                assert!(!m.valid_resource("/"));
                assert!(!m.valid_resource("bad?query"));
            }
        }
    }

    #[test]
    fn reserved_fields_are_scoped_and_helper_only_services_stay_external() {
        for value in [
            "spaces/a/../b",
            "rooms/demo",
            "spaces/demo/messages/hello",
            "spaces/",
            "spaces/demo%2Fb",
            "spaces/a?token",
            "spaces/..",
            "spaces/秘密",
            "spaces/test#fragment",
        ] {
            let args = vec![
                "chat".into(),
                "spaces".into(),
                "get".into(),
                "--params".into(),
                format!(r#"{{"name":"{value}"}}"#),
            ];
            assert!(parse(&args).is_none(), "{value}");
        }
        for cmd in [
            "modelarmor projects locations templates list",
            "modelarmor +sanitize-prompt",
            "script projects updateContent",
            "workflow help",
            "drive files create",
            "workspaceevents subscriptions list",
            "events subscriptions delete",
            "drive files list --format xml",
            "",
        ] {
            let argv = cmd
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            assert!(parse(&argv).is_none(), "{cmd}");
        }
        assert!(!known_word("not-a-command"));
        assert!(known_word("spaces"));
        assert!(known_word("admin-reports"));
        let read = METHODS
            .iter()
            .find(|m| m.id == "reports.activities.list")
            .unwrap();
        assert!(read.command(&["reports", "activities", "list"]));
        assert!(!read.command(&["admin", "activities", "list"]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn path_encoding_matches_gws_and_keeps_query_values_separate() {
        for (id, json, expected) in [
            (
                "drive.files.get",
                r#"{"fileId":"A-B_1./測","fields":"id, name*~"}"#,
                "drive/v3/files/A%2DB%5F1%2E%2F%E6%B8%AC?fields=id%2C+name*%7E",
            ),
            (
                "chat.spaces.messages.get",
                r#"{"name":"spaces/test_id/messages/msg.id"}"#,
                "v1/spaces/test%5Fid/messages/msg%2Eid",
            ),
            (
                "gmail.users.messages.list",
                r#"{"userId":"me","q":"x+y","labelIds":["test","test2"]}"#,
                "gmail/v1/users/me/messages?labelIds=test&labelIds=test2&q=x%2By",
            ),
            (
                "sheets.spreadsheets.values.get",
                r#"{"spreadsheetId":"id","range":"A1:B5"}"#,
                "v4/spreadsheets/id/values/A1%3AB5",
            ),
        ] {
            let m = METHODS.iter().find(|m| m.id == id).unwrap();
            let params = Json::parse(json).unwrap();
            assert!(m.valid_params(&params));
            assert_eq!(
                daemon::url(m, m.origin, &params).unwrap(),
                format!("{}/{expected}", m.origin)
            );
        }
        let method = &METHODS[1];
        for bad in [
            r#"{"fileId":"test","key":"x"}"#,
            r#"{"fileId":"test","{fileId}":"x"}"#,
            r#"{"fileId":"test","alt":"media"}"#,
            r#"{"fileId":"test","other":[]}"#,
        ] {
            assert!(!method.valid_params(&Json::parse(bad).unwrap()));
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

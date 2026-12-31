//! Running a `GET` method as gws 0.22.5 does. Ported in part from gws
//! (Apache-2.0, Copyright 2026 Google LLC):
//! crates/google-workspace-cli/src/executor.rs and
//! crates/google-workspace/src/validate.rs.
use super::cli::Matches;
use super::discovery::{self, Mock};
use super::output::Format;
use super::report::{dangerous, printable, Failure};
use super::sanitize::{self, SanitizeConfig};
use super::value::{self, Value};
use super::{account, auth};
use crate::curl_ffi::{ApiOptions, CurlClient, StreamOptions};
use crate::google::{rpc, CliOutput, Env};
use crate::ipc::{Json, RPC_LIMIT};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// The largest download held in memory; a larger one is left to the original.
const DOWNLOAD: usize = 256 * 1024 * 1024;

pub(super) enum Stop {
    /// Leave the command to the original, with what Rush cannot handle.
    /// Only before anything was printed.
    Original(Cow<'static, str>),
    Failed(Failure),
    /// Already a complete result.
    Done(CliOutput),
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Stop {
        Stop::Failed(failure)
    }
}

fn invalid(message: impl Into<String>) -> Failure {
    Failure::Validation(message.into())
}

/// Zero-width, direction and control characters are not allowed in a path.
fn safe_text(text: &str, flag: &str) -> Result<(), Failure> {
    for c in text.chars() {
        if c.is_control() {
            return Err(invalid(format!(
                "{flag} contains invalid control characters"
            )));
        }
        if dangerous(c) {
            return Err(invalid(format!(
                "{flag} contains invalid Unicode characters"
            )));
        }
    }
    Ok(())
}

/// The canonical form of a path which must stay under the current directory.
pub(super) fn inside_cwd(text: &str, flag: &str) -> Result<PathBuf, Failure> {
    safe_text(text, flag)?;
    let failed = |what: &str, e: std::io::Error| invalid(format!("{what}: {e}"));
    let cwd =
        std::env::current_dir().map_err(|e| failed("Failed to determine current directory", e))?;
    let resolved = cwd.join(text);
    let canonical = if resolved.exists() {
        resolved
            .canonicalize()
            .map_err(|e| failed(&format!("Failed to resolve {flag} '{text}'"), e))?
    } else {
        let mut at = resolved.as_path();
        let mut rest = Vec::new();
        while !at.exists() {
            let (Some(name), Some(parent)) = (at.file_name(), at.parent()) else {
                return Err(invalid(format!(
                    "Cannot resolve path '{}'",
                    resolved.display()
                )));
            };
            rest.push(name);
            at = parent;
        }
        let mut out = at
            .canonicalize()
            .map_err(|e| failed("Failed to canonicalize path", e))?;
        out.extend(rest.into_iter().rev());
        let mut plain = PathBuf::new();
        for part in out.components() {
            match part {
                Component::ParentDir => {
                    plain.pop();
                }
                Component::CurDir => {}
                other => plain.push(other),
            }
        }
        plain
    };
    let root = cwd
        .canonicalize()
        .map_err(|e| failed("Failed to canonicalize current directory", e))?;
    if !canonical.starts_with(root) {
        return Err(invalid(format!(
            "{flag} '{text}' resolves to '{}' which is outside the current directory",
            canonical.display()
        )));
    }
    Ok(canonical)
}

fn encode(text: &str, out: &mut String, keep: &[u8], space: Option<char>) {
    use std::fmt::Write;
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || keep.contains(&b) {
            out.push(b as char);
        } else if let (b' ', Some(plus)) = (b, space) {
            out.push(plus);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
}

fn as_text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.compact(), str::to_string)
}

/// A `{+name}` value may span path segments, but not escape them.
pub(super) fn resource_name(text: &str) -> Result<(), Failure> {
    let rule = if text.is_empty() {
        return Err(invalid("Resource name must not be empty"));
    } else if text.split('/').any(|s| s == "..") {
        "must not contain path traversal ('..') segments"
    } else if text.chars().any(|c| c.is_control() || dangerous(c)) {
        "contains invalid characters"
    } else if text.contains(['?', '#']) {
        "must not contain '?' or '#'"
    } else if text.contains('%') {
        "must not contain '%' (URL encoding bypass attempt)"
    } else {
        return Ok(());
    };
    Err(invalid(format!("Resource name {rule}: {text}")))
}

/// The `{name}` and `{+name}` markers of a template, with their spans.
fn markers(template: &str) -> Vec<(usize, usize, bool, &str)> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(open) = template[at..].find('{').map(|i| i + at) {
        let Some(close) = template[open..].find('}').map(|i| i + open) else {
            break;
        };
        let inner = &template[open + 1..close];
        let name = inner.strip_prefix('+');
        found.push((open, close + 1, name.is_some(), name.unwrap_or(inner)));
        at = close + 1;
    }
    found
}

#[derive(Debug)]
struct Request {
    /// Without the query.
    url: String,
    query: Vec<(String, String)>,
}

impl Request {
    /// The URL sent, with optional extra query parameter(s).
    fn full(&self, page: Option<&str>, upload_multipart: bool) -> String {
        let mut out = self.url.clone();
        let page_param = page.map(|p| ("pageToken".to_string(), p.to_string()));
        let upload_param =
            upload_multipart.then(|| ("uploadType".to_string(), "multipart".to_string()));
        for (i, (key, value)) in self
            .query
            .iter()
            .chain(page_param.as_ref())
            .chain(upload_param.as_ref())
            .enumerate()
        {
            out.push(if i == 0 && !out.contains('?') {
                '?'
            } else {
                '&'
            });
            encode(key, &mut out, b"*-._", Some('+'));
            out.push('=');
            encode(value, &mut out, b"*-._", Some('+'));
        }
        out
    }
}

/// Where the document sends this method, before any parameter is read.
fn base(doc: &Value) -> String {
    doc.str_at("baseUrl").map_or_else(
        || {
            let root = doc.str_at("rootUrl").unwrap_or_default();
            format!("{root}{}", doc.str_at("servicePath").unwrap_or_default())
        },
        str::to_string,
    )
}

fn template(method: &Value) -> &str {
    let path = method.str_at("path").unwrap_or_default();
    let Some(flat) = method.str_at("flatPath") else {
        return path;
    };
    let names: Vec<&str> = markers(flat).iter().map(|m| m.3).collect();
    let all = method
        .entries("parameters")
        .filter(|(_, p)| p.str_at("location") == Some("path"))
        .all(|(name, _)| names.contains(&name.as_str()));
    if all {
        flat
    } else {
        path
    }
}

fn render_template(
    template: &str,
    params: &BTreeMap<String, Value>,
    out: &mut String,
) -> Result<(), Failure> {
    let mut at = 0;
    for (start, end, reserved, name) in markers(template) {
        out.push_str(&template[at..start]);
        at = end;
        let Some(value) = params.get(name) else {
            out.push_str(&template[start..end]);
            continue;
        };
        let text = as_text(value);
        if reserved {
            resource_name(&text)?;
            encode(&text, out, b"/", None);
        } else {
            encode(&text, out, b"", None);
        }
    }
    out.push_str(&template[at..]);
    Ok(())
}

fn upload_endpoint(method: &Value) -> Result<&str, Failure> {
    method
        .get("mediaUpload")
        .and_then(|mu| mu.get("protocols"))
        .and_then(|p| p.get("simple"))
        .and_then(|s| s.str_at("path"))
        .ok_or_else(|| {
            invalid("Method supports media upload but no upload path found in Discovery Document")
        })
}

fn request(
    doc: &Value,
    method: &Value,
    params: &BTreeMap<String, Value>,
    is_upload: bool,
    warnings: &mut String,
) -> Result<Request, Failure> {
    let definitions: BTreeMap<&str, &Value> = method
        .entries("parameters")
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    let is_path =
        |name: &str| definitions.get(name).and_then(|d| d.str_at("location")) == Some("path");
    let required = |name: &str| definitions.get(name).is_some_and(|d| d.flag("required"));
    for name in method
        .get("parameterOrder")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = name.as_str().unwrap_or_default();
        if required(name) && is_path(name) && !params.contains_key(name) {
            return Err(invalid(format!(
                "Required path parameter {name} is missing. Provide it via --params"
            )));
        }
    }
    if let Some(name) = definitions
        .keys()
        .find(|name| required(name) && !params.contains_key(**name))
    {
        return Err(invalid(format!(
            "Required parameter '{name}' is missing. Provide it via --params"
        )));
    }
    let template = template(method);
    let found = markers(template);
    let mut query = Vec::new();
    for (key, value) in params {
        if found.iter().any(|m| m.3 == key) {
            continue;
        }
        if is_path(key) {
            return Err(invalid(format!(
                "Path parameter '{key}' was provided but is not present in URL template '{template}'"
            )));
        }
        let repeated = definitions
            .get(key.as_str())
            .is_some_and(|d| d.flag("repeated"));
        match value.as_array() {
            Some(items) if repeated => {
                query.extend(items.iter().map(|v| (key.clone(), as_text(v))));
                continue;
            }
            Some(_) => warnings.push_str(&format!(
                "Warning: parameter '{key}' is not marked as repeated; array value will be stringified. Use `gws schema` to check which parameters accept arrays.\n"
            )),
            None => {}
        }
        query.push((key.clone(), as_text(value)));
    }
    let mut url = if is_upload {
        let endpoint = upload_endpoint(method)?;
        let mut out = doc
            .str_at("rootUrl")
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_string();
        render_template(endpoint, params, &mut out)?;
        out
    } else {
        let mut out = base(doc);
        render_template(template, params, &mut out)?;
        out
    };
    if url.is_empty() {
        url = base(doc);
    }
    Ok(Request { url, query })
}

/// Validates a JSON request body against a Discovery Document schema.
/// Ported from gws (Apache-2.0, Copyright 2026 Google LLC):
/// crates/google-workspace-cli/src/executor.rs.
fn validate_body_against_schema(
    body: &Value,
    schema_name: &str,
    doc: &Value,
) -> Result<(), Failure> {
    let mut errors = Vec::new();
    validate_value(body, schema_name, doc, "$", 0, &mut errors);
    if !errors.is_empty() {
        return Err(invalid(format!(
            "Request body failed schema validation:\n- {}",
            errors.join("\n- ")
        )));
    }
    Ok(())
}

fn value_type_name(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Float(_) => "number (float)",
        Value::Unsigned(_) | Value::Signed(_) => "integer",
        Value::Str(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn validate_value(
    value: &Value,
    schema_name: &str,
    doc: &Value,
    path: &str,
    depth: usize,
    errors: &mut Vec<String>,
) {
    if depth > 64 {
        return;
    }
    let Some(schema) = doc.get("schemas").and_then(|s| s.get(schema_name)) else {
        errors.push(format!("{path}: Schema '{schema_name}' not found"));
        return;
    };
    let props = schema.get("properties").and_then(Value::as_object);
    if schema.str_at("type") == Some("object") || props.is_some_and(|p| !p.is_empty()) {
        if let Value::Object(obj) = value {
            let empty = BTreeMap::new();
            let required = schema
                .get("required")
                .and_then(Value::as_array)
                .unwrap_or(&[]);
            validate_properties(
                obj,
                props.unwrap_or(&empty),
                required,
                doc,
                path,
                depth + 1,
                errors,
            );
        } else {
            errors.push(format!("{path}: Expected object"));
        }
    }
}

fn validate_properties(
    obj: &BTreeMap<String, Value>,
    properties: &BTreeMap<String, Value>,
    required: &[Value],
    doc: &Value,
    path: &str,
    depth: usize,
    errors: &mut Vec<String>,
) {
    for req_key in required.iter().filter_map(Value::as_str) {
        if !obj.contains_key(req_key) {
            errors.push(format!("{path}: Missing required property '{req_key}'"));
        }
    }
    for (key, val) in obj {
        let current_path = if path == "$" {
            key.clone()
        } else {
            format!("{path}.{key}")
        };
        let Some(prop_schema) = properties.get(key) else {
            let valid_keys: Vec<&str> = properties.keys().map(String::as_str).collect();
            errors.push(format!(
                "{current_path}: Unknown property. Valid properties: {valid_keys:?}"
            ));
            continue;
        };
        validate_property(val, prop_schema, doc, &current_path, depth, errors);
    }
}

fn validate_property(
    value: &Value,
    prop_schema: &Value,
    doc: &Value,
    path: &str,
    depth: usize,
    errors: &mut Vec<String>,
) {
    if depth > 64 {
        return;
    }
    if let Some(ref_name) = prop_schema.str_at("$ref") {
        validate_value(value, ref_name, doc, path, depth + 1, errors);
        return;
    }
    if let Some(expected_type) = prop_schema.str_at("type") {
        let matches = matches!(
            (expected_type, value),
            ("string", Value::Str(_))
                | ("integer", Value::Unsigned(_) | Value::Signed(_))
                | (
                    "number",
                    Value::Unsigned(_) | Value::Signed(_) | Value::Float(_)
                )
                | ("boolean", Value::Bool(_))
                | ("array", Value::Array(_))
                | ("object", Value::Object(_))
                | ("any", _)
        );
        if !matches {
            errors.push(format!(
                "{path}: Expected type '{expected_type}', found {}",
                value_type_name(value)
            ));
            return;
        }
    }
    if prop_schema.str_at("type") == Some("array") {
        if let (Some(items_schema), Value::Array(arr)) = (prop_schema.get("items"), value) {
            for (i, item) in arr.iter().enumerate() {
                validate_property(
                    item,
                    items_schema,
                    doc,
                    &format!("{path}[{i}]"),
                    depth + 1,
                    errors,
                );
            }
        }
    }
    if prop_schema.str_at("type") == Some("object") {
        if let (Some(props), Value::Object(obj)) = (
            prop_schema
                .get("properties")
                .and_then(Value::as_object)
                .filter(|p| !p.is_empty()),
            value,
        ) {
            validate_properties(obj, props, &[], doc, path, depth + 1, errors);
        }
    }
    if let (Some(enum_values), Value::Str(s)) =
        (prop_schema.get("enum").and_then(Value::as_array), value)
    {
        let allowed: Vec<&str> = enum_values.iter().filter_map(Value::as_str).collect();
        if !allowed.contains(&s.as_str()) {
            errors.push(format!(
                "{path}: Value '{s}' is not a valid enum member. Valid options: {allowed:?}"
            ));
        }
    }
}

fn http_timeout_ms(env: &Env<'_>) -> u32 {
    if cfg!(debug_assertions) {
        if let Some(ms) = env
            .get("RUSH_TEST_RPC_TIMEOUT_MS")
            .and_then(|v| v.parse::<u32>().ok())
        {
            return ms.clamp(1, 30_000);
        }
    }
    30_000
}

/// Why there is no reply.
enum Unsent {
    /// The daemon took the request and its answer was lost; it is not repeated.
    Lost(CliOutput),
    Failed(String),
    /// A write was started and its outcome is unknown; never retry or fall back.
    Uncertain(String),
}

impl From<String> for Unsent {
    fn from(error: String) -> Unsent {
        Unsent::Failed(error)
    }
}

struct Reply {
    status: u16,
    content_type: String,
    body: Vec<u8>,
}

struct Credentials {
    token: Option<String>,
    quota: Option<String>,
}

impl Credentials {
    fn headers(&self) -> Vec<String> {
        headers(self.token.as_deref(), self.quota.as_deref())
    }
}

fn headers(token: Option<&str>, quota: Option<&str>) -> Vec<String> {
    api_headers(token, quota)
}

pub(super) fn api_headers(token: Option<&str>, quota: Option<&str>) -> Vec<String> {
    let mut out = vec![
        "Accept: */*".to_string(),
        "x-goog-api-client: gl-rust/google-workspace-0.22.5".to_string(),
    ];
    out.extend(discovery::HEADERS.map(str::to_string));
    out.extend(token.map(|t| format!("Authorization: Bearer {t}")));
    out.extend(quota.map(|q| format!("x-goog-user-project: {q}")));
    out
}

fn extension_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "txt" | "log" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "xml" => "text/xml",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "zip" => "application/zip",
        "gz" | "gzip" => "application/gzip",
        "tar" => "application/x-tar",
        "7z" => "application/x-7z-compressed",
        "rar" => "application/vnd.rar",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        "rtf" => "application/rtf",
        "yaml" | "yml" => "application/yaml",
        "toml" => "application/toml",
        "eml" => "message/rfc822",
        "sh" => "application/x-sh",
        "py" => "text/x-python",
        "rs" => "text/x-rust",
        "go" => "text/x-go",
        "java" => "text/x-java-source",
        "c" | "h" => "text/x-c",
        "cpp" | "cc" | "cxx" => "text/x-c++",
        "ts" | "tsx" => "text/typescript",
        "sql" => "application/sql",
        _ => return None,
    })
}

/// Priority matches gws 0.22.5: `--upload-content-type` > file extension >
/// metadata `mimeType` > `application/octet-stream`, stripping control chars.
fn resolve_upload_mime(
    explicit: Option<&str>,
    upload_path: &Path,
    metadata: Option<&Value>,
) -> String {
    let raw = explicit
        .map(str::to_string)
        .or_else(|| extension_mime(upload_path).map(str::to_string))
        .or_else(|| {
            metadata
                .and_then(|m| m.str_at("mimeType"))
                .map(str::to_string)
        })
        .unwrap_or_else(|| "application/octet-stream".to_string());
    let clean: String = raw.chars().filter(|c| !c.is_control()).collect();
    if clean.is_empty() {
        "application/octet-stream".to_string()
    } else {
        clean
    }
}

/// Streams `preamble + file + postamble` in O(64 KiB) memory for libcurl's
/// `CURLOPT_READFUNCTION`.
struct MultipartReader {
    preamble: Vec<u8>,
    pre_pos: usize,
    file: std::fs::File,
    file_done: bool,
    postamble: Vec<u8>,
    post_pos: usize,
}

impl Read for MultipartReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.pre_pos < self.preamble.len() {
            let n = (self.preamble.len() - self.pre_pos).min(buf.len());
            buf[..n].copy_from_slice(&self.preamble[self.pre_pos..self.pre_pos + n]);
            self.pre_pos += n;
            return Ok(n);
        }
        if !self.file_done {
            let n = self.file.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            self.file_done = true;
        }
        if self.post_pos < self.postamble.len() {
            let n = (self.postamble.len() - self.post_pos).min(buf.len());
            buf[..n].copy_from_slice(&self.postamble[self.post_pos..self.post_pos + n]);
            self.post_pos += n;
            return Ok(n);
        }
        Ok(0)
    }
}

fn multipart_boundary() -> Result<String, Failure> {
    let mut noise = [0u8; 8];
    // SAFETY: buffer length matches the length argument.
    if unsafe { libc::getentropy(noise.as_mut_ptr().cast(), noise.len()) } != 0 {
        let message = format!(
            "Failed to generate multipart boundary: {}",
            std::io::Error::last_os_error()
        );
        return Err(Failure::Internal {
            short: "Failed to generate multipart boundary".into(),
            message,
        });
    }
    Ok(format!("gws_boundary_{:016x}", u64::from_ne_bytes(noise)))
}

fn open_upload_file(path: &Path) -> Result<(std::fs::File, u64), Failure> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| {
            invalid(format!(
                "Failed to get metadata for upload file '{}': {e}",
                path.display()
            ))
        })?;
    let meta = file.metadata().map_err(|e| {
        invalid(format!(
            "Failed to get metadata for upload file '{}': {e}",
            path.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(invalid(format!(
            "Upload path '{}' is not a regular file",
            path.display()
        )));
    }
    Ok((file, meta.len()))
}

fn send_http(
    client: &mut CurlClient,
    method: &str,
    url: &str,
    headers: &[String],
    body: Option<&[u8]>,
    limit: usize,
    timeout_ms: u32,
) -> Result<Reply, String> {
    let options = ApiOptions {
        max_bytes: limit,
        timeout_ms,
        ca_pem: None,
    };
    let response = client.api_request(method, url, headers, body, options)?;
    let content_type = response
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map_or_else(String::new, |(_, v)| v.trim().to_string());
    Ok(Reply {
        status: response.status,
        content_type,
        body: response.body,
    })
}

fn get(
    client: &mut CurlClient,
    url: &str,
    headers: &[String],
    limit: usize,
) -> Result<Reply, String> {
    send_http(client, "GET", url, headers, None, limit, 30_000)
}

fn textual(content_type: &str) -> bool {
    content_type.is_empty()
        || content_type.contains("application/json")
        || content_type.contains("text/json")
}

/// The daemon's half: one GET to a Google API host. A body which is not text
/// stays with the client, which asks again itself.
pub(in crate::google) fn serve(req: &Json, client: &mut CurlClient) -> Option<Json> {
    let mock = std::env::var("RUSH_GWS_API_BASE").ok();
    let url = Mock::from(mock.as_deref()).route(req.get_str("url")?)?;
    let headers = headers(req.get_str("token"), req.get_str("quota"));
    let reply = get(client, &url, &headers, RPC_LIMIT / 2).ok()?;
    let body = String::from_utf8(reply.body).ok()?;
    if (200..300).contains(&reply.status) && !textual(&reply.content_type) {
        return None;
    }
    Some(crate::google::http::result(
        i32::from(reply.status),
        body,
        reply.content_type,
    ))
}

/// The daemon's half for writes (`op: "gws_write"`). Validates inputs before
/// sending; once the HTTP request starts, NEVER returns `None` (`fallback`) so
/// the client will never retry or hand the write back to the original.
pub(in crate::google) fn serve_write(req: &Json, client: &mut CurlClient) -> Option<Json> {
    let method = req.get_str("method")?;
    if !matches!(method, "POST" | "PUT" | "PATCH" | "DELETE") {
        return None;
    }
    let mock = std::env::var("RUSH_GWS_API_BASE").ok();
    let url = Mock::from(mock.as_deref()).route(req.get_str("url")?)?;
    let body = req.get_str("body").map(str::as_bytes);
    let mut hdrs = headers(req.get_str("token"), req.get_str("quota"));
    if body.is_some() {
        hdrs.push("Content-Type: application/json".into());
    }
    let timeout_ms = if cfg!(debug_assertions) {
        req.get_u64("timeout_ms")
            .map(|v| (v as u32).clamp(1, 30_000))
            .unwrap_or(30_000)
    } else {
        30_000
    };
    let reply = match send_http(client, method, &url, &hdrs, body, RPC_LIMIT / 2, timeout_ms) {
        Ok(reply) => reply,
        Err(err) => return Some(crate::google::http::result(0, String::new(), err)),
    };
    match String::from_utf8(reply.body) {
        Ok(text) => Some(crate::google::http::result(
            i32::from(reply.status),
            text,
            reply.content_type,
        )),
        Err(_) => Some(crate::google::http::result(
            0,
            String::new(),
            "non-UTF-8 response after write".into(),
        )),
    }
}

struct Sender<'a, 'e> {
    env: &'a Env<'e>,
    credentials: Credentials,
    mock: Mock,
    /// A download is not worth fetching twice to find out it is not text.
    download: bool,
    client: Option<CurlClient>,
}

impl Sender<'_, '_> {
    fn send(&mut self, url: &str) -> Result<Reply, Unsent> {
        if !self.download {
            let mut fields = Vec::new();
            crate::google::field(&mut fields, "op", "gws_read");
            crate::google::field(&mut fields, "url", url);
            if let Some(token) = &self.credentials.token {
                crate::google::field(&mut fields, "token", token);
            }
            if let Some(quota) = &self.credentials.quota {
                crate::google::field(&mut fields, "quota", quota);
            }
            if let Some(out) = rpc(fields, self.env) {
                if out.status < 100 {
                    return Err(Unsent::Lost(out));
                }
                return Ok(Reply {
                    status: out.status as u16,
                    content_type: String::from_utf8_lossy(&out.stderr).into_owned(),
                    body: out.stdout,
                });
            }
        }
        let url = self
            .mock
            .route(url)
            .ok_or("no permitted route".to_string())?;
        if self.client.is_none() {
            self.client = Some(CurlClient::new()?);
        }
        let client = self.client.as_mut().ok_or("no HTTP client".to_string())?;
        Ok(get(client, &url, &self.credentials.headers(), DOWNLOAD)?)
    }

    /// Sends one non-GET request. Uses the dedicated `gws_write` RPC when
    /// available and the body fits, otherwise sends once directly in-process.
    /// Never retries after sending begins.
    fn send_write(&mut self, method: &str, url: &str, body: Option<&str>) -> Result<Reply, Unsent> {
        let timeout_ms = http_timeout_ms(self.env);
        if cfg!(target_os = "macos")
            && self.env.standard_transport()
            && !self.download
            && body.is_none_or(|b| b.len() <= RPC_LIMIT / 2)
        {
            let mut fields = Vec::new();
            crate::google::field(&mut fields, "op", "gws_write");
            crate::google::field(&mut fields, "method", method);
            crate::google::field(&mut fields, "url", url);
            if let Some(token) = &self.credentials.token {
                crate::google::field(&mut fields, "token", token);
            }
            if let Some(quota) = &self.credentials.quota {
                crate::google::field(&mut fields, "quota", quota);
            }
            if let Some(body) = body {
                crate::google::field(&mut fields, "body", body);
            }
            if cfg!(debug_assertions) && timeout_ms != 30_000 {
                fields.push(("timeout_ms".into(), Json::Int(i64::from(timeout_ms))));
            }
            let req = Json::Object(fields);
            let dir = self.env.daemon_dir();
            let rpc_timeout = if cfg!(debug_assertions) && timeout_ms != 30_000 {
                timeout_ms as i32
            } else {
                45_000
            };
            if let Some(res) = crate::ipc::rpc_once(&dir, &req, rpc_timeout) {
                let resp = res.map_err(|e| Unsent::Uncertain(format!("daemon reply lost: {e}")))?;
                let status = resp.get_i64("exit_code").unwrap_or(0) as i32;
                if status < 100 {
                    let detail = resp.get_str("stderr").unwrap_or("write transport error");
                    return Err(Unsent::Uncertain(detail.to_string()));
                }
                return Ok(Reply {
                    status: status as u16,
                    content_type: resp.get_str("stderr").unwrap_or("").to_string(),
                    body: resp.get_str("stdout").unwrap_or("").as_bytes().to_vec(),
                });
            }
        }
        let routed = self
            .mock
            .route(url)
            .ok_or("no permitted route".to_string())?;
        if self.client.is_none() {
            self.client = Some(CurlClient::new()?);
        }
        let client = self.client.as_mut().ok_or("no HTTP client".to_string())?;
        let mut hdrs = self.credentials.headers();
        if body.is_some() {
            hdrs.push("Content-Type: application/json".into());
        }
        send_http(
            client,
            method,
            &routed,
            &hdrs,
            body.map(str::as_bytes),
            DOWNLOAD,
            timeout_ms,
        )
        .map_err(Unsent::Uncertain)
    }
    fn send_upload(
        &mut self,
        method: &str,
        url: &str,
        file: std::fs::File,
        file_size: u64,
        metadata: Option<&Value>,
        media_mime: &str,
    ) -> Result<Reply, Unsent> {
        let routed = self
            .mock
            .route(url)
            .ok_or("no permitted route".to_string())?;
        let boundary = multipart_boundary().map_err(|f| format!("{f:?}"))?;
        let metadata_json = metadata.map_or_else(|| "{}".to_string(), Value::compact);
        let preamble = format!(
            "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata_json}\r\n\
             --{boundary}\r\nContent-Type: {media_mime}\r\n\r\n"
        );
        let postamble = format!("\r\n--{boundary}--\r\n");
        let content_length = preamble.len() as u64 + file_size + postamble.len() as u64;
        let mut reader = MultipartReader {
            preamble: preamble.into_bytes(),
            pre_pos: 0,
            file,
            file_done: false,
            postamble: postamble.into_bytes(),
            post_pos: 0,
        };
        if self.client.is_none() {
            self.client = Some(CurlClient::new()?);
        }
        let client = self.client.as_mut().ok_or("no HTTP client".to_string())?;
        let mut hdrs = self.credentials.headers();
        hdrs.push(format!(
            "Content-Type: multipart/related; boundary={boundary}"
        ));
        hdrs.push(format!("Content-Length: {content_length}"));
        let timeout = if cfg!(debug_assertions) {
            self.env
                .get("RUSH_TEST_RPC_TIMEOUT_MS")
                .and_then(|v| v.parse::<u32>().ok())
        } else {
            None
        };
        let response = client
            .api_upload_stream(
                method,
                &routed,
                &hdrs,
                &mut reader,
                content_length,
                StreamOptions {
                    max_bytes: RPC_LIMIT,
                    timeout_ms: timeout,
                },
            )
            .map_err(Unsent::Uncertain)?;
        let content_type = response
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map_or_else(String::new, |(_, v)| v.trim().to_string());
        Ok(Reply {
            status: response.status,
            content_type,
            body: response.body,
        })
    }

    /// Streams a GET download directly to disk when the response is 2xx and
    /// binary, avoiding memory limits on large downloads.
    fn send_download_stream(
        &mut self,
        url: &str,
        output: Option<&Path>,
    ) -> Result<(Reply, Option<Value>), DownloadError> {
        let routed = self
            .mock
            .route(url)
            .ok_or_else(|| DownloadError::Transport("no permitted route".into()))?;
        if self.client.is_none() {
            self.client = Some(CurlClient::new().map_err(DownloadError::Transport)?);
        }
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| DownloadError::Transport("no HTTP client".into()))?;
        let mut file_state: Option<(std::fs::File, PathBuf, String, u64)> = None;
        let mut open_failure: Option<Failure> = None;
        let timeout = if cfg!(debug_assertions) {
            self.env
                .get("RUSH_TEST_RPC_TIMEOUT_MS")
                .and_then(|v| v.parse::<u32>().ok())
        } else {
            None
        };
        let (response, streamed) = client
            .api_get_stream(
                &routed,
                &self.credentials.headers(),
                StreamOptions {
                    max_bytes: RPC_LIMIT,
                    timeout_ms: timeout,
                },
                &mut |status, hdrs, chunk| {
                    let content_type = hdrs
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                        .map_or_else(String::new, |(_, v)| v.trim().to_string());
                    if !(200..300).contains(&status) || textual(&content_type) {
                        return Ok(false);
                    }
                    if file_state.is_none() {
                        match open_download_file(output, &content_type) {
                            Ok((file, path)) => {
                                file_state = Some((file, path, content_type, 0));
                            }
                            Err(failure) => {
                                open_failure = Some(failure);
                                return Err("output file failed".into());
                            }
                        }
                    }
                    if let Some((file, _, _, total)) = &mut file_state {
                        if let Err(e) = file.write_all(chunk) {
                            open_failure = Some(Failure::Internal {
                                message: format!("Failed to write to file: {e}"),
                                short: "Failed to write to file".into(),
                            });
                            return Err("write failed".into());
                        }
                        *total += chunk.len() as u64;
                    }
                    Ok(true)
                },
            )
            .map_err(|e| match open_failure.take() {
                Some(failure) => DownloadError::File(failure),
                None => DownloadError::Transport(e),
            })?;
        let content_type = response
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map_or_else(String::new, |(_, v)| v.trim().to_string());
        let saved = if streamed {
            if let Some((mut file, path, mime, bytes)) = file_state {
                file.flush().map_err(|e| {
                    DownloadError::File(Failure::Internal {
                        message: format!("Failed to flush file: {e}"),
                        short: "Failed to flush file".into(),
                    })
                })?;
                Some(Value::object([
                    ("bytes", Value::Unsigned(bytes)),
                    ("mimeType", Value::str(mime)),
                    ("saved_file", Value::str(path.display().to_string())),
                    ("status", Value::str("success")),
                ]))
            } else {
                None
            }
        } else {
            None
        };
        Ok((
            Reply {
                status: response.status,
                content_type,
                body: response.body,
            },
            saved,
        ))
    }
}

enum DownloadError {
    File(Failure),
    Transport(String),
}

/// Server diagnostics can quote a credential back; it is never shown.
pub(super) fn redact(text: &str, token: Option<&str>) -> String {
    let text = match token {
        Some(token) => text.replace(token, "[REDACTED]"),
        None => text.to_string(),
    };
    crate::ipc::redact_secrets(&text)
}

fn error_reply(reply: &Reply, token: Option<&str>) -> Failure {
    let status = reply.status;
    if matches!(status, 401 | 403) && token.is_none() {
        return Failure::Auth("Access denied. No credentials provided. Run `gws auth login` or set GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE to an OAuth credentials JSON file.".into());
    }
    let text = String::from_utf8_lossy(&reply.body);
    let json = value::parse(&text).ok();
    let Some(error) = json.as_ref().and_then(|j| j.get("error")) else {
        return Failure::Api {
            code: status.into(),
            message: redact(&text, token),
            reason: "httpError".into(),
        };
    };
    let code = match error.get("code") {
        Some(Value::Unsigned(n)) => u64::from(*n as u16),
        _ => status.into(),
    };
    let reason = error
        .get("errors")
        .and_then(Value::as_array)
        .and_then(<[Value]>::first)
        .and_then(|v| v.str_at("reason"))
        .or_else(|| error.str_at("reason"))
        .unwrap_or("unknown");
    Failure::Api {
        code,
        message: redact(error.str_at("message").unwrap_or("Unknown error"), token),
        reason: redact(reason, token),
    }
}

/// What is shown, with nothing in it which could drive a terminal.
pub(super) fn shown(text: String) -> String {
    if crate::sys::isatty(1) {
        printable(&text)
    } else {
        text
    }
}

fn render(format: Format, page: &Value, first: Option<bool>) -> Result<String, Stop> {
    let label = match format {
        Format::Json => "json",
        Format::Csv => "csv",
        Format::Yaml => "yaml",
        Format::Table => "table",
    };
    format
        .render(page, first)
        .map(shown)
        .ok_or_else(|| Stop::Original(Cow::Owned(format!("formatting large responses as {label}"))))
}

fn open_download_file(
    output: Option<&Path>,
    content_type: &str,
) -> Result<(std::fs::File, PathBuf), Failure> {
    let path = match output {
        Some(path) => path.to_path_buf(),
        None => PathBuf::from(format!("download.{}", extension(content_type))),
    };
    let failed = |e: std::io::Error| Failure::Internal {
        message: format!("Failed to create output file: {e}"),
        short: "Failed to create output file".into(),
    };
    let link = || {
        invalid(format!(
            "Refusing to write through the symbolic link '{}'",
            path.display()
        ))
    };
    // Every check is made on what was opened, so nothing can change between.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => link(),
            _ => failed(e),
        })?;
    if !file.metadata().map_err(failed)?.is_file() {
        return Err(invalid(format!(
            "Refusing to write to '{}', which is not a regular file",
            path.display()
        )));
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .and_then(|()| file.set_len(0))
        .map_err(failed)?;
    Ok((file, path))
}

fn save(reply: &Reply, output: Option<&Path>) -> Result<Value, Failure> {
    let (mut file, path) = open_download_file(output, &reply.content_type)?;
    file.write_all(&reply.body).map_err(|e| Failure::Internal {
        message: format!("Failed to create output file: {e}"),
        short: "Failed to create output file".into(),
    })?;
    Ok(Value::object([
        ("bytes", Value::Unsigned(reply.body.len() as u64)),
        ("mimeType", Value::str(reply.content_type.as_str())),
        ("saved_file", Value::str(path.display().to_string())),
        ("status", Value::str("success")),
    ]))
}

fn extension(mime: &str) -> &'static str {
    const KNOWN: &[(&str, &str)] = &[
        ("pdf", "pdf"),
        ("png", "png"),
        ("jpeg", "jpg"),
        ("jpg", "jpg"),
        ("gif", "gif"),
        ("csv", "csv"),
        ("zip", "zip"),
        ("xml", "xml"),
        ("html", "html"),
        ("plain", "txt"),
        ("octet-stream", "bin"),
        ("spreadsheet", "xlsx"),
        ("xlsx", "xlsx"),
        ("document", "docx"),
        ("docx", "docx"),
        ("presentation", "pptx"),
        ("pptx", "pptx"),
        ("script", "json"),
    ];
    KNOWN
        .iter()
        .find(|(part, _)| mime.contains(part))
        .map_or("bin", |(_, extension)| extension)
}

/// The project billed for a request.
fn quota(env: &Env<'_>, dir: &Path) -> Option<String> {
    let read = |file: &Path| value::parse(&crate::google::read_text(file, 1024 * 1024)?).ok();
    if let Some(id) = env.nonempty("GOOGLE_WORKSPACE_PROJECT_ID") {
        return Some(id.to_string());
    }
    let client = read(&dir.join("client_secret.json"));
    let project = client
        .as_ref()
        .and_then(|c| c.get("installed")?.str_at("project_id"));
    if let Some(id) = project.filter(|s| !s.is_empty()) {
        return Some(id.to_string());
    }
    let adc = env.get("GOOGLE_APPLICATION_CREDENTIALS").map(PathBuf::from);
    let adc = adc.or_else(|| {
        let home = Path::new(env.get("HOME")?);
        Some(home.join(".config/gcloud/application_default_credentials.json"))
    })?;
    read(&adc)?.str_at("quota_project_id").map(str::to_string)
}

/// Runs the Discovery method (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`) the
/// command line named.
pub(super) fn run(
    env: &Env<'_>,
    dir: &Path,
    doc: &Value,
    method: &Value,
    matches: &Matches,
    format: Format,
    mut printed: String,
) -> Result<CliOutput, Stop> {
    let http_method = method.str_at("httpMethod").unwrap_or("GET");
    if !matches!(http_method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        let message = format!("Unsupported HTTP method: {http_method}");
        return Err(Failure::Internal {
            short: message.clone(),
            message,
        }
        .into());
    }
    let is_write = http_method != "GET";
    let dry_run = matches.flag("dry-run");
    let upload = matches
        .get("upload")
        .map(|p| inside_cwd(p, "--upload"))
        .transpose()?;
    let output = matches
        .get("output")
        .map(|p| inside_cwd(p, "--output"))
        .transpose()?;
    let sanitize_config = SanitizeConfig::from_args(matches, env);
    if !dry_run {
        if let Some(var) = env.transport_setting() {
            return Err(Stop::Original(Cow::Owned(format!(
                "custom proxy or CA setting ({var})"
            ))));
        }
    }
    // The destination is fixed by the document: check it before any token.
    let static_dest = if upload.is_some() {
        let ep = upload_endpoint(method)?;
        format!(
            "{}{}",
            doc.str_at("rootUrl")
                .unwrap_or_default()
                .trim_end_matches('/'),
            ep
        )
    } else {
        format!("{}{}", base(doc), template(method))
    };
    if !discovery::allowed(&static_dest) {
        return Err(Failure::Discovery(
            "The Discovery Document sends this method outside https://*.googleapis.com".into(),
        )
        .into());
    }
    let mock = Mock::from(env.get("RUSH_GWS_API_BASE"));
    if !dry_run && matches!(mock, Mock::Refused) {
        return Err(Stop::Original(Cow::Borrowed(
            "non-loopback RUSH_GWS_API_BASE",
        )));
    }
    let scope = method
        .get("scopes")
        .and_then(Value::as_array)
        .and_then(<[Value]>::first)
        .and_then(Value::as_str);
    let token = match account::access_token(env, scope) {
        Ok((token, notice)) => {
            printed.push_str(&notice);
            Some(token)
        }
        Err(account::Failure::Missing) => None,
        Err(account::Failure::Fallback(why)) => return Err(Stop::Original(why)),
        Err(account::Failure::Undecryptable(before, message)) => {
            return Err(Stop::Done(auth::failure(env, before, 401, &message)))
        }
    };
    let params = match matches.get("params") {
        Some(text) => {
            value::parse_object(text).map_err(|e| invalid(format!("Invalid --params JSON: {e}")))?
        }
        None => BTreeMap::new(),
    };
    let body = match matches.get("json") {
        Some(text) => {
            let val =
                value::parse(text).map_err(|e| invalid(format!("Invalid --json body: {e}")))?;
            if let Some(schema_name) = method.get("request").and_then(|r| r.str_at("$ref")) {
                validate_body_against_schema(&val, schema_name, doc)?;
            }
            Some(val)
        }
        None => None,
    };
    let is_multipart_upload = upload.is_some() && method.flag("supportsMediaUpload");
    let request = request(doc, method, &params, upload.is_some(), &mut printed)?;
    // A parameter must not have moved the request to another host.
    if !discovery::allowed(&request.url) {
        return Err(
            Failure::Discovery("The request would leave https://*.googleapis.com".into()).into(),
        );
    }
    let finish =
        |status, stdout: String, stderr: String| Ok(crate::google::local(status, stdout, stderr));
    if dry_run {
        let query = request
            .query
            .iter()
            .map(|(k, v)| Value::Array(vec![Value::str(k.as_str()), Value::str(v.as_str())]));
        let info = Value::object([
            ("body", body.unwrap_or(Value::Null)),
            ("dry_run", Value::Bool(true)),
            ("is_multipart_upload", Value::Bool(is_multipart_upload)),
            ("method", Value::str(http_method)),
            ("query_params", Value::Array(query.collect())),
            ("url", Value::str(request.url.as_str())),
        ]);
        return finish(0, render(format, &info, None)?, printed);
    }
    let mut upload_file = match &upload {
        Some(path) => {
            let (file, size) = open_upload_file(path)?;
            let mime = resolve_upload_mime(matches.get("upload-content-type"), path, body.as_ref());
            Some((file, size, mime))
        }
        None => None,
    };
    let body_text = body.as_ref().map(Value::compact);
    let paging = !is_write && upload.is_none() && matches.flag("page-all");
    let number = |id: &str, default: u64| {
        matches
            .get(id)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    let (limit, delay) = (number("page-limit", 10), number("page-delay", 100));
    let mut sender = Sender {
        env,
        credentials: Credentials {
            token,
            quota: quota(env, dir),
        },
        mock,
        download: method.flag("supportsMediaDownload")
            && (output.is_some() || params.get("alt").and_then(Value::as_str) == Some("media")),
        client: None,
    };
    let mut page: Option<String> = None;
    let mut fetched = 0u64;
    loop {
        let first = fetched == 0;
        let full_url = request.full(page.as_deref(), upload_file.is_some());
        let (reply, streamed_saved) = if let Some((file, size, mime)) = upload_file.take() {
            let reply = match sender.send_upload(
                http_method,
                &full_url,
                file,
                size,
                body.as_ref(),
                &mime,
            ) {
                Ok(reply) => reply,
                Err(Unsent::Uncertain(e)) => {
                    let mut out = Failure::Internal {
                        message: format!(
                            "HTTP request failed: {}",
                            redact(&e, sender.credentials.token.as_deref())
                        ),
                        short: "HTTP request failed".into(),
                    }
                    .output(env);
                    out.stderr.splice(0..0, printed.into_bytes());
                    out.stderr
                        .extend_from_slice(crate::ipc::WRITE_MAY_HAVE_HAPPENED.as_bytes());
                    return Err(Stop::Done(out));
                }
                Err(Unsent::Lost(out)) => return Err(Stop::Done(out)),
                Err(Unsent::Failed(e)) => {
                    return Err(Failure::Internal {
                        message: format!(
                            "HTTP request failed: {}",
                            redact(&e, sender.credentials.token.as_deref())
                        ),
                        short: "HTTP request failed".into(),
                    }
                    .into())
                }
            };
            (reply, None)
        } else if !is_write && sender.download {
            match sender.send_download_stream(&full_url, output.as_deref()) {
                Ok(pair) => pair,
                Err(DownloadError::File(failure)) => return Err(failure.into()),
                Err(DownloadError::Transport(e)) => {
                    return Err(Failure::Internal {
                        message: format!(
                            "HTTP request failed: {}",
                            redact(&e, sender.credentials.token.as_deref())
                        ),
                        short: "HTTP request failed".into(),
                    }
                    .into())
                }
            }
        } else {
            let reply = match if is_write {
                sender.send_write(http_method, &full_url, body_text.as_deref())
            } else {
                sender.send(&full_url)
            } {
                Ok(reply) => reply,
                Err(Unsent::Lost(out)) => return Err(Stop::Done(out)),
                Err(Unsent::Uncertain(e)) => {
                    let mut out = Failure::Internal {
                        message: format!(
                            "HTTP request failed: {}",
                            redact(&e, sender.credentials.token.as_deref())
                        ),
                        short: "HTTP request failed".into(),
                    }
                    .output(env);
                    out.stderr.splice(0..0, printed.into_bytes());
                    out.stderr
                        .extend_from_slice(crate::ipc::WRITE_MAY_HAVE_HAPPENED.as_bytes());
                    return Err(Stop::Done(out));
                }
                // Too large or too slow for this client; nothing is printed yet.
                Err(Unsent::Failed(e))
                    if !is_write
                        && first
                        && (e.contains("curl error 23") || e.contains("curl error 28")) =>
                {
                    return Err(Stop::Original(Cow::Borrowed(
                        "downloads larger than 256 MiB or slower than 30s",
                    )))
                }
                Err(Unsent::Failed(e)) => {
                    return Err(Failure::Internal {
                        message: format!(
                            "HTTP request failed: {}",
                            redact(&e, sender.credentials.token.as_deref())
                        ),
                        short: "HTTP request failed".into(),
                    }
                    .into())
                }
            };
            (reply, None)
        };
        if !(200..300).contains(&reply.status) {
            let token = sender.credentials.token.as_deref();
            let mut out = error_reply(&reply, token).output(env);
            out.stderr.splice(0..0, printed.into_bytes());
            return Err(Stop::Done(out));
        }
        if let Some(saved) = streamed_saved {
            return finish(0, render(format, &saved, None)?, printed);
        }
        if !textual(&reply.content_type) {
            let saved = save(&reply, output.as_deref())?;
            let out = match render(format, &saved, None) {
                Ok(out) => out,
                Err(Stop::Original(_)) if is_write => {
                    let message = "The write succeeded, but the response is too large to format";
                    return Err(Failure::Internal {
                        message: message.into(),
                        short: message.into(),
                    }
                    .into());
                }
                Err(stop) => return Err(stop),
            };
            return finish(0, out, printed);
        }
        let text = String::from_utf8_lossy(&reply.body);
        let Ok(mut json) = value::parse(&text) else {
            let body = if text.is_empty() {
                String::new()
            } else {
                shown(format!("{text}\n"))
            };
            return finish(0, body, printed);
        };
        if let Some(blocked) = sanitize::apply(
            env,
            &sender.mock,
            &mut sender.client,
            &sanitize_config,
            &mut json,
            &mut printed,
        ) {
            return Err(Stop::Done(blocked));
        }
        fetched += 1;
        let out = match render(format, &json, paging.then_some(fetched == 1)) {
            Ok(out) => out,
            // Earlier pages are printed, or a write already succeeded: never
            // hand back to the original to run again.
            Err(Stop::Original(_)) if is_write || fetched > 1 => {
                let message = if is_write {
                    "The write succeeded, but the response is too large to format"
                } else {
                    "A page is too large to format"
                };
                return Err(Failure::Internal {
                    message: message.into(),
                    short: message.into(),
                }
                .into());
            }
            Err(stop) => return Err(stop),
        };
        let next = json
            .str_at("nextPageToken")
            .filter(|_| paging && fetched < limit);
        let Some(next) = next else {
            return finish(0, out, printed);
        };
        if !crate::sys::write_all(2, printed.as_bytes())
            || !crate::sys::write_all(1, out.as_bytes())
        {
            return finish(1, String::new(), "gws: write error\n".into());
        }
        printed.clear();
        page = Some(next.to_string());
        std::thread::sleep(Duration::from_millis(delay));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_names_and_templates_stay_in_place() {
        for (text, ok) in [
            ("spaces/a.b_c", true),
            ("", false),
            ("a/../b", false),
            ("a\u{202e}", false),
            ("a%2e", false),
            ("a?b", false),
        ] {
            assert_eq!(resource_name(text).is_ok(), ok, "{text:?}");
        }
        assert_eq!(markers("a/{x}/{+y}/{").len(), 2);
        assert!(safe_text("a\nb", "--f").is_err() && safe_text("a\u{200b}", "--f").is_err());
        assert_eq!(extension("image/jpeg"), "jpg");
        assert_eq!(extension("font/woff"), "bin");
    }

    #[test]
    fn templates_fall_back_to_path_and_unmatched_parameters_fail() {
        let method = value::parse(
            r#"{"path":"v1/{+name}","flatPath":"v1/a/{aId}","parameters":{"name":{"location":"path"},"q":{"required":true},"b":{"required":true}},"parameterOrder":["name"]}"#,
        )
        .unwrap();
        assert_eq!(template(&method), "v1/{+name}");
        let doc =
            value::parse(r#"{"rootUrl":"https://a.googleapis.com/","servicePath":"s/"}"#).unwrap();
        assert_eq!(base(&doc), "https://a.googleapis.com/s/");
        let mut warnings = String::new();
        let params = value::parse_object("{}").unwrap();
        assert_eq!(
            request(&doc, &method, &params, false, &mut warnings).unwrap_err(),
            invalid("Required parameter 'b' is missing. Provide it via --params")
        );
        let flat =
            value::parse(r#"{"path":"v1/x","parameters":{"p":{"location":"path"}}}"#).unwrap();
        let params = value::parse_object(r#"{"p":1}"#).unwrap();
        assert_eq!(
            request(&doc, &flat, &params, false, &mut warnings).unwrap_err(),
            invalid("Path parameter 'p' was provided but is not present in URL template 'v1/x'")
        );
        let open = value::parse(r#"{"path":"v1/{x}"}"#).unwrap();
        let params = value::parse_object(r#"{"a":[1]}"#).unwrap();
        let out = request(&doc, &open, &params, false, &mut warnings).unwrap();
        assert_eq!(
            out.full(None, false),
            "https://a.googleapis.com/s/v1/{x}?a=%5B1%5D"
        );
        assert!(warnings.starts_with("Warning: parameter 'a'"));
    }
}

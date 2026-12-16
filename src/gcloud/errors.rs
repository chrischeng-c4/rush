//! Cloud SDK list printers and service-specific API diagnostics.
//! Keep server data separate from CLI status and never print raw headers.
use crate::google::http::{self, Api, Error};
use crate::ipc::Json;
use std::fmt::Write;

pub(super) const EMPTY_ZONE: &str =
    "WARNING: The following filter keys were not present in any resource : zone\n";

const ENV_AUTH: &str = concat!(
    "This command is authenticated with an access token from the ",
    "CLOUDSDK_AUTH_ACCESS_TOKEN environment variable"
);

fn inline_error<'a>(req: &Json, e: &'a Error) -> Option<&'a Json> {
    let error = e.body.get("error")?;
    if !matches!(e.status, 401 | 403 | 404 | 429)
        || error.get_i64("code") != Some(i64::from(e.status))
        || !req.get_str("env_token").is_some_and(|s| !s.is_empty())
    {
        return None;
    }
    Some(error)
}

/// The SDK prints this diagnostic only after location discovery. Rebuild
/// the known API error envelope from decoded and redacted fields, not a
/// raw upstream response (which might be HTML, headers, or credentials).
pub(super) fn repositories(req: &Json, e: &Error, api: &Api<'_>, banner: &str) -> Option<Json> {
    inline_error(req, e)?;
    let text = envelope(e, api)?;
    Some(http::result(
        1,
        String::new(),
        format!("{banner}ERROR: (gcloud.artifacts.repositories.list) {text}\n"),
    ))
}

/// Resource Manager's diagnostic includes an HTTP dump. Restrict the
/// verbose form to public metadata and known Google error envelopes.
pub(super) fn quota(
    req: &Json,
    command: &str,
    error: &Error,
    api: &Api<'_>,
    rows: Option<Vec<Json>>,
) -> Option<Json> {
    inline_error(req, error)?;
    let detail = if let (Some(limit), Some(body)) = (&api.rate_limit, envelope(error, api)) {
        let mut fields = String::new();
        for (name, value) in &limit.headers {
            let _ = write!(fields, "'{name}': '{value}', ");
        }
        format!(
            "HttpError accessing <{}>: response: <{{{fields}'status': 429}}>, content <{body}>\n\
             This may be due to network connectivity issues. Please check your network settings, \
             and the status of the service you are trying to reach.",
            limit.url
        )
    } else {
        format!("HTTPError 429: {}", error.message())
    };
    let output = if command == "projects.list" {
        http::pretty(Json::Array(rows.unwrap_or_default()))
    } else {
        String::new()
    };
    Some(http::result(
        1,
        output,
        format!("ERROR: (gcloud.{command}) {detail}\n"),
    ))
}

fn envelope(e: &Error, api: &Api<'_>) -> Option<String> {
    let error = e.body.get("error")?;
    error.get_str("message")?;
    if e.body.as_object()?.len() != 1
        || error.as_object()?.iter().any(|(k, v)| match k.as_str() {
            "code" => v.as_i64().is_none(),
            "message" | "status" => v.as_str().is_none(),
            "errors" => v.as_array().is_none_or(|a| {
                a.iter().any(|entry| {
                    entry.as_object().is_none_or(|fields| {
                        fields.iter().any(|(k, v)| {
                            !matches!(k.as_str(), "message" | "domain" | "reason")
                                || v.as_str().is_none()
                        })
                    })
                })
            }),
            "details" => !valid_details(v),
            _ => true,
        })
    {
        return None;
    }
    api.error_json(e)
}

fn valid_details(value: &Json) -> bool {
    value.as_array().is_some_and(|details| {
        details.iter().all(|detail| {
            detail.get_str("@type") == Some("type.googleapis.com/google.rpc.ErrorInfo")
                && detail.as_object().is_some_and(|fields| {
                    fields.iter().all(|(k, v)| match k.as_str() {
                        "@type" | "reason" | "domain" => v.as_str().is_some(),
                        "metadata" => v
                            .as_object()
                            .is_some_and(|fields| fields.iter().all(|(_, v)| v.as_str().is_some())),
                        _ => false,
                    })
                })
        })
    })
}

fn list_printer(command: &str, req: &Json) -> bool {
    match command {
        "functions.list" => req.get_str("mode") == Some("v2"),
        "projects.list"
        | "iam.service-accounts.list"
        | "builds.list"
        | "storage.buckets.list"
        | "sql.instances.list"
        | "pubsub.topics.list"
        | "pubsub.subscriptions.list"
        | "secrets.list"
        | "secrets.versions.list"
        | "dns.managed-zones.list"
        | "scheduler.jobs.list"
        | "ai.models.list"
        | "logging.read"
        | "services.list" => true,
        _ => false,
    }
}

fn entity<'a>(command: &str, req: &'a Json) -> Option<(&'static str, &'static str, &'a str)> {
    let project = || Some(("projects", "Projects", req.get_str("project")?));
    match command {
        "projects.describe" => Some(("projects", "Projects", req.get_str("name")?)),
        "iam.service-accounts.list"
        | "secrets.list"
        | "sql.instances.list"
        | "pubsub.topics.list"
        | "pubsub.subscriptions.list"
        | "dns.managed-zones.list"
        | "services.list" => project(),
        "artifacts.repositories.list" if req.get("location").is_none() => project(),
        "functions.list" if req.get_str("mode") != Some("v2") => project(),
        "run.services.list" if req.get_str("location").is_some_and(|s| s != "-") => {
            Some(("namespaces", "Namespaces", req.get_str("project")?))
        }
        "storage.ls" => req
            .get_str("storage_url")
            .and_then(|s| s.strip_prefix("gs://"))
            .map(|s| s.trim_end_matches('/'))
            .filter(|s| !s.contains('/'))
            .map(|s| ("b", "B", s)),
        _ => None,
    }
}

fn prefix(command: &str, req: &Json, status: u16, error: &Json) -> String {
    match (status, entity(command, req)) {
        _ if command.starts_with("container.") => format!("ResponseError: code={status}, message="),
        (403, Some((kind, _, name))) => format!(
            "[None] does not have permission to access {kind} instance [{name}] (or it may not exist): "
        ),
        (404, Some((_, kind, name))) => format!("{kind} instance [{name}] not found: "),
        _ => match (status, error.get_str("status")) {
            (401, Some("UNAUTHENTICATED")) => "UNAUTHENTICATED: ".into(),
            (403, Some("PERMISSION_DENIED")) => "PERMISSION_DENIED: ".into(),
            (404, Some("NOT_FOUND")) if command != "storage.buckets.list" => "NOT_FOUND: ".into(),
            _ => format!("HTTPError {status}: "),
        },
    }
}

/// A 404 for a named cluster prompts one project-wide read. The first
/// matching name in the SDK response supplies the suggested location.
pub(super) fn cluster_hint(req: &Json, list: &Json) -> Option<String> {
    let name = req.get_str("name")?;
    let choices = list.get("clusters").map_or(Some(&[][..]), Json::as_array)?;
    let Some(cluster) = choices.iter().find(|c| c.get_str("name") == Some(name)) else {
        return Some(format!(
            "No cluster named '{name}' in {}.\n",
            req.get_str("project")?
        ));
    };
    let loc = cluster
        .get_str("location")
        .or_else(|| cluster.get_str("zone"))
        .filter(|s| super::identifier(s))?;
    Some(format!(
        "Could not find [{name}] in [{}].\nDid you mean [{name}] in [{loc}]?\n",
        req.get_str("location")?
    ))
}

/// Return only a verified CLI diagnostic. Other authentication sources
/// retain the original token-cache and error paths.
pub(crate) fn render(
    req: &Json,
    command: &str,
    e: &Error,
    rows: Option<Vec<Json>>,
) -> Option<Json> {
    let status = e.status;
    let error = inline_error(req, e)?;
    let message = error.get_str("message")?;
    let gke = command.starts_with("container.");
    let tag = format!("ERROR: (gcloud.{command}) ");
    if command == "compute.instances.list" {
        let values = rows?;
        let mut warning = format!("WARNING: Some requests did not succeed.\n - {message}\n\n");
        if values.is_empty() && req.get_str("location").is_some() {
            warning += EMPTY_ZONE;
        }
        return Some(http::result(0, http::pretty(Json::Array(values)), warning));
    }
    let specific = match (command, status) {
        ("compute.instances.describe", _) => format!("Could not fetch resource:\n - {message}\n"),
        ("run.services.describe", 404) => format!("Cannot find service [{}]", req.get_str("name")?),
        ("sql.instances.describe", 403) => format!(
            "There was no instance found at projects/{}/instances/{} or you are not authorized to access it.",
            req.get_str("project")?, req.get_str("name")?
        ),
        ("functions.describe", _) => {
            format!("ResponseError: status=[{status}], code=[], message=[{message}]")
        }
        _ => String::new(),
    };
    if !specific.is_empty() {
        return Some(http::result(1, String::new(), format!("{tag}{specific}\n")));
    }
    if status == 429 && !gke {
        // gcloud can include a transient date and raw response headers on
        // this path. Do not copy untrusted headers or replay the request.
        return None;
    }
    let mut text = format!("{tag}{}{message}", prefix(command, req, status, error));
    if status != 429 {
        let dot = message.ends_with('.');
        text += if dot { " " } else { ". " };
        text += ENV_AUTH;
        if dot {
            text.push('.');
        }
    }
    text.push('\n');
    if !gke {
        if let Some(detail) = error.get("details") {
            if valid_details(detail) && !detail.as_array()?.is_empty() {
                super::output::render_details(detail, &mut text)?;
            }
        }
    }
    // Generators can emit previous pages before a failure. The shell
    // client will apply its own display flags to this JSON list.
    let stdout = if list_printer(command, req) {
        http::pretty(Json::Array(rows.unwrap_or_default()))
    } else {
        String::new()
    };
    Some(http::result(1, stdout, text))
}

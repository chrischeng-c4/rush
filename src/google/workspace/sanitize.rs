//! Global Model Armor response sanitization (`--sanitize`,
//! `GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE`, `GOOGLE_WORKSPACE_CLI_SANITIZE_MODE`).
//! Ported in part from gws (Apache-2.0, Copyright 2026 Google LLC):
//! crates/google-workspace-cli/src/helpers/modelarmor.rs and executor.rs.
use super::cli::Matches;
use super::discovery::{self, Mock};
use super::execute::{redact, resource_name, shown};
use super::report::printable;
use super::value::{self, Value};
use super::{account, execute};
use crate::curl_ffi::{ApiOptions, CurlClient};
use crate::google::{CliOutput, Env};

const CLOUD_PLATFORM_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum SanitizeMode {
    Warn,
    Block,
}

pub(super) struct SanitizeConfig {
    pub(super) template: Option<String>,
    pub(super) mode: SanitizeMode,
}

impl SanitizeConfig {
    pub(super) fn from_args(matches: &Matches, env: &Env<'_>) -> Self {
        let template = matches.get("sanitize").map(str::to_string).or_else(|| {
            env.nonempty("GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE")
                .map(str::to_string)
        });
        let mode = match env.get("GOOGLE_WORKSPACE_CLI_SANITIZE_MODE") {
            Some(v) if v.eq_ignore_ascii_case("block") => SanitizeMode::Block,
            _ => SanitizeMode::Warn,
        };
        Self { template, mode }
    }
}

fn extract_location(template: &str) -> Option<&str> {
    let parts: Vec<&str> = template.split('/').collect();
    for i in 0..parts.len() {
        if parts[i] == "locations" && i + 1 < parts.len() {
            return Some(parts[i + 1]);
        }
    }
    None
}

fn build_request(template: &str, text: &str) -> Result<(String, String), String> {
    resource_name(template).map_err(|f| format!("{f:?}"))?;
    let location = extract_location(template).ok_or_else(|| {
        "Cannot extract location from --sanitize template. Expected format: projects/PROJECT/locations/LOCATION/templates/TEMPLATE".to_string()
    })?;
    if location.is_empty()
        || !location
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(format!(
            "Invalid Model Armor location '{location}' in --sanitize template"
        ));
    }
    let url = format!(
        "https://modelarmor.{location}.rep.googleapis.com/v1/{template}:sanitizeUserPrompt"
    );
    if !discovery::allowed(&url) {
        return Err("Model Armor URL leaves https://*.googleapis.com".into());
    }
    let body = Value::object([(
        "userPromptData",
        Value::object([("text", Value::str(text))]),
    )])
    .compact();
    Ok((url, body))
}

fn sanitize_text(
    env: &Env<'_>,
    mock: &Mock,
    client: &mut Option<CurlClient>,
    template: &str,
    text: &str,
    printed: &mut String,
) -> Result<Value, String> {
    let (url, body) = build_request(template, text)?;
    let routed = mock
        .route(&url)
        .ok_or_else(|| "Model Armor route not permitted".to_string())?;
    let token = match account::access_token(env, Some(CLOUD_PLATFORM_SCOPE)) {
        Ok((tok, notice)) => {
            printed.push_str(&notice);
            tok
        }
        Err(account::Failure::Missing) => {
            return Err("Failed to get auth token for Model Armor: no credentials found".into());
        }
        Err(account::Failure::Fallback(why)) => {
            return Err(format!("Failed to get auth token for Model Armor: {why}"));
        }
        Err(account::Failure::Undecryptable(before, message)) => {
            printed.push_str(&before);
            return Err(format!(
                "Failed to get auth token for Model Armor: {message}"
            ));
        }
    };
    if client.is_none() {
        *client = Some(CurlClient::new()?);
    }
    let http = client
        .as_mut()
        .ok_or_else(|| "no HTTP client".to_string())?;
    let mut headers = execute::api_headers(Some(&token), None);
    headers.push("Content-Type: application/json".into());
    let options = ApiOptions {
        max_bytes: crate::ipc::RPC_LIMIT / 2,
        timeout_ms: 30_000,
        ca_pem: None,
    };
    let resp = http
        .api_request("POST", &routed, &headers, Some(body.as_bytes()), options)
        .map_err(|e| format!("Model Armor request failed: {}", redact(&e, Some(&token))))?;
    let resp_text = String::from_utf8_lossy(&resp.body);
    if !(200..300).contains(&resp.status) {
        return Err(format!(
            "Model Armor API returned status {}: {}",
            resp.status,
            redact(&resp_text, Some(&token))
        ));
    }
    let parsed = value::parse(&resp_text)
        .map_err(|e| format!("Failed to parse Model Armor response: {e}"))?;
    let result = parsed
        .get("sanitizationResult")
        .ok_or_else(|| "No sanitizationResult in Model Armor response".to_string())?;
    if result.str_at("filterMatchState").is_none() {
        return Err("Missing filterMatchState in sanitizationResult".into());
    }
    Ok(result.clone())
}

/// Applies Model Armor sanitization to one JSON response page.
/// Returns `Some(CliOutput)` when `mode == Block` blocks the response (exit 5);
/// otherwise mutates `json` (adding `_sanitization` when available) and returns `None`.
pub(super) fn apply(
    env: &Env<'_>,
    mock: &Mock,
    client: &mut Option<CurlClient>,
    config: &SanitizeConfig,
    json: &mut Value,
    printed: &mut String,
) -> Option<CliOutput> {
    let template = config.template.as_deref()?;
    let text_to_check = json.compact();
    match sanitize_text(env, mock, client, template, &text_to_check, printed) {
        Ok(result) => {
            let is_match = result.str_at("filterMatchState") == Some("MATCH_FOUND");
            if is_match {
                printed.push_str(
                    "⚠️  Model Armor: prompt injection detected (filterMatchState: MATCH_FOUND)\n",
                );
            }
            if is_match && config.mode == SanitizeMode::Block {
                let blocked = Value::object([
                    ("error", Value::str("Content blocked by Model Armor")),
                    ("sanitizationResult", result),
                ]);
                let stdout = shown(blocked.pretty() + "\n");
                let label = if crate::sys::isatty(2) && env.get("NO_COLOR").is_none() {
                    "\x1b[1;31merror:\x1b[0m"
                } else {
                    "error:"
                };
                let stderr = format!("{printed}{label} Content blocked by Model Armor\n");
                return Some(crate::google::local(5, stdout, stderr));
            }
            if let Value::Object(map) = json {
                map.insert("_sanitization".into(), result);
            }
        }
        Err(err) => {
            printed.push_str(&format!(
                "⚠️  Model Armor sanitization failed: {}\n",
                printable(&err)
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_location_and_host_validation() {
        assert_eq!(
            extract_location("projects/p/locations/us-central1/templates/t"),
            Some("us-central1")
        );
        assert_eq!(extract_location("projects/p/templates/t"), None);
        let (url, body) =
            build_request("projects/p/locations/us-central1/templates/t", "hi").unwrap();
        assert_eq!(
            url,
            "https://modelarmor.us-central1.rep.googleapis.com/v1/projects/p/locations/us-central1/templates/t:sanitizeUserPrompt"
        );
        assert_eq!(body, r#"{"userPromptData":{"text":"hi"}}"#);
        for bad in [
            "projects/p/locations/evil.example/templates/t",
            "projects/p/locations/us-central1#x/templates/t",
            "projects/p/locations/../templates/t",
            "projects/p/templates/t",
        ] {
            assert!(build_request(bad, "hi").is_err(), "{bad}");
        }
    }
}

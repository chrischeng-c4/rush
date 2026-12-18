//! How gws 0.22.5 reports a failure: JSON on standard output, a labelled line
//! on standard error and an exit code per kind.
use super::value::Value;
use crate::google::{CliOutput, Env};

#[derive(Debug, PartialEq)]
pub(super) enum Failure {
    Api {
        code: u64,
        message: String,
        reason: String,
    },
    Auth(String),
    Validation(String),
    Discovery(String),
    Internal {
        /// The whole chain, for the JSON.
        message: String,
        /// The outermost context, for standard error.
        short: String,
    },
}

/// Text from outside, without what could act on a terminal.
pub(super) fn printable(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || c == '\t' || !(c.is_control() || dangerous(c)))
        .collect()
}

/// Zero-width and direction controls.
pub(super) fn dangerous(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200D}' | '\u{FEFF}' | '\u{202A}'..='\u{202E}' | '\u{2028}'..='\u{2029}' | '\u{2066}'..='\u{2069}')
}

/// The URL Google's "enable this API" message asks to be visited.
fn enable_url(message: &str) -> Option<&str> {
    message
        .split("visiting ")
        .nth(1)?
        .split_whitespace()
        .next()
        .map(|s| s.trim_end_matches(['.', ',', ';', ':', ')', ']', '"', '\'']))
        .filter(|s| s.starts_with("http"))
}

impl Failure {
    pub(super) fn output(self, env: &Env<'_>) -> CliOutput {
        let color = crate::sys::isatty(2) && env.get("NO_COLOR").is_none();
        let paint = |text: &str, code: &str| {
            if color {
                format!("\x1b[1;{code}m{text}\x1b[0m")
            } else {
                text.to_string()
            }
        };
        let url = match &self {
            Failure::Api {
                message, reason, ..
            } if reason == "accessNotConfigured" => enable_url(message),
            _ => None,
        };
        let (exit, code, message, reason, label) = match &self {
            Failure::Api {
                code,
                message,
                reason,
            } => (
                1,
                *code,
                message,
                reason.as_str(),
                paint("error[api]:", "31"),
            ),
            Failure::Auth(m) => (2, 401, m, "authError", paint("error[auth]:", "31")),
            Failure::Validation(m) => (
                3,
                400,
                m,
                "validationError",
                paint("error[validation]:", "33"),
            ),
            Failure::Discovery(m) => (
                4,
                500,
                m,
                "discoveryError",
                paint("error[discovery]:", "31"),
            ),
            Failure::Internal { message, .. } => {
                (5, 500, message, "internalError", paint("error:", "31"))
            }
        };
        let mut fields = vec![
            ("code", Value::Unsigned(code)),
            ("message", Value::str(message.as_str())),
            ("reason", Value::str(reason)),
        ];
        if let Some(url) = url {
            fields.push(("enable_url", Value::str(url)));
        }
        let fields = fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let stdout = Value::object([("error", Value::Object(fields))]).pretty() + "\n";
        let stderr = match &self {
            Failure::Api { reason, .. } if reason == "accessNotConfigured" => {
                let visit = match url {
                    Some(url) => format!("      Enable it at: {url}"),
                    None => "      Visit the GCP Console → APIs & Services → Library to enable the required API.".into(),
                };
                format!(
                    "\n{label} {} API not enabled for your GCP project.\n{visit}\n      After enabling, wait a few seconds and retry your command.\n",
                    paint("hint:", "36")
                )
            }
            Failure::Internal { short, .. } => format!("{label} {}\n", printable(short)),
            _ => format!("{label} {}\n", printable(message)),
        };
        crate::google::local(exit, stdout, stderr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_enable_link_is_read_from_the_message() {
        assert_eq!(
            enable_url("enable it by visiting https://x.invalid/a). then"),
            Some("https://x.invalid/a")
        );
        assert_eq!(enable_url("visiting nowhere"), None);
        let vars = std::collections::HashMap::new();
        let env = Env {
            vars: &vars,
            temp: &[],
        };
        let failure = Failure::Api {
            code: 403,
            message: "disabled".into(),
            reason: "accessNotConfigured".into(),
        };
        let out = failure.output(&env);
        assert_eq!(out.status, 1);
        assert!(String::from_utf8_lossy(&out.stderr).contains("Visit the GCP Console"));
        assert!(!String::from_utf8_lossy(&out.stdout).contains("enable_url"));
    }
}

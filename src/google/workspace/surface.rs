//! The command line of gws 0.22.5: its services, the tree it builds from a
//! Discovery document and `auth`. Ported from gws (Apache-2.0, Copyright 2026
//! Google LLC): crates/google-workspace-cli/src/{commands,main,text,
//! auth_commands,setup}.rs and crates/google-workspace/src/services.rs.
use super::cli::{Arg, ArgAction, Command, Number};
use super::helpers;
use super::value::Value;

pub(super) struct Service {
    pub(super) aliases: &'static [&'static str],
    pub(super) api: &'static str,
    pub(super) version: &'static str,
    pub(super) description: &'static str,
}

macro_rules! services {
    ($($aliases:expr, $api:literal, $version:literal, $description:literal;)*) => {
        &[$(Service { aliases: &$aliases, api: $api, version: $version, description: $description }),*]
    };
}

pub(super) const SERVICES: &[Service] = services![
    ["drive"], "drive", "v3", "Manage files, folders, and shared drives";
    ["sheets"], "sheets", "v4", "Read and write spreadsheets";
    ["gmail"], "gmail", "v1", "Send, read, and manage email";
    ["calendar"], "calendar", "v3", "Manage calendars and events";
    ["admin-reports", "reports"], "admin", "reports_v1", "Audit logs and usage reports";
    ["docs"], "docs", "v1", "Read and write Google Docs";
    ["slides"], "slides", "v1", "Read and write presentations";
    ["tasks"], "tasks", "v1", "Manage task lists and tasks";
    ["people"], "people", "v1", "Manage contacts and profiles";
    ["chat"], "chat", "v1", "Manage Chat spaces and messages";
    ["classroom"], "classroom", "v1", "Manage classes, rosters, and coursework";
    ["forms"], "forms", "v1", "Read and write Google Forms";
    ["keep"], "keep", "v1", "Manage Google Keep notes";
    ["meet"], "meet", "v2", "Manage Google Meet conferences";
    ["events"], "workspaceevents", "v1", "Subscribe to Google Workspace events";
    ["modelarmor"], "modelarmor", "v1", "Filter user-generated content for safety";
    ["workflow", "wf"], "workflow", "v1", "Cross-service productivity workflows";
    ["script"], "script", "v1", "Manage Google Apps Script projects";
];

/// The API and default version a service name stands for.
pub(super) fn service(name: &str) -> Result<&'static Service, String> {
    SERVICES
        .iter()
        .find(|s| s.aliases.contains(&name))
        .ok_or_else(|| {
            let known: Vec<&str> = SERVICES.iter().flat_map(|s| s.aliases).copied().collect();
            format!(
                "Unknown service '{name}'. Known services: {}. Use '<api>:<version>' syntax for unlisted APIs.",
                known.join(", ")
            )
        })
}

pub(super) const DESCRIPTION_LIMIT: usize = 200;

/// `[text](url)` becomes `text`.
fn strip_links(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let find = |wanted: char, from: usize| {
        chars[from..]
            .iter()
            .position(|&c| c == wanted)
            .map(|p| p + from)
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            let link = find(']', i + 1)
                .filter(|&close| chars.get(close + 1) == Some(&'('))
                .and_then(|close| Some((close, find(')', close + 2)?)));
            if let Some((close, end)) = link {
                out.extend(&chars[i + 1..close]);
                i = end + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// A description cut at a sentence, else a word, within `limit` characters.
pub(super) fn truncate(text: &str, limit: usize, links: bool) -> String {
    let cleaned = if links {
        strip_links(text)
    } else {
        text.to_string()
    };
    let trimmed: Vec<char> = cleaned.trim().chars().collect();
    if trimmed.len() <= limit {
        return trimmed.into_iter().collect();
    }
    let head = &trimmed[..limit];
    let sentence = (0..limit)
        .rev()
        .find(|&i| head[i] == '.' && head.get(i + 1).is_none_or(|&c| c == ' '));
    if let Some(end) = sentence {
        return head[..=end].iter().collect();
    }
    let cut = head.iter().rposition(|&c| c == ' ').unwrap_or(limit - 1);
    let mut out: String = head[..cut].iter().collect();
    out.push('…');
    out
}

fn flag(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name).long(name).help(help)
}

fn method(name: &str, spec: &Value) -> Command {
    let about = truncate(
        spec.str_at("description").unwrap_or(""),
        DESCRIPTION_LIMIT,
        true,
    );
    let mut cmd = Command::new(name.to_string())
        .about(about)
        .arg(flag("params", "JSON string for URL/Query parameters").value_name("JSON"))
        .arg(
            flag("output", "Output file path for binary responses")
                .short('o')
                .value_name("PATH"),
        );
    if spec.get("request").is_some() {
        cmd = cmd.arg(flag("json", "JSON string for the request body").value_name("JSON"));
    }
    if spec.flag("supportsMediaUpload") {
        cmd = cmd
            .arg(flag("upload", "Local file path to upload as media content (multipart upload)").value_name("PATH"))
            .arg(flag("upload-content-type", "MIME type of the uploaded file content (e.g. text/markdown). If omitted, detected from file extension or metadata mimeType").value_name("MIME"));
    }
    cmd.arg(
        flag(
            "page-all",
            "Auto-paginate through all results, outputting one JSON line per page (NDJSON)",
        )
        .action(ArgAction::SetTrue),
    )
    .arg(
        flag(
            "page-limit",
            "Maximum number of pages to fetch when using --page-all (default: 10)",
        )
        .value_name("N")
        .number(Number::U32),
    )
    .arg(
        flag(
            "page-delay",
            "Delay in milliseconds between page fetches (default: 100)",
        )
        .value_name("MS")
        .number(Number::U64),
    )
}

/// `None` for a resource with nothing under it.
fn resource(name: &str, spec: &Value) -> Option<Command> {
    let mut cmd = Command::new(name.to_string())
        .about(format!("Operations on the '{name}' resource"))
        .group();
    for (name, spec) in spec.entries("methods") {
        cmd = cmd.subcommand(method(name, spec));
    }
    for (name, spec) in spec.entries("resources") {
        if let Some(sub) = resource(name, spec) {
            cmd = cmd.subcommand(sub);
        }
    }
    (!cmd.subs.is_empty()).then_some(cmd)
}

/// The tree for one service's document.
pub(super) fn tree(doc: &Value) -> Command {
    let api = doc.str_at("name").unwrap_or_default();
    let about = doc.str_at("description").unwrap_or("Google Workspace CLI");
    let global = |name, help| flag(name, help).global(true);
    let mut root = Command::new("gws")
        .about(about.to_string())
        .group()
        .arg(global("sanitize", "Sanitize API responses through a Model Armor template. Requires cloud-platform scope. Format: projects/PROJECT/locations/LOCATION/templates/TEMPLATE. Also reads GWS_SANITIZE_TEMPLATE env var.").value_name("TEMPLATE"))
        .arg(global("dry-run", "Validate the request locally without sending it to the API").action(ArgAction::SetTrue))
        .arg(global("format", "Output format: json (default), table, yaml, csv").value_name("FORMAT"));
    root = helpers::add(api, root);
    // These two offer only their helpers.
    if !matches!(api, "modelarmor" | "workflow") {
        for (name, spec) in doc.entries("resources") {
            if let Some(sub) = resource(name, spec) {
                root = root.subcommand(sub);
            }
        }
    }
    root
}

pub(super) fn auth() -> Command {
    let switch = |name, help| flag(name, help).action(ArgAction::SetTrue);
    let login = Command::new("login")
        .about("Authenticate via OAuth2 (opens browser)")
        .arg(switch("readonly", "Request read-only scopes").conflicts_with_all(&["full", "scopes"]))
        .arg(
            switch("full", "Request all scopes incl. pubsub + cloud-platform")
                .conflicts_with_all(&["readonly", "scopes"]),
        )
        .arg(
            flag("scopes", "Comma-separated custom scopes")
                .value_name("scopes")
                .conflicts_with_all(&["readonly", "full"]),
        )
        .arg(
            flag(
                "services",
                "Comma-separated service names to limit scope picker (e.g. drive,gmail,sheets)",
            )
            .short('s')
            .value_name("services"),
        );
    Command::new("auth")
        .about("Manage authentication for Google Workspace APIs")
        .subcommand(login)
        .subcommand(
            Command::new("setup")
                .about("Configure GCP project + OAuth client (requires gcloud)")
                .raw(),
        )
        .subcommand(Command::new("status").about("Show current authentication state"))
        .subcommand(
            Command::new("export")
                .about("Print decrypted credentials to stdout")
                .arg(switch("unmasked", "Show secrets without masking")),
        )
        .subcommand(Command::new("logout").about("Clear saved credentials and token cache"))
}

pub(super) fn auth_setup() -> Command {
    let switch = |name, help| flag(name, help).action(ArgAction::SetTrue);
    Command::new("setup")
        .about("Configure GCP project + OAuth client (requires gcloud)")
        .arg(flag("project", "Use a specific GCP project").value_name("id"))
        .arg(switch(
            "login",
            "Run `gws auth login` after successful setup",
        ))
        .arg(switch("dry-run", "Preview changes without making them"))
}

/// What `gws` alone and `gws --help` print.
pub(super) fn usage() -> String {
    use std::fmt::Write;
    let mut out = String::from(
        r#"gws — Google Workspace CLI

USAGE:
    gws <service> <resource> [sub-resource] <method> [flags]
    gws schema <service.resource.method> [--resolve-refs]

EXAMPLES:
    gws drive files list --params '{"pageSize": 10}'
    gws drive files get --params '{"fileId": "abc123"}'
    gws sheets spreadsheets get --params '{"spreadsheetId": "..."}'
    gws gmail users messages list --params '{"userId": "me"}'
    gws schema drive.files.list

FLAGS:
    --params <JSON>       URL/Query parameters as JSON
    --json <JSON>         Request body as JSON (POST/PATCH/PUT)
    --upload <PATH>       Local file to upload as media content (multipart)
    --upload-content-type <MIME>  MIME type of the uploaded file (auto-detected from extension if omitted)
    --output <PATH>       Output file path for binary responses
    --format <FMT>        Output format: json (default), table, yaml, csv
    --api-version <VER>   Override the API version (e.g., v2, v3)
    --page-all            Auto-paginate, one JSON line per page (NDJSON)
    --page-limit <N>      Max pages to fetch with --page-all (default: 10)
    --page-delay <MS>     Delay between pages in ms (default: 100)

SERVICES:
"#,
    );
    for entry in SERVICES {
        let also = match &entry.aliases[1..] {
            [] => String::new(),
            rest => format!(" (also: {})", rest.join(", ")),
        };
        let _ = writeln!(
            out,
            "    {:<20} {}{also}",
            entry.aliases[0], entry.description
        );
    }
    out.push_str(
        r#"
ENVIRONMENT:
    GOOGLE_WORKSPACE_CLI_TOKEN               Pre-obtained OAuth2 access token (highest priority)
    GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE    Path to OAuth credentials JSON file
    GOOGLE_WORKSPACE_CLI_CLIENT_ID           OAuth client ID (for gws auth login)
    GOOGLE_WORKSPACE_CLI_CLIENT_SECRET       OAuth client secret (for gws auth login)
    GOOGLE_WORKSPACE_CLI_CONFIG_DIR          Override config directory (default: ~/.config/gws)
    GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND     Keyring backend: keyring (default) or file
    GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE   Default Model Armor template
    GOOGLE_WORKSPACE_CLI_SANITIZE_MODE       Sanitization mode: warn (default) or block
    GOOGLE_WORKSPACE_PROJECT_ID              Override the GCP project ID for quota and billing
    GOOGLE_WORKSPACE_CLI_LOG                 Log level for stderr (e.g., gws=debug)
    GOOGLE_WORKSPACE_CLI_LOG_FILE            Directory for JSON log files (daily rotation)

EXIT CODES:
    0    Success
    1    API error  — Google returned an error response
    2    Auth error — credentials missing or invalid
    3    Validation — bad arguments or input
    4    Discovery  — could not fetch API schema
    5    Internal   — unexpected failure

COMMUNITY:
    Star the repo: https://github.com/googleworkspace/cli
    Report bugs / request features: https://github.com/googleworkspace/cli/issues
    Please search existing issues first; if one already exists, comment there.

DISCLAIMER:
    This is not an officially supported Google product.
"#,
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_are_cut_like_the_originals() {
        assert_eq!(truncate(" [a](b) c [d] ", 200, true), "a c [d]");
        assert_eq!(truncate("One. Two three", 8, false), "One.");
        assert_eq!(truncate("alpha beta gamma", 12, false), "alpha beta…");
        assert_eq!(truncate("alphabetagamma", 6, false), "alpha…");
    }
}

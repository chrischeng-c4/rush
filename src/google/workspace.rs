//! gws 0.22.5, natively: its command line, help and errors, every Discovery
//! read, `schema`, `generate-skills` and `auth`. Writes and the other helpers
//! are left to the original. Neither a Discovery document nor an RPC can send
//! a request outside `https://*.googleapis.com`.
use super::{read_bytes, CliOutput, Env, TRANSPORT};

mod account;
pub(crate) mod auth;
mod cli;
mod discovery;
mod encoding;
mod execute;
mod helpers;
mod keychain;
mod login;
mod output;
mod prompt;
mod registry;
mod report;
mod schema;
mod setup;
mod skills;
mod store;
mod surface;
mod value;

use discovery::Loading;
use execute::Stop;
use output::Format;
use report::Failure;
use value::Value;

pub(in crate::google) use execute::serve;

impl From<Loading> for Stop {
    fn from(loading: Loading) -> Stop {
        match loading {
            Loading::Original => Stop::Original,
            Loading::Failed(failure) => Stop::Failed(failure),
        }
    }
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

/// The first word which names a command or service.
fn command_word(words: &[String]) -> Option<&str> {
    let mut words = words.iter().map(String::as_str);
    while let Some(word) = words.next() {
        if word == "--api-version" {
            words.next();
        } else if !word.starts_with("--") || matches!(word, "--help" | "--version") {
            return Some(word);
        }
    }
    None
}

/// Those after the service name, without `--api-version`.
fn service_words(words: &[String], service: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut skipped = false;
    let mut iter = words.iter();
    while let Some(word) = iter.next() {
        if word == "--api-version" {
            iter.next();
        } else if word.starts_with("--api-version=") {
        } else if !skipped && word == service {
            skipped = true;
        } else {
            out.push(word.clone());
        }
    }
    out
}

/// Help text, or a usage error as gws reports it.
fn declined(error: cli::Error) -> Result<CliOutput, Stop> {
    match error {
        cli::Error::Help(text) => Ok(super::local(0, text, String::new())),
        cli::Error::Usage(text) => Err(Failure::Validation(text).into()),
    }
}

fn auth_command(words: &[String], env: &Env<'_>) -> Result<CliOutput, Stop> {
    let tree = surface::auth();
    let matches = match cli::parse(&tree, &words[1..]) {
        Ok(matches) => matches,
        Err(error) => return declined(error),
    };
    match matches.path.first().map(String::as_str) {
        None => return Ok(super::local(0, cli::help(&tree), String::new())),
        Some("setup") => {
            if let Err(error) = cli::parse(&surface::auth_setup(), &matches.rest) {
                return declined(error);
            }
        }
        _ => {}
    }
    let action = auth::parse(words).ok_or(Stop::Original)?;
    auth::run(action, env).ok_or(Stop::Original)
}

/// The method the subcommands name.
fn method<'a>(doc: &'a Value, path: &[String]) -> Option<&'a Value> {
    let (name, resources) = path.split_last()?;
    let mut at = doc;
    for resource in resources {
        at = at.get("resources")?.get(resource)?;
    }
    at.get("methods")?.get(name)
}

fn service_command(words: &[String], first: &str, env: &Env<'_>) -> Result<CliOutput, Stop> {
    let mut version = None;
    for pair in words.windows(2).filter(|w| w[0] == "--api-version") {
        version = Some(pair[1].as_str());
    }
    let (name, suffix) = match first.split_once(':') {
        Some((name, suffix)) => (name, Some(suffix)),
        None => (first, None),
    };
    let service = surface::service(name).map_err(Failure::Validation)?;
    let version = version.or(suffix).unwrap_or(service.version);
    let dir = account::config_dir(env).ok_or(Stop::Original)?;
    let doc = if service.api == "workflow" {
        Value::object([
            ("name", Value::str("workflow")),
            (
                "description",
                Value::str("Cross-service productivity workflows"),
            ),
        ])
    } else {
        discovery::load(env, &dir, service.api, version)?
    };
    let tree = surface::tree(&doc);
    let mut matches = match cli::parse(&tree, &service_words(words, first)) {
        Ok(matches) => matches,
        Err(error) => return declined(error),
    };
    let mut warning = String::new();
    let mut format = match matches.get("format") {
        None => Format::Json,
        Some(text) => Format::parse(text).unwrap_or_else(|| {
            warning = format!(
                "warning: unknown output format '{}'; falling back to json (valid options: json, table, yaml, csv)\n",
                text.to_lowercase()
            );
            Format::Json
        }),
    };
    // Screening responses is not done here yet.
    let screening = [
        "GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE",
        "GWS_SANITIZE_TEMPLATE",
        "GOOGLE_WORKSPACE_CLI_SANITIZE_MODE",
    ];
    if matches.flag("sanitize") || screening.iter().any(|name| env.get(name).is_some()) {
        return Err(Stop::Original);
    }
    if matches.path.first().is_some_and(|p| p.starts_with('+')) {
        // `+read` is `values.get` with the default printer.
        if service.api != "sheets" || matches.path != ["+read"] {
            return Err(Stop::Original);
        }
        let params = Value::object([
            (
                "range",
                Value::str(matches.get("range").unwrap_or_default()),
            ),
            (
                "spreadsheetId",
                Value::str(matches.get("spreadsheet").unwrap_or_default()),
            ),
        ]);
        matches.path = ["spreadsheets", "values", "get"].map(str::to_string).into();
        matches.set("params", params.compact());
        format = Format::Json;
    }
    let method = method(&doc, &matches.path).ok_or(Stop::Original)?;
    if method.str_at("httpMethod") != Some("GET") || matches.flag("json") || matches.flag("upload")
    {
        return Err(Stop::Original);
    }
    execute::run(env, &dir, &doc, method, &matches, format, warning)
}

fn run(words: &[String], env: &Env<'_>) -> Result<CliOutput, Stop> {
    const NO_SERVICE: &str =
        "No service specified. Usage: gws <service> <resource> [sub-resource] <method> [flags]";
    if words.is_empty() {
        let mut out = Failure::Validation(NO_SERVICE.into()).output(env);
        out.stdout.splice(0..0, surface::usage().into_bytes());
        return Err(Stop::Done(out));
    }
    let first = command_word(words).ok_or_else(|| Failure::Validation(NO_SERVICE.into()))?;
    let config = || account::config_dir(env).ok_or(Stop::Original);
    match first {
        "--help" | "-h" => Ok(super::local(0, surface::usage(), String::new())),
        "--version" | "-V" | "version" => Ok(super::local(
            0,
            "gws 0.22.5\nThis is not an officially supported Google product.\n".into(),
            String::new(),
        )),
        "schema" => schema::run(env, &config()?, words),
        "generate-skills" => skills::run(env, &config()?, &words[1..]),
        "auth" => auth_command(words, env),
        _ => service_command(words, first, env),
    }
}

/// `None` leaves the command to the original.
pub(super) fn execute(words: &[String], env: &Env<'_>) -> Option<CliOutput> {
    let logging = ["GOOGLE_WORKSPACE_CLI_LOG", "GOOGLE_WORKSPACE_CLI_LOG_FILE"];
    if logging.iter().any(|name| env.get(name).is_some()) || dotenv_may_apply() {
        return None;
    }
    match run(words, env) {
        Ok(out) | Err(Stop::Done(out)) => Some(out),
        Err(Stop::Failed(failure)) => Some(failure.output(env)),
        Err(Stop::Original) => None,
    }
}

/// How `--agent-coverage` counts a command, from its words alone.
pub(super) fn status(words: &[String]) -> Option<&'static str> {
    if words.iter().any(|w| matches!(w.as_str(), "-h" | "--help")) {
        return Some("in-process");
    }
    let first = command_word(words)?;
    match first {
        "schema" | "generate-skills" | "--version" | "-V" | "version" => Some("in-process"),
        "auth" => auth::parse(words).map(|_| "in-process"),
        _ => {
            let service = surface::service(first.split(':').next()?).ok()?;
            let named = words
                .iter()
                .skip_while(|w| *w != first)
                .skip(1)
                .take_while(|w| !w.starts_with('-'))
                .last()?;
            // A guess from the name; other verbs are often POST methods.
            let read = (named == "+read" && service.api == "sheets")
                || ["get", "list", "export"]
                    .iter()
                    .any(|verb| named.starts_with(verb));
            read.then_some("daemon")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn coverage_counts_reads_and_local_commands() {
        for (line, expected) in [
            ("drive files list --params {}", Some("daemon")),
            ("calendar events get", Some("daemon")),
            ("sheets +read --range A", Some("daemon")),
            ("gmail +read --id 1", None),
            ("drive files download", None),
            ("gmail users messages search", None),
            ("drive:v3 files export", Some("daemon")),
            ("drive files delete", None),
            ("nothing files list", None),
            ("drive", None),
            ("", None),
            ("drive files --help", Some("in-process")),
            ("schema drive.File", Some("in-process")),
            ("auth status", Some("in-process")),
            ("auth nonsense", None),
        ] {
            assert_eq!(status(&words(line)), expected, "{line}");
        }
    }

    #[test]
    fn the_service_and_version_words_are_removed_once() {
        let args = words("--api-version v3 drive files get drive --api-version=v2");
        assert_eq!(command_word(&args), Some("drive"));
        assert_eq!(service_words(&args, "drive"), words("files get drive"));
        assert_eq!(command_word(&words("--api-version v3")), None);
    }

    #[test]
    fn a_settings_file_keeps_the_command_with_the_original() {
        assert!(names_gws_setting(b"# x\ngoogle_workspace_cli_token=1"));
        assert!(names_gws_setting(b"HTTPS_PROXY=x"));
        assert!(!names_gws_setting(b"PATH=/bin"));
    }
}

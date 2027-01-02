//! gws 0.22.5, natively: its command line, help and errors, every Discovery
//! read, `schema`, `generate-skills` and `auth`. Writes and the other helpers
//! are left to the original. Neither a Discovery document nor an RPC can send
//! a request outside `https://*.googleapis.com`.
//! Ported in part from gws (Apache-2.0, Copyright 2026 Google LLC):
//! crates/google-workspace-cli/src/main.rs (command dispatch, `--api-version`
//! handling and the message texts).
use super::{read_bytes, CliOutput, Env, TRANSPORT};
use std::borrow::Cow;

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
mod writes;

use discovery::Loading;
use execute::Stop;
use output::Format;
use report::Failure;
use value::Value;

pub(in crate::google) use execute::serve;

impl From<Loading> for Stop {
    fn from(loading: Loading) -> Stop {
        match loading {
            Loading::Original(why) => Stop::Original(why),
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

fn path_value<'a>(env: &'a Env<'_>) -> &'a str {
    env.temp
        .iter()
        .rev()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.as_str())
        .or_else(|| env.vars.get("PATH").map(|v| v.val.as_str()))
        .unwrap_or("/usr/bin:/bin")
}

/// Whether an original gws could be run in place of this one.
fn original_installed(arg0: &str, env: &Env<'_>) -> bool {
    if arg0.contains('/') {
        use std::os::unix::fs::PermissionsExt;
        return std::path::Path::new(arg0)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    }
    crate::shell::Shell::search_path(path_value(env), "gws").is_some()
}

/// Screening responses is not done here yet.
fn screening_var(env: &Env<'_>) -> Option<&'static str> {
    [
        "GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE",
        "GWS_SANITIZE_TEMPLATE",
        "GOOGLE_WORKSPACE_CLI_SANITIZE_MODE",
    ]
    .into_iter()
    .find(|name| env.get(name).is_some())
}

/// The words which name resources and a method: those which are neither a
/// flag nor the value of one.
fn method_words(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if let Some(flag) = arg.strip_prefix("--") {
            if !flag.contains('=') && !matches!(flag, "dry-run" | "page-all") {
                args.next();
            }
        } else if arg.len() == 2 && arg.starts_with('-') {
            args.next();
        } else if !arg.starts_with('-') {
            out.push(arg.as_str());
        }
    }
    out
}

/// What the words alone show Rush cannot handle yet, without reading Discovery.
fn unsupported_hint(
    alias: &str,
    api: &str,
    args: &[String],
    env: &Env<'_>,
) -> Option<Cow<'static, str>> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return None;
    }
    let words = method_words(args);
    // `help` asks about the words after it.
    if words.contains(&"help") {
        return None;
    }
    let given = |flag: &str| {
        args.iter()
            .any(|a| a.split_once('=').map_or(a.as_str(), |f| f.0) == flag)
    };
    if given("--sanitize") {
        return Some(Cow::Borrowed("--sanitize (Model Armor)"));
    }
    if let Some(var) = screening_var(env) {
        return Some(Cow::Owned(format!("{var} (Model Armor)")));
    }
    if let Some(&helper) = words.first().filter(|w| w.starts_with('+')) {
        if api == "sheets" && helper == "+read" {
            return None;
        }
        return Some(Cow::Owned(format!("helper '{alias} {helper}'")));
    }
    if let Some((_, methods)) = writes::WRITES.iter().find(|(name, _)| *name == api) {
        if let Some(path) = (2..=words.len()).find_map(|n| {
            let path = words[..n].join(".");
            methods.split(' ').any(|m| m == path).then_some(path)
        }) {
            return Some(Cow::Owned(format!("write method '{api}.{path}'")));
        }
    }
    if given("--upload") {
        return Some(Cow::Borrowed("--upload (media upload)"));
    }
    if given("--json") {
        return Some(Cow::Borrowed("--json (request body)"));
    }
    None
}

/// Whether the words alone show that the original will run this command, so
/// that no Discovery document has to be read or fetched for it.
#[cfg(test)]
fn surely_original(api: &str, args: &[String]) -> bool {
    let vars = std::collections::HashMap::new();
    let env = Env {
        vars: &vars,
        temp: &[],
    };
    unsupported_hint(api, api, args, &env).is_some()
}

/// Help text, or a usage error as gws reports it.
fn declined(error: cli::Error) -> Result<CliOutput, Stop> {
    match error {
        cli::Error::Help(text) => Ok(super::local(0, execute::shown(text), String::new())),
        cli::Error::Usage(text) => Err(Failure::Validation(execute::shown(text)).into()),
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
    let action = auth::parse(words).ok_or(Stop::Original(Cow::Borrowed(
        "this `auth` subcommand or flags",
    )))?;
    auth::run(action, env).map_err(Stop::Original)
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

fn service_command(
    arg0: &str,
    words: &[String],
    first: &str,
    env: &Env<'_>,
) -> Result<CliOutput, Stop> {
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
    let args = service_words(words, first);
    let hint = unsupported_hint(name, service.api, &args, env);
    // With no original to run it, usage errors are still reported here.
    if let Some(reason) = hint.as_ref().filter(|_| original_installed(arg0, env)) {
        return Err(Stop::Original(reason.clone()));
    }
    let dir = account::config_dir(env).ok_or(Stop::Original(Cow::Borrowed(
        "configuration directory (HOME is not set)",
    )))?;
    let doc = if service.api == "workflow" {
        Value::object([
            ("name", Value::str("workflow")),
            (
                "description",
                Value::str("Cross-service productivity workflows"),
            ),
        ])
    } else {
        match discovery::load(env, &dir, service.api, version) {
            Ok(doc) => doc,
            Err(Loading::Original(why)) => {
                let reason = if env.transport_setting().is_some() {
                    why
                } else {
                    hint.unwrap_or(why)
                };
                return Err(Stop::Original(reason));
            }
            Err(Loading::Failed(failure)) => return Err(Stop::Failed(failure)),
        }
    };
    let tree = surface::tree(&doc);
    let mut matches = match cli::parse(&tree, &args) {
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
    if matches.flag("sanitize") {
        return Err(Stop::Original(Cow::Borrowed("--sanitize (Model Armor)")));
    }
    if let Some(var) = screening_var(env) {
        return Err(Stop::Original(Cow::Owned(format!("{var} (Model Armor)"))));
    }
    if matches.path.first().is_some_and(|p| p.starts_with('+')) {
        // `+read` is `values.get` with the default printer.
        if service.api != "sheets" || matches.path != ["+read"] {
            return Err(Stop::Original(Cow::Owned(format!(
                "helper '{name} {}'",
                matches.path[0]
            ))));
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
    let method = method(&doc, &matches.path).ok_or_else(|| {
        Stop::Original(Cow::Owned(format!(
            "method '{}.{}'",
            service.api,
            matches.path.join(".")
        )))
    })?;
    let http_method = method.str_at("httpMethod").unwrap_or("unknown");
    if http_method != "GET" {
        return Err(Stop::Original(Cow::Owned(format!(
            "write method '{}.{}' ({http_method})",
            service.api,
            matches.path.join(".")
        ))));
    }
    if matches.flag("upload") {
        return Err(Stop::Original(Cow::Borrowed("--upload (media upload)")));
    }
    if matches.flag("json") {
        return Err(Stop::Original(Cow::Borrowed("--json (request body)")));
    }
    execute::run(env, &dir, &doc, method, &matches, format, warning)
}

fn run(arg0: &str, words: &[String], env: &Env<'_>) -> Result<CliOutput, Stop> {
    const NO_SERVICE: &str =
        "No service specified. Usage: gws <service> <resource> [sub-resource] <method> [flags]";
    if words.is_empty() {
        let mut out = Failure::Validation(NO_SERVICE.into()).output(env);
        out.stdout.splice(0..0, surface::usage().into_bytes());
        return Err(Stop::Done(out));
    }
    let first = command_word(words).ok_or_else(|| Failure::Validation(NO_SERVICE.into()))?;
    let config = || {
        account::config_dir(env).ok_or(Stop::Original(Cow::Borrowed(
            "configuration directory (HOME is not set)",
        )))
    };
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
        _ => service_command(arg0, words, first, env),
    }
}

/// Hand an unsupported form to the original when it is installed (or under
/// `RUSH_TOOL_STRICT=1`); otherwise report why it failed instead of exit 127.
fn hand_over(arg0: &str, env: &Env<'_>, reason: &str) -> Option<CliOutput> {
    if env.get("RUSH_TOOL_STRICT") == Some("1") || original_installed(arg0, env) {
        return None;
    }
    Some(super::local(
        3,
        String::new(),
        format!("rush: gws: {reason} is not supported natively and requires the original gws\n"),
    ))
}

/// `None` leaves the command to the original.
pub(super) fn execute(arg0: &str, words: &[String], env: &Env<'_>) -> Option<CliOutput> {
    if let Some(var) = ["GOOGLE_WORKSPACE_CLI_LOG", "GOOGLE_WORKSPACE_CLI_LOG_FILE"]
        .into_iter()
        .find(|name| env.get(name).is_some())
    {
        return hand_over(arg0, env, var);
    }
    if dotenv_may_apply() {
        return hand_over(arg0, env, ".env configuration");
    }
    match run(arg0, words, env) {
        Ok(out) | Err(Stop::Done(out)) => Some(out),
        Err(Stop::Failed(failure)) => Some(failure.output(env)),
        Err(Stop::Original(reason)) => hand_over(arg0, env, &reason),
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
    fn the_index_agrees_with_the_recorded_documents() {
        fn walk(node: &Value, prefix: String, api: &str, seen: &mut usize) {
            for (name, method) in node.entries("methods") {
                let args = words(&format!("{prefix}{name}").replace('.', " "));
                let write = method.str_at("httpMethod") != Some("GET");
                assert_eq!(surely_original(api, &args), write, "{api} {prefix}{name}");
                *seen += 1;
            }
            for (name, resource) in node.entries("resources") {
                walk(resource, format!("{prefix}{name}."), api, seen);
            }
        }
        let docs = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/google/gws-cli/docs"
        );
        let mut seen = 0;
        for entry in std::fs::read_dir(docs).unwrap() {
            let path = entry.unwrap().path();
            let doc = value::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let api = doc.str_at("name").unwrap().to_string();
            walk(&doc, String::new(), &api, &mut seen);
        }
        assert!(seen > 100, "{seen}");
    }

    #[test]
    fn a_settings_file_keeps_the_command_with_the_original() {
        assert!(names_gws_setting(b"# x\ngoogle_workspace_cli_token=1"));
        assert!(names_gws_setting(b"HTTPS_PROXY=x"));
        assert!(!names_gws_setting(b"PATH=/bin"));
    }
}

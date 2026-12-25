//! Native `lighthouse` (issues #170, #171 and #172): command line, config, presets, how Chrome
//! starts and ends, how it loads a page, and reports of a page or of saved artifacts (`-A`).
//! See docs/issues/027-lighthouse-native.md. A run that rush cannot do yet names what is
//! missing, starts no Chrome and writes no report.
//!
//! Ported from Lighthouse 13.9.1 (`cli/bin.js`, `cli/cli-flags.js`), Apache-2.0,
//! Copyright 2016-2017 Google LLC; rewritten in Rust for rush.

mod args;
mod audits;
mod cdp;
mod chrome;
mod chrome_flags;
mod config;
mod data;
mod date;
mod domains;
mod driver;
mod gatherers;
mod images;
mod instruments;
mod js;
mod link_header;
mod messages;
mod navigation;
mod network;
mod report;
mod robots;
mod run;
mod signals;
#[cfg(test)]
mod tests;
mod url;
mod wait;

use crate::ipc::Json;
use args::{text, Parsed, Value};
use std::path::Path;

/// What `rush` prints for `--version`.
const VERSION: &str = "13.9.1";
/// `--help` as official Lighthouse prints it to a pipe and to an 80-column terminal.
const HELP_PIPE: &str = include_str!("lighthouse/data/help-pipe.txt");
const HELP_TERMINAL: &str = include_str!("lighthouse/data/help-80.txt");
const LIST_AUDITS: &str = include_str!("lighthouse/data/list-all-audits.json");
const LIST_LOCALES: &str = include_str!("lighthouse/data/list-locales.txt");
const LIST_TRACE_CATEGORIES: &str = include_str!("lighthouse/data/list-trace-categories.txt");

/// What a command line asks for.
#[derive(Debug)]
pub(crate) enum Plan {
    Help,
    Version,
    ListAudits,
    ListLocales,
    ListTraceCategories,
    /// A command line that official Lighthouse refuses before it starts.
    Usage(String),
    /// A config that official Lighthouse refuses.
    Config(String),
    /// Refused by `rush` on purpose (027 section 11).
    Refused(String),
    Run(Box<Run>),
}

#[derive(Debug)]
pub(crate) struct Run {
    pub urls: Vec<String>,
    /// The values of `--chrome-flags`, and the arguments for Chrome that they make.
    #[cfg_attr(not(test), allow(dead_code))]
    pub chrome_flags: Vec<String>,
    pub chrome_args: Vec<String>,
    pub ignore_default_flags: bool,
    pub settings: Json,
    /// Category id and number of its audits, in report order.
    pub categories: Vec<(String, usize)>,
    /// Ids, in the order of the config.
    pub audits: Vec<String>,
    /// `--output`, and the file or directory for it.
    pub outputs: Vec<String>,
    pub output_path: Option<String>,
    pub quiet: bool,
    /// Flags for files that rush does not write or read yet.
    pub extras: Vec<&'static str>,
}

impl Run {
    /// `auditMode` (`-A`): use saved artifacts. `gatherMode` (`-G`): save them.
    fn has_mode(&self, key: &str) -> bool {
        match self.settings.get(key) {
            Some(Json::Bool(on)) => *on,
            Some(Json::Str(dir)) => !dir.is_empty(),
            _ => false,
        }
    }
}

pub(crate) struct Output {
    pub stdout: String,
    pub stderr: String,
    pub status: i32,
}

/// Run the command line of `lighthouse`; `terminal`: stdout is a terminal, `env`: the
/// environment of the command.
pub(crate) fn run(args: &[String], cwd: &Path, terminal: bool, env: &[(String, String)]) -> Output {
    let out = |stdout: &str| Output {
        stdout: stdout.to_string(),
        stderr: String::new(),
        status: 0,
    };
    let fail = |stderr: String| Output {
        stdout: String::new(),
        stderr,
        status: 1,
    };
    match plan(args, cwd) {
        Plan::Help if terminal => out(HELP_TERMINAL),
        Plan::Help => out(HELP_PIPE),
        Plan::Version => out(&format!("{VERSION}\n")),
        Plan::ListAudits => out(LIST_AUDITS),
        Plan::ListLocales => out(LIST_LOCALES),
        Plan::ListTraceCategories => out(LIST_TRACE_CATEGORIES),
        Plan::Usage(m) => fail(format!("{m}\n\nSpecify --help for available options\n")),
        Plan::Config(m) => fail(format!("Runtime error encountered: {m}\n")),
        Plan::Refused(m) => fail(format!("rush: lighthouse: {m}\n")),
        Plan::Run(run) => {
            if cfg!(debug_assertions) {
                if let Some(how) = chrome::var(env, "RUSH_TEST_LIGHTHOUSE_LAUNCH") {
                    return only_launch(&run, cwd, env, how);
                }
            }
            let missing = run::unsupported(&run);
            if missing.is_empty() {
                return run::run(&run, cwd, terminal, env);
            }
            // A report is whole or it is not written.
            fail(format!(
                "rush: lighthouse: the native version cannot run this yet: {}. No report was \
                 written. To run it, install Lighthouse (npm install -g lighthouse).\n",
                missing.join("; ")
            ))
        }
    }
}

/// For the tests of #171, in a debug build: start Chrome, print its version and end it. `how`
/// is `<ms>`, the time that Chrome has to start, and then maybe `,hold`: wait until Chrome is
/// quiet for that time, or `,panic`.
fn only_launch(run: &Run, cwd: &Path, env: &[(String, String)], how: &str) -> Output {
    let (ms, then) = how.split_once(',').unwrap_or((how, ""));
    let limit = std::time::Duration::from_millis(ms.parse().unwrap_or(0));
    let launch = || {
        let mut chrome = chrome::Chrome::launch(&chrome::Options {
            flags: &run.chrome_args,
            ignore_default_flags: run.ignore_default_flags,
            env,
            cwd,
            startup: limit,
        })?;
        assert!(then != "panic", "RUSH_TEST_LIGHTHOUSE_LAUNCH");
        if then == "hold" {
            while chrome.cdp.event(limit)?.is_some() {}
        }
        Ok(format!("{}\n", chrome.product))
    };
    let (stdout, stderr, status) = match launch() {
        Ok(product) => (product, String::new(), 0),
        Err(cdp::Error::Interrupted(signal)) => (String::new(), String::new(), 128 + signal),
        Err(e) => (
            String::new(),
            format!("Runtime error encountered: {e}\n"),
            1,
        ),
    };
    Output {
        stdout,
        stderr,
        status,
    }
}

pub(crate) fn plan(args: &[String], cwd: &Path) -> Plan {
    let mut parsed = args::scan(args);
    // `help` and `--version` come before every error.
    if parsed.flag("help") || parsed.positional.last().is_some_and(|p| p == "help") {
        return Plan::Help;
    }
    if parsed.flag("version") {
        return Plan::Version;
    }
    if let Err(m) = args::merge_file(&mut parsed, cwd) {
        return Plan::Usage(m);
    }
    let flags = match Flags::read(&parsed, cwd) {
        Ok(flags) => flags,
        Err(m) => return Plan::Usage(m),
    };
    if parsed.flag("listAllAudits") {
        return Plan::ListAudits;
    }
    if parsed.flag("listLocales") {
        return Plan::ListLocales;
    }
    if parsed.flag("listTraceCategories") {
        return Plan::ListTraceCategories;
    }
    if let Some(m) = refused(&parsed) {
        return Plan::Refused(m);
    }
    resolve(&parsed, flags, cwd)
}

/// The flags after `coerce`, choices and the check of `yargs`.
struct Flags {
    urls: Vec<String>,
    output_path: Option<String>,
    settings: Vec<(String, Json)>,
}

/// `value` of a flag that is a string or a boolean, such as `-G`.
fn optional(parsed: &Parsed, name: &str) -> Result<Option<Value>, String> {
    match parsed.values(name) {
        None => Ok(None),
        Some([v @ (Value::Str(_) | Value::Bool(_))]) => Ok(Some(v.clone())),
        Some(_) => Err("Invalid value: Argument must be a string or a boolean".into()),
    }
}

fn truthy(value: &Option<Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Str(s)) => !s.is_empty(),
        _ => false,
    }
}

fn number(n: f64) -> Json {
    if !n.is_finite() {
        Json::Null
    } else if n.fract() == 0.0 && n.abs() < 9e15 {
        Json::Int(n as i64)
    } else {
        Json::Float(n)
    }
}

fn json(value: &Value) -> Json {
    match value {
        Value::Bool(b) => Json::Bool(*b),
        Value::Str(s) => Json::Str(s.clone()),
        Value::Num(n) => number(*n),
        Value::Json(j) => j.clone(),
    }
}

fn list(items: Vec<String>) -> Json {
    Json::Array(items.into_iter().map(Json::Str).collect())
}

fn split(items: Vec<String>) -> Vec<String> {
    items
        .iter()
        .flat_map(|v| v.split(',').map(str::to_string))
        .collect()
}

/// Was `--no-<name>` given?
fn negated(parsed: &Parsed, name: &str) -> bool {
    parsed
        .values(name)
        .is_some_and(|v| v.contains(&Value::Bool(false)))
}

/// `--screenEmulation.*` and `--throttling.*`: an object of numbers and booleans.
fn object(
    parsed: &Parsed,
    name: &str,
    numbers: &[&str],
    booleans: &[&str],
) -> Result<Option<Json>, String> {
    let example = match name {
        "throttling" => "'throttling.rttMs', 'throttling.throughputKbps', etc",
        _ => "'screenEmulation.width', 'screenEmulation.deviceScaleFactor', etc",
    };
    if parsed.values(name).is_some() {
        return Err(format!(
            "Invalid value: Argument '{name}' must be an object, specified per-property ({example})"
        ));
    }
    if !parsed.has_members(name) {
        return Ok(None);
    }
    let mut out = Vec::new();
    for key in numbers {
        match parsed.member(name, key) {
            None => {}
            Some([Value::Num(n)]) => out.push((key.to_string(), number(*n))),
            Some(_) => return Err(format!("Invalid value: '{name}.{key}' must be a number")),
        }
    }
    for key in booleans {
        let value = match parsed.member(name, key) {
            None => continue,
            Some([Value::Bool(b)]) => *b,
            Some([Value::Str(s)]) if s == "true" || s == "false" => s == "true",
            Some(_) => return Err(format!("Invalid value: '{name}.{key}' must be a boolean")),
        };
        out.push((key.to_string(), Json::Bool(value)));
    }
    Ok(Some(Json::Object(out)))
}

const CHOICES: &[(&str, &str, &[&str])] = &[
    ("preset", "preset", &["perf", "experimental", "desktop"]),
    ("formFactor", "form-factor", &["mobile", "desktop"]),
    (
        "throttlingMethod",
        "throttling-method",
        &["devtools", "provided", "simulate"],
    ),
];

impl Flags {
    /// The order of the checks is that of `yargs`: the first error is reported.
    fn read(parsed: &Parsed, cwd: &Path) -> Result<Flags, String> {
        let mut settings: Vec<(String, Json)> = Vec::new();
        let mut set = |key: &str, value: Json| settings.push((key.to_string(), value));

        if let Some(screen) = object(
            parsed,
            "screenEmulation",
            &["width", "height", "deviceScaleFactor"],
            &["mobile", "disabled"],
        )? {
            set("screenEmulation", screen);
        }
        if let Some(agent) = optional(parsed, "emulatedUserAgent")? {
            set("emulatedUserAgent", json(&agent));
        }
        let gather = optional(parsed, "gatherMode")?;
        let audit = optional(parsed, "auditMode")?;
        for (key, value) in [("gatherMode", &gather), ("auditMode", &audit)] {
            if let Some(value) = value {
                set(key, json(value));
            }
        }
        for key in ["onlyAudits", "onlyCategories", "skipAudits"] {
            if negated(parsed, key) {
                return Err("value.split is not a function".into());
            }
            if let Some(items) = parsed.list(key) {
                set(key, list(split(items)));
            }
        }

        let mut urls = parsed.positional.clone();
        if let Some(values) = parsed.values("urlFile") {
            let name: Vec<String> = values.iter().map(text).collect();
            let name = name.join(",");
            let unreadable = || format!("--url-file ({name}) cannot be read");
            if name.is_empty() || values.len() != 1 || negated(parsed, "urlFile") {
                return Err(unreadable());
            }
            let lines = std::fs::read_to_string(cwd.join(&name)).map_err(|_| unreadable())?;
            urls.extend(
                lines
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .map(str::to_string),
            );
        }

        if negated(parsed, "output") {
            return Err(
                "Invalid values. Argument 'output' must be an array from choices \"json\", \"html\", \"csv\""
                    .into(),
            );
        }
        let outputs = split(parsed.list("output").unwrap_or_else(|| vec!["html".into()]));
        if let Some(bad) = outputs
            .iter()
            .find(|o| !["json", "html", "csv"].contains(&o.as_str()))
        {
            return Err(format!(
                "\"{bad}\" is not a valid 'output' value. Argument 'output' must be an array from choices \"json\", \"html\", \"csv\""
            ));
        }
        set("output", list(outputs));

        let mut output_path = None;
        if let Some(values) = parsed.values("outputPath") {
            let name: Vec<String> = values.iter().map(text).collect();
            let name = name.join(",");
            let parent = Path::new(&name)
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            if name.is_empty()
                || values.len() != 1
                || negated(parsed, "outputPath")
                || !cwd.join(parent).exists()
            {
                return Err(format!("--output-path ({name}) cannot be written to"));
            }
            output_path = Some(name);
        }

        match parsed.values("locale") {
            None => {}
            Some([Value::Str(s)]) => set("locale", Json::Str(s.clone())),
            Some(_) => return Err("Invalid value: Argument 'locale' must be a string".into()),
        }
        if let Some(throttling) = object(
            parsed,
            "throttling",
            &[
                "rttMs",
                "throughputKbps",
                "requestLatencyMs",
                "downloadThroughputKbps",
                "uploadThroughputKbps",
                "cpuSlowdownMultiplier",
            ],
            &[],
        )? {
            set("throttling", throttling);
        }
        if negated(parsed, "plugins") {
            return Err("value.split is not a function".into());
        }
        // Given twice, `refused` answers.
        if let Some(values @ [_]) = parsed.values("extraHeaders") {
            set("extraHeaders", extra_headers(values, cwd)?);
        }

        let mut bad = String::new();
        for name in parsed.names() {
            let Some((_, flag, choices)) = CHOICES.iter().find(|(n, ..)| *n == name) else {
                continue;
            };
            for value in parsed.values(name).unwrap_or_default() {
                let given = match value {
                    Value::Bool(b) => b.to_string(),
                    other => format!("\"{}\"", text(other)),
                };
                if !choices.contains(&text(value).as_str()) {
                    let choices: Vec<String> = choices.iter().map(|c| format!("\"{c}\"")).collect();
                    bad.push_str(&format!(
                        "\n  Argument: {flag}, Given: {given}, Choices: {}",
                        choices.join(", ")
                    ));
                }
            }
        }
        if !bad.is_empty() {
            return Err(format!("Invalid values:{bad}"));
        }
        // Given twice it is an array, which the check of the settings can refuse.
        for key in ["formFactor", "throttlingMethod"] {
            match parsed.values(key) {
                Some([value]) => set(key, json(value)),
                Some(values) => set(key, Json::Array(values.iter().map(json).collect())),
                None => {}
            }
        }

        let gathers = truthy(&gather) || truthy(&audit);
        if urls.len() > 1 {
            if gathers {
                return Err(
                    "Cannot use -G/--gather-mode or -A/--audit-mode when auditing multiple URLs"
                        .into(),
                );
            }
            if output_path.as_ref().is_some_and(|p| !cwd.join(p).is_dir()) {
                return Err(
                    "--output-path must be an existing directory when auditing multiple URLs"
                        .into(),
                );
            }
        }
        let lists = ["listAllAudits", "listLocales", "listTraceCategories"]
            .iter()
            .any(|f| parsed.flag(f));
        let audit_only = truthy(&audit) && !truthy(&gather);
        if urls.is_empty() && !lists && !audit_only {
            return Err("Please provide a url".into());
        }

        if let Some(value) = parsed.single("maxWaitForLoad") {
            // `--no-max-wait-for-load` is 0.
            let value = match value {
                Value::Bool(false) => Json::Int(0),
                other => json(other),
            };
            set("maxWaitForLoad", value);
        }
        if let Some(value) = parsed.single("additionalTraceCategories") {
            set("additionalTraceCategories", json(value));
        }
        if let Some(values) = parsed.values("blockedUrlPatterns") {
            set(
                "blockedUrlPatterns",
                Json::Array(values.iter().map(json).collect()),
            );
        }
        for key in [
            "disableStorageReset",
            "disableFullPageScreenshot",
            "ignoreStatusCode",
        ] {
            if parsed.values(key).is_some() {
                set(key, Json::Bool(parsed.flag(key)));
            }
        }
        // `cli/run.js` overrides what `--channel` says.
        set("channel", Json::Str("cli".into()));
        Ok(Flags {
            urls,
            output_path,
            settings,
        })
    }
}

/// A JSON object, or the path of a file that holds one.
fn extra_headers(values: &[Value], cwd: &Path) -> Result<Json, String> {
    let value = match values {
        [Value::Json(object)] => return Ok(object.clone()),
        [Value::Str(value)] => value,
        _ => return Err("Invalid value: Argument 'extra-headers' must be a string".into()),
    };
    // The headers can hold secrets: an error never repeats them.
    let text = if value.starts_with('{') {
        value.clone()
    } else {
        std::fs::read_to_string(cwd.join(value)).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                format!("ENOENT: no such file or directory, open '{value}'")
            }
            _ => format!("cannot read '{value}': {e}"),
        })?
    };
    Json::parse(&text).map_err(|_| "Invalid value: 'extra-headers' is not valid JSON".into())
}

/// Flags that `refused` allows only once; `formFactor` is checked after the settings.
const ONCE: &[(&str, &str)] = &[
    ("cliFlagsPath", "--cli-flags-path"),
    ("maxWaitForLoad", "--max-wait-for-load"),
    ("throttlingMethod", "--throttling-method"),
    ("additionalTraceCategories", "--additional-trace-categories"),
    ("port", "--port"),
    ("hostname", "--hostname"),
    ("extraHeaders", "--extra-headers"),
    (
        "precomputedLanternDataPath",
        "--precomputed-lantern-data-path",
    ),
    ("lanternDataOutputPath", "--lantern-data-output-path"),
    ("configPath", "--config-path"),
    ("preset", "--preset"),
];

/// Forms that `rush` does not support and does not answer differently.
fn refused(parsed: &Parsed) -> Option<String> {
    // Official Lighthouse takes each of these as an array when it is given twice,
    // and goes wrong later or ignores one of the values. rush does not guess.
    for (name, flag) in ONCE {
        if parsed.values(name).is_some_and(|v| v.len() > 1) {
            return Some(format!("{flag} was given more than once."));
        }
    }
    if parsed.flag("debugNavigation") {
        return Some("--debug-navigation is not supported.".into());
    }
    if parsed
        .values("port")
        .unwrap_or_default()
        .iter()
        // `--no-port` is port 0.
        .any(|v| !matches!(v, Value::Num(n) if *n == 0.0) && !matches!(v, Value::Bool(false)))
    {
        return Some(
            "--port is not supported: rush starts its own Chrome and talks to it over a pipe."
                .into(),
        );
    }
    let local =
        |host: &str| host == "localhost" || host == "127.0.0.1" || host.ends_with(".localhost");
    if parsed
        .values("hostname")
        .unwrap_or_default()
        .iter()
        .any(|v| !local(&text(v)))
    {
        return Some("--hostname with a remote host is not supported.".into());
    }
    if parsed.values("plugins").is_some_and(|v| !v.is_empty()) {
        return Some("--plugins is not supported: rush does not run JavaScript.".into());
    }
    None
}

/// The config file or the preset, then the settings and the selected audits.
fn resolve(parsed: &Parsed, flags: Flags, cwd: &Path) -> Plan {
    let mut experimental = false;
    let path = parsed
        .single("configPath")
        .filter(|v| !matches!(v, Value::Bool(false)))
        .map(text)
        .filter(|p| !p.is_empty());
    let config = match path {
        Some(path) => match config_file(&path, cwd) {
            Ok(settings) => settings,
            Err(plan) => return plan,
        },
        None => match parsed.single("preset") {
            None => Vec::new(),
            Some(name) => {
                let name = text(name);
                experimental = name == "experimental";
                config::preset(&name)
            }
        },
    };
    let settings = match config::settings(config, flags.settings) {
        Ok(settings) => settings,
        Err(m) => return Plan::Config(m),
    };
    // The flag is refused before; a config file can ask for it too.
    let is_debugged = match settings.get("debugNavigation") {
        None | Some(Json::Null | Json::Bool(false) | Json::Int(0)) => false,
        Some(Json::Str(text)) => !text.is_empty(),
        Some(_) => true,
    };
    if is_debugged {
        return Plan::Refused("the setting 'debugNavigation' is not supported.".into());
    }
    if parsed.values("formFactor").is_some_and(|v| v.len() > 1) {
        return Plan::Refused("--form-factor was given more than once.".into());
    }
    let selection = match config::select(&settings, experimental) {
        Ok(selection) => selection,
        Err(m) => return Plan::Config(m),
    };
    let chrome_flags: Vec<String> = parsed
        .values("chromeFlags")
        .unwrap_or_default()
        .iter()
        .filter(|v| !matches!(v, Value::Bool(_)))
        .map(text)
        .filter(|f| !f.is_empty())
        .collect();
    let chrome_args = match chrome_flags::split(&chrome_flags) {
        Ok(args) => args,
        Err(m) => return Plan::Refused(m),
    };
    let extras = [
        ("saveAssets", "--save-assets"),
        ("lanternDataOutputPath", "--lantern-data-output-path"),
        (
            "precomputedLanternDataPath",
            "--precomputed-lantern-data-path",
        ),
    ];
    let is_given = |name: &str| match parsed.single(name) {
        Some(Value::Bool(on)) => *on,
        Some(value) => !text(value).is_empty(),
        None => false,
    };
    Plan::Run(Box::new(Run {
        urls: flags.urls,
        output_path: flags.output_path,
        outputs: run::outputs(&settings),
        quiet: parsed.flag("quiet") && !parsed.flag("verbose"),
        extras: extras
            .into_iter()
            .filter(|(name, _)| is_given(name))
            .map(|(_, flag)| flag)
            .collect(),
        chrome_flags,
        chrome_args,
        ignore_default_flags: parsed.flag("chromeIgnoreDefaultFlags"),
        settings,
        categories: selection.categories,
        audits: selection.audits,
    }))
}

/// The settings of a `.json` config that extends the default one.
fn config_file(path: &str, cwd: &Path) -> Result<Vec<(String, Json)>, Plan> {
    if !path.ends_with(".json") {
        return Err(Plan::Refused(format!(
            "{path}: only .json configs are supported; rush does not run .js configs."
        )));
    }
    let read = std::fs::read_to_string(cwd.join(path))
        .map_err(|e| e.to_string())
        .and_then(|t| Json::parse(&t));
    let entries = match read {
        Ok(Json::Object(entries)) => entries,
        Ok(_) => return Err(Plan::Refused(format!("{path}: not a JSON object."))),
        Err(e) => return Err(Plan::Refused(format!("cannot read {path}: {e}"))),
    };
    let mut settings = Vec::new();
    let mut extends = false;
    for (key, value) in entries {
        match (key.as_str(), value) {
            ("extends", Json::Str(s)) if s == "lighthouse:default" => extends = true,
            ("extends", _) => {
                return Err(Plan::Config(
                    "`lighthouse:default` is the only valid extension method.".into(),
                ))
            }
            ("settings", Json::Object(entries)) => settings = entries,
            // What official Lighthouse says of it.
            ("settings", Json::Null) => {
                return Err(Plan::Config(
                    "Cannot convert undefined or null to object".into(),
                ))
            }
            (key, _) => {
                return Err(Plan::Refused(format!(
                    "{path}: the config key '{key}' is not supported yet; \
                     only 'extends' and 'settings' are."
                )))
            }
        }
    }
    if !extends {
        return Err(Plan::Refused(format!(
            "{path}: a config must extend 'lighthouse:default'."
        )));
    }
    Ok(settings)
}

/// A program that `PATH` gives, but that cannot start: a Node script without its
/// `node` (027 section 8, D12). Any other program runs.
pub(crate) fn lacks_node(program: &str, path: &str) -> bool {
    use std::io::Read;
    let mut head = [0u8; 256];
    let Ok(n) = std::fs::File::open(program).and_then(|mut f| f.read(&mut head)) else {
        return false;
    };
    let Some(line) = head[..n].strip_prefix(b"#!") else {
        return false;
    };
    let line = line.split(|&b| b == b'\n').next().unwrap_or_default();
    let line = String::from_utf8_lossy(line);
    let mut words = line.split_whitespace();
    let Some(interpreter) = words.next() else {
        return false;
    };
    let name = interpreter.rsplit('/').next().unwrap_or_default();
    match name {
        "node" => crate::shell::Shell::search_path("", interpreter).is_none(),
        "env" => {
            let program = words.find(|w| !w.starts_with('-') && !w.contains('='));
            program == Some("node") && crate::shell::Shell::search_path(path, "node").is_none()
        }
        _ => false,
    }
}

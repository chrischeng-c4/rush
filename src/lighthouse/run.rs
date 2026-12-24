//! A run: the artifacts of a page or, with `-A`, saved ones, and the report from them (027
//! section 7.4).
//!
//! Ported from Lighthouse 13.9.1 (`cli/run.js`, `cli/printer.js`, `core/runner.js`,
//! `core/lib/asset-saver.js` and `report/generator/file-namer.js`), Apache-2.0,
//! Copyright 2016-2017 Google LLC; rewritten in Rust for rush.

use super::audits;
use super::cdp;
use super::date::{self, Zone};
use super::driver::Error;
use super::js;
use super::navigation;
use super::network;
use super::report::{self, Source, Texts};
use super::url::Url;
use super::{Output, Run};
use crate::ipc::Json;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// What rush cannot do of this run yet.
pub(super) fn unsupported(run: &Run) -> Vec<String> {
    let mut out = Vec::new();
    if run.has_mode("gatherMode") {
        out.push("save the artifacts (-G)".to_string());
    } else if run.urls.len() > 1 && !run.has_mode("auditMode") {
        out.push("test more than one URL".into());
    }
    let other = |id: &&String| !audits::IDS.contains(&id.as_str());
    let missing: Vec<&str> = run
        .audits
        .iter()
        .filter(other)
        .map(String::as_str)
        .collect();
    let by_id = run.settings.get("onlyAudits").and_then(Json::as_array);
    if !missing.is_empty() {
        out.push(if by_id.is_some() || run.categories.is_empty() {
            format!("run these audits: {}", missing.join(", "))
        } else {
            let names: Vec<&str> = run.categories.iter().map(|(n, _)| n.as_str()).collect();
            format!("run these categories: {}", names.join(", "))
        });
    }
    if run.outputs.iter().any(|output| output == "html") {
        out.push("write an html report (use --output=json or --output=csv)".into());
    }
    out.extend(run.extras.iter().map(|flag| format!("use {flag}")));
    out
}

/// The lines for standard error, as `lighthouse-logger` writes them.
struct Log {
    text: String,
    quiet: bool,
}

impl Log {
    fn line(&mut self, title: &str, text: &str) {
        if !self.quiet {
            self.text
                .push_str(&format!("  LH:{title} {}\n", printable(text)));
        }
    }
}

/// Without what could act on a terminal.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|&c| matches!(c, '\n' | '\t') || !js::is_control(c))
        .collect()
}

/// `terminal`: stdout is a terminal.
pub(super) fn run(run: &Run, cwd: &Path, terminal: bool, env: &[(String, String)]) -> Output {
    let mut log = Log {
        text: String::new(),
        quiet: run.quiet,
    };
    let mut stdout = String::new();
    let error = match report(run, cwd, env, &mut log, &mut stdout) {
        Ok(runtime_error) => runtime_error,
        Err(Stop::Signal(signal)) => {
            return Output {
                stdout: String::new(),
                stderr: log.text,
                status: 128 + signal,
            }
        }
        Err(Stop::Error(error)) => Some(error),
    };
    if terminal {
        stdout = match run.outputs == ["csv"] {
            true => {
                let rows: Vec<String> = stdout.split("\r\n").map(printable).collect();
                rows.join("\r\n")
            }
            false => js::for_terminal(&stdout),
        };
    }
    let mut stderr = log.text;
    if let Some(error) = &error {
        stderr.push_str(&format!(
            "Runtime error encountered: {}\n",
            printable(error)
        ));
    }
    Output {
        stdout,
        stderr,
        status: error.is_some().into(),
    }
}

/// Why there is no report.
enum Stop {
    Signal(i32),
    Error(String),
}

impl From<String> for Stop {
    fn from(error: String) -> Stop {
        Stop::Error(error)
    }
}

impl From<&str> for Stop {
    fn from(error: &str) -> Stop {
        Stop::Error(error.into())
    }
}

/// Make and write the report. The result is the error of the page, if it has one.
fn report(
    run: &Run,
    cwd: &Path,
    env: &[(String, String)],
    log: &mut Log,
    stdout: &mut String,
) -> Result<Option<String>, Stop> {
    let start = Instant::now();
    let saved = run
        .has_mode("auditMode")
        .then(|| cwd.join(run.settings.get_str("auditMode").unwrap_or("latest-run")));
    let artifacts = saved.as_deref().map(|dir| {
        if !run.urls.is_empty() {
            log.line(
                "CLI:warn",
                "URL parameter is ignored if -A flag is used without -G flag",
            );
        }
        let artifacts = load(dir, log)?;
        if let Some(saved) = artifacts.get("settings").filter(|s| **s != Json::Null) {
            same_settings(saved, &run.settings)?;
        }
        Ok::<_, String>(artifacts)
    });
    let artifacts = artifacts.transpose()?;

    // Every language but two is English (D1).
    let locale = run.settings.get_str("locale").unwrap_or("en-US");
    let mut settings = run.settings.clone();
    let mut warnings = Vec::new();
    if !["en-US", "en", "zh-TW"].contains(&locale) {
        warnings.push(Json::Str(format!(
            "rush has no report texts for the language {locale}; this report is in English."
        )));
        if let Json::Object(entries) = &mut settings {
            for (_, value) in entries.iter_mut().filter(|(key, _)| key == "locale") {
                *value = Json::Str("en-US".into());
            }
        }
    }
    let mut texts = Texts::load(locale)?;
    texts.zone = Zone::of(env);
    let artifacts = match artifacts {
        Some(artifacts) => artifacts,
        None => gather(run, cwd, env, &texts, start, log)?,
    };
    if report::has_unknown_error(&artifacts, &texts) {
        return Err("the artifacts have an error of another version of Lighthouse".into());
    }

    log.line("status", "Analyzing and running audits...");
    for id in &run.audits {
        let meta = texts.data.get("audits").and_then(|audits| audits.get(id));
        let title = meta.and_then(|m| m.get("title")?.get_str("formattedDefault"));
        log.line("status", &format!("Auditing: {}", title.unwrap_or(id)));
    }
    let lhr = report::result(Source {
        artifacts: &artifacts,
        settings: &settings,
        categories: run.categories.iter().map(|(id, _)| id.as_str()).collect(),
        audits: &run.audits,
        warnings,
        texts: &texts,
        start,
    })?;
    log.line("status", "Generating results...");
    let json = js::pretty(&lhr);
    if let Some(dir) = &saved {
        write(&dir.join("lhr.report.json"), &json)?;
    }

    let make = |output: &str| match output {
        "csv" => report::csv(&lhr),
        _ => json.clone(),
    };
    let given = run.output_path.as_deref();
    let is_dir = given.is_some_and(|path| cwd.join(path).is_dir());
    let to_stdout =
        (given == Some("stdout") && !is_dir) || (given.is_none() && run.outputs == ["json"]);
    if let ([output], true) = (&run.outputs[..], to_stdout) {
        *stdout = make(output) + "\n";
    } else {
        // Official Lighthouse never writes into a directory of this name.
        let given = given.filter(|path| *path != "stdout");
        let prefix = match given {
            Some(path) if !is_dir => cwd.join(without_extension(path)),
            _ => cwd
                .join(given.unwrap_or_default())
                .join(file_name(&lhr, &texts.zone)?),
        };
        for output in &run.outputs {
            let path = match given {
                Some(path) if !is_dir && run.outputs.len() == 1 => cwd.join(path),
                _ => {
                    let mut path = prefix.clone().into_os_string();
                    path.push(format!(".report.{output}"));
                    PathBuf::from(path)
                }
            };
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot make {}: {e}", parent.display()))?;
            }
            write(&path, &make(output))?;
            let path = path.display();
            log.line("Printer", &format!("{output} output written to {path}"));
        }
    }
    let error = lhr.get("runtimeError");
    Ok(error.and_then(|e| e.get_str("message")).map(str::to_string))
}

/// The artifacts of the page.
fn gather(
    run: &Run,
    cwd: &Path,
    env: &[(String, String)],
    texts: &Texts,
    start: Instant,
    log: &mut Log,
) -> Result<Json, Stop> {
    let mut say = |title: &str, text: &str| log.line(title, text);
    navigation::gather(run, cwd, env, texts, start, &mut say).map_err(|error| match error {
        Error::Chrome(cdp::Error::Interrupted(signal)) => Stop::Signal(signal),
        Error::Chrome(error) => Stop::Error(error.to_string()),
        Error::Known(code, properties) => {
            let message = texts.error(code, properties);
            let message = report::formatted(&message, texts).ok().flatten();
            Stop::Error(message.unwrap_or_else(|| code.into()))
        }
        Error::Other(message, _) => Stop::Error(message),
    })
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// `assetSaver.loadArtifacts`. No audit that rush has needs the trace.
fn load(dir: &Path, log: &mut Log) -> Result<Json, String> {
    let shown = dir.components().collect::<PathBuf>();
    log.line(
        "Reading",
        &format!("artifacts from disk: {}", shown.display()),
    );
    if !dir.exists() {
        return Err(format!("No saved artifacts found at {}", shown.display()));
    }
    let read = |name: &str| {
        let path = shown.join(name);
        let packed = shown.join(format!("{name}.gz"));
        let bytes = match packed.exists() {
            true => unpacked(&packed),
            false => std::fs::read(&path).map_err(|e| e.to_string()),
        };
        bytes
            .map(|bytes| js::whole_characters(String::from_utf8_lossy(&bytes).into_owned()))
            .and_then(|text| Json::parse(&text))
            .map_err(|e| format!("cannot read {}: {e}", path.display()))
    };
    let Json::Object(mut artifacts) = read("artifacts.json")? else {
        return Err(format!(
            "{} is not an object",
            shown.join("artifacts.json").display()
        ));
    };
    // Official Lighthouse throws a `TypeError` for each of these, and then makes no report.
    for name in ["URL", "GatherContext"] {
        let is_there = |(key, value): &(String, Json)| key == name && value.as_object().is_some();
        if !artifacts.iter().any(is_there) {
            return Err(format!("the artifacts have no {name}"));
        }
    }
    if ["devtoolslog.json", "devtoolslog.json.gz"]
        .iter()
        .any(|name| dir.join(name).exists())
    {
        let log = read("devtoolslog.json")?;
        artifacts.retain(|(name, _)| name != "DevtoolsLog");
        artifacts.push(("DevtoolsLog".into(), log));
    }
    let log = artifacts.iter().find(|(name, _)| name == "DevtoolsLog");
    if log.is_some_and(|(_, log)| !report::is_error(log) && !network::is_log(log)) {
        return Err("the DevTools log is not a list of the events of a page".into());
    }
    Ok(Json::Object(artifacts))
}

/// The content of a `.gz` file. Only the API of official Lighthouse writes them, so this is
/// left to the program of macOS.
fn unpacked(path: &Path) -> Result<Vec<u8>, String> {
    let out = std::process::Command::new("/usr/bin/gzip")
        .arg("-dc")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    match out.status.success() {
        true => Ok(out.stdout),
        false => Err("it is not a gzip file".into()),
    }
}

/// `isEqual`: the order of keys does not count.
fn equal(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Object(x), Json::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|other| equal(value, other)))
        }
        (Json::Array(x), Json::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| equal(a, b))
        }
        _ => a == b || (a.as_f64().is_some() && a.as_f64() == b.as_f64()),
    }
}

/// The settings must be those that the artifacts were gathered with.
fn same_settings(saved: &Json, now: &Json) -> Result<(), String> {
    const FREE: [&str; 5] = ["locale", "gatherMode", "auditMode", "output", "channel"];
    let keys = [saved, now]
        .into_iter()
        .flat_map(|settings| settings.as_object().unwrap_or_default())
        .map(|(key, _)| key.as_str())
        .filter(|key| !FREE.contains(key));
    for key in keys {
        let same = match (saved.get(key), now.get(key)) {
            (Some(a), Some(b)) => equal(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        if !same {
            // The values of headers are never shown.
            let (saved, now) = (report::redacted(saved), report::redacted(now));
            let show = |settings: &Json| settings.get(key).map_or("undefined".into(), js::pretty);
            return Err(format!(
                "Cannot change settings between gathering and auditing…\n\
                 Difference found at: `{key}`: {}\nvs: {}",
                show(&saved),
                show(&now)
            ));
        }
    }
    Ok(())
}

/// `replace(/\.\w{2,4}$/, '')`.
fn without_extension(path: &str) -> &str {
    match path.rsplit_once('.') {
        Some((start, end))
            if (2..=4).contains(&end.len())
                && end.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
        {
            start
        }
        _ => path,
    }
}

/// `getLhrFilenamePrefix`: `<host><path>_<date>_<time>`, in local time.
fn file_name(lhr: &Json, zone: &Zone) -> Result<String, String> {
    let url = lhr.get_str("finalDisplayedUrl").and_then(Url::parse);
    let url = url.ok_or("Invalid URL")?;
    let path = url.pathname();
    let name = url.hostname().to_string() + path.strip_suffix('/').unwrap_or(&path);
    let name: String = name.chars().take(200).collect();
    let time = lhr
        .get_str("fetchTime")
        .and_then(|time| date::parse(time, |local| zone.utc(local)))
        .unwrap_or_else(date::now);
    let unsafe_in_names = ['/', '?', '<', '>', '\\', ':', '*', '|', '"'];
    Ok(format!("{name}_{}", zone.name(time)).replace(unsafe_in_names, "-"))
}

/// The settings that say what is written: `--output`.
pub(super) fn outputs(settings: &Json) -> Vec<String> {
    match settings.get("output") {
        Some(Json::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        Some(Json::Str(one)) => vec![one.clone()],
        _ => Vec::new(),
    }
}

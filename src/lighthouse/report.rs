//! The Lighthouse result: from artifacts to JSON and CSV (027 section 7.4).
//!
//! Ported from Lighthouse 13.9.1 (`core/runner.js`, `core/scoring.js`, `core/lib/lh-error.js`,
//! `core/lib/stack-packs.js`, `shared/localization/format.js` and
//! `report/generator/report-generator.js`), Apache-2.0, Copyright 2016-2021 Google LLC;
//! rewritten in Rust for rush.

use super::audits;
use super::data::{self, Data};
use super::date::Zone;
use super::domains::{Entities, Suffixes};
use super::js;
use super::messages::Catalog;
use super::network;
use crate::ipc::Json;
use std::collections::HashSet;
use std::time::Instant;

type Fields = Vec<(String, Json)>;

/// The texts and tables of the reports in one language, and the time zone of the run.
pub(super) struct Texts {
    pub data: Json,
    pub english: Catalog,
    /// `None` for English.
    pub locale: Option<Catalog>,
    pub zone: Zone,
}

impl Texts {
    /// Any language but Traditional Chinese is English.
    pub fn load(locale: &str) -> Result<Texts, String> {
        let locale = match locale {
            "zh-TW" => Some(Catalog::load(locale)?),
            _ => None,
        };
        Ok(Texts {
            data: Json::parse(&data::text(Data::Report)?)?,
            english: Catalog::load("en-US")?,
            locale,
            zone: Zone::default(),
        })
    }

    /// A message that is not localized yet: what `createIcuMessageFn` makes.
    pub fn message(&self, id: &str, values: Fields) -> Json {
        let english = self.english.format(id, &values).ok().flatten();
        let mut out = vec![("i18nId".to_string(), Json::Str(id.into()))];
        if !values.is_empty() {
            out.push(("values".into(), Json::Object(values)));
        }
        let english = english.unwrap_or_else(|| id.to_string());
        out.push(("formattedDefault".into(), Json::Str(english)));
        Json::Object(out)
    }

    /// The message of a `LighthouseError`.
    pub fn error(&self, code: &str, properties: Fields) -> Json {
        let id = self
            .data
            .get("errors")
            .and_then(|errors| errors.get(code)?.get_str("message"));
        let mut values = vec![("errorCode".to_string(), Json::Str(code.into()))];
        values.extend(properties);
        match id {
            Some(id) => self.message(id, values),
            None => Json::Str(code.into()),
        }
    }
}

/// Why an audit or the page failed.
pub(super) struct Failure {
    pub message: Json,
    pub stack: Option<String>,
}

pub(super) fn is_error(value: &Json) -> bool {
    matches!(
        value.get_str("sentinel"),
        Some("__LighthouseErrorSentinel" | "__ErrorSentinel")
    )
}

/// Is there an error with a code that this version does not have? Official Lighthouse cannot
/// read such artifacts. The log is not searched: a server chooses the names of its headers.
pub(super) fn has_unknown_error(value: &Json, texts: &Texts) -> bool {
    match value {
        Json::Array(items) => items.iter().any(|item| has_unknown_error(item, texts)),
        Json::Object(entries) => {
            let known = texts.data.get("errors");
            (value.get_str("sentinel") == Some("__LighthouseErrorSentinel")
                && value
                    .get_str("code")
                    .and_then(|code| known?.get(code))
                    .is_none())
                || entries
                    .iter()
                    .any(|(name, item)| name != "DevtoolsLog" && has_unknown_error(item, texts))
        }
        _ => false,
    }
}

/// The error that a saved artifact stands for, if it is one.
pub(super) fn failure(artifact: &Json, texts: &Texts) -> Option<Failure> {
    if !is_error(artifact) {
        return None;
    }
    let message = match artifact.get("friendlyMessage") {
        Some(message) if *message != Json::Null => message.clone(),
        _ => match artifact.get_str("message") {
            Some(message) => Json::Str(message.into()),
            None => {
                let properties = artifact.get("properties").and_then(Json::as_object);
                texts.error(
                    artifact.get_str("code").unwrap_or_default(),
                    properties.unwrap_or_default().to_vec(),
                )
            }
        },
    };
    // The stack closest to the error.
    let stack = artifact
        .get("cause")
        .and_then(|cause| cause.get_str("stack"))
        .or_else(|| artifact.get_str("stack"));
    Some(Failure {
        message,
        stack: stack.map(str::to_string),
    })
}

/// `isIcuMessage`: the id, the values and the English text.
fn as_message(value: &Json) -> Option<(&str, Option<&Json>, &str)> {
    let id = value.get_str("i18nId").filter(|id| id.contains(' '))?;
    let english = value.get_str("formattedDefault")?;
    let values = value.get("values");
    let plain =
        |(_, value): &(String, Json)| matches!(value, Json::Str(_) | Json::Int(_) | Json::Float(_));
    if values.is_some_and(|values| !values.as_object().is_some_and(|v| v.iter().all(plain))) {
        return None;
    }
    Some((id, values, english))
}

/// `getFormatted`.
pub(super) fn formatted(value: &Json, texts: &Texts) -> Result<Option<String>, String> {
    let Some((id, values, english)) = as_message(value) else {
        return Ok(value.as_str().map(str::to_string));
    };
    let values = values.and_then(Json::as_object).unwrap_or_default();
    let catalog = texts.locale.as_ref().unwrap_or(&texts.english);
    let text = catalog.format(id, values)?;
    Ok(Some(text.unwrap_or_else(|| english.to_string())))
}

/// `replaceIcuMessages`: put the text in the place of each message; the result says where
/// each one was.
pub(super) fn localize(value: &mut Json, texts: &Texts) -> Result<Json, String> {
    let mut paths = Vec::new();
    replace(value, texts, &mut Vec::new(), &mut paths)?;
    Ok(Json::Object(paths))
}

fn replace(
    value: &mut Json,
    texts: &Texts,
    path: &mut Vec<String>,
    paths: &mut Fields,
) -> Result<(), String> {
    match value {
        Json::Array(items) => {
            for (at, item) in items.iter_mut().enumerate() {
                path.push(at.to_string());
                replace_one(item, texts, path, paths)?;
                path.pop();
            }
        }
        Json::Object(entries) => {
            for (key, item) in entries {
                path.push(key.clone());
                replace_one(item, texts, path, paths)?;
                path.pop();
            }
        }
        _ => {}
    }
    Ok(())
}

fn replace_one(
    item: &mut Json,
    texts: &Texts,
    path: &mut Vec<String>,
    paths: &mut Fields,
) -> Result<(), String> {
    let Some((id, values, _)) = as_message(item) else {
        return replace(item, texts, path, paths);
    };
    let place = Json::Str(path_text(path)?);
    let place = match values {
        Some(values) => object([("values", Some(values.clone())), ("path", Some(place))]),
        None => place,
    };
    match paths.iter_mut().find(|(known, _)| known == id) {
        Some((_, Json::Array(places))) => places.push(place),
        _ => paths.push((id.into(), Json::Array(vec![place]))),
    }
    if let Some(text) = formatted(item, texts)? {
        *item = Json::Str(text);
    }
    Ok(())
}

fn path_text(path: &[String]) -> Result<String, String> {
    let mut out = String::new();
    for part in path {
        if !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphabetic()) {
            if !out.is_empty() {
                out.push('.');
            }
            out.push_str(part);
        } else if part.contains([']', '"', '\'']) || part.contains(js::is_space) {
            return Err(format!("Cannot handle \"{part}\" in i18n"));
        } else {
            out.push_str(&format!("[{part}]"));
        }
    }
    Ok(out)
}

/// An object without the fields that JavaScript would leave undefined.
pub(super) fn object<const N: usize>(fields: [(&str, Option<Json>); N]) -> Json {
    Json::Object(
        fields
            .into_iter()
            .filter_map(|(key, value)| Some((key.into(), value?)))
            .collect(),
    )
}

/// What a report is made from.
pub(super) struct Source<'a> {
    pub artifacts: &'a Json,
    pub settings: &'a Json,
    /// Ids, in report order.
    pub categories: Vec<&'a str>,
    pub audits: &'a [String],
    /// The first warnings of the report.
    pub warnings: Vec<Json>,
    pub texts: &'a Texts,
    pub start: Instant,
}

/// The times of a phase: gathering, or the audits.
pub(super) struct Timing {
    pub start: Instant,
    pub entries: Vec<Json>,
}

impl Timing {
    pub fn add(&mut self, name: &str, from: Instant) {
        let ms = |time: std::time::Duration| Json::Float(time.as_secs_f64() * 1000.0);
        self.entries.push(object([
            ("startTime", Some(ms(from - self.start))),
            ("name", Some(Json::Str(name.into()))),
            ("duration", Some(ms(from.elapsed()))),
            ("entryType", Some(Json::Str("measure".into()))),
        ]));
    }

    /// `Runner._getTiming`.
    fn result(self, artifacts: &Json) -> Json {
        // `parseFloat(n.toFixed(2))`: from the exact value, and up from the middle.
        let hundredths = |n: f64| {
            let eighths = n * 8.0;
            Json::Float(match eighths.fract() == 0.0 && eighths % 2.0 != 0.0 {
                true => (n.abs() * 100.0 + 0.5).floor() / 100.0 * n.signum(),
                false => format!("{n:.2}").parse().unwrap_or(n),
            })
        };
        let saved = artifacts.get("Timing").and_then(Json::as_array);
        let mut entries: Vec<Json> = Vec::new();
        let mut seen = HashSet::new();
        for entry in saved.unwrap_or_default().iter().chain(&self.entries) {
            let time = |key: &str| entry.get_f64(key).unwrap_or(0.0);
            let (start, duration) = (time("startTime"), time("duration"));
            let name = entry.get_str("name").unwrap_or_default();
            if !seen.insert((start.to_bits(), name, duration.to_bits())) {
                continue;
            }
            entries.push(object([
                ("startTime", Some(hundredths(start))),
                ("name", entry.get("name").cloned()),
                ("duration", Some(hundredths(duration))),
                ("entryType", entry.get("entryType").cloned()),
            ]));
        }
        let start = |entry: &Json| entry.get_f64("startTime").unwrap_or(0.0);
        entries.sort_by(|a, b| start(a).total_cmp(&start(b)));
        let time = |name: &str| {
            let entry = entries.iter().find(|e| e.get_str("name") == Some(name));
            entry.and_then(|e| e.get_f64("duration")).unwrap_or(0.0)
        };
        let total = time("lh:runner:gather") + time("lh:runner:audit");
        object([
            ("entries", Some(Json::Array(entries))),
            ("total", Some(Json::Float(total))),
        ])
    }
}

/// `Runner.audit`: the whole result, in the language of the run.
pub(super) fn result(source: Source) -> Result<Json, String> {
    let Source {
        artifacts,
        settings,
        texts,
        ..
    } = source;
    let mut timing = Timing {
        start: source.start,
        entries: Vec::new(),
    };
    let audit_start = Instant::now();
    let mut results: Fields = Vec::new();
    for id in source.audits {
        let from = Instant::now();
        results.push((id.clone(), audits::run(id, artifacts, texts)));
        timing.add(&format!("lh:audit:{id}"), from);
    }
    timing.add("lh:runner:auditing", audit_start);
    let from = Instant::now();
    let categories = categories(&source, &results);
    timing.add("lh:runner:generate", from);
    timing.add("lh:runner:audit", audit_start);

    let urls = artifacts.get("URL");
    let url = |key: &str| urls.and_then(|urls| urls.get(key)).cloned();
    let known = |name: &str| {
        let artifact = artifacts.get(name);
        artifact.filter(|value| !is_error(value) && **value != Json::Null)
    };
    let mut warnings = source.warnings;
    let saved = artifacts.get("LighthouseRunWarnings");
    warnings.extend_from_slice(saved.and_then(Json::as_array).unwrap_or_default());

    let credits = object([
        (
            "axe-core",
            known("Accessibility")
                .and_then(|axe| axe.get("version"))
                .cloned(),
        ),
        (
            "ard",
            known("AgentResourceDiscovery").map(|_| Json::Str("0.91 (ed38eb8)".into())),
        ),
        (
            "rush-native",
            Some(Json::Str(env!("CARGO_PKG_VERSION").into())),
        ),
    ]);
    let environment = object([
        (
            "networkUserAgent",
            artifacts.get("NetworkUserAgent").cloned(),
        ),
        ("hostUserAgent", artifacts.get("HostUserAgent").cloned()),
        ("benchmarkIndex", artifacts.get("BenchmarkIndex").cloned()),
        ("credits", Some(credits)),
    ]);
    let entities = network::entities(artifacts, &Suffixes::load()?, &Entities::load()?);
    let no_screenshot = settings.get_bool("disableFullPageScreenshot") == Some(true);
    let i18n = object([
        ("rendererFormattedStrings", Some(renderer_strings(texts))),
        ("icuMessagePaths", Some(Json::Object(Vec::new()))),
    ]);
    let context = artifacts.get("GatherContext");
    let mut lhr = object([
        ("lighthouseVersion", Some(Json::Str(super::VERSION.into()))),
        ("requestedUrl", url("requestedUrl")),
        ("mainDocumentUrl", url("mainDocumentUrl")),
        ("finalDisplayedUrl", url("finalDisplayedUrl")),
        ("finalUrl", url("mainDocumentUrl")),
        ("fetchTime", artifacts.get("fetchTime").cloned()),
        (
            "gatherMode",
            context
                .and_then(|context| context.get("gatherMode"))
                .cloned(),
        ),
        ("runtimeError", runtime_error(artifacts, texts)),
        ("runWarnings", Some(Json::Array(warnings))),
        ("userAgent", artifacts.get("HostUserAgent").cloned()),
        ("environment", Some(environment)),
        ("audits", Some(Json::Object(results))),
        ("configSettings", Some(redacted(settings))),
        ("categories", Some(categories)),
        ("categoryGroups", texts.data.get("groups").cloned()),
        ("stackPacks", Some(stack_packs(artifacts, texts))),
        ("entities", (entities != Json::Null).then_some(entities)),
        (
            "fullPageScreenshot",
            known("FullPageScreenshot")
                .filter(|_| !no_screenshot)
                .cloned(),
        ),
        ("timing", Some(timing.result(artifacts))),
        ("i18n", Some(i18n)),
    ]);
    let paths = localize(&mut lhr, texts)?;
    if let Some(Json::Object(i18n)) = field(&mut lhr, "i18n") {
        i18n.retain(|(key, _)| key != "icuMessagePaths");
        i18n.push(("icuMessagePaths".into(), paths));
    }
    Ok(lhr)
}

fn field<'a>(value: &'a mut Json, name: &str) -> Option<&'a mut Json> {
    let Json::Object(entries) = value else {
        return None;
    };
    entries
        .iter_mut()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
}

/// `ReportScoring.scoreAllCategories`, for the audits that ran.
fn categories(source: &Source, results: &[(String, Json)]) -> Json {
    let known = source.texts.data.get("categories");
    let result = |id: Option<&str>| {
        let (_, result) = results.iter().find(|(name, _)| Some(name.as_str()) == id)?;
        Some(result)
    };
    let mut out = Vec::new();
    for id in &source.categories {
        let Some(mut category) = known.and_then(|known| known.get(id)).cloned() else {
            continue;
        };
        let mut sum = 0.0;
        let mut total = 0.0;
        let mut is_null = false;
        if let Some(Json::Array(refs)) = field(&mut category, "auditRefs") {
            refs.retain(|audit| result(audit.get_str("id")).is_some());
            for audit in refs {
                let Some(result) = result(audit.get_str("id")) else {
                    continue;
                };
                let mode = result.get_str("scoreDisplayMode").unwrap_or_default();
                if ["notApplicable", "informative", "manual"].contains(&mode) {
                    if let Some(weight) = field(audit, "weight") {
                        *weight = Json::Int(0);
                    }
                }
                let weight = audit.get_f64("weight").unwrap_or(0.0);
                if weight > 0.0 {
                    let score = result.get_f64("score");
                    is_null |= score.is_none();
                    sum += score.unwrap_or(0.0) * weight;
                    total += weight;
                }
            }
        }
        let score = match total {
            _ if is_null => Json::Null,
            0.0 => Json::Int(0),
            _ => Json::Float((sum / total * 100.0).round() / 100.0),
        };
        if let Json::Object(entries) = &mut category {
            entries.push(("id".into(), Json::Str(id.to_string())));
            entries.push(("score".into(), score));
        }
        out.push((id.to_string(), category));
    }
    Json::Object(out)
}

/// `Runner.getArtifactRuntimeError`: the first error that makes the page useless.
fn runtime_error(artifacts: &Json, texts: &Texts) -> Option<Json> {
    let all = artifacts.as_object()?;
    let page = all.iter().filter(|(name, _)| name == "PageLoadError");
    let (name, artifact) = page.chain(all).find(|(_, artifact)| {
        let definition = artifact
            .get_str("code")
            .and_then(|code| texts.data.get("errors")?.get(code));
        artifact.get_str("sentinel") == Some("__LighthouseErrorSentinel")
            && definition.and_then(|d| d.get_bool("lhrRuntimeError")) == Some(true)
    })?;
    let failure = failure(artifact, texts)?;
    Some(object([
        ("code", artifact.get("code").cloned()),
        ("message", Some(failure.message)),
        ("errorStack", failure.stack.map(Json::Str)),
        ("artifactKey", Some(Json::Str(name.clone()))),
    ]))
}

/// Headers can hold secrets: only their names are in a report. A file can also give JSON that
/// is not an object: `Object.keys` counts the parts of a list or a text, and a number has none.
pub(super) fn redacted(settings: &Json) -> Json {
    let mut settings = settings.clone();
    if let Some(headers) = field(&mut settings, "extraHeaders") {
        let count = |n: usize| (0..n).map(|at| at.to_string()).collect();
        let names: Vec<String> = match headers {
            Json::Object(headers) => headers.iter().map(|(name, _)| name.clone()).collect(),
            Json::Array(items) => count(items.len()),
            Json::Str(text) if !text.is_empty() => count(text.encode_utf16().count()),
            Json::Bool(true) => Vec::new(),
            Json::Int(n) if *n != 0 => Vec::new(),
            Json::Float(n) if *n != 0.0 => Vec::new(),
            _ => return settings,
        };
        let hidden = |name| (name, Json::Str("[REDACTED]".into()));
        *headers = Json::Object(names.into_iter().map(hidden).collect());
    }
    settings
}

/// Advice for the frameworks of the page, in the order of the official list.
fn stack_packs(artifacts: &Json, texts: &Texts) -> Json {
    let known = texts.data.get("stackPacks").and_then(Json::as_array);
    let known = known.unwrap_or_default();
    let stacks = artifacts.get("Stacks").and_then(Json::as_array);
    let mut found: Vec<usize> = stacks
        .unwrap_or_default()
        .iter()
        .filter_map(|stack| {
            let name = format!("{}:{}", stack.get_str("detector")?, stack.get_str("id")?);
            known
                .iter()
                .position(|pack| pack.get_str("stack") == Some(name.as_str()))
        })
        .collect();
    found.sort_unstable();
    let packs = found.into_iter().filter_map(|at| known[at].get("pack"));
    Json::Array(packs.cloned().collect())
}

/// The texts of the HTML report, with their placeholders.
fn renderer_strings(texts: &Texts) -> Json {
    let catalog = texts.locale.as_ref().unwrap_or(&texts.english);
    let strings = catalog.all().filter_map(|(id, message)| {
        let (file, name) = id.split_once(" | ")?;
        (file == "report/renderer/report-utils.js")
            .then(|| (name.to_string(), Json::Str(message.into())))
    });
    Json::Object(strings.collect())
}

/// `ReportGenerator.generateReportCSV`.
pub(super) fn csv(lhr: &Json) -> String {
    let text = |value: Option<&Json>| match value {
        Some(Json::Str(text)) => text.clone(),
        Some(Json::Int(n)) => n.to_string(),
        Some(Json::Float(n)) => js::number(*n),
        _ => "null".into(),
    };
    let row = |cells: &[String]| {
        let cells: Vec<String> = cells
            .iter()
            .map(|cell| format!("\"{}\"", cell.replace('"', "\"\"")))
            .collect();
        cells.join(",")
    };
    let keys = [
        "requestedUrl",
        "finalDisplayedUrl",
        "fetchTime",
        "gatherMode",
    ];
    let mut rows = vec![
        row(&keys.map(str::to_string)),
        row(&keys.map(|key| text(lhr.get(key)))),
        String::new(),
        "category,score".into(),
    ];
    let categories = lhr.get("categories").and_then(Json::as_object);
    let categories = categories.unwrap_or_default();
    for (_, category) in categories {
        rows.push(row(&["id", "score"].map(|key| text(category.get(key)))));
    }
    rows.push(String::new());
    rows.push("category,audit,score,displayValue,description".into());
    for (id, category) in categories {
        let refs = category.get("auditRefs").and_then(Json::as_array);
        for name in refs
            .unwrap_or_default()
            .iter()
            .filter_map(|r| r.get_str("id"))
        {
            let Some(audit) = lhr.get("audits").and_then(|audits| audits.get(name)) else {
                continue;
            };
            rows.push(row(&[
                id.clone(),
                name.to_string(),
                text(audit.get("score")),
                audit.get_str("displayValue").unwrap_or_default().into(),
                text(audit.get("description")),
            ]));
        }
    }
    rows.join("\r\n")
}

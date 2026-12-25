//! The gatherers that listen to Chrome: from before the page loads, or for the time that a
//! part of it is on (027 section 7.5). No audit that rush has reads them yet.
//!
//! Ported from Lighthouse 13.9.1 (`core/gather/gatherers/`: `console-messages.js`,
//! `inspector-issues.js`, `js-usage.js`, `css-usage.js`, `stylesheets.js`,
//! `main-document-content.js`, `bf-cache-failures.js`), Apache-2.0, Copyright 2016-2023
//! Google LLC; rewritten in Rust for rush.

use super::driver::{none, text, Error, COMMAND};
use super::navigation::Page;
use super::network;
use super::report::object;
use crate::ipc::Json;
use std::time::{Duration, Instant};

/// Those that start before the page loads, in the order of official Lighthouse.
const EARLY: [&str; 3] = ["ConsoleMessages", "InspectorIssues", "JsUsage"];

const CONSOLE: [&str; 3] = [
    "Runtime.consoleAPICalled",
    "Runtime.exceptionThrown",
    "Log.entryAdded",
];

/// What was heard from before the page loaded until it was loaded.
#[derive(Default)]
pub(super) struct Instruments {
    /// Those that are wanted, and why one of them could not start or stop.
    wanted: Vec<(&'static str, Option<Error>)>,
    console: Vec<Json>,
    issues: Vec<Json>,
    coverage: Vec<Json>,
}

/// Start to listen for those of `wanted` that start before the page.
pub(super) fn start(page: &mut Page, wanted: impl Fn(&str) -> bool) -> Result<Instruments, Error> {
    let mut instruments = Instruments::default();
    let names: Vec<&str> = EARLY.into_iter().filter(|name| wanted(name)).collect();
    if names.is_empty() {
        return Ok(instruments);
    }
    // For the stacks of what runs later, such as after a timer.
    page.driver.follow_async()?;
    for name in names {
        let started = match name {
            "ConsoleMessages" => start_console(page),
            "InspectorIssues" => {
                page.driver.watch(&["Audits.issueAdded"]);
                page.driver.call("Audits.enable", none()).map(|_| ())
            }
            _ => start_coverage(page),
        };
        instruments.wanted.push((name, fatal(started)?));
    }
    Ok(instruments)
}

/// The error of one gatherer; one of Chrome ends the run.
fn fatal(result: Result<(), Error>) -> Result<Option<Error>, Error> {
    match result {
        Ok(()) => Ok(None),
        Err(error @ Error::Chrome(_)) => Err(error),
        Err(error) => Ok(Some(error)),
    }
}

fn start_console(page: &mut Page) -> Result<(), Error> {
    page.driver.watch(&CONSOLE);
    page.driver.call("Log.enable", none())?;
    let rule = object([
        ("name", text("discouragedAPIUse")),
        ("threshold", Some(Json::Int(-2))),
    ]);
    let config = object([("config", Some(Json::Array(vec![rule])))]);
    page.driver.call("Log.startViolationsReport", config)?;
    page.driver.call("Runtime.enable", none())?;
    Ok(())
}

fn start_coverage(page: &mut Page) -> Result<(), Error> {
    page.driver.call("Profiler.enable", none())?;
    let detailed = object([("detailed", Some(Json::Bool(false)))]);
    page.driver
        .call("Profiler.startPreciseCoverage", detailed)?;
    Ok(())
}

impl Instruments {
    /// The page is loaded: take what was heard.
    pub fn stop(&mut self, page: &mut Page) -> Result<(), Error> {
        for at in 0..self.wanted.len() {
            let (name, ref failed) = self.wanted[at];
            if failed.is_some() {
                continue;
            }
            let stopped = match name {
                "ConsoleMessages" => self.stop_console(page),
                "InspectorIssues" => {
                    self.issues = page.driver.unwatch(&["Audits.issueAdded"]);
                    page.driver.call("Audits.disable", none()).map(|_| ())
                }
                _ => self.stop_coverage(page),
            };
            self.wanted[at].1 = fatal(stopped)?;
        }
        page.driver.stop_following()
    }

    fn stop_console(&mut self, page: &mut Page) -> Result<(), Error> {
        page.driver.call("Log.stopViolationsReport", none())?;
        self.console = page.driver.unwatch(&CONSOLE);
        // Official Lighthouse also turns `Runtime` off; rush still needs it.
        page.driver.call("Log.disable", none())?;
        Ok(())
    }

    fn stop_coverage(&mut self, page: &mut Page) -> Result<(), Error> {
        let taken = page.driver.call("Profiler.takePreciseCoverage", none())?;
        let result = taken.get("result").and_then(Json::as_array);
        self.coverage = result.unwrap_or_default().to_vec();
        page.driver.call("Profiler.stopPreciseCoverage", none())?;
        page.driver.call("Profiler.disable", none())?;
        Ok(())
    }

    /// The artifact of one that started before the page.
    pub fn artifact(&mut self, name: &str, log: &Json) -> Result<Json, Error> {
        let wanted = self.wanted.iter_mut().find(|(other, _)| *other == name);
        if let Some(error) = wanted.and_then(|(_, error)| error.take()) {
            return Err(error);
        }
        Ok(match name {
            "ConsoleMessages" => Json::Array(self.console.iter().filter_map(message).collect()),
            "InspectorIssues" => issues(&self.issues, log),
            _ => coverage(&self.coverage),
        })
    }
}

/// `String(value)` or what Chrome says about an object.
fn shown(object: &Json) -> String {
    match object.get("value") {
        Some(Json::Str(value)) => return value.clone(),
        Some(Json::Null) => return "null".into(),
        Some(Json::Bool(value)) => return value.to_string(),
        Some(Json::Int(value)) => return value.to_string(),
        Some(value @ Json::Float(_)) => {
            return super::js::number(value.as_f64().unwrap_or(0.0));
        }
        Some(value) => return value.to_json_string(),
        None => {}
    }
    let kind = object.get_str("type").unwrap_or_default();
    if kind == "undefined" {
        return "undefined".into();
    }
    let class = object.get_str("className");
    match object.get_str("description") {
        Some(description) if Some(description) != class => description.into(),
        _ => {
            let kind = object.get_str("subtype").filter(|kind| !kind.is_empty());
            let class = class.filter(|class| !class.is_empty()).unwrap_or("Object");
            format!(
                "[{} {class}]",
                kind.unwrap_or(object.get_str("type").unwrap_or_default())
            )
        }
    }
}

/// An entry of `ConsoleMessages` for an event, if it is one.
fn message(event: &Json) -> Option<Json> {
    let params = event.get("params")?;
    let first = |stack: Option<&Json>| stack?.get("callFrames")?.as_array()?.first().cloned();
    let part = |from: &Option<Json>, name: &str| from.as_ref()?.get(name).cloned();
    match event.get_str("method")? {
        "Runtime.consoleAPICalled" => {
            let kind = params.get_str("type")?;
            let source = match kind {
                "warning" => "console.warn",
                "error" => "console.error",
                _ => return None,
            };
            let args = params.get("args").and_then(Json::as_array);
            let args: Vec<String> = args.unwrap_or_default().iter().map(shown).collect();
            let said = args.join(" ");
            let stack = params.get("stackTrace");
            if said.is_empty() && stack.is_none() {
                return None;
            }
            let frame = first(stack);
            Some(object([
                ("eventType", text("consoleAPI")),
                ("source", text(source)),
                ("level", text(kind)),
                ("text", Some(Json::Str(said))),
                ("stackTrace", stack.cloned()),
                ("timestamp", params.get("timestamp").cloned()),
                ("url", part(&frame, "url")),
                ("lineNumber", part(&frame, "lineNumber")),
                ("columnNumber", part(&frame, "columnNumber")),
            ]))
        }
        "Runtime.exceptionThrown" => {
            let details = params.get("exceptionDetails")?;
            let said = match details.get("exception") {
                Some(exception) => exception.get_str("description"),
                None => details.get_str("text"),
            };
            let said = said.filter(|said| !said.is_empty())?;
            let part = |name: &str| details.get(name).cloned();
            Some(object([
                ("eventType", text("exception")),
                ("source", text("exception")),
                ("level", text("error")),
                ("text", text(said)),
                ("stackTrace", part("stackTrace")),
                ("timestamp", params.get("timestamp").cloned()),
                ("url", part("url")),
                ("scriptId", part("scriptId")),
                ("lineNumber", part("lineNumber")),
                ("columnNumber", part("columnNumber")),
            ]))
        }
        _ => {
            let entry = params.get("entry")?;
            let frame = first(entry.get("stackTrace"));
            let of = |name: &str| entry.get(name).cloned();
            Some(object([
                ("eventType", text("protocolLog")),
                ("source", of("source")),
                ("level", of("level")),
                ("text", of("text")),
                ("stackTrace", of("stackTrace")),
                ("timestamp", of("timestamp")),
                ("url", of("url")),
                ("scriptId", part(&frame, "scriptId")),
                ("lineNumber", of("lineNumber")),
                ("columnNumber", part(&frame, "columnNumber")),
            ]))
        }
    }
}

/// The issues by their kind; one of a request that the log does not have is left out.
fn issues(events: &[Json], log: &Json) -> Json {
    let requests = network::requests(log);
    let mut out: Vec<(String, Vec<Json>)> = Vec::new();
    for event in events {
        let details = event
            .get("params")
            .and_then(|params| params.get("issue")?.get("details")?.as_object());
        let Some((key, details)) = details.and_then(<[_]>::first) else {
            continue;
        };
        if *details == Json::Null {
            continue;
        }
        let request = details
            .get("request")
            .and_then(|request| request.get_str("requestId"))
            .filter(|id| !id.is_empty());
        if request.is_some_and(|id| !requests.iter().any(|request| request.id == id)) {
            continue;
        }
        let key = key.replacen("Details", "", 1);
        match out.iter_mut().find(|(other, _)| *other == key) {
            Some((_, items)) => items.push(details.clone()),
            None => out.push((key, vec![details.clone()])),
        }
    }
    Json::Object(
        out.into_iter()
            .map(|(key, items)| (key, Json::Array(items)))
            .collect(),
    )
}

/// The coverage of each script of the page, by its id.
fn coverage(scripts: &[Json]) -> Json {
    let kept = scripts.iter().filter_map(|script| {
        let url = script.get_str("url")?;
        let is_own = ["", "_lighthouse-eval.js", "__puppeteer_evaluation_script__"];
        (!is_own.contains(&url))
            .then(|| Some((script.get_str("scriptId")?.to_string(), script.clone())))?
    });
    Json::Object(kept.collect())
}

/// Make Chrome work out the styles, so that it tells of the rules that it used.
fn style(page: &mut Page) -> Result<(), Error> {
    let program = page.driver.programs.program("reflow").to_string();
    page.driver.evaluate(&program)?;
    Ok(())
}

pub(super) fn css_usage(page: &mut Page) -> Result<Json, Error> {
    page.driver.call("DOM.enable", none())?;
    page.driver.call("CSS.enable", none())?;
    page.driver.call("CSS.startRuleUsageTracking", none())?;
    style(page)?;
    let used = page.driver.call("CSS.stopRuleUsageTracking", none())?;
    page.driver.call("CSS.disable", none())?;
    page.driver.call("DOM.disable", none())?;
    Ok(used.get("ruleUsage").cloned().unwrap_or(Json::Null))
}

pub(super) fn stylesheets(page: &mut Page) -> Result<Json, Error> {
    const ADDED: [&str; 1] = ["CSS.styleSheetAdded"];
    page.driver.watch(&ADDED);
    let listened = (|| {
        page.driver.call("DOM.enable", none())?;
        page.driver.call("CSS.enable", none())?;
        style(page)
    })();
    let added = page.driver.unwatch(&ADDED);
    listened?;

    let headers: Vec<&Json> = added
        .iter()
        .filter_map(|event| event.get("params")?.get("header"))
        .collect();
    let ids: Vec<i64> = headers
        .iter()
        .map(|header| {
            let id = object([("styleSheetId", header.get("styleSheetId").cloned())]);
            page.driver.send("CSS.getStyleSheetText", id)
        })
        .collect();
    // One time limit for all of them, not one after the other.
    page.driver.deadline = Some(Instant::now() + COMMAND);
    let mut sheets: Vec<(String, Json)> = Vec::new();
    for (header, id) in headers.into_iter().zip(ids) {
        // One that is gone is left out.
        let answer = match page.driver.answer(id, "CSS.getStyleSheetText", COMMAND) {
            Err(error @ Error::Chrome(_)) => return Err(error),
            Err(_) => continue,
            Ok(answer) => answer,
        };
        if header.get_f64("length") == Some(0.0) {
            continue;
        }
        let content = answer.get_str("text").unwrap_or_default().to_string();
        let sheet = object([
            ("header", Some(header.clone())),
            ("content", Some(Json::Str(content.clone()))),
        ]);
        match sheets.iter_mut().find(|(other, _)| *other == content) {
            Some((_, other)) => *other = sheet,
            None => sheets.push((content, sheet)),
        }
    }
    page.driver.deadline = None;
    page.driver.call("CSS.disable", none())?;
    page.driver.call("DOM.disable", none())?;
    Ok(Json::Array(
        sheets.into_iter().map(|(_, sheet)| sheet).collect(),
    ))
}

/// The HTML of the page as the server sent it.
pub(super) fn main_document_content(page: &mut Page, log: &Json) -> Result<Json, Error> {
    let main = network::main_document(&page.main_document_url, log).map_err(Error::other)?;
    let id = main.id.split(':').next().unwrap_or_default();
    let body = page.driver.call_within(
        "Network.getResponseBody",
        object([("requestId", text(id))]),
        Duration::from_secs(1),
    )?;
    Ok(body.get("body").cloned().unwrap_or(Json::Null))
}

/// Why the page was not kept when the user went back to it. rush leaves and comes back.
pub(super) fn bf_cache_failures(page: &mut Page, log: &Json) -> Result<Json, Error> {
    const NOT_USED: &str = "Page.backForwardCacheNotUsed";
    let mut reasons: Vec<Json> = log
        .as_array()
        .unwrap_or_default()
        .iter()
        .filter(|event| event.get_str("method") == Some(NOT_USED))
        .filter_map(|event| event.get("params").cloned())
        .collect();
    if !page.is_on("usePassiveGathering") {
        reasons.extend(go_back(page)?);
    }
    Ok(Json::Array(reasons.iter().map(tree).collect()))
}

/// To another page and back: the reason that Chrome gave, if it gave one.
fn go_back(page: &mut Page) -> Result<Option<Json>, Error> {
    const HEARD: [&str; 3] = [
        "Page.loadEventFired",
        "Page.frameNavigated",
        "Page.backForwardCacheNotUsed",
    ];
    let history = page.driver.call("Page.getNavigationHistory", none())?;
    let at = history.get_i64("currentIndex").unwrap_or(0);
    let entry = history
        .get("entries")
        .and_then(Json::as_array)
        .and_then(|entries| entries.get(usize::try_from(at).ok()?))
        .and_then(|entry| entry.get("id"))
        .cloned();
    page.driver.watch(&HEARD);
    let result = (|| {
        let url = object([("url", text("chrome://terms"))]);
        page.driver.call("Page.navigate", url)?;
        page.driver.wait_for_event(HEARD[0])?;
        page.driver.pause(Duration::from_millis(100))?;
        page.driver.forget(HEARD[1]);
        let entry = object([("entryId", entry)]);
        page.driver.call("Page.navigateToHistoryEntry", entry)?;
        let came = page.driver.wait_for_event(HEARD[1])?;
        page.driver.pause(Duration::from_millis(100))?;
        Ok::<_, Error>(came)
    })();
    let heard = page.driver.unwatch(&HEARD);
    let came = result?;
    let reason = heard
        .iter()
        .rev()
        .find(|event| event.get_str("method") == Some(HEARD[2]))
        .and_then(|event| event.get("params").cloned());
    let kind = came.get("params").and_then(|params| params.get_str("type"));
    if kind != Some("BackForwardCacheRestore") && reason.is_none() {
        return Err(Error::other(
            "bfcache failed but the failure reasons were not emitted in time",
        ));
    }
    Ok(reason)
}

/// The reasons by their type, each with the URLs of the frames that have it.
fn tree(event: &Json) -> Json {
    let mut kinds: Vec<(&str, Vec<(String, Json)>)> =
        ["Circumstantial", "PageSupportNeeded", "SupportPending"]
            .map(|kind| (kind, Vec::new()))
            .into();
    let mut add = |explanation: &Json, url: Option<&Json>| {
        let kind = explanation.get_str("type").unwrap_or_default();
        let Some((_, reasons)) = kinds.iter_mut().find(|(other, _)| *other == kind) else {
            return;
        };
        let reason = explanation.get_str("reason").unwrap_or_default();
        let at = match reasons.iter().position(|(other, _)| other == reason) {
            Some(at) => at,
            None => {
                reasons.push((reason.into(), Json::Array(Vec::new())));
                reasons.len() - 1
            }
        };
        if let (Json::Array(urls), Some(url)) = (&mut reasons[at].1, url) {
            urls.push(url.clone());
        }
    };
    fn walk(node: &Json, add: &mut impl FnMut(&Json, Option<&Json>)) {
        let of = |name: &str| node.get(name).and_then(Json::as_array).unwrap_or_default();
        for explanation in of("explanations") {
            add(explanation, node.get("url"));
        }
        for child in of("children") {
            walk(child, add);
        }
    }
    match event.get("notRestoredExplanationsTree") {
        Some(node) => walk(node, &mut add),
        None => {
            let list = event
                .get("notRestoredExplanations")
                .and_then(Json::as_array);
            for explanation in list.unwrap_or_default() {
                add(explanation, None);
            }
        }
    }
    let kinds = kinds
        .into_iter()
        .map(|(kind, reasons)| (kind.to_string(), Json::Object(reasons)));
    object([(
        "notRestoredReasonsTree",
        Some(Json::Object(kinds.collect())),
    )])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    #[test]
    fn console_values_are_shown_as_javascript_shows_them() {
        for (given, wanted) in [
            (r#"{"type":"string","value":"a"}"#, "a"),
            (r#"{"type":"object","subtype":"null","value":null}"#, "null"),
            (r#"{"type":"undefined"}"#, "undefined"),
            (r#"{"type":"number","value":1}"#, "1"),
            (
                r#"{"type":"number","unserializableValue":"NaN","description":"NaN"}"#,
                "NaN",
            ),
            (
                r#"{"type":"object","className":"Object","description":"Object"}"#,
                "[object Object]",
            ),
            (
                r#"{"type":"object","subtype":"map","className":"Map","description":"Map(0)"}"#,
                "Map(0)",
            ),
            (r#"{"type":"object","subtype":"proxy"}"#, "[proxy Object]"),
        ] {
            assert_eq!(shown(&parsed(given)), wanted, "{given}");
        }
    }

    #[test]
    fn the_reasons_of_the_cache_are_by_type_with_their_frames() {
        let event = parsed(
            r#"{"notRestoredExplanationsTree":{"url":"a","explanations":
            [{"type":"Circumstantial","reason":"X"}],"children":[{"url":"b","explanations":
            [{"type":"Circumstantial","reason":"X"},{"type":"SupportPending","reason":"Y"}],
            "children":[]}]}}"#,
        );
        let wanted = r#"{"notRestoredReasonsTree":{"Circumstantial":{"X":["a","b"]},"PageSupportNeeded":{},"SupportPending":{"Y":["b"]}}}"#;
        assert_eq!(tree(&event).to_json_string(), wanted);
        let list =
            parsed(r#"{"notRestoredExplanations":[{"type":"PageSupportNeeded","reason":"Z"}]}"#);
        let wanted = r#"{"notRestoredReasonsTree":{"Circumstantial":{},"PageSupportNeeded":{"Z":[]},"SupportPending":{}}}"#;
        assert_eq!(tree(&list).to_json_string(), wanted);
    }

    #[test]
    fn an_issue_of_a_request_that_is_not_known_is_left_out() {
        let log = parsed(
            r#"[{"method":"Network.requestWillBeSent","params":{"requestId":"1",
            "request":{"url":"http://a/"},"timestamp":1}}]"#,
        );
        let issue = |details: &str| {
            parsed(&format!(
                r#"{{"params":{{"issue":{{"details":{details}}}}}}}"#
            ))
        };
        let events = [
            issue(r#"{"cookieIssueDetails":{"request":{"requestId":"1"}}}"#),
            issue(r#"{"cookieIssueDetails":{"request":{"requestId":"2"}}}"#),
            issue(r#"{"genericIssueDetails":{"a":1}}"#),
            issue(r#"{}"#),
        ];
        let wanted = r#"{"cookieIssue":[{"request":{"requestId":"1"}}],"genericIssue":[{"a":1}]}"#;
        assert_eq!(issues(&events, &log).to_json_string(), wanted);
    }

    #[test]
    fn messages_without_anything_to_say_are_not_kept() {
        for event in [
            r#"{"method":"Runtime.consoleAPICalled","params":{"type":"log","args":[]}}"#,
            r#"{"method":"Runtime.consoleAPICalled","params":{"type":"error","args":[]}}"#,
            r#"{"method":"Runtime.exceptionThrown","params":{"exceptionDetails":{"text":""}}}"#,
        ] {
            assert!(message(&parsed(event)).is_none(), "{event}");
        }
        let thrown = r#"{"method":"Runtime.exceptionThrown","params":{"timestamp":1,
        "exceptionDetails":{"text":"Uncaught"}}}"#;
        let kept = message(&parsed(thrown)).unwrap();
        assert_eq!(kept.get_str("text"), Some("Uncaught"));
    }
}

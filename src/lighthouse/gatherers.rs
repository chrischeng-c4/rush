//! What rush collects from a loaded page (027 section 7.5).
//!
//! Ported from Lighthouse 13.9.1 (`core/gather/runner-helpers.js`, `core/gather/fetcher.js`,
//! `core/gather/driver/dom.js` and `core/gather/gatherers/`: `seo/robots-txt.js`,
//! `anchor-elements.js`, `link-elements.js`, `meta-elements.js`, `network-user-agent.js`,
//! `stacks.js`, `full-page-screenshot.js`, `dobetterweb/doctype.js`, `inputs.js`,
//! `iframe-elements.js`, `viewport-dimensions.js`), Apache-2.0, Copyright 2016-2024 Google LLC;
//! rewritten in Rust for rush.

use super::driver::{none, text, Error, COMMAND};
use super::instruments::{self, Instruments};
use super::navigation::{unless_fatal, Page};
use super::report::object;
use super::url::Url;
use super::wait::Quiet;
use super::{images, js, link_header, network};
use crate::ipc::Json;
use std::time::{Duration, Instant};

/// In the order of official Lighthouse. `NetworkUserAgent`, `Stacks` and
/// `FullPageScreenshot` are in every report.
const NAMES: [&str; 19] = [
    "RobotsTxt",
    "AnchorElements",
    "ConsoleMessages",
    "CSSUsage",
    "Doctype",
    "Inputs",
    "IFrameElements",
    "ImageElements",
    "InspectorIssues",
    "JsUsage",
    "LinkElements",
    "MainDocumentContent",
    "MetaElements",
    "NetworkUserAgent",
    "Stacks",
    "Stylesheets",
    "ViewportDimensions",
    "FullPageScreenshot",
    // It leaves the page.
    "BFCacheFailures",
];

/// The artifacts that a run collects.
pub(super) fn chosen(page: &Page, audits: &[String]) -> Vec<&'static str> {
    let known = page.texts.data.get("audits");
    let needed = |name: &str| {
        audits.iter().any(|id| {
            let audit = known.and_then(|known| known.get(id));
            let needs = audit.and_then(|audit| audit.get("requiredArtifacts"));
            let needs = needs.and_then(Json::as_array).unwrap_or_default();
            needs.iter().any(|need| need.as_str() == Some(name))
        })
    };
    NAMES
        .into_iter()
        .filter(|name| match *name {
            "FullPageScreenshot" => !page.is_on("disableFullPageScreenshot"),
            "NetworkUserAgent" | "Stacks" => true,
            name => page.takes_all || needed(name),
        })
        .collect()
}

/// The artifacts that these audits need. One that fails is an error; its audits fail, and
/// the run goes on.
pub(super) fn collect(
    page: &mut Page,
    names: &[&str],
    heard: &mut Instruments,
    log: &Json,
) -> Result<Vec<(String, Json)>, Error> {
    let mut out = Vec::new();
    // A page that is gone or does not answer: nothing more can be collected.
    let mut fatal: Option<Json> = None;
    for &name in names {
        if let Some(error) = &fatal {
            out.push((name.to_string(), error.clone()));
            continue;
        }
        let from = Instant::now();
        page.say("status", &format!("Getting artifact: {name}"));
        let result = match name {
            "RobotsTxt" => robots_txt(page),
            "AnchorElements" => anchors(page),
            "LinkElements" => links(page, log),
            "MetaElements" => in_page(page, "metas"),
            "NetworkUserAgent" => Ok(user_agent(log)),
            "Stacks" => stacks(page),
            "ConsoleMessages" | "InspectorIssues" | "JsUsage" => heard.artifact(name, log),
            "CSSUsage" => instruments::css_usage(page),
            "Doctype" => in_page(page, "doctype"),
            "Inputs" => in_page(page, "inputs"),
            "IFrameElements" => in_page(page, "iframes"),
            "ImageElements" => images::collect(page),
            "MainDocumentContent" => instruments::main_document_content(page, log),
            "Stylesheets" => instruments::stylesheets(page),
            "ViewportDimensions" => viewport(page),
            "BFCacheFailures" => instruments::bf_cache_failures(page, log),
            _ => screenshot(page),
        };
        page.timing
            .add(&format!("lh:gather:getArtifact:{name}"), from);
        let result = result.or_else(|error| match error.is("PROTOCOL_TIMEOUT") {
            true => {
                let note = "Gatherer timed out. Checking if page is hung...";
                page.say(&format!("{name}:warn"), note);
                page.driver.check_hung().and(Err(error))
            }
            false => Err(error),
        });
        let artifact = match result {
            Ok(artifact) => artifact,
            Err(error @ Error::Chrome(_)) => return Err(error),
            Err(Error::Known(code, properties)) => {
                let error = page.known(code, properties, None);
                page.say(&format!("{name}:error"), code);
                if ["PAGE_HUNG", "TARGET_CRASHED"].contains(&code) {
                    page.warnings.extend(error.get("friendlyMessage").cloned());
                    fatal = Some(error.clone());
                }
                error
            }
            Err(Error::Other(message, stack)) => {
                page.say(&format!("{name}:error"), &message);
                let stack = stack.unwrap_or_else(|| format!("Error: {message}"));
                object([
                    ("sentinel", text("__ErrorSentinel")),
                    ("message", Some(Json::Str(message))),
                    ("stack", Some(Json::Str(stack))),
                ])
            }
        };
        out.push((name.to_string(), artifact));
    }
    Ok(out)
}

/// What a recorded program of official Lighthouse finds, apart from the JavaScript of the
/// page.
fn in_page(page: &mut Page, name: &str) -> Result<Json, Error> {
    let program = page.driver.programs.program(name).to_string();
    page.driver.evaluate(&program)
}

fn viewport(page: &mut Page) -> Result<Json, Error> {
    let found = in_page(page, "viewport")?;
    let parts = found.as_object().unwrap_or_default();
    if parts.iter().any(|(_, part)| part.as_f64().is_none()) {
        let found = found.to_json_string();
        return Err(Error::other(format!(
            "ViewportDimensions results were not numeric: {found}"
        )));
    }
    Ok(found)
}

fn robots_txt(page: &mut Page) -> Result<Json, Error> {
    let url = Url::join("/robots.txt", &page.final_displayed_url)
        .ok_or_else(|| Error::other("Invalid URL"))?;
    match fetch(page, &url.href()) {
        Err(error @ Error::Chrome(_)) => Err(error),
        Err(error) => {
            let message = match error {
                Error::Other(message, _) => message,
                Error::Known(code, _) => code.into(),
                Error::Chrome(_) => String::new(),
            };
            page.say("RobotsTxt:error", &message);
            Ok(object([
                ("status", Some(Json::Null)),
                ("content", Some(Json::Null)),
                ("errorMessage", Some(Json::Str(message))),
            ]))
        }
        result => result,
    }
}

/// `Fetcher.fetchResource`: ask Chrome for a file, with the cookies of the page.
fn fetch(page: &mut Page, url: &str) -> Result<Json, Error> {
    const LIMIT: Duration = Duration::from_secs(2);
    let start = Instant::now();
    let late = |message: &'static str| {
        move |error: Error| match error.is("PROTOCOL_TIMEOUT") {
            true => Error::other(message),
            false => error,
        }
    };
    page.driver.deadline = Some(start + LIMIT);
    let load = |page: &mut Page| {
        let options = object([
            ("disableCache", Some(Json::Bool(true))),
            ("includeCredentials", Some(Json::Bool(true))),
        ]);
        let resource = object([
            ("frameId", Some(page.driver.frame()?)),
            ("url", text(url)),
            ("options", Some(options)),
        ]);
        page.driver.call("Network.loadNetworkResource", resource)
    };
    let mut fetch = || {
        let loaded = load(page).map_err(late("Timed out fetching resource"))?;
        let resource = loaded.get("resource").unwrap_or(&Json::Null);
        let status = resource
            .get("httpStatusCode")
            .filter(|s| s.as_f64() != Some(0.0));
        let headers = resource.get("headers").map(|headers| {
            let headers = headers.as_object().unwrap_or_default().iter();
            let lower = headers.map(|(name, value)| (name.to_lowercase(), value.clone()));
            Json::Object(lower.collect())
        });
        let is_ok = status
            .and_then(Json::as_f64)
            .is_some_and(|status| (200.0..=299.0).contains(&status));
        let stream = resource
            .get("stream")
            .filter(|_| is_ok && resource.get_bool("success") == Some(true));
        let content = match stream {
            Some(stream) => Json::Str(read(page, stream).map_err(late(
                "Waiting for the end of the IO stream exceeded the allotted time.",
            ))?),
            None => Json::Null,
        };
        Ok(object([
            ("status", Some(status.cloned().unwrap_or(Json::Null))),
            ("content", Some(content)),
            ("headers", Some(headers.unwrap_or(Json::Null))),
        ]))
    };
    let result = fetch();
    page.driver.deadline = None;
    result
}

fn read(page: &mut Page, stream: &Json) -> Result<String, Error> {
    let mut out = String::new();
    loop {
        let part = object([("handle", Some(stream.clone()))]);
        let part = page.driver.call("IO.read", part)?;
        let data = part.get_str("data").unwrap_or_default();
        if part.get_bool("base64Encoded") == Some(true) {
            let bytes = crate::tools::base64_decode(data.as_bytes()).unwrap_or_default();
            out.push_str(&String::from_utf8_lossy(&bytes));
        } else {
            out.push_str(data);
        }
        if part.get_bool("eof") == Some(true) {
            return Ok(out);
        }
    }
}

/// The links, and what listens to those without a target.
fn anchors(page: &mut Page) -> Result<Json, Error> {
    let program = page.driver.programs.program("anchors").to_string();
    let Json::Array(mut anchors) = page.driver.evaluate(&program)? else {
        return Err(Error::other("the links are not a list"));
    };
    let places: Vec<usize> = (0..anchors.len())
        .filter(|&at| needs_listeners(&anchors[at]))
        .collect();
    if places.is_empty() {
        return Ok(Json::Array(anchors));
    }
    page.driver.call("DOM.enable", none())?;
    let found = listeners(page, &anchors, &places);
    unless_fatal(page.driver.call("DOM.disable", none()))?;
    for (at, listeners) in places.iter().zip(found?) {
        if let Json::Object(anchor) = &mut anchors[*at] {
            anchor.push(("listeners".into(), listeners));
        }
    }
    Ok(Json::Array(anchors))
}

fn needs_listeners(anchor: &Json) -> bool {
    let has = |name: &str| !js::trim(anchor.get_str(name).unwrap_or_default()).is_empty();
    if has("role") || has("name") || !anchor.get_str("id").unwrap_or_default().is_empty() {
        return false;
    }
    let names = anchor.get("attributeNames").and_then(Json::as_array);
    let of_links = [
        "href",
        "target",
        "download",
        "ping",
        "rel",
        "hreflang",
        "type",
        "referrerpolicy",
    ];
    !names
        .unwrap_or_default()
        .iter()
        .any(|name| of_links.contains(&name.as_str().unwrap_or_default()))
}

/// The types of the listeners of each anchor.
fn listeners(page: &mut Page, anchors: &[Json], places: &[usize]) -> Result<Vec<Json>, Error> {
    // Official Lighthouse asks for the whole tree. Chrome needs the document only.
    page.driver.call("DOM.getDocument", none())?;
    let mut out = Vec::new();
    for places in places.chunks(16) {
        let paths = places.iter().map(|&at| {
            let node = anchors[at].get("node");
            let path = node.and_then(|node| node.get("devtoolsNodePath"));
            Some(object([("path", path.cloned())]))
        });
        let nodes = ask(page, "DOM.pushNodeByPathToFrontend", paths.collect())?;
        let nodes = nodes.iter().map(|node| {
            let id = node.as_ref()?.get("nodeId");
            Some(object([("nodeId", id.cloned())]))
        });
        let objects = ask(page, "DOM.resolveNode", nodes.collect())?;
        let objects = objects.iter().map(|found| {
            let id = found.as_ref()?.get("object")?.get("objectId")?;
            Some(object([("objectId", Some(id.clone()))]))
        });
        let found = ask(page, "DOMDebugger.getEventListeners", objects.collect())?;
        out.extend(found.iter().map(|found| {
            let found = found.as_ref().and_then(|found| found.get("listeners"));
            let found = found.and_then(Json::as_array).unwrap_or_default().iter();
            let kinds = found.map(|listener| object([("type", listener.get("type").cloned())]));
            Json::Array(kinds.collect())
        }));
    }
    Ok(out)
}

/// Ask the same of several nodes at once. `None`: the node is gone.
fn ask(
    page: &mut Page,
    method: &str,
    params: Vec<Option<Json>>,
) -> Result<Vec<Option<Json>>, Error> {
    let ids: Vec<Option<i64>> = params
        .into_iter()
        .map(|params| Some(page.driver.send(method, params?)))
        .collect();
    let mut out = Vec::new();
    for id in ids {
        let answer = id.map(|id| page.driver.answer(id, method, COMMAND));
        out.push(match answer.transpose() {
            Err(Error::Other(message, _)) if is_missing_node(&message) => None,
            answer => answer?,
        });
    }
    Ok(out)
}

/// `/No node.*found/` and `/Node.*does not belong to the document/`.
fn is_missing_node(message: &str) -> bool {
    [
        ("No node", "found"),
        ("Node", "does not belong to the document"),
    ]
    .iter()
    .any(|(start, end)| {
        let rest = message.split_once(start);
        rest.is_some_and(|(_, rest)| rest.contains(end))
    })
}

/// The links of the page and those of its headers.
fn links(page: &mut Page, log: &Json) -> Result<Json, Error> {
    let program = page.driver.programs.program("links").to_string();
    let Json::Array(mut links) = page.driver.evaluate(&program)? else {
        return Err(Error::other("the links are not a list"));
    };
    let main = network::main_document(&page.main_document_url, log).map_err(Error::other)?;
    for (name, header) in &main.headers {
        if name.to_lowercase() != "link" {
            continue;
        }
        let found = match link_header::parse(header) {
            Ok(found) => found,
            Err(error) => {
                let values = vec![
                    ("error".into(), Json::Str(error)),
                    ("header".into(), truncated(page, header)?),
                ];
                let id = "core/gather/gatherers/link-elements.js | headerParseWarning";
                page.warnings.push(page.texts.message(id, values));
                continue;
            }
        };
        for link in found {
            let part = |name: &str| link.get(name).cloned().filter(|value| *value != string(""));
            // A list, in JavaScript, is its items with commas.
            let url = match link.get("uri") {
                Some(Json::Array(parts)) => {
                    let parts: Vec<&str> = parts.iter().filter_map(Json::as_str).collect();
                    parts.join(",")
                }
                url => url.and_then(Json::as_str).unwrap_or_default().into(),
            };
            let href = Url::join(&url, &page.final_displayed_url);
            let origin = link
                .get_str("crossorigin")
                .filter(|origin| ["anonymous", "use-credentials"].contains(origin));
            links.push(object([
                ("rel", Some(part("rel").unwrap_or(string("")))),
                (
                    "href",
                    Some(href.map_or(Json::Null, |url| Json::Str(url.href()))),
                ),
                ("hrefRaw", Some(part("uri").unwrap_or(string("")))),
                ("hreflang", Some(part("hreflang").unwrap_or(string("")))),
                ("as", Some(part("as").unwrap_or(string("")))),
                ("crossOrigin", Some(origin.map_or(Json::Null, string))),
                ("source", text("headers")),
                ("fetchPriority", link.get("fetchpriority").cloned()),
                ("node", Some(Json::Null)),
            ]));
        }
    }
    for link in &mut links {
        if let Some(rel) = link.get_str_mut("rel") {
            *rel = rel.to_lowercase();
        }
    }
    Ok(Json::Array(links))
}

fn string(value: &str) -> Json {
    Json::Str(value.into())
}

/// `Util.truncate(header, 100)`. Only Chrome knows the characters outside of ASCII.
fn truncated(page: &mut Page, header: &str) -> Result<Json, Error> {
    if header.is_ascii() {
        return Ok(match header.len() > 100 {
            true => Json::Str(format!("{}…", &header[..99])),
            false => string(header),
        });
    }
    let program = page.driver.programs.program("segmenter");
    let given = format!("({},100)", string(header).to_json_string());
    let program = program.replace("(\"aaa\",2)", &given);
    page.driver.evaluate(&program)
}

fn user_agent(log: &Json) -> Json {
    let agent = log
        .as_array()
        .unwrap_or_default()
        .iter()
        .filter(|event| event.get_str("method") == Some("Network.requestWillBeSent"))
        .find_map(|event| {
            let request = event.get("params")?.get("request")?;
            let agent = request.get("headers")?.get_str("User-Agent")?;
            (!agent.is_empty()).then_some(agent)
        });
    string(agent.unwrap_or_default())
}

/// The libraries and systems of the page. One that cannot be found is not an error.
fn stacks(page: &mut Page) -> Result<Json, Error> {
    let from = Instant::now();
    page.say("status", "Collect stacks");
    let program = page.driver.programs.program("stacks").to_string();
    let found = match page.driver.evaluate_in_page(&program) {
        Err(error @ Error::Chrome(_)) => return Err(error),
        Err(_) => return Ok(Json::Array(Vec::new())),
        Ok(found) => found,
    };
    page.timing.add("lh:gather:collectStacks", from);
    let stacks = found.as_array().unwrap_or_default().iter().map(|library| {
        let part = |name: &str| match library.get(name)? {
            Json::Str(text) if !text.is_empty() => Some(string(text)),
            Json::Int(n) => Some(Json::Str(n.to_string())),
            Json::Float(n) => Some(Json::Str(js::number(*n))),
            _ => None,
        };
        object([
            ("detector", text("js")),
            ("id", library.get("id").cloned()),
            ("name", library.get("name").cloned()),
            ("version", part("version")),
            ("npm", part("npm")),
        ])
    });
    Ok(Json::Array(stacks.collect()))
}

/// The whole page as a picture, and where the elements of the other artifacts are in it.
fn screenshot(page: &mut Page) -> Result<Json, Error> {
    let settings = page.settings;
    let screen = settings.get("screenEmulation").unwrap_or(&Json::Null);
    let is_emulated = screen.get_bool("disabled") != Some(true);
    let mut metrics = ["mobile", "deviceScaleFactor", "height", "width"]
        .map(|name| (name, screen.get(name).cloned()));
    if page.is_on("usePassiveGathering") {
        return picture(page);
    }
    if !is_emulated {
        let program = page.driver.programs.program("metrics").to_string();
        // The page keeps its size when this is not known.
        let now = page.driver.evaluate(&program)?;
        let is_mobile = settings.get_str("formFactor") == Some("mobile");
        for (name, value) in &mut metrics {
            *value = match *name {
                "mobile" => Some(Json::Bool(is_mobile)),
                name => now.get(name).cloned(),
            };
        }
    }
    let result = resize(page, &metrics).and_then(|()| picture(page));
    // The page gets its size back, also after an error.
    let restored = match is_emulated {
        true => page.emulate(),
        false => {
            let method = "Emulation.setDeviceMetricsOverride";
            page.driver.call(method, object(metrics)).map(|_| ())
        }
    };
    restored.and(result)
}

/// `_resizeViewport`: make the window as high as the page.
fn resize(page: &mut Page, metrics: &[(&str, Option<Json>); 4]) -> Result<(), Error> {
    /// No WebP picture can be higher.
    const HIGHEST: f64 = 16383.0;
    let part = |name: &str| metrics.iter().find(|(n, _)| *n == name)?.1.clone();
    let number = |name: &str| part(name).and_then(|n| n.as_f64()).unwrap_or(0.0);
    let layout = page.driver.call("Page.getLayoutMetrics", none())?;
    let size = |part: &str, name: &str| layout.get(part).and_then(|part| part.get_f64(name));
    let view = |name: &str| size("cssLayoutViewport", name).unwrap_or(0.0);
    let content = size("cssContentSize", "height").unwrap_or(0.0);
    // `Math.round`.
    let height = (number("height") * content / view("clientHeight") + 0.5).floor();
    let height = height.min(HIGHEST);
    let is_resized = height != view("clientHeight") || number("width") != view("clientWidth");
    let started = page.driver.recorder.as_ref().map(|r| r.started);
    let start = Instant::now();
    let is_idle = |page: &Page| {
        let recorder = page.driver.recorder.as_ref();
        recorder.is_none_or(|recorder| recorder.is_critical_idle())
    };
    let was_idle = is_idle(page);
    let size = object([
        ("mobile", part("mobile")),
        ("deviceScaleFactor", Some(Json::Int(1))),
        ("height", Some(Json::Int(height as i64))),
        ("width", part("width")),
    ]);
    page.driver
        .call("Emulation.setDeviceMetricsOverride", size)?;
    let frames = page.driver.programs.program("frames").to_string();
    if is_resized {
        wait_for_network(page, start, was_idle)?;
        page.driver.evaluate(&frames)?;
        return Ok(());
    }
    page.driver.evaluate(&frames)?;
    let is_new = started != page.driver.recorder.as_ref().map(|r| r.started);
    if is_new || !is_idle(page) {
        let is_idle = is_idle(page);
        wait_for_network(page, Instant::now(), is_idle)?;
        page.driver.evaluate(&frames)?;
    }
    Ok(())
}

/// Until the page asked for nothing important for 1 second, but not longer than 5.
fn wait_for_network(page: &mut Page, start: Instant, is_idle: bool) -> Result<(), Error> {
    let mut quiet = Quiet::new(Duration::from_secs(1), is_idle, start);
    let limit = Instant::now() + Duration::from_secs(5);
    loop {
        let now = Instant::now();
        if let Some(recorder) = &page.driver.recorder {
            quiet.set(recorder.is_critical_idle(), now);
        }
        let until = quiet.end().map_or(limit, |end| end.min(limit));
        if until <= now {
            return Ok(());
        }
        page.driver.check()?;
        page.driver.pump(until)?;
    }
}

fn picture(page: &mut Page) -> Result<Json, Error> {
    // All at once, so that the page changes less in the meantime.
    let layout = page.driver.send("Page.getLayoutMetrics", none());
    let format = object([("format", text("webp")), ("quality", Some(Json::Int(30)))]);
    let picture = page.driver.send("Page.captureScreenshot", format);
    let program = page.driver.programs.program("nodes").to_string();
    let of_page = page.driver.evaluate_in_page(&program);
    let of_page = of_page.and_then(|nodes| Ok((nodes, page.driver.evaluate(&program)?)));
    let layout = page.driver.answer(layout, "Page.getLayoutMetrics", COMMAND);
    let picture = page
        .driver
        .answer(picture, "Page.captureScreenshot", COMMAND);
    let (layout, picture, (nodes, isolated)) = (layout?, picture?, of_page?);

    let mut nodes = nodes.as_object().unwrap_or_default().to_vec();
    for (id, place) in isolated.as_object().unwrap_or_default() {
        match nodes.iter_mut().find(|(other, _)| other == id) {
            Some((_, other)) => *other = place.clone(),
            None => nodes.push((id.clone(), place.clone())),
        }
    }
    let data = picture.get_str("data").unwrap_or_default();
    let view = layout.get("cssVisualViewport").unwrap_or(&Json::Null);
    let screenshot = object([
        (
            "data",
            Some(Json::Str(format!("data:image/webp;base64,{data}"))),
        ),
        ("width", view.get("clientWidth").cloned()),
        ("height", view.get("clientHeight").cloned()),
    ]);
    Ok(object([
        ("screenshot", Some(screenshot)),
        ("nodes", Some(Json::Object(nodes))),
    ]))
}

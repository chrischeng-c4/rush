//! Network requests from a DevTools log, and the parties they went to (027 section 7.4).
//!
//! Ported from Lighthouse 13.9.1 (`core/lib/network-recorder.js`, `network-request.js`,
//! `core/gather/driver/network-monitor.js`, `core/computed/main-resource.js`,
//! `entity-classification.js`, `core/lib/url-utils.js`), Apache-2.0, Copyright 2016-2022
//! Google LLC, and from trace_engine 0.0.72 (`models/trace/lantern/core/NetworkAnalyzer.js`:
//! the documents of a URL), BSD-3-Clause, Copyright 2024 The Chromium Authors; rewritten in
//! Rust for rush.

use super::domains::{Entities, Entity, Suffixes};
use super::url::Url;
use crate::ipc::Json;
use std::collections::{HashMap, HashSet};

/// What the audits and the load of a page need to know of a request.
#[derive(Default)]
pub(super) struct Request {
    /// The id that Chrome gave it.
    pub id: String,
    pub url: String,
    pub status: i64,
    /// Name and value; a header that came more than once is there more than once.
    pub headers: Vec<(String, String)>,
    /// Its URL was one when it was sent.
    pub is_valid: bool,
    /// Such as `Document`.
    pub kind: Option<String>,
    pub failed: bool,
    pub finished: bool,
    /// Why it failed, such as `net::ERR_ABORTED`.
    pub error: String,
    pub mime_type: String,
    /// The URL of the document that asked for it.
    pub document_url: String,
    /// When it went to the network, in milliseconds.
    pub time: f64,
    priority: String,
    /// Such as `h2`, or a scheme such as `data`.
    protocol: String,
    scheme: String,
    from_memory: bool,
    frame: Option<String>,
    session: Option<String>,
    /// The request that this one was redirected to, and the one that led to it.
    next: Option<usize>,
    previous: Option<usize>,
}

impl Request {
    fn sent(params: &Json, session: Option<&str>) -> Option<Request> {
        let request = params.get("request")?;
        let url = request.get_str("url")?;
        let text = |value: Option<&str>| value.unwrap_or_default().to_string();
        Some(Request {
            scheme: Url::parse(url)?.protocol().trim_end_matches(':').into(),
            id: text(params.get_str("requestId")),
            url: url.into(),
            status: -1,
            is_valid: true,
            kind: params.get_str("type").map(str::to_string),
            document_url: text(params.get_str("documentURL")),
            time: params.get_f64("timestamp").unwrap_or(0.0) * 1000.0,
            priority: text(request.get_str("initialPriority")),
            frame: params.get_str("frameId").map(str::to_string),
            session: session.map(str::to_string),
            ..Request::default()
        })
    }

    pub fn is_document(&self) -> bool {
        self.kind.as_deref() == Some("Document")
    }

    fn respond(&mut self, response: &Json, kind: Option<&str>) {
        let text = |name: &str| response.get_str(name).unwrap_or_default().to_string();
        self.url = text("url");
        self.status = response
            .get("status")
            .and_then(Json::as_f64)
            .map_or(-1, |status| status as i64);
        self.mime_type = text("mimeType");
        if let Some(protocol) = response.get_str("protocol").filter(|p| !p.is_empty()) {
            self.protocol = protocol.into();
        }
        if let Some(kind) = kind {
            self.kind = Some(kind.into());
        }
        let timing = response.get("timing").filter(|_| !self.from_memory);
        let time = |name: &str| timing.and_then(|t| t.get_f64(name)).filter(|t| *t != -1.0);
        if let (Some(start), Some(_)) = (time("requestTime"), time("receiveHeadersEnd")) {
            self.time = start * 1000.0;
        }
        self.headers.clear();
        for (name, value) in response
            .get("headers")
            .and_then(Json::as_object)
            .unwrap_or_default()
        {
            let values = value.as_str().unwrap_or_default().split('\n');
            self.headers
                .extend(values.map(|value| (name.clone(), value.to_string())));
        }
    }

    fn fail(&mut self, error: &str) {
        self.finished = true;
        self.failed = true;
        self.error = error.into();
    }

    /// `isNonNetworkRequest`.
    fn is_local(&self) -> bool {
        let is_local = |scheme: &str| {
            let schemes = [
                "blob",
                "data",
                "intent",
                "file",
                "filesystem",
                "chrome-extension",
            ];
            schemes.contains(&scheme.split(':').next().unwrap_or_default())
        };
        is_local(&self.protocol) || is_local(&self.scheme)
    }
}

/// Is this a log that the audits can read? If not, official Lighthouse makes no report.
pub(super) fn is_log(log: &Json) -> bool {
    let is_event = |event: &Json| {
        let there = |value: Option<&Json>| value.is_some_and(|value| *value != Json::Null);
        let params = event.get("params");
        let part = |name: &str| params.and_then(|params| params.get(name));
        match event.get_str("method").unwrap_or_default() {
            "Network.requestWillBeSent" => there(part("request")) && there(part("initiator")),
            "Network.responseReceived" => there(part("response").and_then(|r| r.get("headers"))),
            "Runtime.executionContextCreated" => {
                there(part("context").and_then(|context| context.get("origin")))
            }
            "Network.requestServedFromCache"
            | "Network.responseReceivedExtraInfo"
            | "Network.dataReceived"
            | "Network.loadingFinished"
            | "Network.loadingFailed"
            | "Network.resourceChangedPriority"
            | "Page.frameDetached"
            | "Target.detachedFromTarget" => there(params),
            _ => *event != Json::Null,
        }
    };
    log.as_array()
        .is_some_and(|events| events.iter().all(is_event))
}

/// `NetworkRecorder`: the requests so far, in the order they started.
#[derive(Default)]
pub(super) struct Recorder {
    all: Vec<Request>,
    by_id: HashMap<String, usize>,
    /// How many requests started.
    pub started: usize,
}

impl Recorder {
    pub fn of(log: &[Json]) -> Recorder {
        let mut recorder = Recorder::default();
        for event in log {
            recorder.record(event);
        }
        recorder
    }

    /// Take an event of the log. The result says whether a request started, finished, or
    /// became important or unimportant.
    pub fn record(&mut self, event: &Json) -> bool {
        let (Some(method), Some(params)) = (event.get_str("method"), event.get("params")) else {
            return false;
        };
        match method {
            "Target.detachedFromTarget" => {
                let session = params.get_str("sessionId");
                return self.detach(|request| request.session.as_deref() == session);
            }
            // A swapped frame goes on in another process.
            "Page.frameDetached" if params.get_str("reason") == Some("remove") => {
                let frame = params.get_str("frameId");
                return self.detach(|request| request.frame.as_deref() == frame);
            }
            _ if !method.starts_with("Network.") => return false,
            _ => {}
        }
        let session = event.get_str("sessionId");
        let Some(id) = params.get_str("requestId") else {
            return false;
        };
        // All requests of a redirect have the same id; the last one is meant.
        let mut at = self.by_id.get(id).copied();
        while let Some(next) = at.and_then(|at| self.all[at].next) {
            at = Some(next);
        }
        let Some(at) = at else {
            if method != "Network.requestWillBeSent" {
                return false;
            }
            // The id of one without a valid URL can be used again.
            let request = Request::sent(params, session);
            if request.is_some() {
                self.by_id.insert(id.into(), self.all.len());
            }
            self.start(request);
            return true;
        };
        let next = self.all.len();
        let request = &mut self.all[at];
        request.session = session.map(str::to_string);
        let kind = params.get_str("type");
        match method {
            "Network.requestWillBeSent" => {
                let Some(response) = params.get("redirectResponse") else {
                    return false;
                };
                request.respond(response, None);
                request.kind = None;
                request.finished = true;
                // Also one to an invalid URL gets the events that follow.
                request.next = Some(next);
                self.start(Request::sent(params, session));
                self.all[next].previous = Some(at);
                return true;
            }
            "Network.requestServedFromCache" => request.from_memory = true,
            "Network.responseReceived" => {
                if let Some(response) = params.get("response") {
                    request.respond(response, kind);
                }
                request.frame = params.get_str("frameId").map(str::to_string);
            }
            "Network.resourceChangedPriority" => {
                let priority = params
                    .get_str("newPriority")
                    .unwrap_or_default()
                    .to_string();
                let was_idle = self.is_critical_idle();
                self.all[at].priority = priority;
                return self.is_critical_idle() != was_idle;
            }
            "Network.loadingFinished" => {
                request.finished = true;
                return true;
            }
            "Network.loadingFailed" => {
                if !request.finished {
                    request.fail(params.get_str("errorText").unwrap_or_default());
                    request.kind = kind.map(str::to_string);
                }
                return true;
            }
            _ => {}
        }
        false
    }

    fn start(&mut self, request: Option<Request>) {
        self.all.push(request.unwrap_or_default());
        self.started += 1;
    }

    /// These requests will get no more events.
    fn detach(&mut self, is_detached: impl Fn(&Request) -> bool) -> bool {
        let mut found = false;
        for request in &mut self.all {
            if request.is_valid && !request.finished && is_detached(request) {
                request.fail("net::ERR_ABORTED");
                found = true;
            }
        }
        found
    }

    fn in_flight(&self, counts: impl Fn(&Request) -> bool) -> usize {
        let is_waiting = |r: &&Request| !r.finished && counts(r) && !r.is_local();
        self.all.iter().filter(is_waiting).count()
    }

    /// `is2Idle`.
    pub fn is_almost_idle(&self) -> bool {
        self.in_flight(|_| true) <= 2
    }

    /// `isCriticalIdle`: the main frame waits for nothing important.
    pub fn is_critical_idle(&self) -> bool {
        let root = self.all.iter().find(|request| request.is_document());
        let frame = root.and_then(|request| request.frame.as_deref());
        self.in_flight(|request| {
            request.frame.as_deref() == frame
                && !matches!(request.kind.as_deref(), Some("WebSocket" | "EventSource"))
                && matches!(request.priority.as_str(), "VeryHigh" | "High")
        }) == 0
    }

    /// The URL that a navigation to `url` began with, before the redirects.
    pub fn first_url<'a>(&'a self, url: &'a str) -> &'a str {
        let mut found = self.all.iter().find(|request| request.url == url);
        let mut first = url;
        while let Some(previous) = found.and_then(|request| request.previous) {
            found = Some(&self.all[previous]);
            first = &self.all[previous].url;
        }
        first
    }

    /// Those with a valid URL.
    pub fn requests(&self) -> impl Iterator<Item = &Request> {
        self.all.iter().filter(|request| request.is_valid)
    }

    /// The document of a page, also one that failed, and the last request of its redirects.
    pub fn document<'a>(&'a self, url: &str) -> Option<(&'a Request, &'a Request)> {
        let last = |request: &'a Request| {
            let mut last = request;
            while let Some(next) = last.next {
                last = &self.all[next];
            }
            last
        };
        let is_page = |request: &&Request| {
            url.starts_with(&request.url) && without_fragment(&request.url) == without_fragment(url)
        };
        // Of a redirect to another origin, Chrome can tell the origin only.
        let origin = Url::parse(url).map(|url| url.origin());
        let is_origin = |request: &&'a Request| {
            let is_start = origin
                .as_ref()
                .is_some_and(|o| request.url == format!("{o}/"));
            let last = last(request);
            request.next.is_some()
                && is_start
                && last.is_document()
                && !last.failed
                && Url::parse(&last.url).map(|url| url.origin()) != origin
        };
        let first = || {
            let documents = self.requests().filter(|request| request.is_document());
            documents.reduce(|min, request| {
                if request.time < min.time {
                    request
                } else {
                    min
                }
            })
        };
        let found = self.requests().find(is_page);
        let found = found.or_else(|| self.requests().find(is_origin));
        let page = found.or_else(first)?;
        Some((page, last(page)))
    }
}

/// `NetworkRecorder.recordsFromLogs`.
pub(super) fn requests(log: &Json) -> Vec<Request> {
    let mut recorder = Recorder::of(log.as_array().unwrap_or_default());
    recorder.all.retain(|request| request.is_valid);
    recorder.all
}

/// `MainResource`: the last document that loaded from the URL of the main document.
pub(super) fn main_resource(artifacts: &Json) -> Result<Request, String> {
    let url = artifacts
        .get("URL")
        .and_then(|urls| urls.get_str("mainDocumentUrl"))
        .unwrap_or_default();
    main_document(url, artifacts.get("DevtoolsLog").unwrap_or(&Json::Null))
}

pub(super) fn main_document(url: &str, log: &Json) -> Result<Request, String> {
    if url.is_empty() {
        return Err("mainDocumentUrl must exist to get the main resource".into());
    }
    requests(log)
        .into_iter()
        .rfind(|request| {
            request.is_document()
                && !request.failed
                && url.starts_with(&request.url)
                && without_fragment(&request.url) == without_fragment(url)
        })
        .ok_or("Unable to identify the main resource".into())
}

fn without_fragment(url: &str) -> Option<String> {
    Some(Url::parse(url)?.without_fragment().href())
}

/// `UrlUtils.equalWithExcludedFragments`.
pub(super) fn equal_without_fragments(one: &str, other: &str) -> bool {
    let href = |url: &str| {
        // Chrome adds a slash to its own URLs.
        let own = url.strip_prefix("chrome://").map(|rest| {
            let rest = rest.strip_suffix('/').unwrap_or(rest);
            format!("chrome://{}", rest.strip_prefix("chrome/").unwrap_or(rest))
        });
        without_fragment(own.as_deref().unwrap_or(url))
    };
    match (href(one), href(other)) {
        (Some(one), Some(other)) => one == other,
        _ => false,
    }
}

const EXTENSION: &str = "chrome-extension:";

/// Who a request went to.
#[derive(Clone, Copy)]
enum Party<'a> {
    Known(&'a Entity),
    /// Made from the URL: a place in the list of `Made`.
    Made(usize),
}

impl Party<'_> {
    /// Not the same for two parties.
    fn key(&self) -> (bool, usize) {
        match self {
            Party::Known(entity) => (true, std::ptr::from_ref(*entity) as usize),
            Party::Made(at) => (false, *at),
        }
    }
}

/// An extension or a site that no list has.
struct Made {
    name: String,
    /// The host of an extension.
    extension: Option<String>,
}

struct Parties<'a> {
    known: &'a Entities,
    suffixes: &'a Suffixes,
    made: Vec<Made>,
    /// By the origin of an extension, or the root domain of a site.
    by_key: HashMap<String, usize>,
}

impl<'a> Parties<'a> {
    fn make(&mut self, key: String, name: &str, extension: Option<String>) -> usize {
        if let Some(at) = self.by_key.get(&key) {
            return *at;
        }
        self.by_key.insert(key, self.made.len());
        self.made.push(Made {
            name: name.into(),
            extension,
        });
        self.made.len() - 1
    }

    fn extension(&mut self, url: &Url, name: Option<&str>) -> usize {
        let host = url.host();
        let name = name.filter(|name| !name.is_empty()).unwrap_or(&host);
        self.make(origin(url).unwrap_or_default(), name, Some(host.clone()))
    }

    fn of(&mut self, url: &str) -> Option<Party<'a>> {
        if let Some(entity) = self.known.find(url) {
            return Some(Party::Known(entity));
        }
        let url = Url::parse(url)?;
        if url.protocol() == EXTENSION {
            return Some(Party::Made(self.extension(&url, None)));
        }
        if !url.protocol().starts_with("http") {
            return None;
        }
        let root = self.suffixes.root_domain(&url);
        if root.is_empty() {
            return None;
        }
        Some(Party::Made(self.make(root.clone(), &root, None)))
    }
}

/// `UrlUtils.getOrigin`.
fn origin(url: &Url) -> Option<String> {
    if url.protocol() == EXTENSION {
        return Some(format!("{EXTENSION}//{}", url.host()));
    }
    (!url.host().is_empty()).then(|| url.origin())
}

/// `Runner.getEntityClassification`: the `entities` of a report, or null without a log.
pub(super) fn entities(artifacts: &Json, suffixes: &Suffixes, known: &Entities) -> Json {
    let Some(log) = artifacts.get("DevtoolsLog") else {
        return Json::Null;
    };
    let mut parties = Parties {
        known,
        suffixes,
        made: Vec::new(),
        by_key: HashMap::new(),
    };
    // The log has the names of the extensions.
    for event in log.as_array().unwrap_or_default() {
        if event.get_str("method") != Some("Runtime.executionContextCreated") {
            continue;
        }
        let context = event.get("params").and_then(|p| p.get("context"));
        let from = context.and_then(|c| c.get_str("origin"));
        if let Some(url) = from
            .filter(|from| from.starts_with(EXTENSION))
            .and_then(Url::parse)
        {
            parties.extension(&url, context.and_then(|c| c.get_str("name")));
        }
    }

    let mut seen = HashSet::new();
    let mut found: Vec<(Party, Vec<String>)> = Vec::new();
    let mut places = HashMap::new();
    let mut origins = HashSet::new();
    for request in requests(log) {
        if !seen.insert(request.url.clone()) {
            continue;
        }
        let Some(party) = parties.of(&request.url) else {
            continue;
        };
        let at = *places.entry(party.key()).or_insert(found.len());
        if at == found.len() {
            found.push((party, Vec::new()));
        }
        if let Some(origin) = Url::parse(&request.url).as_ref().and_then(origin) {
            if origins.insert((at, origin.clone())) {
                found[at].1.push(origin);
            }
        }
    }

    let urls = artifacts.get("URL");
    let main = ["mainDocumentUrl", "finalDisplayedUrl"]
        .iter()
        .find_map(|name| urls?.get_str(name).filter(|url| !url.is_empty()));
    let first = main.and_then(|url| parties.of(url));

    let list = found.into_iter().map(|(party, origins)| {
        let mut out = Vec::new();
        let mut text = |key: &str, value: &str| out.push((key.into(), Json::Str(value.into())));
        let (category, is_unrecognized) = match party {
            Party::Known(entity) => {
                text("name", &entity.name);
                if let Some(homepage) = &entity.homepage {
                    text("homepage", homepage);
                }
                (entity.category.as_str(), false)
            }
            Party::Made(at) => {
                let made = &parties.made[at];
                text("name", &made.name);
                if let Some(host) = &made.extension {
                    text(
                        "homepage",
                        &format!("https://chromewebstore.google.com/detail/{host}"),
                    );
                }
                match made.extension {
                    Some(_) => ("Chrome Extension", false),
                    None => ("", true),
                }
            }
        };
        let origins = origins.into_iter().map(Json::Str).collect();
        out.push(("origins".into(), Json::Array(origins)));
        if first.is_some_and(|first| first.key() == party.key()) {
            out.push(("isFirstParty".into(), Json::Bool(true)));
        }
        if is_unrecognized {
            out.push(("isUnrecognized".into(), Json::Bool(true)));
        }
        if !category.is_empty() {
            out.push(("category".into(), Json::Str(category.into())));
        }
        Json::Object(out)
    });
    Json::Array(list.collect())
}

//! Network requests from a DevTools log, and the parties they went to (027 section 7.4).
//!
//! Ported from Lighthouse 13.9.1 (`core/lib/network-recorder.js`, `network-request.js`,
//! `core/computed/main-resource.js`, `entity-classification.js`, `core/lib/url-utils.js`),
//! Apache-2.0, Copyright 2016-2022 Google LLC, and from trace_engine 0.0.72
//! (`models/trace/lantern/core/NetworkAnalyzer.js`: the last document of a URL), BSD-3-Clause,
//! Copyright 2024 The Chromium Authors; rewritten in Rust for rush.

use super::domains::{Entities, Entity, Suffixes};
use super::url::Url;
use crate::ipc::Json;
use std::collections::{HashMap, HashSet};

/// What the audits need to know of a request.
#[derive(Default)]
pub(super) struct Request {
    pub url: String,
    pub status: i64,
    /// Name and value; a header that came more than once is there more than once.
    pub headers: Vec<(String, String)>,
    /// Its URL was one when it was sent.
    is_valid: bool,
    is_document: bool,
    failed: bool,
    finished: bool,
    frame: String,
    session: Option<String>,
    /// The request that this one was redirected to.
    next: Option<usize>,
}

impl Request {
    fn sent(params: &Json, session: Option<&str>) -> Option<Request> {
        let url = params.get("request")?.get_str("url")?;
        Url::parse(url)?;
        Some(Request {
            url: url.into(),
            status: -1,
            is_valid: true,
            is_document: params.get_str("type") == Some("Document"),
            frame: params.get_str("frameId").unwrap_or_default().into(),
            session: session.map(str::to_string),
            ..Request::default()
        })
    }

    fn respond(&mut self, response: &Json, kind: Option<&str>) {
        self.url = response.get_str("url").unwrap_or_default().into();
        self.status = response
            .get("status")
            .and_then(Json::as_f64)
            .map_or(-1, |status| status as i64);
        if let Some(kind) = kind {
            self.is_document = kind == "Document";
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

    /// The request will get no more events.
    fn detach(&mut self) {
        if !self.finished {
            self.finished = true;
            self.failed = true;
        }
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

/// `NetworkRecorder.recordsFromLogs`: the requests in the order they started.
pub(super) fn requests(log: &Json) -> Vec<Request> {
    let mut all: Vec<Request> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for event in log.as_array().unwrap_or_default() {
        let (Some(method), Some(params)) = (event.get_str("method"), event.get("params")) else {
            continue;
        };
        match method {
            "Target.detachedFromTarget" => {
                let session = params.get_str("sessionId");
                all.iter_mut()
                    .filter(|r| r.session.as_deref() == session)
                    .for_each(Request::detach);
                continue;
            }
            "Page.frameDetached" => {
                // A swapped frame goes on in another process.
                if params.get_str("reason") == Some("remove") {
                    let frame = params.get_str("frameId").unwrap_or_default();
                    all.iter_mut()
                        .filter(|r| r.frame == frame)
                        .for_each(Request::detach);
                }
                continue;
            }
            _ => {}
        }
        let session = event.get_str("sessionId");
        let Some(id) = params.get_str("requestId") else {
            continue;
        };
        // All requests of a redirect have the same id; the last one is meant.
        let mut at = by_id.get(id).copied();
        while let Some(next) = at.and_then(|at| all[at].next) {
            at = Some(next);
        }
        let Some(at) = at else {
            if method == "Network.requestWillBeSent" {
                // One without a valid URL does not count, and the id can be used again.
                if let Some(request) = Request::sent(params, session) {
                    by_id.insert(id.into(), all.len());
                    all.push(request);
                }
            }
            continue;
        };
        all[at].session = session.map(str::to_string);
        let kind = params.get_str("type");
        match method {
            "Network.requestWillBeSent" => {
                let Some(response) = params.get("redirectResponse") else {
                    continue;
                };
                all[at].respond(response, None);
                all[at].is_document = false;
                all[at].finished = true;
                // Also one to an invalid URL gets the events that follow.
                all[at].next = Some(all.len());
                all.push(Request::sent(params, session).unwrap_or_default());
            }
            "Network.responseReceived" => {
                if let Some(response) = params.get("response") {
                    all[at].respond(response, kind);
                }
                all[at].frame = params.get_str("frameId").unwrap_or_default().into();
            }
            "Network.loadingFinished" => all[at].finished = true,
            "Network.loadingFailed" if !all[at].finished => {
                all[at].finished = true;
                all[at].failed = true;
                all[at].is_document = kind == Some("Document");
            }
            _ => {}
        }
    }
    all.retain(|request| request.is_valid);
    all
}

/// `MainResource`: the last document that loaded from the URL of the main document.
pub(super) fn main_resource(artifacts: &Json) -> Result<Request, String> {
    let url = artifacts
        .get("URL")
        .and_then(|urls| urls.get_str("mainDocumentUrl"))
        .filter(|url| !url.is_empty())
        .ok_or("mainDocumentUrl must exist to get the main resource")?;
    let log = artifacts.get("DevtoolsLog").unwrap_or(&Json::Null);
    requests(log)
        .into_iter()
        .rfind(|request| {
            request.is_document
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

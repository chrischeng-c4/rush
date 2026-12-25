//! `lighthouse <url>`: load a page in Chrome and collect what the audits need (027 section
//! 7.5).
//!
//! Ported from Lighthouse 13.9.1 (`core/gather/navigation-runner.js`, `base-artifacts.js`,
//! `runner-helpers.js`, `core/gather/driver/navigation.js`, `prepare.js`, `storage.js`,
//! `environment.js`, `core/lib/emulation.js`, `navigation-error.js` and `url-utils.js`),
//! Apache-2.0, Copyright 2016-2024 Google LLC; rewritten in Rust for rush.

use super::chrome::{self, Chrome, Options};
use super::driver::{none, text, Driver, Error, Programs};
use super::gatherers;
use super::instruments;
use super::network::{equal_without_fragments, Recorder};
use super::report::{self, object, Texts, Timing};
use super::url::Url;
use super::wait::{Limits, Load, Step};
use super::{cdp, date, js, Run};
use crate::ipc::Json;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long Chrome may take to start (027 section 6.5).
const STARTUP: Duration = Duration::from_secs(25);

/// The page that the run is for.
pub(super) struct Page<'a> {
    pub driver: Driver<'a>,
    pub settings: &'a Json,
    pub texts: &'a Texts,
    pub timing: Timing,
    /// The warnings of the report.
    pub warnings: Vec<Json>,
    /// Every artifact that rush can collect, not only what the audits need: for the tests.
    pub takes_all: bool,
    pub main_document_url: String,
    pub final_displayed_url: String,
    say: &'a mut dyn FnMut(&str, &str),
}

/// The artifacts of a run, or the error that ends it. Chrome is gone when this returns. `say`
/// takes the title and the text of a line for the user.
pub(super) fn gather(
    run: &Run,
    cwd: &Path,
    env: &[(String, String)],
    texts: &Texts,
    start: Instant,
    say: &mut dyn FnMut(&str, &str),
) -> Result<Json, Error> {
    let url = run.urls.first().and_then(|url| Url::parse(url));
    let url = url
        .filter(|url| {
            ["https:", "http:", "chrome:", "chrome-extension:"].contains(&url.protocol().as_str())
        })
        .ok_or_else(|| Error::known("INVALID_URL"))?;
    // No command writes artifacts yet. A debug build does it for the tests (027 section 7.5).
    let all_to = chrome::var(env, "RUSH_TEST_LIGHTHOUSE_ARTIFACTS");
    let all_to = all_to.filter(|_| cfg!(debug_assertions));
    let programs = Programs::load().map_err(Error::other)?;
    let mut chrome = Chrome::launch(&Options {
        flags: &run.chrome_args,
        ignore_default_flags: run.ignore_default_flags,
        env,
        cwd,
        startup: STARTUP,
    })?;
    let timing = Timing {
        start,
        entries: Vec::new(),
    };
    let from = Instant::now();
    say("status", "Connecting to browser");
    let mut page = Page {
        driver: Driver::connect(&mut chrome.cdp, programs)?,
        settings: &run.settings,
        texts,
        timing,
        warnings: Vec::new(),
        takes_all: all_to.is_some(),
        main_document_url: String::new(),
        final_displayed_url: String::new(),
        say,
    };
    page.timing.add("lh:driver:connect", from);
    let artifacts = page.gather(&url, &run.audits);
    page.tell_notes();
    if let (Some(path), Ok(artifacts)) = (all_to, &artifacts) {
        std::fs::write(cwd.join(path), artifacts.to_json_string())
            .map_err(|e| Error::other(format!("cannot write {path}: {e}")))?;
    }
    artifacts
}

/// The URL that the run began with, and the one that it came to.
struct Urls {
    main_document: String,
    warnings: Vec<Json>,
}

impl Page<'_> {
    pub fn say(&mut self, title: &str, text: &str) {
        self.tell_notes();
        (self.say)(title, text);
    }

    fn tell_notes(&mut self) {
        for (title, note) in std::mem::take(&mut self.driver.notes) {
            (self.say)(title, &note);
        }
    }

    /// `log.time` and `log.timeEnd`.
    pub fn timed<T>(
        &mut self,
        id: &str,
        message: &str,
        work: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let from = Instant::now();
        self.say("status", message);
        let result = work(self);
        self.timing.add(id, from);
        result
    }

    /// Is this setting on?
    pub fn is_on(&self, name: &str) -> bool {
        self.settings.get_bool(name) == Some(true)
    }

    fn gather(&mut self, url: &Url, audits: &[String]) -> Result<Json, Error> {
        let start = self.timing.start;
        let url = url.href();
        if !self.is_on("skipAboutBlank") {
            let blank = self.settings.get_str("blankPage").unwrap_or("about:blank");
            let message = format!("Navigating to {blank}");
            self.timed("lh:driver:navigate", &message, |page| page.go_blank(blank))?;
        }
        self.driver.recorder = Some(Recorder::default());
        let mut artifacts = self.base_artifacts()?;
        self.timed(
            "lh:prepare:navigationMode",
            "Preparing target for navigation mode",
            |page| page.prepare(&url),
        )?;

        let names = gatherers::chosen(self, audits);
        let mut heard = instruments::start(self, |name| names.contains(&name))?;
        self.driver.log = Some(Vec::new());
        let message = format!("Navigating to {url}");
        let went = self.timed("lh:driver:navigate", &message, |page| page.go(&url));
        let (urls, error) = match went {
            Ok(urls) => (urls, None),
            Err(Error::Known(code @ ("NO_FCP" | "PAGE_HUNG" | "TARGET_CRASHED"), properties)) => {
                let urls = Urls {
                    main_document: url.clone(),
                    warnings: Vec::new(),
                };
                (urls, Some(self.known(code, properties, None)))
            }
            Err(error) => return Err(error),
        };
        self.warnings.extend(urls.warnings);
        self.main_document_url = urls.main_document;
        self.final_displayed_url = self.driver.url.clone();
        let log = self.driver.log.take().unwrap_or_default();
        self.stop_throttling()?;
        heard.stop(self)?;

        // Only what was recorded counts, not the events since then.
        let failure = self.page_error(&Recorder::of(&log), error);
        let log = Json::Array(log);
        let is_failed = failure.is_some();
        if let Some(failure) = &failure {
            let message = failure.get("friendlyMessage").cloned();
            let message = message.unwrap_or(Json::Null);
            let shown = report::formatted(&message, self.texts).ok().flatten();
            let shown = shown.unwrap_or_default();
            self.say("NavigationRunner:error", &format!("{shown} {url}"));
            self.warnings.push(message);
        }
        artifacts.extend([
            ("PageLoadError".into(), failure.unwrap_or(Json::Null)),
            (
                "URL".into(),
                object([
                    ("requestedUrl", text(&url)),
                    ("mainDocumentUrl", text(&self.main_document_url)),
                    ("finalDisplayedUrl", text(&self.final_displayed_url)),
                ]),
            ),
        ]);
        if is_failed {
            artifacts.push(("DevtoolsLogError".into(), log));
        } else {
            artifacts.extend(gatherers::collect(self, &names, &mut heard, &log)?);
            artifacts.push(("DevtoolsLog".into(), log));
        }

        let benchmark = artifacts.iter().find(|(name, _)| name == "BenchmarkIndex");
        let benchmark = benchmark.and_then(|(_, index)| index.as_f64());
        if self.is_slow(benchmark.unwrap_or(0.0)) {
            let id = "core/gather/driver/environment.js | warningSlowHostCpu";
            self.warnings.push(self.texts.message(id, Vec::new()));
        }
        let mut warnings: Vec<Json> = Vec::new();
        for warning in self.warnings.drain(..) {
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
        self.timing.add("lh:runner:gather", start);
        artifacts.extend([
            ("LighthouseRunWarnings".into(), Json::Array(warnings)),
            (
                "Timing".into(),
                Json::Array(std::mem::take(&mut self.timing.entries)),
            ),
        ]);
        Ok(Json::Object(artifacts))
    }

    /// Nothing of the page before stays, and rush learns what the machine can do.
    fn go_blank(&mut self, url: &str) -> Result<(), Error> {
        self.driver.navigated = false;
        self.driver
            .call("Page.navigate", object([("url", text(url))]))?;
        let until = Instant::now() + super::driver::COMMAND;
        while !self.driver.navigated {
            self.driver.check()?;
            if !self.driver.pump(until)? {
                return Err(cdp::Error::Timeout("Page.navigate".into()).into());
            }
        }
        Ok(())
    }

    /// `getBaseArtifacts`.
    fn base_artifacts(&mut self) -> Result<Vec<(String, Json)>, Error> {
        let program = self.driver.programs.program("benchmark").to_string();
        let index = self.timed(
            "lh:gather:getBenchmarkIndex",
            "Benchmarking machine",
            |page| page.driver.evaluate(&program),
        )?;
        let version = self.driver.call("Browser.getVersion", none())?;
        let agent = version.get_str("userAgent").unwrap_or_default();
        let is_mobile = agent.contains("Android") || agent.contains("Mobile");
        let form = if is_mobile { "mobile" } else { "desktop" };
        let program = self.driver.programs.program("pixelRatio").to_string();
        let ratio = self.timed(
            "lh:gather:getDevicePixelRatio",
            "Host device pixel ratio",
            |page| page.driver.evaluate(&program),
        )?;
        let time = date::iso(date::now());
        let mode = object([("gatherMode", text("navigation"))]);
        let artifacts = [
            ("fetchTime", text(&time)),
            ("BenchmarkIndex", Some(index)),
            ("HostDPR", Some(ratio)),
            ("HostUserAgent", text(agent)),
            ("HostFormFactor", text(form)),
            ("HostProduct", version.get("product").cloned()),
            ("GatherContext", Some(mode)),
        ];
        Ok(artifacts
            .into_iter()
            .filter_map(|(name, value)| Some((name.to_string(), value?)))
            .collect())
    }

    /// `getSlowHostCpuWarning`.
    fn is_slow(&self, index: f64) -> bool {
        let throttling = self.settings.get("throttling");
        let slowdown = throttling.and_then(|t| t.get_f64("cpuSlowdownMultiplier"));
        self.settings.get_str("channel") == Some("cli")
            && ["simulate", "devtools"].contains(
                &self
                    .settings
                    .get_str("throttlingMethod")
                    .unwrap_or_default(),
            )
            && slowdown == Some(4.0)
            && index <= 1000.0
    }

    /// `prepareTargetForNavigationMode`.
    fn prepare(&mut self, url: &str) -> Result<(), Error> {
        self.driver.call("Network.enable", none())?;
        self.emulate()?;
        self.driver.call("Page.enable", none())?;
        let mut scripts = vec![self.driver.programs.on_new_document("natives").to_string()];
        let throttling = self.settings.get("throttling");
        if self.settings.get_str("throttlingMethod") == Some("simulate") {
            let slowdown = throttling.and_then(|t| t.get_f64("cpuSlowdownMultiplier"));
            let slowdown = slowdown.map_or("undefined".into(), js::number);
            let idle = self.driver.programs.on_new_document("idle");
            scripts.push(idle.replace("<CPU>", &slowdown));
        }
        for script in &scripts {
            let source = object([("source", text(script))]);
            self.driver
                .call("Page.addScriptToEvaluateOnNewDocument", source)?;
        }
        let program = self.driver.programs.program("segmenter").to_string();
        self.driver.evaluate(&program)?;
        if !self.is_on("disableStorageReset") {
            self.clear_storage(url)?;
        }
        self.timed(
            "lh:gather:prepareThrottlingAndNetwork",
            "Preparing network conditions",
            Self::prepare_network,
        )
    }

    /// `emulation.emulate`.
    pub fn emulate(&mut self) -> Result<(), Error> {
        if let Some(agent) = self.settings.get_str("emulatedUserAgent") {
            let version = self.driver.call("Browser.getVersion", none())?;
            let product = version.get_str("product").unwrap_or_default();
            let major = product
                .split('/')
                .skip(1)
                .map(|rest| {
                    &rest[..rest
                        .find(|c: char| !c.is_ascii_digit())
                        .unwrap_or(rest.len())]
                })
                .find(|digits| !digits.is_empty())
                .unwrap_or("0");
            let form = self.settings.get_str("formFactor");
            let agent = object([
                ("userAgent", Some(Json::Str(with_version(agent, major)))),
                ("userAgentMetadata", Some(metadata(major, form))),
            ]);
            self.driver.call("Network.setUserAgentOverride", agent)?;
        }
        let screen = self.settings.get("screenEmulation");
        let part = |name: &str| screen.and_then(|screen| screen.get(name)).cloned();
        if part("disabled") != Some(Json::Bool(true)) {
            let metrics = object(
                ["width", "height", "deviceScaleFactor", "mobile"].map(|name| (name, part(name))),
            );
            self.driver
                .call("Emulation.setDeviceMetricsOverride", metrics)?;
            let touch = object([("enabled", part("mobile"))]);
            self.driver
                .call("Emulation.setTouchEmulationEnabled", touch)?;
        }
        Ok(())
    }

    /// `resetStorageForUrl`.
    fn clear_storage(&mut self, url: &str) -> Result<(), Error> {
        let warning = |name: &str| format!("core/gather/driver/storage.js | {name}");
        let origin = Url::parse(url).map_or("null".into(), |url| url.origin());
        if origin != "null" {
            let types = self.settings.get("clearStorageTypes");
            let types = types.and_then(Json::as_array).unwrap_or_default();
            let types: Vec<&str> = types.iter().filter_map(Json::as_str).collect();
            let data = object([
                ("origin", Some(Json::Str(origin))),
                ("storageTypes", Some(Json::Str(types.join(",")))),
            ]);
            let cleared = self.timed(
                "lh:storage:clearDataForOrigin",
                "Cleaning origin data",
                |page| {
                    let limit = Duration::from_secs(5);
                    page.driver
                        .call_within("Storage.clearDataForOrigin", data, limit)
                },
            );
            self.warn_if_late(cleared, &warning("warningOriginDataTimeout"))?;
        }
        let cleared = self.timed(
            "lh:storage:clearBrowserCaches",
            "Cleaning browser cache",
            |page| {
                page.driver.call("Network.clearBrowserCache", none())?;
                // This also empties the cache in the memory.
                for off in [true, false] {
                    let off = object([("cacheDisabled", Some(Json::Bool(off)))]);
                    page.driver.call("Network.setCacheDisabled", off)?;
                }
                Ok(Json::Null)
            },
        );
        self.warn_if_late(cleared, &warning("warningCacheTimeout"))?;

        let usage = self
            .driver
            .call("Storage.getUsageAndQuota", object([("origin", text(url))]))?;
        let usage = usage.get("usageBreakdown").and_then(Json::as_array);
        let locations: Vec<&str> = usage
            .unwrap_or_default()
            .iter()
            .filter(|usage| usage.get_f64("usage").is_some_and(|n| n != 0.0))
            .filter_map(|usage| match usage.get_str("storageType")? {
                "local_storage" => Some("Local Storage"),
                "indexeddb" => Some("IndexedDB"),
                "websql" => Some("Web SQL"),
                _ => None,
            })
            .collect();
        if !locations.is_empty() {
            let values = vec![
                ("locations".into(), Json::Str(locations.join(", "))),
                ("locationCount".into(), Json::Int(locations.len() as i64)),
            ];
            self.warnings
                .push(self.texts.message(&warning("warningData"), values));
        }
        Ok(())
    }

    fn warn_if_late(&mut self, result: Result<Json, Error>, warning: &str) -> Result<(), Error> {
        match result {
            Err(error) if error.is("PROTOCOL_TIMEOUT") => {
                self.warnings.push(self.texts.message(warning, Vec::new()));
                Ok(())
            }
            result => result.map(|_| ()),
        }
    }

    /// `prepareThrottlingAndNetwork`.
    fn prepare_network(&mut self) -> Result<(), Error> {
        let throttling = self.settings.get("throttling").unwrap_or(&Json::Null);
        let number = |name: &str| throttling.get_f64(name).unwrap_or(0.0);
        if self.settings.get_str("throttlingMethod") == Some("devtools") {
            // Bytes in a second.
            let speed = |name: &str| (number(name) * 1024.0 / 8.0).floor();
            let network = conditions(
                number("requestLatencyMs"),
                speed("downloadThroughputKbps"),
                speed("uploadThroughputKbps"),
            );
            self.driver
                .call("Network.emulateNetworkConditions", network)?;
            let cpu = object([("rate", throttling.get("cpuSlowdownMultiplier").cloned())]);
            self.driver.call("Emulation.setCPUThrottlingRate", cpu)?;
        } else {
            let normal = conditions(0.0, 0.0, 0.0);
            let result = self.driver.call("Network.emulateNetworkConditions", normal);
            unless_fatal(result)?;
        }
        let blocked = self.settings.get("blockedUrlPatterns");
        let blocked = blocked.and_then(Json::as_array).unwrap_or_default();
        let blocked = object([("urls", Some(Json::Array(blocked.to_vec())))]);
        self.driver.call("Network.setBlockedURLs", blocked)?;
        if let Some(headers) = self
            .settings
            .get("extraHeaders")
            .filter(|h| **h != Json::Null)
        {
            let headers = object([("headers", Some(headers.clone()))]);
            self.driver.call("Network.setExtraHTTPHeaders", headers)?;
        }
        Ok(())
    }

    /// `clearThrottling`.
    fn stop_throttling(&mut self) -> Result<(), Error> {
        let network = conditions(0.0, 0.0, 0.0);
        let result = self
            .driver
            .call("Network.emulateNetworkConditions", network);
        unless_fatal(result)?;
        let cpu = object([("rate", Some(Json::Int(1)))]);
        unless_fatal(self.driver.call("Emulation.setCPUThrottlingRate", cpu))
    }

    /// `gotoURL`: go to the page and wait until it is loaded.
    fn go(&mut self, url: &str) -> Result<Urls, Error> {
        self.driver.call("Page.enable", none())?;
        let events = object([("enabled", Some(Json::Bool(true)))]);
        self.driver.call("Page.setLifecycleEventsEnabled", events)?;
        let limits = Limits::of(self.settings);
        let sent = self
            .driver
            .send("Page.navigate", object([("url", text(url))]));
        let too_slow = self.wait(limits);
        self.driver.load = None;
        self.driver.deadline = None;
        let too_slow = too_slow?;

        let main_document = match self.driver.navigations.last() {
            Some(url) if !url.is_empty() => url.clone(),
            _ => url.to_string(),
        };
        if let (Some(recorder), Some(first)) =
            (&self.driver.recorder, self.driver.navigations.first())
        {
            let first = recorder.first_url(first);
            if !equal_without_fragments(url, first) {
                let note =
                    format!("Provided URL ({url}) did not match initial navigation URL ({first})");
                self.say("Navigation:error", &note);
            }
        }
        let limit = self.settings.get_f64("maxWaitForLoad").unwrap_or(45_000.0);
        let limit = Duration::from_secs_f64((limit / 1000.0).clamp(1.0, 2_147_483.0));
        self.driver.answer(sent, "Page.navigate", limit)?;

        let mut warnings = Vec::new();
        let mut warn = |name: &str, values| {
            let id = format!("core/gather/driver/navigation.js | {name}");
            warnings.push(self.texts.message(&id, values));
        };
        if too_slow {
            warn("warningTimeout", Vec::new());
        }
        if !equal_without_fragments(url, &main_document) {
            let values = vec![
                ("requested".into(), Json::Str(url.into())),
                ("final".into(), Json::Str(main_document.clone())),
            ];
            warn("warningRedirected", values);
        }
        Ok(Urls {
            main_document,
            warnings,
        })
    }

    /// `waitForFullyLoaded`. True: the page took too long, but it answers.
    fn wait(&mut self, limits: Limits) -> Result<bool, Error> {
        let cpu = limits.cpu;
        let empty = Recorder::default();
        let recorder = self.driver.recorder.as_ref().unwrap_or(&empty);
        let load = Load::new(limits, recorder, Instant::now());
        let deadline = load.deadline();
        self.driver.load = Some(load);
        loop {
            self.driver.check()?;
            let Some(load) = &mut self.driver.load else {
                break;
            };
            match load.step(Instant::now()) {
                Step::Wait(until) => {
                    self.driver.pump(until)?;
                }
                Step::NoPaint => return Err(Error::known("NO_FCP")),
                Step::TooSlow => return self.too_slow(),
                Step::Quiet => break,
            }
        }
        if cpu.is_zero() {
            return Ok(false);
        }
        // The page is asked in a context of its own, as official Lighthouse does it.
        self.driver.deadline = Some(deadline);
        let context = std::mem::take(&mut self.driver.context);
        let idle = self.wait_for_cpu(cpu, deadline);
        self.driver.deadline = None;
        self.driver.context = context;
        match idle {
            Err(Error::Chrome(error)) => Err(Error::Chrome(error)),
            Err(error) if error.is("TARGET_CRASHED") => Err(error),
            _ if Instant::now() >= deadline => self.too_slow(),
            result => result.map(|()| false),
        }
    }

    fn wait_for_cpu(&mut self, quiet: Duration, deadline: Instant) -> Result<(), Error> {
        let program = self.driver.programs.program("longTask").to_string();
        let quiet = quiet.as_secs_f64() * 1000.0;
        while Instant::now() < deadline {
            let idle = self.driver.evaluate(&program)?.as_f64().unwrap_or(0.0);
            if idle >= quiet {
                return Ok(());
            }
            let next = Instant::now() + Duration::from_secs_f64((quiet - idle).max(0.0) / 1000.0);
            let next = next.min(deadline);
            while Instant::now() < next {
                self.driver.pump(next)?;
                self.driver.check()?;
            }
        }
        Ok(())
    }

    fn too_slow(&mut self) -> Result<bool, Error> {
        self.driver.deadline = None;
        let note = "Timed out waiting for page load. Checking if page is hung...";
        self.say("waitFor:warn", note);
        self.driver.check_hung()?;
        Ok(true)
    }

    /// The artifact that stands for a `LighthouseError`.
    pub fn known(
        &self,
        code: &str,
        properties: Vec<(String, Json)>,
        message: Option<Json>,
    ) -> Json {
        let message = message.unwrap_or_else(|| self.texts.error(code, properties.clone()));
        object([
            ("sentinel", text("__LighthouseErrorSentinel")),
            ("code", text(code)),
            ("stack", Some(Json::Str(format!("LighthouseError: {code}")))),
            ("properties", Some(Json::Object(properties))),
            ("friendlyMessage", Some(message)),
        ])
    }

    /// `getPageLoadError`.
    fn page_error(&mut self, recorder: &Recorder, navigation: Option<Json>) -> Option<Json> {
        let Some((main, last)) = recorder.document(&self.main_document_url) else {
            return navigation;
        };
        let message = |name: &str| format!("core/lib/navigation-error.js | {name}");
        let xhtml = "application/xhtml+xml";
        if last.mime_type == xhtml {
            self.warnings
                .push(self.texts.message(&message("warningXhtml"), Vec::new()));
        }
        let network = if main.failed {
            let is_dns = matches!(
                main.error.as_str(),
                "net::ERR_NAME_NOT_RESOLVED" | "net::ERR_NAME_RESOLUTION_FAILED"
            ) || main.error.starts_with("net::ERR_DNS_");
            Some(match is_dns {
                true => self.known("DNS_FAILURE", Vec::new(), None),
                false => {
                    let details = ("errorDetails".into(), Json::Str(main.error.clone()));
                    self.known("FAILED_DOCUMENT_REQUEST", vec![details], None)
                }
            })
        } else if main.status >= 400 && self.is_on("ignoreStatusCode") {
            let status = vec![("errorCode".into(), Json::Int(main.status))];
            self.warnings
                .push(self.texts.message(&message("warningStatusCode"), status));
            None
        } else if main.status >= 400 {
            let code = "ERRORED_DOCUMENT_REQUEST";
            let status = vec![("statusCode".into(), Json::Str(main.status.to_string()))];
            let blocked = is_blocked(main.status, &main.headers).then(|| {
                let mut values = vec![("errorCode".into(), Json::Str(code.into()))];
                values.extend(status.clone());
                let id = "core/lib/lh-error.js | pageLoadFailedBotProtection";
                self.texts.message(id, values)
            });
            Some(self.known(code, status, blocked))
        } else {
            None
        };
        let is_interstitial = main.failed
            && recorder
                .requests()
                .any(|request| request.document_url.starts_with("chrome-error://"));
        if is_interstitial {
            return Some(match main.error.starts_with("net::ERR_CERT") {
                true => {
                    let messages = ("securityMessages".into(), Json::Str(main.error.clone()));
                    self.known("INSECURE_DOCUMENT_REQUEST", vec![messages], None)
                }
                false => self.known("CHROME_INTERSTITIAL_ERROR", Vec::new(), None),
            });
        }
        let is_html = ["", "text/html", xhtml].contains(&last.mime_type.as_str());
        let not_html = (!is_html && last.status != -1).then(|| {
            let kind = ("mimeType".into(), Json::Str(last.mime_type.clone()));
            self.known("NOT_HTML", vec![kind], None)
        });
        network.or(not_html).or(navigation)
    }
}

/// An error that official Lighthouse ignores, but not when Chrome is gone.
pub(super) fn unless_fatal(result: Result<Json, Error>) -> Result<(), Error> {
    match result {
        Err(error @ Error::Chrome(_)) => Err(error),
        _ => Ok(()),
    }
}

fn conditions(latency: f64, download: f64, upload: f64) -> Json {
    object([
        ("offline", Some(Json::Bool(false))),
        ("latency", Some(Json::Float(latency))),
        ("downloadThroughput", Some(Json::Float(download))),
        ("uploadThroughput", Some(Json::Float(upload))),
    ])
}

/// The user agent with the version of this Chrome: `replace(/(Chrome\/)[\d.]+/, …)`.
fn with_version(agent: &str, major: &str) -> String {
    let is_version = |c: char| c.is_ascii_digit() || c == '.';
    let places = agent
        .match_indices("Chrome/")
        .map(|(at, name)| at + name.len());
    for at in places {
        let rest = agent[at..].trim_start_matches(is_version);
        if rest.len() < agent.len() - at {
            return format!("{}{major}.0.0.0{rest}", &agent[..at]);
        }
    }
    agent.into()
}

/// `parseUseragentIntoMetadata`.
fn metadata(major: &str, form: Option<&str>) -> Json {
    let is_mobile = form == Some("mobile");
    let brand = |name: &str| object([("brand", text(name)), ("version", text(major))]);
    let [platform, version, architecture, model] = match is_mobile {
        true => ["Android", "11.0", "", "moto g power (2022)"],
        false => ["macOS", "10.15.7", "x86", ""],
    };
    object([
        (
            "brands",
            Some(Json::Array(["Chromium", "Google Chrome"].map(brand).into())),
        ),
        ("fullVersion", Some(Json::Str(format!("{major}.0.0.0")))),
        ("platform", text(platform)),
        ("platformVersion", text(version)),
        ("architecture", text(architecture)),
        ("model", text(model)),
        ("mobile", Some(Json::Bool(is_mobile))),
    ])
}

/// `isBlockedByWafOrRateLimit`.
fn is_blocked(status: i64, headers: &[(String, String)]) -> bool {
    if status != 403 {
        return status == 429;
    }
    let has = |name: &str, part: &str| {
        let mut headers = headers.iter();
        headers.any(|(n, v)| n.to_lowercase() == name && v.to_lowercase().contains(part))
    };
    has("cf-mitigated", "challenge")
        || (has("server", "cloudflare") && has("cf-ray", ""))
        || has("server", "akamaighost")
        || ["imperva", "incapsula"].iter().any(|cdn| has("x-cdn", cdn))
        || has("x-cache", "error from cloudfront")
        || [
            "akamai-grn",
            "x-amzn-waf-action",
            "x-amzn-errortype",
            "x-datadome",
            "x-dd-b",
            "x-iinfo",
        ]
        .iter()
        .any(|name| has(name, ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_agent_gets_the_version_of_this_chrome() {
        for (given, wanted) in [
            ("A Chrome/136.0.0.0 B", "A Chrome/159.0.0.0 B"),
            ("Chrome/ Chrome/1.2x", "Chrome/ Chrome/159.0.0.0x"),
            ("HeadlessChrome/12", "HeadlessChrome/159.0.0.0"),
            ("another", "another"),
        ] {
            assert_eq!(with_version(given, "159"), wanted);
        }
    }

    #[test]
    fn a_firewall_is_known_by_its_headers() {
        let is = |status, headers: &[(&str, &str)]| {
            let headers = headers.iter();
            let headers: Vec<_> = headers
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect();
            is_blocked(status, &headers)
        };
        assert!(is(429, &[]));
        assert!(!is(403, &[]));
        assert!(!is(404, &[("CF-Mitigated", "challenge")]));
        assert!(is(403, &[("CF-Mitigated", "Challenge")]));
        assert!(is(403, &[("Server", "Cloudflare"), ("CF-Ray", "1")]));
        assert!(!is(403, &[("Server", "Cloudflare")]));
        assert!(is(403, &[("X-CDN", "Incapsula")]));
        assert!(is(403, &[("X-DataDome", "")]));
    }
}

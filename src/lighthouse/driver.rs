//! A tab of Chrome (027 section 7.5): commands, events, frames, workers and JavaScript in the
//! page. There is one loop: while it waits for an answer, it also takes care of the events.
//!
//! Ported from Lighthouse 13.9.1 (`core/gather/session.js`, `core/gather/driver.js`,
//! `core/gather/driver/target-manager.js`, `network-monitor.js`, `execution-context.js` and
//! `prepare.js`), Apache-2.0, Copyright 2016-2021 Google LLC; rewritten in Rust for rush.

use super::cdp::{self, Cdp};
use super::data::{self, Data};
use super::network::Recorder;
use super::report::object;
use super::wait::Load;
use crate::ipc::Json;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// `DEFAULT_PROTOCOL_TIMEOUT`, and that of JavaScript in the page.
pub(super) const COMMAND: Duration = Duration::from_secs(30);
const SCRIPT: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub(super) enum Error {
    /// No more can be done with this Chrome.
    Chrome(cdp::Error),
    /// A `LighthouseError`: its code and properties.
    Known(&'static str, Vec<(String, Json)>),
    /// Any other: the message and the stack of JavaScript.
    Other(String, Option<String>),
}

impl Error {
    pub fn known(code: &'static str) -> Error {
        Error::Known(code, Vec::new())
    }

    pub fn other(message: impl Into<String>) -> Error {
        Error::Other(message.into(), None)
    }

    pub fn is(&self, code: &str) -> bool {
        matches!(self, Error::Known(known, _) if *known == code)
    }
}

impl From<cdp::Error> for Error {
    fn from(error: cdp::Error) -> Error {
        match error {
            cdp::Error::Timeout(method) => Error::Known(
                "PROTOCOL_TIMEOUT",
                vec![("protocolMethod".into(), Json::Str(method))],
            ),
            cdp::Error::Failed(message) => Error::other(message),
            error => Error::Chrome(error),
        }
    }
}

/// The JavaScript of official Lighthouse. `scripts/lighthouse-page-js.mjs` recorded it.
pub(super) struct Programs {
    data: Json,
    /// What comes before the number of the context, before the program, and after it.
    wrapper: [String; 3],
}

impl Programs {
    pub fn load() -> Result<Programs, String> {
        let data = Json::parse(&data::text(Data::Page)?)?;
        let wrapper = data.get_str("wrapper").unwrap_or_default();
        let parts = wrapper
            .split_once("<ID>")
            .and_then(|(start, rest)| Some((start, rest.split_once("<EXPRESSION>")?)));
        let (start, (middle, end)) = parts.ok_or("the JavaScript of the pages has no wrapper")?;
        let wrapper = [start, middle, end].map(str::to_string);
        Ok(Programs { data, wrapper })
    }

    fn get(&self, part: &str, name: &str) -> &str {
        let text = self.data.get(part).and_then(|part| part.get_str(name));
        debug_assert!(text.is_some(), "{name}");
        text.unwrap_or_default()
    }

    /// A program that runs when it is asked for.
    pub fn program(&self, name: &str) -> &str {
        self.get("programs", name)
    }

    /// A program that runs before those of each new document.
    pub fn on_new_document(&self, name: &str) -> &str {
        self.get("onNewDocument", name)
    }
}

/// An `ExecutionContext`: JavaScript apart from that of the page.
#[derive(Default)]
pub(super) struct Context {
    id: Option<i64>,
    /// How many there were; it is a part of the ids of the elements.
    created: u32,
}

pub(super) struct Driver<'a> {
    cdp: &'a mut Cdp,
    pub programs: Programs,
    session: String,
    /// The type of the target of each session that counts.
    targets: HashMap<String, String>,
    /// All targets so far. Official Lighthouse does not listen to one that comes again.
    seen: HashSet<String>,
    answers: HashMap<i64, Json>,
    /// Answers that somebody waits for.
    wanted: Vec<i64>,
    main_frame: String,
    /// The URL of the main frame, with its fragment.
    pub url: String,
    is_crashed: bool,
    /// Tell of the first navigation from now on.
    pub navigated: bool,
    /// From the page that is tested: its requests, and the URLs of its main frame.
    pub recorder: Option<Recorder>,
    pub navigations: Vec<String>,
    /// The log, while it is recorded.
    pub log: Option<Vec<Json>>,
    pub load: Option<Load>,
    /// No answer comes later than this.
    pub deadline: Option<Instant>,
    pub context: Context,
    /// The events of the tab that somebody listens for, and those that came.
    watched: Vec<&'static str>,
    heard: Vec<Json>,
    /// Stacks go on through timers and promises.
    is_following_async: bool,
    /// What the user should know: a title and a text.
    pub notes: Vec<(&'static str, String)>,
}

pub(super) fn text(value: &str) -> Option<Json> {
    Some(Json::Str(value.into()))
}

pub(super) fn none() -> Json {
    Json::Object(Vec::new())
}

impl<'a> Driver<'a> {
    /// Open a tab and take part in all that happens there.
    pub fn connect(cdp: &'a mut Cdp, programs: Programs) -> Result<Driver<'a>, Error> {
        let url = "about:blank";
        let made = cdp.call("Target.createTarget", object([("url", text(url))]), COMMAND)?;
        let target = made.get("targetId").cloned();
        let id = made.get_str("targetId").unwrap_or_default().to_string();
        let attached = cdp.call(
            "Target.attachToTarget",
            object([("targetId", target), ("flatten", Some(Json::Bool(true)))]),
            COMMAND,
        )?;
        let session = attached
            .get_str("sessionId")
            .ok_or_else(|| Error::other("Chrome gave no session for the tab"))?
            .to_string();
        let mut driver = Driver {
            cdp,
            programs,
            targets: HashMap::from([(session.clone(), "page".to_string())]),
            session,
            seen: HashSet::from([id]),
            answers: HashMap::new(),
            wanted: Vec::new(),
            main_frame: String::new(),
            url: url.into(),
            is_crashed: false,
            navigated: false,
            recorder: None,
            navigations: Vec::new(),
            log: None,
            load: None,
            deadline: None,
            context: Context::default(),
            watched: Vec::new(),
            heard: Vec::new(),
            is_following_async: false,
            notes: Vec::new(),
        };
        for method in ["Page.enable", "Runtime.enable", "Network.enable"] {
            driver.call(method, none())?;
        }
        driver.call("Target.setAutoAttach", attach())?;
        driver.frame()?;
        Ok(driver)
    }

    /// Send a command to the tab; its answer is for `answer`.
    pub fn send(&mut self, method: &str, params: Json) -> i64 {
        let id = self.cdp.send(Some(&self.session), method, params);
        self.wanted.push(id);
        id
    }

    /// Send a command whose answer does not count.
    pub fn tell(&mut self, method: &str, params: Json) {
        self.cdp.send(Some(&self.session), method, params);
    }

    pub fn call(&mut self, method: &str, params: Json) -> Result<Json, Error> {
        self.call_within(method, params, COMMAND)
    }

    pub fn call_within(
        &mut self,
        method: &str,
        params: Json,
        limit: Duration,
    ) -> Result<Json, Error> {
        let id = self.send(method, params);
        self.answer(id, method, limit)
    }

    /// Wait for the answer to a command that `send` sent.
    pub fn answer(&mut self, id: i64, method: &str, limit: Duration) -> Result<Json, Error> {
        let until = Instant::now() + limit;
        let until = self.deadline.map_or(until, |deadline| deadline.min(until));
        let result = loop {
            if let Some(answer) = self.answers.remove(&id) {
                break Cdp::answer(answer, method);
            }
            if self.is_crashed {
                self.wanted.retain(|other| *other != id);
                return Err(Error::known("TARGET_CRASHED"));
            }
            // A page can send events without an end.
            if !self.pump(until)? || (Instant::now() >= until && !self.answers.contains_key(&id)) {
                break Err(cdp::Error::Timeout(method.into()));
            }
        };
        self.wanted.retain(|other| *other != id);
        result.map_err(|error| match error {
            // Both Puppeteer and Lighthouse name the method.
            cdp::Error::Failed(message) => {
                Error::other(format!("Protocol error ({method}): {message}"))
            }
            error => error.into(),
        })
    }

    /// Take one message; false when the time is up.
    pub fn pump(&mut self, until: Instant) -> Result<bool, Error> {
        let Some(message) = self.cdp.receive(until)? else {
            return Ok(false);
        };
        match message.get_i64("id") {
            Some(id) if self.wanted.contains(&id) => {
                self.answers.insert(id, message);
            }
            Some(_) => {}
            None => self.event(message),
        }
        Ok(true)
    }

    /// Keep the events of the tab with these names from now on.
    pub fn watch(&mut self, methods: &[&'static str]) {
        self.watched.extend(methods);
    }

    /// Those that came, in their order; they are not kept any more.
    pub fn unwatch(&mut self, methods: &[&str]) -> Vec<Json> {
        self.watched.retain(|method| !methods.contains(method));
        let is_one = |event: &mut Json| methods.contains(&event.get_str("method").unwrap_or(""));
        self.heard.extract_if(.., is_one).collect()
    }

    /// Drop those that came so far.
    pub fn forget(&mut self, method: &str) {
        self.heard
            .retain(|event| event.get_str("method") != Some(method));
    }

    /// The first event with this name that is watched, also one that came before.
    pub fn wait_for_event(&mut self, method: &str) -> Result<Json, Error> {
        let until = Instant::now() + COMMAND;
        loop {
            let found = self
                .heard
                .iter()
                .find(|e| e.get_str("method") == Some(method));
            if let Some(event) = found {
                return Ok(event.clone());
            }
            self.check()?;
            if !self.pump(until)? || Instant::now() >= until {
                return Err(cdp::Error::Timeout(method.into()).into());
            }
        }
    }

    /// Take the events for this long.
    pub fn pause(&mut self, time: Duration) -> Result<(), Error> {
        let until = Instant::now() + time;
        while Instant::now() < until {
            self.check()?;
            self.pump(until)?;
        }
        Ok(())
    }

    /// `enableAsyncStacks`.
    pub fn follow_async(&mut self) -> Result<(), Error> {
        self.is_following_async = true;
        for (method, params) in async_stacks() {
            self.call(method, params)?;
        }
        Ok(())
    }

    /// Turn `Debugger` off again.
    pub fn stop_following(&mut self) -> Result<(), Error> {
        if !std::mem::take(&mut self.is_following_async) {
            return Ok(());
        }
        match self.call("Debugger.disable", none()) {
            Err(error @ Error::Chrome(_)) => Err(error),
            _ => Ok(()),
        }
    }

    /// Like the crash promise of official Lighthouse.
    pub fn check(&self) -> Result<(), Error> {
        match self.is_crashed {
            true => Err(Error::known("TARGET_CRASHED")),
            false => Ok(()),
        }
    }

    fn event(&mut self, event: Json) {
        let now = Instant::now();
        let session = event.get_str("sessionId").unwrap_or_default().to_string();
        let Some(kind) = self.targets.get(&session).cloned() else {
            return;
        };
        let null = Json::Null;
        let method = event.get_str("method").unwrap_or_default();
        let params = event.get("params").unwrap_or(&null);
        let is_page = session == self.session;
        if is_page && self.watched.contains(&method) {
            self.heard.push(event.clone());
        }
        match method {
            "Debugger.paused" if is_page && self.is_following_async => {
                self.tell("Debugger.resume", none());
            }
            "Target.attachedToTarget" => self.attached(params),
            "Page.frameNavigated" if is_page => {
                self.context.id = None;
                let frame = params.get("frame").unwrap_or(&null);
                if frame.get_str("parentId").is_none_or(str::is_empty) {
                    let url = frame.get_str("url").unwrap_or_default();
                    self.url = url.to_string() + frame.get_str("urlFragment").unwrap_or_default();
                    self.main_frame = frame.get_str("id").unwrap_or_default().into();
                    self.navigated = true;
                    if self.recorder.is_some() {
                        self.navigations.push(url.into());
                    }
                    self.tell("Target.setAutoAttach", attach());
                    // Chrome forgets to skip pauses with each navigation.
                    if self.is_following_async {
                        for (method, params) in async_stacks() {
                            self.tell(method, params);
                        }
                    }
                }
            }
            "Page.navigatedWithinDocument" if is_page => {
                if params.get_str("frameId") == Some(&self.main_frame) {
                    self.url = params.get_str("url").unwrap_or_default().into();
                }
            }
            "Page.javascriptDialogOpening" if is_page => {
                let kind = params.get_str("type").unwrap_or_default();
                let note = format!("{kind} dialog opened by the page automatically suppressed.");
                self.notes.push(("Driver:warn", note));
                let answer = object([
                    ("accept", Some(Json::Bool(true))),
                    ("promptText", text("Lighthouse prompt response")),
                ]);
                self.tell("Page.handleJavaScriptDialog", answer);
            }
            "Runtime.executionContextDestroyed" if is_page => {
                if params.get_i64("executionContextId") == self.context.id {
                    self.context.id = None;
                }
            }
            "Inspector.targetCrashed" if is_page => self.is_crashed = true,
            _ => {}
        }
        let changed = self
            .recorder
            .as_mut()
            .is_some_and(|recorder| recorder.record(&event));
        if let (Some(load), Some(recorder)) = (&mut self.load, &self.recorder) {
            load.event(if is_page { &event } else { &null }, changed, recorder, now);
        }
        if let Some(log) = &mut self.log {
            let domains = ["Page.", "Network.", "Target.", "Runtime."];
            // Official Lighthouse has no `Runtime` events of workers in its log.
            let is_of_worker = kind == "worker" && method.starts_with("Runtime.");
            if !is_of_worker && domains.iter().any(|domain| method.starts_with(domain)) {
                log.push(object([
                    ("method", text(method)),
                    ("params", event.get("params").cloned()),
                    ("targetType", text(&kind)),
                    ("sessionId", text(&session)),
                ]));
            }
        }
        if method == "Target.detachedFromTarget" {
            if let Some(session) = params.get_str("sessionId") {
                self.targets.remove(session);
            }
        }
    }

    /// A frame or a worker of the page waits until it may go on.
    fn attached(&mut self, params: &Json) {
        let Some(session) = params.get_str("sessionId") else {
            return;
        };
        let info = params.get("targetInfo").unwrap_or(&Json::Null);
        let kind = info.get_str("type").unwrap_or_default();
        let id = info.get_str("targetId").unwrap_or_default();
        if matches!(kind, "page" | "iframe" | "worker") && self.seen.insert(id.into()) {
            self.targets.insert(session.into(), kind.into());
            self.cdp.send(Some(session), "Network.enable", none());
            // Without it, Chrome tells no stack of what a worker throws.
            if kind == "worker" && self.watched.contains(&"Runtime.consoleAPICalled") {
                self.cdp.send(Some(session), "Runtime.enable", none());
            }
            self.cdp
                .send(Some(session), "Target.setAutoAttach", attach());
        }
        self.cdp
            .send(Some(session), "Runtime.runIfWaitingForDebugger", none());
    }

    /// The main frame, as Chrome has it now.
    pub fn frame(&mut self) -> Result<Json, Error> {
        let tree = self.call("Page.getFrameTree", none())?;
        let frame = tree.get("frameTree").and_then(|tree| tree.get("frame"));
        let id = frame.and_then(|frame| frame.get_str("id"));
        let id = id.ok_or_else(|| Error::other("Chrome gave no main frame"))?;
        self.main_frame = id.into();
        Ok(Json::Str(id.into()))
    }

    /// The context apart from the page.
    fn isolated(&mut self) -> Result<i64, Error> {
        if let Some(id) = self.context.id {
            return Ok(id);
        }
        let world = object([
            ("frameId", Some(self.frame()?)),
            ("worldName", text("lighthouse_isolated_context")),
        ]);
        let made = self.call("Page.createIsolatedWorld", world)?;
        let id = made
            .get_i64("executionContextId")
            .ok_or_else(|| Error::other("Chrome gave no context"))?;
        self.context.id = Some(id);
        self.context.created += 1;
        Ok(id)
    }

    /// The value of a program that runs apart from the JavaScript of the page.
    pub fn evaluate(&mut self, program: &str) -> Result<Json, Error> {
        let context = self.isolated()?;
        match self.run(program, Some(context)) {
            Err(Error::Other(message, _)) if message.contains("Cannot find context") => {
                self.context.id = None;
                let context = self.isolated()?;
                self.run(program, Some(context))
            }
            result => result,
        }
    }

    /// The value of a program that runs with that of the page.
    pub fn evaluate_in_page(&mut self, program: &str) -> Result<Json, Error> {
        self.run(program, None)
    }

    fn run(&mut self, program: &str, context: Option<i64>) -> Result<Json, Error> {
        let number = match context {
            Some(_) => self.context.created.to_string(),
            None => "undefined".into(),
        };
        let [start, middle, end] = &self.programs.wrapper;
        let expression = [start, number.as_str(), middle, program, end].concat();
        let on = Some(Json::Bool(true));
        let params = object([
            ("expression", Some(Json::Str(expression))),
            ("includeCommandLineAPI", on.clone()),
            ("awaitPromise", on.clone()),
            ("returnByValue", on),
            ("timeout", Some(Json::Int(SCRIPT.as_millis() as i64))),
            ("contextId", context.map(Json::Int)),
        ]);
        let answer = self.call_within("Runtime.evaluate", params, SCRIPT)?;
        if let Some(exception) = answer.get("exceptionDetails") {
            let thrown = exception.get("exception");
            let thrown = thrown.and_then(|thrown| thrown.get_str("description"));
            let why = thrown.or(exception.get_str("text")).unwrap_or_default();
            let start: String = program.split_whitespace().collect::<Vec<_>>().join(" ");
            let start: String = start.chars().take(100).collect();
            let place = |name: &str| exception.get_i64(name).unwrap_or(0) + 1;
            let place = match exception.get("stackTrace") {
                Some(_) => String::new(),
                None => format!(
                    "Parse error at: {}:{}\n",
                    place("lineNumber"),
                    place("columnNumber")
                ),
            };
            return Err(Error::other(format!(
                "Runtime.evaluate exception\nExpression: {start}\n---- (elided)\n{place}{why}"
            )));
        }
        let result = answer.get("result").ok_or_else(|| {
            Error::other("Runtime.evaluate response did not contain a \"result\" object")
        })?;
        let value = result.get("value").cloned().unwrap_or(Json::Null);
        if value.get_bool("__failedInBrowser") == Some(true) {
            let text = |name: &str| value.get_str(name).map(str::to_string);
            let message = text("message").unwrap_or_default();
            return Err(Error::Other(message, text("stack")));
        }
        Ok(value)
    }

    /// `throwIfPageHung`.
    pub fn check_hung(&mut self) -> Result<(), Error> {
        let ping = object([
            ("expression", text("\"ping\"")),
            ("returnByValue", Some(Json::Bool(true))),
        ]);
        match self.call_within("Runtime.evaluate", ping, Duration::from_secs(1)) {
            Ok(_) => Ok(()),
            Err(error @ Error::Chrome(_)) => Err(error),
            Err(error) if error.is("TARGET_CRASHED") => Err(error),
            Err(_) => {
                let note = "Page appears to be hung, killing JavaScript...";
                self.notes.push(("PageHung:warn", note.into()));
                let off = object([("value", Some(Json::Bool(true)))]);
                self.tell("Emulation.setScriptExecutionDisabled", off);
                self.tell("Runtime.terminateExecution", none());
                Err(Error::known("PAGE_HUNG"))
            }
        }
    }
}

fn async_stacks() -> [(&'static str, Json); 3] {
    let skip = object([("skip", Some(Json::Bool(true)))]);
    let depth = object([("maxDepth", Some(Json::Int(8)))]);
    [
        ("Debugger.enable", none()),
        ("Debugger.setSkipAllPauses", skip),
        ("Debugger.setAsyncCallStackDepth", depth),
    ]
}

/// Stop every new frame and worker until rush listens to it.
fn attach() -> Json {
    let on = Some(Json::Bool(true));
    object([
        ("autoAttach", on.clone()),
        ("flatten", on.clone()),
        ("waitForDebuggerOnStart", on),
    ])
}

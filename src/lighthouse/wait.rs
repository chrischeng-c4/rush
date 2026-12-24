//! When a page is loaded (027 section 7.5). Times come from the caller, so nothing waits here.
//!
//! Ported from Lighthouse 13.9.1 (`core/gather/driver/wait-for-condition.js` and
//! `navigation.js`), Apache-2.0, Copyright 2021 Google LLC; rewritten in Rust for rush.

use super::network::Recorder;
use crate::ipc::Json;
use std::time::{Duration, Instant};

/// Quiet for some time: since when, and for how long it must be.
pub(super) struct Quiet {
    limit: Duration,
    since: Option<Instant>,
}

impl Quiet {
    pub fn new(limit: Duration, is_idle: bool, now: Instant) -> Quiet {
        Quiet {
            limit,
            since: is_idle.then_some(now),
        }
    }

    pub fn set(&mut self, is_idle: bool, now: Instant) {
        self.since = match is_idle {
            true => self.since.or(Some(now)),
            false => None,
        };
    }

    /// When it was quiet for long enough, if it stays so.
    pub fn end(&self) -> Option<Instant> {
        Some(self.since? + self.limit)
    }
}

/// How long to wait for what.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Limits {
    after_fcp: Duration,
    after_load: Duration,
    network: Duration,
    /// Shorter than `network`: then a late important request still counts.
    critical: Duration,
    pub cpu: Duration,
    load: Duration,
    /// `None`: do not wait for a first paint.
    fcp: Option<Duration>,
}

impl Limits {
    /// `resolveWaitForFullyLoadedOptions`.
    pub fn of(settings: &Json) -> Limits {
        let ms = |name: &str, default: f64| {
            let ms = settings.get_f64(name).unwrap_or(default).max(0.0);
            // A timer of Node with a longer time ends at once; rush waits.
            Duration::from_secs_f64((ms / 1000.0).min(2_147_483.0))
        };
        let network = ms("networkQuietThresholdMs", 5000.0);
        let is_simulated = match settings.get_str("throttlingMethod") {
            Some(method) => method == "simulate",
            None => true,
        };
        // 5250 is the threshold of a run that throttles for real.
        let is_short = !is_simulated && network == Duration::from_millis(5250);
        let critical = if is_short {
            1000.0
        } else {
            network.as_secs_f64() * 1000.0
        };
        let after_fcp = ms("pauseAfterFcpMs", 0.0);
        Limits {
            after_fcp,
            after_load: ms("pauseAfterLoadMs", 0.0),
            network,
            critical: ms("criticalNetworkQuietThresholdMs", critical),
            cpu: ms("cpuQuietThresholdMs", 0.0),
            load: ms("maxWaitForLoad", 45_000.0),
            fcp: (!after_fcp.is_zero())
                .then(|| ms("maxWaitForFcp", 30_000.0))
                .filter(|limit| !limit.is_zero()),
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Step {
    /// Nothing happens before this time without an event.
    Wait(Instant),
    /// All but the CPU is quiet.
    Quiet,
    /// Nothing was painted in time.
    NoPaint,
    TooSlow,
}

/// A condition that holds from some time on: then it is not asked again.
#[derive(Clone, Copy)]
enum Until {
    /// It did not begin yet.
    Unknown,
    At(Instant),
    Done,
}

impl Until {
    fn at(time: Option<Instant>) -> Until {
        time.map_or(Until::Unknown, Until::At)
    }

    fn pass(&mut self, now: Instant) {
        if matches!(self, Until::At(time) if *time <= now) {
            *self = Until::Done;
        }
    }
}

/// `waitForFullyLoaded`, without the CPU.
pub(super) struct Load {
    limits: Limits,
    start: Instant,
    fcp: Until,
    load: Until,
    network: Until,
    critical: Until,
    /// From DOMContentLoaded on.
    network_quiet: Option<Quiet>,
    critical_quiet: Option<Quiet>,
}

impl Load {
    pub fn new(limits: Limits, recorder: &Recorder, now: Instant) -> Load {
        let is_late = limits.critical < limits.network;
        let quiet = |limit| Quiet::new(limit, recorder.is_critical_idle(), now);
        Load {
            start: now,
            fcp: match limits.fcp {
                Some(_) => Until::Unknown,
                None => Until::Done,
            },
            load: Until::Unknown,
            network: Until::Unknown,
            critical: Until::Unknown,
            network_quiet: None,
            critical_quiet: is_late.then(|| quiet(limits.critical)),
            limits,
        }
    }

    fn is_critical_late(&self) -> bool {
        self.limits.critical < self.limits.network
    }

    /// The end of the time that the page has.
    pub fn deadline(&self) -> Instant {
        self.start + self.limits.load
    }

    /// Take an event of the page; `recorder` already has it. `changed`: a request started or
    /// finished.
    pub fn event(&mut self, event: &Json, changed: bool, recorder: &Recorder, now: Instant) {
        self.pass(now);
        let name = event.get("params").and_then(|p| p.get_str("name"));
        match event.get_str("method").unwrap_or_default() {
            "Page.lifecycleEvent" if matches!(self.fcp, Until::Unknown) => {
                if name == Some("firstContentfulPaint") {
                    self.fcp = Until::At(now + self.limits.after_fcp);
                }
            }
            "Page.loadEventFired" if matches!(self.load, Until::Unknown) => {
                self.load = Until::At(now + self.limits.after_load);
            }
            "Page.domContentEventFired" if self.network_quiet.is_none() => {
                let quiet = |limit, is_idle| Some(Quiet::new(limit, is_idle, now));
                self.network_quiet = quiet(self.limits.network, recorder.is_almost_idle());
                if !self.is_critical_late() {
                    self.critical_quiet = quiet(self.limits.critical, recorder.is_critical_idle());
                }
            }
            _ => {}
        }
        if changed {
            if let Some(quiet) = &mut self.network_quiet {
                quiet.set(recorder.is_almost_idle(), now);
            }
            if let Some(quiet) = &mut self.critical_quiet {
                quiet.set(recorder.is_critical_idle(), now);
            }
        }
        let end = |quiet: &Option<Quiet>| Until::at(quiet.as_ref().and_then(Quiet::end));
        if !matches!(self.network, Until::Done) {
            self.network = end(&self.network_quiet);
        }
        // A late one is not done before the others are.
        if !matches!(self.critical, Until::Done) || self.is_critical_late() {
            self.critical = end(&self.critical_quiet);
        }
    }

    fn pass(&mut self, now: Instant) {
        self.fcp.pass(now);
        self.load.pass(now);
        self.network.pass(now);
        self.critical.pass(now);
    }

    pub fn step(&mut self, now: Instant) -> Step {
        self.pass(now);
        let all = [self.fcp, self.load, self.network, self.critical];
        if all.iter().all(|until| matches!(until, Until::Done)) {
            return Step::Quiet;
        }
        let deadline = self.deadline();
        let no_paint = match self.fcp {
            Until::Done => None,
            _ => self.limits.fcp.map(|limit| self.start + limit),
        };
        if no_paint.is_some_and(|limit| limit <= now && limit <= deadline) {
            return Step::NoPaint;
        }
        if deadline <= now {
            return Step::TooSlow;
        }
        let times = all.iter().filter_map(|until| match until {
            Until::At(time) => Some(*time),
            _ => None,
        });
        Step::Wait(
            times
                .chain(no_paint)
                .chain([deadline])
                .min()
                .unwrap_or(deadline),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(text: &str) -> Limits {
        Limits::of(&Json::parse(text).unwrap())
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// Quiet times of 1 second, 10 for the first paint and 20 for all.
    const FAST: &str = r#"{"pauseAfterFcpMs":1000,"pauseAfterLoadMs":1000,
        "networkQuietThresholdMs":1000,"cpuQuietThresholdMs":1000,"maxWaitForFcp":10000,
        "maxWaitForLoad":20000,"throttlingMethod":"simulate"}"#;

    struct Page {
        start: Instant,
        recorder: Recorder,
        load: Load,
    }

    impl Page {
        fn new(limits: &str) -> Page {
            let (start, recorder) = (Instant::now(), Recorder::default());
            Page {
                load: Load::new(settings(limits), &recorder, start),
                start,
                recorder,
            }
        }

        fn event(&mut self, at: u64, event: &str) -> &mut Page {
            let event = Json::parse(event).unwrap();
            let changed = self.recorder.record(&event);
            let now = self.start + ms(at);
            self.load.event(&event, changed, &self.recorder, now);
            self
        }

        fn paint(&mut self, at: u64) -> &mut Page {
            let name = "firstContentfulPaint";
            let event =
                format!(r#"{{"method":"Page.lifecycleEvent","params":{{"name":"{name}"}}}}"#);
            self.event(at, &event)
        }

        fn loaded(&mut self, at: u64) -> &mut Page {
            self.event(at, r#"{"method":"Page.domContentEventFired"}"#)
                .event(at, r#"{"method":"Page.loadEventFired"}"#)
        }

        fn request(&mut self, at: u64, id: u64, priority: &str) -> &mut Page {
            let event = format!(
                r#"{{"method":"Network.requestWillBeSent","targetType":"page","params":{{
                "requestId":"{id}","frameId":"F","loaderId":"L","type":"Script","timestamp":1,
                "wallTime":1,"documentURL":"http://a.test/","initiator":{{"type":"other"}},
                "request":{{"url":"http://a.test/{id}","method":"GET","headers":{{}},
                "initialPriority":"{priority}"}}}}}}"#
            );
            self.event(at, &event)
        }

        fn finished(&mut self, at: u64, id: u64) -> &mut Page {
            let event = format!(
                r#"{{"method":"Network.loadingFinished","targetType":"page","params":{{
                "requestId":"{id}","timestamp":2,"encodedDataLength":1}}}}"#
            );
            self.event(at, &event)
        }

        fn priority(&mut self, at: u64, id: u64, priority: &str) -> &mut Page {
            let event = format!(
                r#"{{"method":"Network.resourceChangedPriority","targetType":"page","params":{{
                "requestId":"{id}","newPriority":"{priority}","timestamp":2}}}}"#
            );
            self.event(at, &event)
        }

        /// The next step; a time to wait for is in milliseconds.
        fn step(&mut self, at: u64) -> Result<u128, Step> {
            match self.load.step(self.start + ms(at)) {
                Step::Wait(until) => Ok((until - self.start).as_millis()),
                step => Err(step),
            }
        }
    }

    #[test]
    fn a_page_is_loaded_when_all_was_quiet_for_long_enough() {
        let mut page = Page::new(FAST);
        assert_eq!(page.step(0), Ok(10_000));
        page.paint(100).loaded(300);
        assert_eq!(page.step(300), Ok(1100));
        assert_eq!(page.step(1100), Ok(1300));
        assert_eq!(page.step(1299), Ok(1300));
        assert_eq!(page.step(1300), Err(Step::Quiet));
    }

    #[test]
    fn requests_that_start_in_time_begin_the_wait_again() {
        let mut page = Page::new(FAST);
        page.paint(0).loaded(0);
        for id in 0..3 {
            page.request(500, id, "Low");
        }
        // Three at once are too many.
        assert_eq!(page.step(2000), Ok(20_000));
        page.finished(2500, 0);
        assert_eq!(page.step(2500), Ok(3500));
        assert_eq!(page.step(3500), Err(Step::Quiet));
    }

    #[test]
    fn a_request_can_become_important_and_unimportant() {
        let document = r#"{"method":"Network.requestWillBeSent","targetType":"page","params":{
            "requestId":"D","frameId":"F","loaderId":"L","type":"Document","timestamp":1,
            "wallTime":1,"documentURL":"http://a.test/","initiator":{"type":"other"},
            "request":{"url":"http://a.test/","method":"GET","headers":{},
            "initialPriority":"VeryHigh"}}}"#;
        let done = r#"{"method":"Network.loadingFinished","targetType":"page","params":{
            "requestId":"D","timestamp":2,"encodedDataLength":1}}"#;
        let mut page = Page::new(FAST);
        page.event(0, document).event(0, done).paint(0).loaded(0);
        page.request(500, 1, "Low").priority(600, 1, "High");
        assert_eq!(page.step(2000), Ok(20_000));
        page.priority(3000, 1, "Low");
        assert_eq!(page.step(3000), Ok(4000));
        assert_eq!(page.step(4000), Err(Step::Quiet));
    }

    #[test]
    fn a_quiet_network_is_not_asked_again() {
        let mut page = Page::new(FAST);
        page.loaded(0);
        for id in 0..3 {
            page.request(1500, id, "Low");
        }
        page.paint(2000);
        assert_eq!(page.step(3000), Err(Step::Quiet));
    }

    #[test]
    fn a_page_without_a_paint_fails_and_a_slow_one_does_not() {
        let mut page = Page::new(FAST);
        page.loaded(0);
        assert_eq!(page.step(9999), Ok(10_000));
        assert_eq!(page.step(10_000), Err(Step::NoPaint));

        let mut page = Page::new(FAST);
        page.paint(9000);
        assert_eq!(page.step(10_000), Ok(20_000));
        assert_eq!(page.step(20_000), Err(Step::TooSlow));

        // The time for all is over first.
        let mut page = Page::new(&FAST.replace("20000", "5000"));
        assert_eq!(page.step(5000), Err(Step::TooSlow));
    }

    #[test]
    fn a_page_whose_paint_does_not_matter_is_not_failed() {
        let limits = FAST.replace("\"pauseAfterFcpMs\":1000", "\"pauseAfterFcpMs\":0");
        let mut page = Page::new(&limits);
        page.loaded(0);
        assert_eq!(page.step(1000), Err(Step::Quiet));
    }

    #[test]
    fn important_requests_count_for_less_long_when_the_run_throttles_for_real() {
        let of = |method: &str, network: u64| {
            let limits = settings(&format!(
                r#"{{"throttlingMethod":"{method}","networkQuietThresholdMs":{network}}}"#
            ));
            (limits.network, limits.critical)
        };
        assert_eq!(of("devtools", 5250), (ms(5250), ms(1000)));
        assert_eq!(of("provided", 5250), (ms(5250), ms(1000)));
        assert_eq!(of("devtools", 5000), (ms(5000), ms(5000)));
        assert_eq!(of("simulate", 5250), (ms(5250), ms(5250)));
    }
}

//! Native `lighthouse` (issue #170): command line, config and presets. See
//! docs/issues/027-lighthouse-native.md.

use crate::ipc::Json;
use std::path::Path;

#[cfg(test)]
mod tests;

/// What a command line asks for.
#[derive(Debug)]
#[allow(dead_code)]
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
#[allow(dead_code)]
pub(crate) struct Run {
    pub urls: Vec<String>,
    pub chrome_flags: Vec<String>,
    pub settings: Json,
    /// Category id and number of its audits, in report order.
    pub categories: Vec<(String, usize)>,
    pub audits: usize,
}

#[allow(dead_code)]
pub(crate) fn plan(_args: &[String], _cwd: &Path) -> Plan {
    Plan::Refused(String::new())
}

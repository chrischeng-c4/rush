//! Network requests from a DevTools log, and the parties they went to (027 section 7.4).

use super::domains::{Entities, Suffixes};
use crate::ipc::Json;

/// `Runner.getEntityClassification`: the `entities` of a report, or null without a log.
pub(super) fn entities(_artifacts: &Json, _suffixes: &Suffixes, _known: &Entities) -> Json {
    Json::Null
}

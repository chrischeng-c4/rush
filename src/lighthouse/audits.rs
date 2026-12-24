//! The audits of the SEO category that need no axe-core (027 section 7.4).

use super::report::Texts;
use crate::ipc::Json;

/// `Runner._runAudit`: the result of one audit, with messages that are not localized yet.
pub(super) fn run(_id: &str, _artifacts: &Json, _texts: &Texts) -> Json {
    Json::Null
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighthouse::domains::{Entities, Suffixes};
    use crate::lighthouse::js::pretty;
    use crate::lighthouse::network;
    use crate::lighthouse::report::localize;
    use crate::lighthouse::tests::unit_cases;

    /// Audits and, as `entities`, `Runner.getEntityClassification`.
    #[test]
    fn results_are_those_of_official_lighthouse() {
        let texts = Texts::load("en-US").unwrap();
        let suffixes = Suffixes::load().unwrap();
        let entities = Entities::load().unwrap();
        let mut failures = Vec::new();
        for case in unit_cases("audits.json") {
            let artifacts = case.get("artifacts").unwrap();
            let mut result = match case.get_str("audit").unwrap() {
                "entities" => network::entities(artifacts, &suffixes, &entities),
                id => run(id, artifacts, &texts),
            };
            if let Json::Object(fields) = &mut result {
                fields.retain(|(name, _)| name != "errorStack");
            }
            let mut boxed = Json::Object(vec![("value".into(), result)]);
            let paths = localize(&mut boxed, &texts).unwrap();
            let got = (pretty(boxed.get("value").unwrap()), pretty(&paths));
            let want = (
                pretty(case.get("result").unwrap()),
                pretty(case.get("paths").unwrap()),
            );
            if got != want || want.0.is_empty() {
                failures.push(format!(
                    "{} {}\n  got {} {}\n want {} {}",
                    case.get_str("audit").unwrap(),
                    artifacts.to_json_string(),
                    got.0,
                    got.1,
                    want.0,
                    want.1
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}

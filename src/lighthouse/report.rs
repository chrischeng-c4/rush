//! The Lighthouse result: from saved artifacts to JSON and CSV (027 section 7.4).

use super::messages::Catalog;
use crate::ipc::Json;

/// The texts and tables of the reports in one language.
pub(super) struct Texts {
    pub data: Json,
    pub english: Catalog,
    /// `None` for English.
    pub locale: Option<Catalog>,
}

impl Texts {
    pub fn load(_locale: &str) -> Result<Texts, String> {
        Err("not implemented".into())
    }
}

/// `replaceIcuMessages`: put the text in the place of each message; the result says where
/// each one was.
pub(super) fn localize(_value: &mut Json, _texts: &Texts) -> Result<Json, String> {
    Err("not implemented".into())
}

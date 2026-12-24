//! Third-party data in the executable: zlib files that `scripts/lighthouse-data.py` makes
//! (027 section 7.1). Nothing is read or unpacked before a run needs it.

#[derive(Clone, Copy, Debug)]
pub(super) enum Data {
    /// The messages of Lighthouse in English and in Traditional Chinese.
    EnUs,
    ZhTw,
    /// The third parties of `third-party-web`.
    Entities,
    /// The ICANN rules of the Public Suffix List, sorted, one on a line.
    Suffixes,
    /// Titles, categories, errors and stack packs of the reports.
    Report,
    /// The language codes of axe-core: a line for each first two letters, then the third
    /// letters, and `.` for the code of two.
    Langs,
    /// The JavaScript that Lighthouse runs in a page, and that of js-library-detector.
    Page,
}

/// The unpacked data.
pub(super) fn text(data: Data) -> Result<String, String> {
    let packed: &[u8] = match data {
        Data::EnUs => include_bytes!("data/en-US.z"),
        Data::ZhTw => include_bytes!("data/zh-TW.z"),
        Data::Entities => include_bytes!("data/entities.z"),
        Data::Suffixes => include_bytes!("data/suffixes.z"),
        Data::Report => include_bytes!("data/report.z"),
        Data::Langs => include_bytes!("data/langs.z"),
        Data::Page => include_bytes!("data/page.z"),
    };
    let bytes = crate::zlib_ffi::zlib_decompress(packed)
        .map_err(|e| format!("cannot unpack the data {data:?}: {e}"))?;
    String::from_utf8(bytes).map_err(|e| format!("the data {data:?} is not UTF-8: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha256(data: &[u8]) -> String {
        ring::digest::digest(&ring::digest::SHA256, data)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[test]
    fn the_data_unpacks_to_what_its_sources_say() {
        let table = include_str!("data/sources.tsv");
        let mut seen = 0;
        for line in table.lines() {
            let cells: Vec<&str> = line.split('\t').collect();
            let [name, source, original, hash] = cells[..] else {
                panic!("{line}");
            };
            let data = match name {
                "en-US" => Data::EnUs,
                "zh-TW" => Data::ZhTw,
                "entities" => Data::Entities,
                "suffixes" => Data::Suffixes,
                "report" => Data::Report,
                "langs" => Data::Langs,
                "page" => Data::Page,
                _ => panic!("{line}"),
            };
            assert_eq!(sha256(text(data).unwrap().as_bytes()), hash, "{name}");
            // A source in this repository can be checked too; the others are not changed.
            match source.starts_with("third_party/") || source.starts_with("scripts/") {
                true => {
                    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(source);
                    assert_eq!(sha256(&std::fs::read(path).unwrap()), original, "{source}");
                }
                false => assert_eq!(original, hash, "{name}"),
            }
            seen += 1;
        }
        assert_eq!(seen, 7);
    }
}

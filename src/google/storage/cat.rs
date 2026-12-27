//! gsutil cat. Metadata fixes the generation before the first media
//! request. A page is sent only after the previous page drains, so a slow
//! pipeline reader never occupies a daemon worker for the full download.
use super::{generation, parse};
use crate::google::{field, rpc, CliOutput, Fields};
use crate::ipc::{self, Json};

const CHUNK: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Range {
    From(u64, Option<u64>),
    Tail(u64),
}

fn decimal(s: &str) -> Option<u64> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

impl Range {
    fn parse(s: &str) -> Option<Self> {
        let (l, r) = s.split_once('-')?;
        if l.is_empty() && !r.is_empty() {
            return Some(Self::Tail(decimal(r).filter(|n| *n > 0)?));
        }
        let start = if l.is_empty() { 0 } else { decimal(l)? };
        let end = if r.is_empty() {
            None
        } else {
            Some(decimal(r)?)
        };
        if end.is_some_and(|e| e < start) {
            return None;
        }
        Some(Self::From(start, end))
    }

    fn bounds(self, size: u64) -> (u64, u64) {
        match self {
            Self::From(start, last) => (
                start.min(size),
                last.map_or(size, |v| v.saturating_add(1).min(size)),
            ),
            Self::Tail(n) => (size.saturating_sub(n), size),
        }
    }
}

pub(crate) struct Cat<'a> {
    url: &'a str,
    header: bool,
    range: Range,
}

pub(crate) fn command(args: &[String]) -> Option<Cat<'_>> {
    let (op, args) = args.split_first()?;
    if op != "cat" {
        return None;
    }
    let (url, mut flags) = args.split_last()?;
    parse("gsutil_cat", url)?;
    let mut header = false;
    let mut range = None;
    while let Some((key, rest)) = flags.split_first() {
        flags = rest;
        match key.as_str() {
            "-h" if !header => header = true,
            "-r" if range.is_none() => {
                let (text, next) = rest.split_first()?;
                range = Some(Range::parse(text)?);
                flags = next;
            }
            _ => return None,
        }
    }
    Some(Cat {
        url,
        header,
        range: range.unwrap_or(Range::From(0, None)),
    })
}

// Reflected CRC-32C (Castagnoli), as used in the GCS JSON API.
const CRC32C: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut v = i as u32;
        let mut j = 0;
        while j < 8 {
            v = (v >> 1) ^ if v & 1 != 0 { 0x82f63b78 } else { 0 };
            j += 1;
        }
        table[i] = v;
        i += 1;
    }
    table
};

fn update_crc(mut crc: u32, bytes: &[u8]) -> u32 {
    for b in bytes {
        crc = CRC32C[(crc as u8 ^ *b) as usize] ^ (crc >> 8)
    }
    crc
}

fn fail(mut result: CliOutput, message: &str) -> Option<CliOutput> {
    result.status = 1;
    result.stdout.clear();
    result.stderr = format!("gsutil: {message}\n").into_bytes();
    Some(result)
}

impl Cat<'_> {
    pub(crate) fn run(&self, common: Fields, env: &crate::google::Env<'_>) -> Option<CliOutput> {
        let mut fields = common.clone();
        field(&mut fields, "kind", "gsutil_cat");
        field(&mut fields, "storage_url", self.url);
        let mut result = rpc(fields, env)?;
        if result.status != 0 {
            return Some(result);
        }
        let metadata = Json::parse_exact(std::str::from_utf8(&result.stdout).ok()?).ok()?;
        let version = metadata.get_str("generation")?;
        let size = decimal(metadata.get_str("size")?).filter(|s| *s <= 5 * 1024u64.pow(4))?;
        let (url, requested) = generation(self.url)?;
        if requested.is_some_and(|v| v != version) || decimal(version)? == 0 {
            return None;
        }
        let (mut start, stop) = self.range.bounds(size);
        let full = start == 0 && stop == size;
        let expected = if full {
            let digest = crate::tools::base64_decode(metadata.get_str("crc32c")?.as_bytes())?;
            Some(u32::from_be_bytes(digest.try_into().ok()?))
        } else {
            None
        };
        let mut crc = u32::MAX;
        result.stdout.clear();
        if self.header {
            result.stderr = format!("==> {} <==\n", self.url).into_bytes();
        }
        let mut common = common;
        field(&mut common, "kind", "gsutil_media");
        field(&mut common, "storage_url", &format!("{url}#{version}"));
        common.push(("size".into(), Json::Int(size as i64)));
        let mut emitted = false;
        while start < stop {
            let end = (start + CHUNK).min(stop);
            let mut fields = common.clone();
            fields.push(("begin".into(), Json::Int(start as i64)));
            fields.push(("end".into(), Json::Int(end as i64)));
            // No request is in flight between two blocks, so a daemon can hand over here.
            let dir = env.daemon_dir();
            let Some(page) = ipc::across_switch(&dir, || rpc(fields.clone(), env)) else {
                if !emitted {
                    return None;
                }
                return fail(result, "incomplete download");
            };
            if page.status != 0 {
                return Some(page);
            }
            if page.route == "rush_daemon_auth" {
                result.route = page.route;
            }
            let Some(bytes) = crate::tools::base64_decode(&page.stdout)
                .filter(|bytes| bytes.len() as u64 == end - start)
            else {
                return fail(result, "incomplete media reply");
            };
            if full {
                crc = update_crc(crc, &bytes)
            }
            // Hold the final block until the complete-object CRC is known.
            if end == stop && expected.is_some_and(|want| !crc != want) {
                return fail(result, "CRC32C mismatch");
            }
            if !emitted && !result.stderr.is_empty() {
                if !crate::sys::write_all(2, &result.stderr) {
                    return fail(result, "header write failed");
                }
                result.stderr.clear()
            }
            if !crate::sys::write_all(1, &bytes) {
                return fail(result, "write failed");
            }
            start = end;
            emitted = true;
        }
        if size == 0 && expected != Some(0) {
            return fail(result, "CRC32C mismatch");
        }
        Some(result)
    }
}

#[cfg(target_os = "macos")]
pub(super) fn media(
    api: &mut crate::google::http::Api<'_>,
    path: &str,
    req: &Json,
    generation: Option<&str>,
) -> crate::google::http::Response<String> {
    use crate::google::http::Error;
    let version = generation.ok_or_else(Error::invalid)?;
    let size = req.get_u64("size").ok_or_else(Error::invalid)?;
    let start = req.get_u64("begin").ok_or_else(Error::invalid)?;
    let stop = req.get_u64("end").ok_or_else(Error::invalid)?;
    if stop <= start || stop > size || stop - start > CHUNK || size > 5 * 1024u64.pow(4) {
        return Err(Error::invalid());
    }
    let url = format!("{path}?alt=media&generation={version}");
    let data = api.media(&url, version, start, stop - 1, size)?;
    let mut bytes = crate::tools::base64_encode(&data);
    bytes.pop();
    String::from_utf8(bytes).map_err(|_| Error::invalid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32c_standard_vector_and_split_blocks() {
        assert_eq!(!update_crc(u32::MAX, b""), 0);
        let crc = update_crc(u32::MAX, b"12345");
        assert_eq!(!update_crc(crc, b"6789"), 0xe3069283);
        let binary = [0x00, 0xff, 0x00, 0x01];
        assert_eq!(
            update_crc(u32::MAX, &binary),
            update_crc(update_crc(u32::MAX, &binary[..1]), &binary[1..])
        );
    }

    #[test]
    fn ranges_use_inclusive_endpoints_without_overflow() {
        for (input, expected) in [
            ("-", (0, 7)),
            ("0-0", (0, 1)),
            ("1-", (1, 7)),
            ("-3", (4, 7)),
            ("2-4", (2, 5)),
            ("-100", (0, 7)),
            ("120-", (7, 7)),
            ("1-18446744073709551615", (1, 7)),
        ] {
            assert_eq!(Range::parse(input).unwrap().bounds(7), expected, "{input}");
        }
        for bad in ["1", "bad-", "4-3", "-0", "a-b", "2-3-4", "-+1", "２-"] {
            assert!(Range::parse(bad).is_none(), "{bad}");
        }
        for flags in ["-h -h", "-r", "-r 2-3 -r 3-4", "--help", "-m"] {
            let args = format!("cat {flags} gs://bucket/file")
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            assert!(command(&args).is_none(), "{flags}");
        }
    }
}

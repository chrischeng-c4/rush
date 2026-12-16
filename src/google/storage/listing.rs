//! Local formatting and traversal of delimited Cloud Storage listings.
//! Each prefix has an independent page cursor. All subrequests share the
//! same byte budget and deadline. Nothing is emitted until traversal ends.
use super::daemon::number;
use crate::google::http::{encode, Api, Error, Response, MAX_BYTES};
use crate::ipc::Json;
use std::fmt::Write;

#[derive(Default)]
pub(super) struct Listing {
    gcloud: bool,
    long: bool,
    recurse: bool,
    usage: bool,
    human: bool,
    objects: u64,
    headers: usize,
    output: String,
}

impl Listing {
    pub(super) fn for_kind(kind: &str) -> Option<Self> {
        let mut opt = Self::default();
        match kind {
            "storage_ls" => opt.gcloud = true,
            "gsutil_ls" => {}
            "gsutil_ls_l" => opt.long = true,
            "gsutil_ls_lh" => {
                opt.long = true;
                opt.human = true
            }
            "gsutil_ls_r" => opt.recurse = true,
            "gsutil_ls_lr" => {
                opt.long = true;
                opt.recurse = true
            }
            "gsutil_du" => {
                opt.usage = true;
                opt.recurse = true
            }
            _ => return None,
        }
        Some(opt)
    }

    fn fields(&self) -> &'static str {
        if self.long {
            "name,size,timeCreated,updated"
        } else if self.usage {
            "name,size"
        } else if self.gcloud {
            "name,size,generation"
        } else {
            "name"
        }
    }

    fn children(&self, api: &mut Api<'_>, objects: &str, key: &str) -> Response<Vec<Json>> {
        let names = self.fields().replace(',', ",items/");
        let fields = encode(&format!("prefixes,items/{names},nextPageToken"));
        let mut url = format!(
            "{objects}?alt=json&delimiter=%2F&maxResults=1000&projection=noAcl&fields={fields}"
        );
        if !key.is_empty() {
            let _ = write!(url, "&prefix={}", encode(key));
        }
        if self.gcloud {
            url.push_str("&includeFoldersAsPrefixes=True");
        } else {
            url.push_str("&versions=False");
        }
        api.list(&url, "items")
    }

    fn write_item(&mut self, bucket: &str, name: &str, obj: &Json) -> Option<u64> {
        let size = if self.long || self.usage {
            u64::try_from(number(obj.get("size")?)?).ok()?
        } else {
            0
        };
        if self.long {
            let ts = obj.get_str("timeCreated")?.strip_suffix('Z')?;
            let seconds = ts.split('.').next()?;
            if seconds.len() != 19 || !seconds.is_ascii() {
                return None;
            }
            let n = if self.human {
                human(size)
            } else {
                size.to_string()
            };
            let _ = write!(self.output, "{n:>10}  {seconds}Z  ");
        } else if self.usage {
            let _ = write!(self.output, "{size:<11}  ");
        }
        let _ = writeln!(self.output, "gs://{bucket}/{name}");
        self.objects += 1;
        (self.output.len() <= MAX_BYTES).then_some(size)
    }

    fn visit(
        &mut self,
        api: &mut Api<'_>,
        objects: &str,
        bucket: &str,
        key: &str,
        depth: usize,
    ) -> Response<u64> {
        if depth > 64 {
            return Err(Error::invalid());
        }
        if self.recurse && !self.usage && !key.is_empty() {
            if self.headers > 0 {
                self.output.push('\n')
            }
            self.headers += 1;
            let _ = writeln!(self.output, "gs://{bucket}/{key}:");
        }
        let mut total = 0u64;
        for item in self.children(api, objects, key)? {
            let n = if let Some(prefix) = item.as_str() {
                if !prefix.starts_with(key) || !prefix.ends_with('/') || prefix == key {
                    return Err(Error::invalid());
                }
                if self.recurse {
                    let child = self.visit(api, objects, bucket, prefix, depth + 1)?;
                    if self.usage {
                        let _ = writeln!(self.output, "{child:<11}  gs://{bucket}/{prefix}");
                    }
                    child
                } else {
                    let space = if self.long { 33 } else { 0 };
                    let _ = writeln!(self.output, "{:space$}gs://{bucket}/{prefix}", "");
                    0
                }
            } else {
                let name = item
                    .get_str("name")
                    .filter(|s| s.starts_with(key))
                    .ok_or_else(Error::invalid)?;
                self.write_item(bucket, name, &item)
                    .ok_or_else(Error::invalid)?
            };
            total = total.checked_add(n).ok_or_else(Error::invalid)?;
            if self.output.len() > MAX_BYTES {
                return Err(Error::invalid());
            }
        }
        if self.usage && depth == 0 && !key.is_empty() {
            let _ = writeln!(self.output, "{total:<11}  gs://{bucket}/{key}");
        }
        Ok(total)
    }

    pub(super) fn run(
        mut self,
        api: &mut Api<'_>,
        objects: &str,
        bucket: &str,
        key: &str,
    ) -> Response<String> {
        let mut single = None;
        if !key.is_empty() {
            // The two CLIs probe an exact object first, then expand a
            // matching directory. gsutil strips a final slash for this GET.
            let probe = if self.gcloud {
                key
            } else {
                key.strip_suffix('/').unwrap_or(key)
            };
            if matches!(probe, "." | ".." | "") {
                return Err(Error::invalid());
            }
            let url = format!(
                "{objects}/{}?alt=json&fields={}&projection=noAcl",
                encode(probe),
                encode(self.fields())
            );
            match api.get(&url) {
                Ok(obj) if obj.get_str("name") == Some(probe) => {
                    single = Some(
                        self.write_item(bucket, probe, &obj)
                            .ok_or_else(Error::invalid)?,
                    );
                }
                Ok(_) => return Err(Error::invalid()),
                Err(e) if e.status == 404 => {}
                Err(e) => return Err(e),
            }
        }
        let total = if let Some(size) = single {
            size
        } else {
            let prefix = if key.is_empty() {
                String::new()
            } else {
                format!("{}/", key.strip_suffix('/').unwrap_or(key))
            };
            if !prefix.is_empty() {
                let matches = self.children(api, objects, &prefix[..prefix.len() - 1])?;
                if !matches.iter().any(|v| v.as_str() == Some(&prefix)) {
                    return Err(Error {
                        status: 404,
                        body: Json::Null,
                    });
                }
            }
            self.visit(api, objects, bucket, &prefix, 0)?
        };
        if self.long && self.objects > 0 {
            let _ = writeln!(
                self.output,
                "TOTAL: {} objects, {total} bytes ({})",
                self.objects,
                human(total)
            );
        }
        Ok(self.output)
    }
}

fn human(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut suffix = "B";
    for unit in ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        suffix = unit;
    }
    let value = format!("{value:.2}");
    format!(
        "{} {suffix}",
        value.trim_end_matches('0').trim_end_matches('.')
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_sizes_and_invalid_metadata() {
        for (size, want) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1 KiB"),
            (60183, "58.77 KiB"),
            (6190979, "5.9 MiB"),
            (1 << 60, "1 EiB"),
        ] {
            assert_eq!(human(size), want);
        }
        let mut ls = Listing::for_kind("gsutil_ls_lh").unwrap();
        for bad in [r#"{"size":-1}"#, r#"{"size":"0","timeCreated":"badZ"}"#] {
            assert!(ls
                .write_item("b", "f", &Json::parse(bad).unwrap())
                .is_none());
        }
        assert_eq!(
            ls.write_item(
                "b",
                "f",
                &Json::parse(r#"{"size":"10240","timeCreated":"2026-12-16T00:00:00.100Z"}"#)
                    .unwrap()
            ),
            Some(10240)
        );
        assert_eq!(ls.output, "    10 KiB  2026-12-16T00:00:00Z  gs://b/f\n");
    }
}

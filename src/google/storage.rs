//! GCS reads adapted from faberline/core 39a463a, storage-object/src/gcs.rs.
//! MIT © 2025 Chris Cheng, see tests/fixtures/google/core-gke/LICENSE.
//! The CLI must preserve object slashes and delimited prefixes. In particular,
//! these are not filesystem paths and must never pass through Path::join.

use super::{field, Fields};
pub(crate) mod cat;
pub(crate) mod hash;
#[cfg(target_os = "macos")]
mod listing;
#[cfg(target_os = "macos")]
mod metadata;
#[cfg(target_os = "macos")]
pub(crate) use metadata::buckets;

#[derive(Clone, Copy)]
pub(crate) struct Read<'a> {
    kind: &'a str,
    url: &'a str,
}

impl Read<'_> {
    pub fn fields(&self, fields: &mut Fields, project: Option<&str>) -> Option<()> {
        if self.url.is_empty() {
            field(fields, "project", project.filter(|s| !s.is_empty())?);
        }
        field(fields, "kind", self.kind);
        field(fields, "storage_url", self.url);
        Some(())
    }
}

pub fn gsutil(args: &[String]) -> Option<Read<'_>> {
    if matches!(args, [cmd] if cmd=="ls") || matches!(args,[cmd,flag] if cmd=="ls" && flag=="-l") {
        return parse("gsutil_buckets", "");
    }
    let (url, rest) = args.split_last()?;
    let kind = match rest {
        [op] if op == "ls" => "gsutil_ls",
        [op] if op == "stat" => "gsutil_stat",
        [op] if op == "du" => "gsutil_du",
        [op, flag] if op == "du" && flag == "-h" => "gsutil_du_h",
        [op, flag] if op == "ls" => match flag.as_str() {
            "-l" => "gsutil_ls_l",
            "-lh" | "-hl" => "gsutil_ls_lh",
            "-r" | "-R" => "gsutil_ls_r",
            "-lr" | "-rl" | "-Rl" | "-lR" => "gsutil_ls_lr",
            _ => return None,
        },
        [op, first, second] if op == "ls" => match (first.as_str(), second.as_str()) {
            ("-r" | "-R", "-l") | ("-l", "-r" | "-R") => "gsutil_ls_lr",
            ("-h", "-l") | ("-l", "-h") => "gsutil_ls_lh",
            _ => return None,
        },
        _ => return None,
    };
    parse(kind, url)
}

fn generation(url: &str) -> Option<(&str, Option<&str>)> {
    let Some((key, gen)) = url.rsplit_once('#') else {
        return Some((url, None));
    };
    let value = gen.parse::<u64>().ok()?;
    (value > 0 && value.to_string() == gen).then_some((key, Some(gen)))
}

fn split(url: &str) -> Option<(&str, &str)> {
    let path = url.strip_prefix("gs://")?;
    let (bucket, key) = path.split_once('/').unwrap_or((path, ""));
    if bucket.is_empty()
        || bucket.starts_with('.')
        || bucket.ends_with('.')
        || !bucket.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
        || key.contains('#')
        || key.chars().any(char::is_control)
    {
        return None;
    }
    Some((bucket, key))
}

fn pattern(key: &str) -> bool {
    key.contains(['*', '?', '[', ']'])
}

/// One wildcard component or a recursive ** with an optional filename
/// suffix. A trailing slash and wildcards in several components are left
/// to the CLI, which differs between gsutil and gcloud for these cases.
fn wildcard(key: &str) -> Option<(&str, &str, bool)> {
    if key.contains('\\') || key.len() > 1024 || key.ends_with('/') || key.contains("//") {
        return None;
    }
    let first = key.find(['*', '?', '['])?;
    let prefix = &key[..first];
    let pattern = &key[first..];
    if prefix.contains(']') {
        return None;
    }
    if let Some(rest) = pattern.strip_prefix("**") {
        if !prefix.is_empty() && !prefix.ends_with('/') {
            return None;
        }
        if rest.is_empty() {
            return Some((prefix, "", true));
        }
        let name = rest.strip_prefix('/')?;
        let suffix = name.strip_prefix('*').unwrap_or(name);
        if suffix.is_empty() || suffix.contains(['*', '?', '[', ']', '/']) {
            return None;
        }
        return Some((prefix, name, true));
    }
    if pattern.contains("**") || pattern.contains('/') || pattern.len() > 256 {
        return None;
    }
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c == ']' {
            return None;
        }
        if c != '[' {
            continue;
        }
        let mut found = false;
        loop {
            match chars.next()? {
                ']' if found => break,
                c if c.is_ascii_alphanumeric() => found = true,
                '-' => {
                    if !found || !chars.next()?.is_ascii_alphanumeric() {
                        return None;
                    }
                }
                _ => return None,
            }
        }
    }
    Some((prefix, pattern, false))
}

pub fn parse<'a>(kind: &'a str, url: &'a str) -> Option<Read<'a>> {
    if matches!(kind, "gsutil_buckets" | "storage_ls_buckets") {
        return url.is_empty().then_some(Read { kind, url });
    }
    let (key_url, gen) = generation(url)?;
    let (_, key) = split(key_url)?;
    let supported = match kind {
        "storage_ls" | "storage_ls_l" | "storage_ls_r" | "storage_ls_lr" | "storage_ls_lh"
        | "storage_ls_lrh" | "gsutil_ls" | "gsutil_ls_l" | "gsutil_ls_r" | "gsutil_ls_lr"
        | "gsutil_ls_lh" | "gsutil_du" | "gsutil_du_h" => {
            gen.is_none()
                && (!pattern(key) || wildcard(key).is_some())
                && !matches!(key.trim_end_matches('/'), "." | "..")
                && !key.ends_with("//")
                && key != "/"
        }
        "gsutil_media" if gen.is_none() => false,
        "gsutil_cat" | "gsutil_media" if key.ends_with('/') => false,
        "gsutil_cat" | "gsutil_media" | "gsutil_stat" | "storage_object" | "storage_object_raw" => {
            !key.is_empty() && !pattern(key) && !matches!(key, "." | "..")
        }
        _ => false,
    };
    supported.then_some(Read { kind, url })
}

#[cfg(target_os = "macos")]
pub use daemon::{from_request, request};

#[cfg(target_os = "macos")]
mod daemon {
    use super::*;
    use crate::google::http::{self, encode, Api, Error, Response};
    use crate::ipc::Json;
    use std::fmt::Write;

    pub fn from_request<'a>(kind: &'a str, req: &'a Json) -> Option<Read<'a>> {
        parse(kind, req.get_str("storage_url")?)
    }

    pub fn request(read: Read<'_>, req: &Json, base: Option<&str>, api: &mut Api<'_>) -> Json {
        let mut partial = String::new();
        let output = match execute(read, req, base, api, &mut partial) {
            Ok(text) => return http::result(0, text, String::new()),
            Err(e) if e.status == 0 && e.body == Json::Null => return http::fallback(),
            Err(e) => e,
        };
        if output.status == 0 {
            partial.clear();
        }
        let bucket = split(read.url).map(|(b, _)| b).unwrap_or_default();
        if read.kind.starts_with("storage_") && output.status != 404 {
            let command = if read.kind.starts_with("storage_ls") {
                "storage.ls"
            } else {
                "storage.objects.describe"
            };
            if let Some(mut result) = crate::gcloud::errors::render(req, command, &output, None) {
                if let Some(text) = result.get_str_mut("stdout") {
                    *text = partial;
                }
                return result;
            }
        }
        let message = match (read.kind, output.status) {
            ("storage_object" | "storage_object_raw", 404) => format!(
                "ERROR: (gcloud.storage.objects.describe) {} not found: 404.\n",
                read.url
            ),
            (kind, 404) if kind.starts_with("storage_ls") && output.body == Json::Null => {
                "ERROR: (gcloud.storage.ls) One or more URLs matched no objects.\n".into()
            }
            (kind, 404)
                if (kind.starts_with("gsutil_ls") || kind.starts_with("gsutil_du"))
                    && output.body == Json::Null =>
            {
                "CommandException: One or more URLs matched no objects.\n".into()
            }
            ("gsutil_cat", 404) if output.body == Json::Null => {
                format!("CommandException: No URLs matched: {}\n", read.url)
            }
            (kind, 404) if kind.starts_with("storage_ls") && !bucket.is_empty() => {
                format!("ERROR: (gcloud.storage.ls) gs://{bucket} not found: 404.\n")
            }
            (kind, 404)
                if (kind.starts_with("gsutil_ls")
                    || kind.starts_with("gsutil_du")
                    || kind == "gsutil_cat")
                    && !bucket.is_empty() =>
            {
                format!("BucketNotFoundException: 404 gs://{bucket} bucket does not exist.\n")
            }
            ("gsutil_media", 0) => "ServiceException: incomplete object range\n".into(),
            ("gsutil_stat", 404) => format!("No URLs matched: {}\n", read.url),
            ("gsutil_stat", 403) => format!(
                "You aren't authorized to read {} - skipping\nNo URLs matched: {}\n",
                read.url, read.url
            ),
            (kind, 403) if kind.starts_with("gsutil_") => {
                format!("AccessDeniedException: 403 {}\n", output.message())
            }
            (kind, s) if kind.starts_with("gsutil_") => {
                format!("ServiceException: {s} {}\n", output.message())
            }
            (kind, s) => {
                let cmd = if kind.starts_with("storage_ls") {
                    "ls"
                } else {
                    "objects.describe"
                };
                format!(
                    "ERROR: (gcloud.storage.{cmd}) HTTPError {s}: {}\n",
                    output.message()
                )
            }
        };
        let mut result = http::result(1, partial, message);
        if output.status == 401 {
            if let Json::Object(m) = &mut result {
                m.push(("auth_retry".into(), Json::Bool(true)))
            }
        }
        result
    }

    fn execute(
        read: Read<'_>,
        req: &Json,
        base: Option<&str>,
        api: &mut Api<'_>,
        partial: &mut String,
    ) -> Response<String> {
        let base = base
            .unwrap_or("https://storage.googleapis.com")
            .trim_end_matches('/');
        if read.url.is_empty() {
            let project = req
                .get_str("project")
                .filter(|s| !s.is_empty())
                .ok_or_else(Error::invalid)?;
            let which = if read.kind == "gsutil_buckets" {
                "id"
            } else {
                "name"
            };
            let url=format!("{base}/storage/v1/b?alt=json&fields=items%2F{which}%2CnextPageToken&maxResults=1000&project={}&projection=noAcl", encode(project));
            let (buckets, failure) = match api.list(&url, "items") {
                Ok(items) => (items, None),
                Err(e) if e.status != 0 => (api.take_failed_rows().unwrap_or_default(), Some(e)),
                Err(e) => return Err(e),
            };
            let mut out = String::new();
            for bucket in buckets {
                let name = bucket
                    .get_str(which)
                    .filter(|n| {
                        !n.is_empty() && !n.contains('/') && !n.chars().any(char::is_control)
                    })
                    .ok_or_else(Error::invalid)?;
                let _ = writeln!(out, "gs://{name}/");
            }
            if let Some(e) = failure {
                *partial = out;
                return Err(e);
            }
            return Ok(out);
        }
        let (url, gen) = generation(read.url).ok_or_else(Error::invalid)?;
        let (bucket, key) = split(url).ok_or_else(Error::invalid)?;
        let objects = format!("{base}/storage/v1/b/{}/o", encode(bucket));
        if let Some(mut list) = listing::Listing::for_kind(read.kind) {
            let result = list.run(api, &objects, bucket, key);
            *partial = list.output;
            return result;
        }
        let path = format!("{objects}/{}", encode(key));
        if read.kind == "gsutil_media" {
            return cat::media(api, &path, req, gen);
        }
        let mut target = if read.kind == "gsutil_cat" {
            format!("{path}?alt=json&projection=noAcl&fields=name%2Cbucket%2Cgeneration%2Csize%2Ccrc32c%2CcontentEncoding%2CcustomerEncryption")
        } else {
            format!("{path}?alt=json&projection=full")
        };
        if let Some(gen) = gen {
            let _ = write!(target, "&generation={gen}");
        }
        let obj = match api.get(&target) {
            Err(e)
                if read.kind == "gsutil_cat" && gen.is_none() && matches!(e.status, 403 | 404) =>
            {
                // gsutil probes the exact prefix if metadata lookup failed.
                // An absent bucket and an absent object have different errors.
                let fields = "items%2Fname%2Cprefixes%2CnextPageToken";
                let url = format!(
                    "{objects}?alt=json&fields={fields}&delimiter=%2F&maxResults=1000&prefix={}&projection=noAcl&versions=False",
                    encode(key)
                );
                let listed = api.get(&url)?;
                if listed.get("nextPageToken").is_some()
                    || ["items", "prefixes"].iter().any(|k| {
                        listed
                            .get(k)
                            .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
                    })
                {
                    return Err(Error::invalid());
                }
                return Err(Error {
                    status: 404,
                    body: Json::Null,
                });
            }
            Err(e) if read.kind == "gsutil_cat" && e.status == 404 => {
                return Err(Error {
                    status: 404,
                    body: Json::Null,
                })
            }
            response => response?,
        };
        if gen.is_some_and(|n| obj.get_str("generation") != Some(n))
            || obj.get_str("name").is_some_and(|v| v != key)
            || obj.get_str("bucket").is_some_and(|v| v != bucket)
        {
            return Err(Error::invalid());
        }
        match read.kind {
            "gsutil_cat"
                if obj.get("customerEncryption").is_none()
                    && obj.get("contentEncoding").is_none()
                    && obj.get_str("name") == Some(key)
                    && obj.get_str("bucket") == Some(bucket) =>
            {
                Some(obj.to_json_string())
            }
            "gsutil_cat" => None,
            "gsutil_stat" => stat(read.url, &obj),
            "storage_object_raw" => metadata::raw(obj).map(http::pretty),
            _ => describe(url, &obj),
        }
        .ok_or_else(Error::invalid)
    }

    // The GCS API timestamps are UTC. Do not depend on the daemon's locale.
    pub(super) fn date(s: &str, gsutil: bool) -> Option<String> {
        let timestamp = s.strip_suffix('Z')?;
        let (utc, fraction) = timestamp.split_once('.').unwrap_or((timestamp, ""));
        if utc.len() != 19 || !utc.is_ascii() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if !gsutil {
            // gcloud drops subseconds even when the API supplied them.
            return Some(format!("{utc}+0000"));
        }
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = utc[..4].parse::<i32>().ok()? - 1900;
        tm.tm_mon = utc[5..7].parse::<i32>().ok()? - 1;
        tm.tm_mday = utc[8..10].parse().ok()?;
        tm.tm_hour = utc[11..13].parse().ok()?;
        tm.tm_min = utc[14..16].parse().ok()?;
        tm.tm_sec = utc[17..19].parse().ok()?;
        // timegm normalizes the calendar and fills tm_wday.
        unsafe { libc::timegm(&mut tm) };
        let wd = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"].get(tm.tm_wday as usize)?;
        let mo = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ]
        .get(tm.tm_mon as usize)?;
        Some(format!(
            "{wd}, {} {mo} {} {} GMT",
            &utc[8..10],
            &utc[..4],
            &utc[11..]
        ))
    }

    pub(super) fn number(v: &Json) -> Option<i64> {
        v.as_i64().or_else(|| v.as_str()?.parse().ok())
    }

    fn stat(url: &str, obj: &Json) -> Option<String> {
        let mut out = format!("{url}:\n");
        let mut line = |label: &str, v: &str| {
            let _ = writeln!(out, "{:<28}{}", format!("    {label}:"), v);
        };
        for (k, label) in [
            ("timeCreated", "Creation time"),
            ("updated", "Update time"),
            ("timeStorageClassUpdated", "Storage class update time"),
        ] {
            if let Some(value) = obj.get_str(k) {
                if k != "timeStorageClassUpdated" || obj.get_str("timeCreated") != Some(value) {
                    line(label, &date(value, true)?);
                }
            }
        }
        if let Some(v) = obj.get_str("storageClass") {
            line("Storage class", v)
        }
        for (k, label) in [
            ("temporaryHold", "Temporary Hold"),
            ("eventBasedHold", "Event-Based Hold"),
        ] {
            if obj.get_bool(k) == Some(true) {
                line(label, "Enabled")
            }
        }
        if let Some(v) = obj.get_str("retentionExpirationTime") {
            line("Retention Expiration", &date(v, true)?)
        }
        for (k, label) in [
            ("kmsKeyName", "KMS key"),
            ("cacheControl", "Cache-Control"),
            ("contentDisposition", "Content-Disposition"),
            ("contentEncoding", "Content-Encoding"),
            ("contentLanguage", "Content-Language"),
        ] {
            if let Some(v) = obj.get_str(k) {
                line(label, v)
            }
        }
        line("Content-Length", &number(obj.get("size")?)?.to_string());
        line("Content-Type", obj.get_str("contentType").unwrap_or("None"));
        if let Some(n) = obj.get_i64("componentCount") {
            line("Component-Count", &n.to_string())
        }
        if let Some(v) = obj.get_str("customTime") {
            line("Custom-Time", v)
        }
        if let Some(v) = obj.get_str("timeDeleted") {
            line("Noncurrent time", &date(v, true)?)
        }
        if let Some(m) = obj
            .get("metadata")
            .and_then(Json::as_object)
            .filter(|m| !m.is_empty())
        {
            line("Metadata", "");
            for (k, v) in m {
                line(&format!("    {k}"), v.as_str()?)
            }
        }
        if obj.get("customerEncryption").is_some() {
            return None;
        }
        for (key, label) in [("crc32c", "Hash (crc32c)"), ("md5Hash", "Hash (md5)")] {
            if let Some(v) = obj.get_str(key) {
                line(label, v)
            }
        }
        line("ETag", obj.get_str("etag")?.trim_matches(['"', '\'']));
        for (key, label) in [
            ("generation", "Generation"),
            ("metageneration", "Metageneration"),
        ] {
            if let Some(v) = obj.get(key) {
                line(label, &number(v)?.to_string())
            }
        }
        Some(out)
    }

    fn describe(url: &str, obj: &Json) -> Option<String> {
        let mut fields = Vec::new();
        for (k, v) in obj.as_object()? {
            let key = match k.as_str() {
                "name" | "bucket" | "etag" | "acl" | "generation" => k,
                "metadata" => "custom_fields",
                "contentType" => "content_type",
                "crc32c" => "crc32c_hash",
                "storageClass" => "storage_class",
                "md5Hash" => "md5_hash",
                "cacheControl" => "cache_control",
                "contentEncoding" => "content_encoding",
                "contentLanguage" => "content_language",
                "contentDisposition" => "content_disposition",
                "kmsKeyName" => "kms_key",
                "temporaryHold" | "eventBasedHold" if v.as_bool() == Some(false) => continue,
                "temporaryHold" => "temporary_hold",
                "eventBasedHold" => "event_based_hold",
                "size" | "metageneration" => {
                    fields.push((k.clone(), Json::Int(number(v)?)));
                    continue;
                }
                "componentCount" => "component_count",
                "timeCreated" => "creation_time",
                "updated" => "update_time",
                "timeStorageClassUpdated" => "storage_class_update_time",
                "retentionExpirationTime" => "retention_expiration",
                "customTime" => "custom_time",
                "kind" | "selfLink" | "mediaLink" | "id" => continue,
                _ => return None,
            };
            let v = if key.ends_with("_time") || key == "retention_expiration" {
                Json::Str(date(v.as_str()?, false)?)
            } else {
                v.clone()
            };
            fields.push((key.to_string(), v));
        }
        field(
            &mut fields,
            "storage_url",
            &format!("{url}#{}", obj.get_str("generation")?),
        );
        Some(http::pretty(Json::Object(fields)))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn metadata_keeps_generation_and_handles_optional_fields() {
            let obj=Json::parse(r#"{
              "name":"hello","bucket":"demo","size":"123","generation":"9007199254740993","metageneration":"2",
              "etag":"\"abc\"","cacheControl":"public","contentType":"text/html","contentEncoding":"br",
              "contentDisposition":"attachment","contentLanguage":"fr","metadata":{"note":"試算表"},
              "crc32c":"hash","storageClass":"STANDARD","componentCount":2,"kmsKeyName":"key",
              "timeCreated":"2024-02-29T11:01:20.999Z","updated":"2024-03-01T00:00:01Z",
              "timeStorageClassUpdated":"2024-03-01T00:00:00Z","customTime":"2024-03-02T00:00:00Z",
              "temporaryHold":true,"eventBasedHold":true,"retentionExpirationTime":"2030-07-01T00:00:00Z"
            }"#).unwrap();
            let url = "gs://demo/hello";
            let text = stat(url, &obj).unwrap();
            for value in [
                "Thu, 29 Feb 2024 11:01:20 GMT",
                "Fri, 01 Mar 2024 00:00:01 GMT",
                "Storage class update time",
                "    Metadata:",
                "        note:",
                "試算表",
                "Generation:",
                "9007199254740993",
                "KMS key",
                "Enabled",
                "Component-Count:",
                "Content-Language:",
                "abc",
            ] {
                assert!(text.contains(value), "{text}");
            }
            let j = Json::parse(&describe(url, &obj).unwrap()).unwrap();
            assert_eq!(
                j.get_str("storage_url"),
                Some("gs://demo/hello#9007199254740993")
            );
            assert_eq!(j.get_str("creation_time"), Some("2024-02-29T11:01:20+0000"));
            assert_eq!(j.get_i64("size"), Some(123));
            assert!(date("not-a-dateZ", true).is_none());
            assert!(date("2024-01-01T02:03:04.badZ", false).is_none());
            assert!(describe(url, &Json::parse(r#"{"unknown":true}"#).unwrap()).is_none());
            assert!(stat(
                url,
                &Json::parse(r#"{"size":"1","customerEncryption":{}}"#).unwrap()
            )
            .is_none());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn object_and_prefix_syntax_are_separate() {
        assert_eq!(
            split("gs://test-bucket/hello//there "),
            Some(("test-bucket", "hello//there "))
        );
        for url in [
            "gs://",
            "gs://invalid./a",
            "gs://Upper/name",
            "gs://bucket/a?b",
            "gs://bucket/**",
            "gs://bucket/a[0]",
            "gs://b/a#bad",
            "gs://b/a#0",
            "gs://b/a#04",
            "gs://b/a\n",
            "s3://other/path",
        ] {
            assert!(parse("gsutil_stat", url).is_none(), "{url:?}");
        }
        for kind in ["storage_ls", "gsutil_ls"] {
            for url in ["gs://bucket", "gs://bucket/", "gs://bucket/dir/"] {
                assert!(parse(kind, url).is_some());
            }
            assert!(parse(kind, "gs://bucket/file").is_some());
            assert!(parse(kind, "gs://bucket/file#2").is_none());
        }
        for invalid in [
            "a/*/z",
            "logs/*/",
            "/***",
            "**.txt",
            "pre**",
            "**/*",
            "**/file*.txt",
            "**/a/b",
            "[0-9",
            "a]",
            "a]*",
            "[-a]",
            "[a-]",
            "[a-:]",
            "[!0-9]",
            "a//b*",
            "a\\*",
        ] {
            assert!(
                parse("gsutil_ls", &format!("gs://bucket/{invalid}")).is_none(),
                "{invalid}"
            );
        }
        for key in [
            "*",
            "[0-9]*.txt",
            "dir/測?.doc",
            "x[ab]",
            "**",
            "logs/**",
            "logs/**/*.txt",
        ] {
            let url = format!("gs://bucket/{key}");
            assert!(parse("gsutil_ls", &url).is_some(), "{url}");
            assert!(parse("storage_ls", &url).is_some(), "{url}");
            for kind in ["gsutil_stat", "gsutil_cat", "storage_object"] {
                assert!(parse(kind, &url).is_none(), "{kind} {url}");
            }
        }
        assert!(parse("delete", "gs://bucket/object").is_none());
        assert!(parse("gsutil_stat", "gs://bucket").is_none());
    }
}

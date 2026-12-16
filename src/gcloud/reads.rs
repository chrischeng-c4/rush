//! Issue 022c. Read grammars and service-specific paging defaults for the
//! second Cloud SDK batch. RPCs carry identifiers, never an API URL or verb.
mod catalog;
use super::{identifier, LoadedConfig};
use crate::google::{field, Args, Fields};
use crate::ipc::Json;

pub(super) struct Query<'a> {
    kind: &'static str,
    location: Option<&'a str>,
    name: Option<&'a str>,
    limit: Option<i64>,
    logs: Option<Logs<'a>>,
    mode: Option<&'static str>,
}
struct Logs<'a> {
    filter: &'a str,
    order: &'a str,
    seconds: i64,
}

fn duration(s: &str) -> Option<i64> {
    let unit = s.chars().last()?;
    let mul = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86400,
        _ => return None,
    };
    let digits = &s[..s.len() - 1];
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits
        .parse::<i64>()
        .ok()?
        .checked_mul(mul)
        .filter(|s| (1..=31_536_000).contains(s))
}

pub(super) fn limit(s: &str) -> Option<i64> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok().filter(|v| *v > 0)
}

pub(super) fn parse<'a>(words: &[&'a str], a: &mut Args<'a>) -> Option<Query<'a>> {
    let mut logs = None;
    let (kind, location, name) = match words {
        ["compute", "instances", "list"] => ("compute.instances.list", a.take(&["--zones"]), None),
        ["compute", "instances", "describe", name] => (
            "compute.instances.describe",
            a.take(&["--zone"]),
            Some(*name),
        ),
        ["builds", "list"] => ("builds.list", a.take(&["--region"]), None),
        ["builds", "describe", name] => ("builds.describe", a.take(&["--region"]), Some(*name)),
        ["artifacts", "repositories", "list"] => {
            ("artifacts.repositories.list", a.take(&["--location"]), None)
        }
        ["iam", "service-accounts", "list"] => ("iam.service-accounts.list", None, None),
        ["logging", "read", rest @ ..] if rest.len() <= 1 => {
            let filter = rest.first().copied().unwrap_or("");
            let order = a.take(&["--order"]).unwrap_or("desc");
            if !matches!(order, "desc" | "asc") || filter.len() > 20_000 || filter.contains('\0') {
                return None;
            }
            logs = Some(Logs {
                filter,
                order,
                seconds: duration(a.take(&["--freshness"]).unwrap_or("1d"))?,
            });
            ("logging.read", None, None)
        }
        _ => return catalog::parse(words, a),
    };
    if location.into_iter().chain(name).any(|s| !identifier(s)) {
        return None;
    }
    let limit = if kind.ends_with(".list") || logs.is_some() {
        match a.take(&["--limit"]) {
            Some(n) => Some(limit(n)?),
            None => None,
        }
    } else {
        None
    };
    Some(Query {
        kind,
        location,
        name,
        limit,
        logs,
        mode: None,
    })
}

impl Query<'_> {
    pub(super) fn fields(self, out: &mut Fields, cfg: &LoadedConfig) -> Option<()> {
        field(out, "kind", self.kind);
        let project = cfg.property("core", "project").filter(|s| identifier(s))?;
        field(out, "project", project);
        let location = match self.kind {
            "compute.instances.describe" => {
                Some(self.location.or_else(|| cfg.property("compute", "zone"))?)
            }
            "builds.list" | "builds.describe" => Some(
                self.location
                    .or_else(|| cfg.property("builds", "region"))
                    .unwrap_or("global"),
            ),
            "artifacts.repositories.list" => self
                .location
                .or_else(|| cfg.property("artifacts", "location"))
                .filter(|s| *s != "all"),
            _ => catalog::location(self.kind, self.location, cfg)?,
        };
        if let Some(loc) = location {
            if !identifier(loc) {
                return None;
            }
            field(out, "location", loc)
        }
        if let Some(name) = self.name {
            field(out, "name", name)
        }
        if let Some(n) = self.limit {
            out.push(("limit".into(), Json::Int(n)))
        }
        if let Some(mode) = self.mode {
            field(out, "mode", mode)
        }
        if let Some(logs) = self.logs {
            field(out, "log_filter", logs.filter);
            field(out, "order", logs.order);
            out.push(("freshness".into(), Json::Int(logs.seconds)))
        }
        Some(())
    }
}

#[cfg(target_os = "macos")]
pub(super) use daemon::{execute, known};

#[cfg(target_os = "macos")]
mod daemon {
    use super::*;
    use crate::google::http::{encode, Api, Error, Response};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    pub(in crate::gcloud) fn known(kind: &str) -> bool {
        matches!(
            kind,
            "compute.instances.list"
                | "compute.instances.describe"
                | "builds.list"
                | "builds.describe"
                | "artifacts.repositories.list"
                | "iam.service-accounts.list"
                | "logging.read"
        ) || catalog::known(kind)
    }

    fn aggregate(
        api: &mut Api<'_>,
        base: &str,
        limit: usize,
        page_size: usize,
        filter: Option<&crate::gcloud::output::Filter>,
    ) -> Response<Json> {
        let mut out = Vec::new();
        let mut links = std::collections::HashSet::new();
        let mut cursor = String::new();
        let mut matched = 0;
        let take = if filter.is_some() {
            page_size
        } else {
            page_size.min(limit)
        };
        let url =
            format!("{base}/aggregated/instances?alt=json&includeAllScopes=True&maxResults={take}");
        loop {
            let page = api.page(&format!("{url}{cursor}"), &mut out)?;
            if page.get("unreachables").is_some() {
                return Err(Error::invalid());
            }
            if let Some(items) = page.get("items") {
                for (_, scope) in items.as_object().ok_or_else(Error::invalid)? {
                    if let Some(warning) = scope.get("warning") {
                        if warning.get_str("code") != Some("NO_RESULTS_ON_PAGE") {
                            return Err(Error::invalid());
                        }
                        continue;
                    }
                    let instances = scope
                        .get("instances")
                        .and_then(Json::as_array)
                        .ok_or_else(Error::invalid)?;
                    for instance in instances {
                        let link = instance.get_str("selfLink").ok_or_else(Error::invalid)?;
                        if !links.insert(link.to_owned()) {
                            continue;
                        }
                        let include = match filter {
                            Some(predicate) => {
                                predicate.matches(instance).ok_or_else(Error::invalid)?
                            }
                            None => true,
                        };
                        // Look one match ahead, retaining the input so the
                        // client distinguishes no matches from no rows.
                        if include {
                            if matched == limit {
                                return Ok(Json::Array(out));
                            }
                            matched += 1;
                        }
                        out.push(instance.clone());
                    }
                }
            }
            let Some(next) = page.get("nextPageToken") else {
                break;
            };
            let next = next.as_str().ok_or_else(Error::invalid)?;
            if next.is_empty() {
                break;
            }
            api.remember(next)?;
            cursor = format!("&pageToken={}", encode(next));
        }
        Ok(Json::Array(out))
    }

    fn repositories(
        api: &mut Api<'_>,
        origin: &str,
        project: &str,
        loc: Option<&str>,
        limit: usize,
        status: &mut String,
    ) -> Response<Json> {
        let locations = if let Some(loc) = loc {
            vec![loc.to_owned()]
        } else {
            let path = format!("{origin}/v1beta2/projects/{project}/locations?alt=json");
            api.list(&path, "locations")?
                .iter()
                .map(|s| {
                    s.get_str("locationId")
                        .filter(|loc| identifier(loc))
                        .map(str::to_owned)
                        .ok_or_else(Error::invalid)
                })
                .collect::<Response<Vec<_>>>()?
        };
        // The SDK does not print this until location discovery succeeds.
        let scope = loc.map_or_else(
            || "across all locations".into(),
            |s| format!("location {s}"),
        );
        *status = format!("Listing items under project {project}, {scope}.\n\n");
        let mut rows = Vec::new();
        for loc in locations {
            let url = format!(
                "{origin}/v1/projects/{project}/locations/{}/repositories?alt=json",
                encode(&loc)
            );
            rows.extend(api.list(&url, "repositories")?);
        }
        rows.truncate(limit);
        Ok(Json::Array(rows))
    }

    fn timestamp(now: Duration, age: u64) -> Option<String> {
        let since = now.checked_sub(Duration::from_secs(age))?;
        let time = since.as_secs() as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if unsafe { libc::gmtime_r(&time, &mut tm) }.is_null() {
            return None;
        }
        Some(format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec,
            since.subsec_micros()
        ))
    }

    fn query(req: &Json, project: &str, now: Duration) -> Option<Fields> {
        let order = req.get_str("order")?;
        let filter = req.get_str("log_filter")?;
        let seconds = req.get_u64("freshness")?;
        if !matches!(order, "asc" | "desc")
            || !(1..=31_536_000).contains(&seconds)
            || filter.len() > 20_000
        {
            return None;
        }
        let mut parts = Vec::new();
        if order == "desc" && !filter.contains("timestamp") {
            parts.push(format!("timestamp>=\"{}\"", timestamp(now, seconds)?))
        }
        if !filter.is_empty() {
            parts.push(filter.to_owned())
        }
        let mut fields = vec![(
            "resourceNames".into(),
            Json::Array(vec![Json::Str(format!("projects/{project}"))]),
        )];
        if !parts.is_empty() {
            field(&mut fields, "filter", &parts.join(" AND "))
        }
        field(&mut fields, "orderBy", &format!("timestamp {order}"));
        Some(fields)
    }

    fn logging(api: &mut Api<'_>, base: &str, fields: Fields, limit: usize) -> Response<Json> {
        let mut rows = Vec::new();
        let mut cursor = None;
        loop {
            let mut request = fields.clone();
            request.push((
                "pageSize".into(),
                Json::Int(1000.min(limit - rows.len()) as i64),
            ));
            if let Some(token) = cursor.take() {
                request.push(("pageToken".into(), Json::Str(token)))
            }
            let page = api.log_page(base, &Json::Object(request), &mut rows)?;
            if let Some(entries) = page.get("entries") {
                rows.extend_from_slice(entries.as_array().ok_or_else(Error::invalid)?);
            }
            if rows.len() >= limit {
                rows.truncate(limit);
                break;
            }
            let Some(next) = page.get("nextPageToken") else {
                break;
            };
            let next = next.as_str().ok_or_else(Error::invalid)?;
            if next.is_empty() {
                break;
            }
            api.remember(next)?;
            cursor = Some(next.into())
        }
        Ok(Json::Array(rows))
    }

    pub(in crate::gcloud) fn execute(
        kind: &str,
        req: &Json,
        base: Option<&str>,
        api: &mut Api<'_>,
        status: &mut String,
    ) -> Option<Response<Json>> {
        let project = req.get_str("project").filter(|s| identifier(s))?;
        let p = encode(project);
        let loc = req.get_str("location");
        if loc.is_some_and(|s| !identifier(s)) {
            return None;
        }
        let name = || req.get_str("name").filter(|s| identifier(s)).map(encode);
        let limit = match req.get("limit") {
            Some(_) => usize::try_from(req.get_u64("limit").filter(|v| *v > 0)?).ok()?,
            None if kind == "builds.list" => 50,
            None => usize::MAX,
        };
        Some(match kind {
            "compute.instances.list" | "compute.instances.describe" => {
                let page_size = match req.get("compute_page_size") {
                    Some(_) => usize::try_from(
                        req.get_u64("compute_page_size")
                            .filter(|n| (1..=500).contains(n))?,
                    )
                    .ok()?,
                    None => 500,
                };
                let endpoint = base.unwrap_or("https://compute.googleapis.com");
                let root = format!("{endpoint}/compute/v1/projects/{p}");
                if kind.ends_with(".describe") {
                    api.get(&format!(
                        "{root}/zones/{}/instances/{}?alt=json",
                        encode(loc?),
                        name()?
                    ))
                } else if let Some(zone) = loc {
                    let url = format!(
                        "{root}/zones/{}/instances?alt=json&maxResults={}",
                        encode(zone),
                        limit.min(page_size)
                    );
                    api.list_up_to(&url, "items", limit.saturating_add(1))
                        .map(|mut rows| {
                            if rows.is_empty() {
                                status.push_str(crate::gcloud::errors::EMPTY_ZONE);
                            }
                            rows.truncate(limit);
                            Json::Array(rows)
                        })
                } else {
                    let (bound, filter) =
                        match (req.get("compute_filter"), req.get("compute_match_limit")) {
                            (None, None) => (limit, None),
                            (Some(expr), Some(n)) if limit == usize::MAX => {
                                let matched =
                                    usize::try_from(n.as_i64().filter(|n| *n > 0)?).ok()?;
                                let predicate =
                                    crate::gcloud::output::Filter::local(expr.as_str()?)?;
                                (matched, Some(predicate))
                            }
                            _ => return None,
                        };
                    aggregate(api, &root, bound, page_size, filter.as_ref())
                }
            }
            "builds.list" | "builds.describe" => {
                let origin = base.unwrap_or("https://cloudbuild.googleapis.com");
                let root = format!("{origin}/v1/projects/{p}/locations/{}/builds", encode(loc?));
                if kind.ends_with(".describe") {
                    api.get(&format!("{root}/{}?alt=json", name()?))
                } else {
                    api.list_up_to(&format!("{root}?alt=json&pageSize=20"), "builds", limit)
                        .map(Json::Array)
                }
            }
            "artifacts.repositories.list" => {
                let origin = base.unwrap_or("https://artifactregistry.googleapis.com");
                repositories(api, origin, &p, loc, limit, status)
            }
            "iam.service-accounts.list" => {
                let origin = base.unwrap_or("https://iam.googleapis.com");
                let url = format!("{origin}/v1/projects/{p}/serviceAccounts?alt=json");
                api.list_sized(&url, "accounts", limit, 100)
                    .map(Json::Array)
            }
            "logging.read" => {
                let fields = query(
                    req,
                    project,
                    SystemTime::now().duration_since(UNIX_EPOCH).ok()?,
                )?;
                logging(
                    api,
                    base.unwrap_or("https://logging.googleapis.com"),
                    fields,
                    limit,
                )
            }
            _ => return catalog::request(kind, req, base, api, status, limit),
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn logging_freshness_is_utc_and_respects_the_user_filter() {
            let now = Duration::new(86_401, 123456789);
            assert_eq!(
                timestamp(now, 86_400).unwrap(),
                "1970-01-01T00:00:01.123456Z"
            );
            assert_eq!(timestamp(now, 86_402), None);
            let make = |order: &str, s: &str, seconds: i64| {
                let mut fields = vec![("freshness".into(), Json::Int(seconds))];
                field(&mut fields, "order", order);
                field(&mut fields, "log_filter", s);
                query(&Json::Object(fields), "demo", now).map(Json::Object)
            };
            let result = make("desc", "severity=ERROR", 86400).unwrap();
            assert_eq!(
                result.get_str("filter"),
                Some(r#"timestamp>="1970-01-01T00:00:01.123456Z" AND severity=ERROR"#)
            );
            assert_eq!(result.get_str("orderBy"), Some("timestamp desc"));
            let explicit = r#"timestamp>="2026-01-01T00:00:00Z""#;
            assert_eq!(
                make("desc", explicit, 1).unwrap().get_str("filter"),
                Some(explicit)
            );
            assert!(make("asc", "", 1).unwrap().get("filter").is_none());
            assert_eq!(
                make("asc", "hello", 60).unwrap().get_str("filter"),
                Some("hello")
            );
            for (order, age) in [("other", 1), ("desc", 0), ("asc", 31_536_001)] {
                assert!(make(order, "", age).is_none())
            }
        }

        #[test]
        fn malformed_rpc_fields_never_select_an_endpoint() {
            let mut c = crate::curl_ffi::CurlClient::new().unwrap();
            let mut api = Api::new(&mut c, vec![]);
            for (kind, req) in [
                ("not-an-operation", r#"{"project":"p"}"#),
                (
                    "compute.instances.list",
                    r#"{"project":"p","location":".."}"#,
                ),
                (
                    "compute.instances.describe",
                    r#"{"project":"p","name":"one"}"#,
                ),
                (
                    "builds.list",
                    r#"{"project":"p","location":"global","limit":-1}"#,
                ),
                ("iam.service-accounts.list", r#"{"project":"../etc"}"#),
                ("artifacts.repositories.list", r#"{"location":"west"}"#),
                (
                    "logging.read",
                    r#"{"project":"p","order":"bad","log_filter":"","freshness":1}"#,
                ),
            ] {
                assert!(
                    execute(
                        kind,
                        &Json::parse(req).unwrap(),
                        None,
                        &mut api,
                        &mut String::new()
                    )
                    .is_none(),
                    "{kind}"
                );
            }
            for invalid in [
                "https://example.invalid",
                "https://logging.googleapis.com/other",
                "http://127.0.0.1:80/nested",
            ] {
                assert!(api.log_page(invalid, &Json::Null, &mut Vec::new()).is_err());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durations_and_limits_do_not_wrap() {
        for (s, want) in [
            ("1s", 1),
            ("4m", 240),
            ("2h", 7200),
            ("1d", 86400),
            ("365d", 31536000),
        ] {
            assert_eq!(duration(s), Some(want));
        }
        for bad in [
            "",
            "2.0m",
            "1h30m",
            "123",
            "367d",
            "0s",
            "-4s",
            "9223372036854775807d",
            "2秒",
        ] {
            assert!(duration(bad).is_none(), "{bad}")
        }
        for bad in ["0", "", "-1", "2.5", "18446744073709551615"] {
            assert!(limit(bad).is_none(), "{bad}")
        }
    }
}

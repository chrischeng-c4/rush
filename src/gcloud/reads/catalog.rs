//! Google Cloud resource metadata. The route and response collection are
//! constants, independent of RPC input. Secret payload access is not a route.
use super::{Args, LoadedConfig, Query};

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Method {
    command: &'static str,
    host: &'static str,
    path: &'static str,
    collection: &'static str,
    query: &'static str,
}

const fn get(
    command: &'static str,
    host: &'static str,
    path: &'static str,
    collection: &'static str,
    query: &'static str,
) -> Method {
    Method {
        command,
        host,
        path,
        collection,
        query,
    }
}

// An empty collection selects a single resource. {loc} and {id} identify
// exactly one path component each. No RPC can supply a URL or a suffix.
#[rustfmt::skip]
const METHODS: &[Method] = &[
    get("sql.instances.list", "sqladmin", "sql/v1beta4/projects/{p}/instances", "items", "maxResults=1000"),
    get("sql.instances.describe", "sqladmin", "sql/v1beta4/projects/{p}/instances/{id}", "", ""),
    get("pubsub.topics.list", "pubsub", "v1/projects/{p}/topics", "topics", ""),
    get("pubsub.topics.describe", "pubsub", "v1/projects/{p}/topics/{id}", "", ""),
    get("pubsub.subscriptions.list", "pubsub", "v1/projects/{p}/subscriptions", "subscriptions", ""),
    get("pubsub.subscriptions.describe", "pubsub", "v1/projects/{p}/subscriptions/{id}", "", ""),
    get("secrets.list", "secretmanager", "v1/projects/{p}/secrets", "secrets", "pageSize=100"),
    get("secrets.describe", "secretmanager", "v1/projects/{p}/secrets/{id}", "", ""),
    get("secrets.versions.list", "secretmanager", "v1/projects/{p}/secrets/{id}/versions", "versions", "pageSize=0"),
    get("dns.managed-zones.list", "dns", "dns/v1/projects/{p}/managedZones", "managedZones", "maxResults=100"),
    get("dns.managed-zones.describe", "dns", "dns/v1/projects/{p}/managedZones/{id}", "", ""),
    get("scheduler.jobs.list", "cloudscheduler", "v1/projects/{p}/locations/{loc}/jobs", "jobs", ""),
    get("scheduler.jobs.describe", "cloudscheduler", "v1/projects/{p}/locations/{loc}/jobs/{id}", "", ""),
    get("ai.models.list", "aiplatform", "v1/projects/{p}/locations/{loc}/models", "models", "pageSize=100"),
    get("services.list", "serviceusage", "v1/projects/{p}/services", "services", "pageSize=200"),
    get("functions.list", "cloudfunctions", "v2/projects/{p}/locations/{loc}/functions", "functions", "pageSize=100"),
    get("functions.describe", "cloudfunctions", "v2/projects/{p}/locations/{loc}/functions/{id}", "", ""),
];

pub(super) fn parse<'a>(words: &[&'a str], args: &mut Args<'a>) -> Option<Query<'a>> {
    let method = METHODS.iter().find(|m| {
        let count = m.command.split('.').count();
        words.len() == count + usize::from(m.path.contains("{id}"))
            && m.command.split('.').eq(words[..count].iter().copied())
    })?;
    let mut mode = None;
    let loc = match method.command {
        "ai.models.list" => args.take(&["--region"]),
        "scheduler.jobs.list" | "scheduler.jobs.describe" => Some(args.take(&["--location"])?),
        "services.list" => {
            if args.take(&["--available"]).is_some() {
                mode = Some("available")
            } else {
                args.take(&["--enabled"]);
            }
            None
        }
        "functions.list" | "functions.describe" => {
            if args.take(&["--v2"]).is_some() {
                mode = Some("v2")
            };
            if method.command == "functions.list" {
                args.take(&["--regions"])
            } else {
                args.take(&["--region"])
            }
        }
        _ => None,
    };
    let name = if method.path.contains("{id}") {
        Some(*words.last()?)
    } else {
        None
    };
    if name.into_iter().chain(loc).any(|v| !super::identifier(v)) {
        return None;
    }
    let limit = if !method.collection.is_empty() {
        match args.take(&["--limit"]) {
            Some(s) => Some(super::limit(s)?),
            None => None,
        }
    } else {
        None
    };
    Some(Query {
        kind: method.command,
        name,
        location: loc,
        limit,
        logs: None,
        mode,
    })
}

pub(super) fn location<'a>(
    kind: &str,
    explicit: Option<&'a str>,
    cfg: &'a LoadedConfig,
) -> Option<Option<&'a str>> {
    if kind.starts_with("functions.") && cfg.property("functions", "gen2").is_some() {
        return None;
    }
    let location = match kind {
        "ai.models.list" => Some(explicit.or_else(|| cfg.property("ai", "region"))?),
        "functions.list" => Some(explicit.unwrap_or("-")),
        "functions.describe" => Some(explicit.or_else(|| cfg.property("functions", "region"))?),
        _ => explicit,
    };
    Some(location)
}

#[cfg(target_os = "macos")]
pub(super) use daemon::{known, request};

#[cfg(target_os = "macos")]
mod daemon {
    use super::*;
    use crate::gcloud::identifier;
    use crate::google::http::{encode, Api, Error, Response};
    use crate::ipc::Json;
    use std::fmt::Write;

    pub(in crate::gcloud::reads) fn known(kind: &str) -> bool {
        METHODS.iter().any(|m| m.command == kind)
    }

    fn ai_origin(loc: &str) -> Option<String> {
        if loc.is_empty()
            || !loc
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
        Some(if loc == "us" {
            "https://aiplatform.us.rep.googleapis.com".to_string()
        } else {
            format!("https://{loc}-aiplatform.googleapis.com")
        })
    }

    fn functions(
        api: &mut Api<'_>,
        origin: &str,
        path: &str,
        loc: &str,
        v2: bool,
        limit: usize,
    ) -> Response<Json> {
        let url = format!("{origin}/{path}?alt=json");
        let legacy = format!("{origin}/{}?alt=json", path.replacen("v2/", "v1/", 1));
        if !path.ends_with("/functions") {
            let item = api.get(&url)?;
            if v2 || item.get_str("environment") == Some("GEN_2") {
                if item.get("stateMessages").is_some() {
                    return Err(Error::invalid());
                }
                return Ok(item);
            }
            return api.get(&legacy);
        }
        let count = limit.min(100);
        if v2 {
            return api
                .list_up_to(&format!("{url}&pageSize={count}"), "functions", limit)
                .map(Json::Array);
        }
        let prefix = legacy
            .split_once("/locations/")
            .ok_or_else(Error::invalid)?
            .0;
        let locations = api.list(
            &format!("{prefix}/locations?alt=json&pageSize=100"),
            "locations",
        )?;
        let mut rows = api.list_up_to(
            &format!("{url}&filter=environment%3D%22GEN_2%22&pageSize={count}"),
            "functions",
            limit,
        )?;
        if rows.len() < limit
            && (loc == "-"
                || locations
                    .iter()
                    .any(|s| s.get_str("locationId") == Some(loc)))
        {
            rows.extend(api.list_up_to(
                &format!("{legacy}&pageSize={count}"),
                "functions",
                limit - rows.len(),
            )?);
        }
        Ok(Json::Array(rows))
    }

    pub(in crate::gcloud::reads) fn request(
        kind: &str,
        req: &Json,
        base: Option<&str>,
        api: &mut Api<'_>,
        status: &mut String,
        limit: usize,
    ) -> Option<Response<Json>> {
        let m = METHODS.iter().find(|m| m.command == kind)?;
        let part = |key| req.get_str(key).filter(|v| identifier(v)).map(encode);
        let mut path = m.path.replace("{p}", &part("project")?);
        if path.contains("{id}") {
            path = path.replace("{id}", &part("name")?)
        }
        if path.contains("{loc}") {
            path = path.replace("{loc}", &part("location")?)
        }
        let origin = if m.host == "aiplatform" {
            let production = ai_origin(req.get_str("location")?)?;
            let url = base.unwrap_or(&production).to_owned();
            *status = format!("Using endpoint [{url}/]\n");
            url
        } else {
            base.map(str::to_string)
                .unwrap_or_else(|| format!("https://{}.googleapis.com", m.host))
        };
        let mode = req.get_str("mode");
        if m.host == "cloudfunctions" {
            return Some(functions(
                api,
                &origin,
                &path,
                req.get_str("location")?,
                mode == Some("v2"),
                limit,
            ));
        }
        let mut url = format!("{origin}/{path}?alt=json");
        if m.host == "serviceusage" && mode != Some("available") {
            url += "&filter=state%3AENABLED";
        }
        if let Some((k, n)) = m.query.split_once('=') {
            let page = n.parse::<usize>().ok()?.min(limit);
            let _ = write!(url, "&{k}={page}");
        }
        Some(if m.collection.is_empty() {
            api.get(&url)
        } else {
            api.list_up_to(&url, m.collection, limit).map(Json::Array)
        })
    }

    #[cfg(test)]
    #[test]
    fn regional_endpoint_never_accepts_other_hosts() {
        assert_eq!(
            ai_origin("us").unwrap(),
            "https://aiplatform.us.rep.googleapis.com"
        );
        assert_eq!(
            ai_origin("us-east1").unwrap(),
            "https://us-east1-aiplatform.googleapis.com"
        );
        for invalid in ["", "x.invalid", "x@foo", "../west", "us:443", "user?"] {
            assert!(ai_origin(invalid).is_none())
        }
    }
}

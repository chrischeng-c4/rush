//! The audits of the SEO category that need no axe-core (027 section 7.4).
//!
//! Ported from Lighthouse 13.9.1 (`core/audits/audit.js`, `core/audits/seo/*.js` and
//! `Runner._runAudit` of `core/runner.js`), Apache-2.0, Copyright 2016-2020 Google LLC;
//! rewritten in Rust for rush.

use super::data::{self, Data};
use super::date::{self, Zone};
use super::js;
use super::network::{self, Request};
use super::report::{failure, is_error, Failure, Texts};
use super::robots::Robots;
use super::url::Url;
use crate::ipc::Json;
use std::collections::HashSet;

/// The audits that rush can run.
pub(super) const IDS: [&str; 9] = [
    "canonical",
    "crawlable-anchors",
    "hreflang",
    "http-status-code",
    "is-crawlable",
    "link-text",
    "meta-description",
    "robots-txt",
    "structured-data",
];

/// What an audit finds.
#[derive(Default)]
struct Product {
    passes: bool,
    not_applicable: bool,
    display: Option<Json>,
    explanation: Option<Json>,
    warnings: Option<Json>,
    details: Option<Json>,
}

impl Product {
    fn new(passes: bool) -> Product {
        Product {
            passes,
            ..Product::default()
        }
    }

    fn not_applicable() -> Product {
        Product {
            not_applicable: true,
            ..Product::new(true)
        }
    }

    fn explained(explanation: Json) -> Product {
        Product {
            explanation: Some(explanation),
            ..Product::new(false)
        }
    }
}

fn string(text: impl Into<String>) -> Json {
    Json::Str(text.into())
}

fn object<const N: usize>(entries: [(&str, Json); N]) -> Json {
    Json::Object(entries.map(|(key, value)| (key.into(), value)).into())
}

/// `Runner._runAudit`: the result of one audit, with messages that are not localized yet.
pub(super) fn run(id: &str, artifacts: &Json, texts: &Texts) -> Json {
    let null = Json::Null;
    let meta = texts
        .data
        .get("audits")
        .and_then(|audits| audits.get(id))
        .unwrap_or(&null);
    let product = required(id, meta, artifacts, texts).and_then(|()| {
        let product = match id {
            "canonical" => canonical(artifacts, texts),
            "crawlable-anchors" => Ok(crawlable_anchors(artifacts, texts)),
            "hreflang" => hreflang(artifacts, texts),
            "http-status-code" => http_status_code(artifacts),
            "is-crawlable" => is_crawlable(artifacts, texts),
            "link-text" => Ok(link_text(artifacts, texts)),
            "meta-description" => Ok(meta_description(artifacts, texts)),
            "robots-txt" => Ok(robots_txt(artifacts, texts)),
            _ => Ok(Product::default()),
        };
        product.map_err(|message| Failure {
            stack: Some(format!("Error: {message}")),
            message: string(message),
        })
    });

    let given = meta.get_str("scoreDisplayMode").unwrap_or("binary");
    let (mode, product, error) = match product {
        Ok(product) if product.not_applicable => ("notApplicable", product, None),
        Ok(product) => (given, product, None),
        Err(error) => ("error", Product::default(), Some(error)),
    };
    let score = (mode == "binary").then_some(product.passes);
    let title = match score {
        Some(false) => meta.get("failureTitle").or_else(|| meta.get("title")),
        _ => meta.get("title"),
    };
    let (message, stack) = match error {
        Some(error) => (Some(error.message), error.stack.map(string)),
        None => (None, None),
    };
    let fields = [
        ("id", Some(string(id))),
        ("title", title.cloned()),
        ("description", meta.get("description").cloned()),
        (
            "score",
            Some(score.map_or(Json::Null, |passes| Json::Int(passes.into()))),
        ),
        ("scoreDisplayMode", Some(string(mode))),
        ("displayValue", product.display),
        ("explanation", product.explanation),
        ("errorMessage", message),
        ("errorStack", stack),
        ("warnings", product.warnings),
        ("details", product.details),
    ];
    Json::Object(
        fields
            .into_iter()
            .filter_map(|(key, value)| Some((key.into(), value?)))
            .collect(),
    )
}

/// The page did not load, or an artifact is missing or is an error.
fn required(id: &str, meta: &Json, artifacts: &Json, texts: &Texts) -> Result<(), Failure> {
    if let Some(error) = artifacts
        .get("PageLoadError")
        .and_then(|e| failure(e, texts))
    {
        return Err(error);
    }
    let names = meta.get("requiredArtifacts").and_then(Json::as_array);
    for name in names.unwrap_or_default().iter().filter_map(Json::as_str) {
        let artifact = artifacts.get(name);
        let (code, cause) = match artifact {
            None => ("MISSING_REQUIRED_ARTIFACT", false),
            Some(artifact) if !is_usable(id, name, artifact) => {
                let message = format!("the artifact {name} does not have its data");
                return Err(Failure {
                    stack: Some(format!("Error: {message}")),
                    message: string(message),
                });
            }
            Some(artifact) if is_error(artifact) => ("ERRORED_REQUIRED_ARTIFACT", true),
            Some(_) => continue,
        };
        let mut values = vec![("artifactName".to_string(), string(name))];
        let mut stack = format!("LighthouseError: {code}");
        if cause {
            // The message of a `LighthouseError` is its code.
            let said = artifact.and_then(|a| a.get_str("message").or_else(|| a.get_str("code")));
            values.push(("errorMessage".into(), string(said.unwrap_or_default())));
            if let Some(own) = artifact.and_then(|a| a.get_str("stack")) {
                stack = own.into();
            }
        }
        return Err(Failure {
            message: texts.error(code, values),
            stack: Some(stack),
        });
    }
    Ok(())
}

/// Does an artifact have what the audits read? Official Lighthouse throws a `TypeError` later.
fn is_usable(id: &str, name: &str, artifact: &Json) -> bool {
    is_error(artifact)
        || match name {
            "AnchorElements" | "LinkElements" | "MetaElements" => artifact.as_array().is_some(),
            // Its content is read only after a good answer.
            "RobotsTxt" if id == "robots-txt" => {
                let status = artifact.get_f64("status").unwrap_or(0.0);
                artifact.get("content").is_some()
                    || status == 0.0
                    || status >= 400.0
                    || !text(artifact, "errorMessage").is_empty()
            }
            _ => true,
        }
}

fn items<'a>(artifacts: &'a Json, name: &str) -> &'a [Json] {
    artifacts
        .get(name)
        .and_then(Json::as_array)
        .unwrap_or_default()
}

/// A text that may be missing.
fn text<'a>(item: &'a Json, key: &str) -> &'a str {
    item.get_str(key).unwrap_or_default()
}

fn heading(key: &str, kind: &str, label: Json) -> Json {
    object([
        ("key", string(key)),
        ("valueType", string(kind)),
        ("label", label),
    ])
}

fn table(headings: Vec<Json>, items: Vec<Json>) -> Json {
    object([
        ("type", string("table")),
        ("headings", Json::Array(headings)),
        ("items", Json::Array(items)),
    ])
}

/// `Audit.makeNodeItem`; `snippet` replaces that of the node.
fn node_item(node: Option<&Json>, snippet: Option<String>) -> Json {
    let mut out = vec![("type".to_string(), string("node"))];
    for (key, from) in [
        ("lhId", "lhId"),
        ("path", "devtoolsNodePath"),
        ("selector", "selector"),
        ("boundingRect", "boundingRect"),
        ("snippet", "snippet"),
        ("nodeLabel", "nodeLabel"),
    ] {
        let value = match &snippet {
            Some(snippet) if key == "snippet" => Some(string(snippet.as_str())),
            _ => node.and_then(|node| node.get(from)).cloned(),
        };
        out.extend(value.map(|value| (key.to_string(), value)));
    }
    Json::Object(out)
}

fn canonical(artifacts: &Json, texts: &Texts) -> Result<Product, String> {
    let main = network::main_resource(artifacts)?;
    let base = Url::parse(&main.url).ok_or("Invalid URL")?;
    let explain = |name: &str, values: Vec<(String, Json)>| {
        let id = format!("core/audits/seo/canonical.js | {name}");
        Ok(Product::explained(texts.message(&id, values)))
    };
    let mut seen = HashSet::new();
    let mut absolute: Vec<&str> = Vec::new();
    let mut alternates: Vec<&str> = Vec::new();
    let mut invalid = None;
    let mut relative = None;
    for link in items(artifacts, "LinkElements") {
        if text(link, "source") == "body" {
            continue;
        }
        let (href, raw) = (text(link, "href"), text(link, "hrefRaw"));
        match text(link, "rel") {
            "canonical" if raw.is_empty() => {}
            "canonical" if href.is_empty() || Url::join(raw, "https://example.com").is_none() => {
                invalid = Some(raw);
            }
            "canonical" if Url::parse(raw).is_none() => relative = Some(raw),
            "canonical" if seen.insert(href) => absolute.push(href),
            "alternate" if !href.is_empty() && !text(link, "hreflang").is_empty() => {
                alternates.push(href);
            }
            _ => {}
        }
    }
    if let Some(raw) = invalid {
        return explain("explanationInvalid", vec![("url".into(), string(raw))]);
    }
    if let Some(raw) = relative {
        return explain("explanationRelative", vec![("url".into(), string(raw))]);
    }
    let [only] = absolute[..] else {
        if absolute.is_empty() {
            return Ok(Product::not_applicable());
        }
        let list = string(absolute.join(", "));
        return explain("explanationConflict", vec![("urlList".into(), list)]);
    };
    let url = Url::parse(only).ok_or("Invalid URL")?;
    let (from, to) = (base.href(), url.href());
    if from != to && alternates.contains(&from.as_str()) && alternates.contains(&to.as_str()) {
        return explain(
            "explanationPointsElsewhere",
            vec![("url".into(), string(from))],
        );
    }
    if url.origin() == base.origin() && url.pathname() == "/" && base.pathname() != "/" {
        return explain("explanationRoot", Vec::new());
    }
    Ok(Product::new(true))
}

/// Attributes that mean nothing without `href`.
const HREF_ATTRIBUTES: [&str; 7] = [
    "target",
    "download",
    "ping",
    "rel",
    "hreflang",
    "type",
    "referrerpolicy",
];

fn crawlable_anchors(artifacts: &Json, texts: &Texts) -> Product {
    let page = artifacts
        .get("URL")
        .and_then(|urls| urls.get_str("finalDisplayedUrl"))
        .unwrap_or_default();
    let fails = |anchor: &Json| {
        let raw: String = text(anchor, "rawHref")
            .chars()
            .filter(|c| !js::is_space(*c))
            .collect();
        if !js::trim(text(anchor, "role")).is_empty()
            || raw.starts_with("mailto:")
            || (raw.is_empty() && !text(anchor, "id").is_empty())
        {
            return false;
        }
        if raw.starts_with("file:") {
            return true;
        }
        if !js::trim(text(anchor, "name")).is_empty() {
            return false;
        }
        let has = |name: &str| {
            items(anchor, "attributeNames")
                .iter()
                .any(|a| a.as_str() == Some(name))
        };
        if !has("href") && !HREF_ATTRIBUTES.iter().any(|name| has(name)) {
            // A placeholder, unless something happens on a click.
            return !items(anchor, "listeners").is_empty();
        }
        anchor.get_str("href") == Some("")
            || raw.contains("javascript:void(0")
            || raw.contains("javascript:void0")
            || Url::join(&raw, page).is_none()
    };
    let failing: Vec<Json> = items(artifacts, "AnchorElements")
        .iter()
        .filter(|anchor| fails(anchor))
        .map(|anchor| object([("node", node_item(anchor.get("node"), None))]))
        .collect();
    let label = texts.message(
        "core/audits/seo/crawlable-anchors.js | columnFailingLink",
        Vec::new(),
    );
    Product {
        details: Some(table(vec![heading("node", "node", label)], failing.clone())),
        ..Product::new(failing.is_empty())
    }
}

/// `isValidLang` of axe-core: a code of two or three letters. `codes` is `Data::Langs`.
fn is_language(lang: &str, codes: &str) -> bool {
    // axe-core fills a code of two letters up with this sign.
    let lang = lang
        .strip_suffix('`')
        .filter(|l| l.len() == 2)
        .unwrap_or(lang);
    if !lang.bytes().all(|b| b.is_ascii_lowercase()) || !(2..=3).contains(&lang.len()) {
        return false;
    }
    let (start, third) = lang.split_at(2);
    let third = if third.is_empty() { "." } else { third };
    codes
        .lines()
        .filter_map(|line| line.split_once(' '))
        .any(|(two, thirds)| {
            two == start && thirds.contains(third) && (third == "." || thirds != ".")
        })
}

fn hreflang(artifacts: &Json, texts: &Texts) -> Result<Product, String> {
    let codes = data::text(Data::Langs)?;
    let mut failing = Vec::new();
    for link in items(artifacts, "LinkElements") {
        let (lang, raw, source) = (
            text(link, "hreflang"),
            text(link, "hrefRaw"),
            text(link, "source"),
        );
        if text(link, "rel") != "alternate" || lang.is_empty() {
            continue;
        }
        let mut reasons = Vec::new();
        let mut reason = |name: &str| {
            let id = format!("core/audits/seo/hreflang.js | {name}");
            reasons.push(object([("reason", texts.message(&id, Vec::new()))]));
        };
        // Only the language is checked, not the script or the region.
        let language = lang.split('-').next().unwrap_or_default().to_lowercase();
        if lang.to_lowercase() != "x-default" && !is_language(&language, &codes) {
            reason("unexpectedLanguage");
        }
        let lower = raw.to_lowercase();
        if !lower.starts_with("http:") && !lower.starts_with("https:") {
            reason("notFullyQualified");
        }
        if reasons.is_empty() {
            continue;
        }
        let source = match source {
            "head" => {
                let snippet =
                    format!("<link rel=\"alternate\" hreflang=\"{lang}\" href=\"{raw}\" />");
                let node = link.get("node").filter(|node| **node != Json::Null);
                node_item(node, Some(snippet))
            }
            "headers" => string(format!(
                "Link: <{raw}>; rel=\"alternate\"; hreflang=\"{lang}\""
            )),
            _ => continue,
        };
        failing.push(object([
            ("source", source),
            (
                "subItems",
                object([
                    ("type", string("subitems")),
                    ("items", Json::Array(reasons)),
                ]),
            ),
        ]));
    }
    let heading = object([
        ("key", string("source")),
        ("valueType", string("code")),
        (
            "subItemsHeading",
            object([("key", string("reason")), ("valueType", string("text"))]),
        ),
        ("label", string("")),
    ]);
    let passes = failing.is_empty();
    Ok(Product {
        details: Some(table(vec![heading], failing)),
        ..Product::new(passes)
    })
}

fn http_status_code(artifacts: &Json) -> Result<Product, String> {
    let status = network::main_resource(artifacts)?.status;
    let failed = (400..=599).contains(&status);
    Ok(Product {
        display: failed.then(|| string(status.to_string())),
        ..Product::new(!failed)
    })
}

/// Robots that may have their own rules; `None` is every other one.
const ROBOTS: [Option<&str>; 5] = [
    None,
    Some("Googlebot"),
    Some("bingbot"),
    Some("DuckDuckBot"),
    Some("archive.org_bot"),
];

/// Does a list of directives, without the name of a robot, block the page?
fn blocks(directives: &str, zone: &Zone) -> bool {
    directives.split(',').any(|directive| {
        let directive = directive.to_lowercase();
        let directive = js::trim(&directive);
        directive == "noindex"
            || directive == "none"
            || directive
                .strip_prefix("unavailable_after:")
                .is_some_and(|date| zone.is_past(date, date::now()))
    })
}

/// The robot that a header is for: `googlebot: noindex`.
fn robot_of(header: &str) -> Option<&str> {
    let end = header.find([',', ':'])?;
    let name = &header[..end];
    (header[end..].starts_with(':')
        && !name.is_empty()
        && name.to_lowercase() != "unavailable_after")
        .then_some(name)
}

/// What stops this robot.
fn blocking(
    robot: Option<&str>,
    main: &Request,
    url: &Url,
    metas: &[Json],
    robots: Option<&Robots>,
    robots_url: &Url,
    zone: &Zone,
) -> Vec<Json> {
    let mut out = Vec::new();
    let named = |name: &str| metas.iter().find(|meta| meta.get_str("name") == Some(name));
    let meta = robot
        .and_then(|robot| named(&robot.to_lowercase()))
        .or_else(|| named("robots"));
    if let Some(meta) = meta {
        let content = text(meta, "content");
        if blocks(content, zone) {
            let snippet = format!(
                "<meta name=\"{}\" content=\"{content}\" />",
                text(meta, "name")
            );
            out.push(object([(
                "source",
                node_item(meta.get("node"), Some(snippet)),
            )]));
        }
    }
    for (name, value) in &main.headers {
        if name.to_lowercase() != "x-robots-tag" {
            continue;
        }
        let given = robot_of(value);
        if given.is_some() && given != robot {
            continue;
        }
        let prefix = robot.map(|robot| format!("{robot}:"));
        let directives = prefix
            .and_then(|prefix| value.strip_prefix(prefix.as_str()))
            .unwrap_or(value);
        if blocks(directives, zone) {
            out.push(object([("source", string(format!("{name}: {value}")))]));
        }
    }
    if let Some(robots) = robots.filter(|robots| !robots.is_allowed(url, robot)) {
        // The line is that of the rules for every robot.
        let line = robots.line(url, None).map_or(-1, |line| line as i64);
        out.push(object([(
            "source",
            object([
                ("type", string("source-location")),
                ("url", string(robots_url.href())),
                ("urlProvider", string("network")),
                ("line", Json::Int(line - 1)),
                ("column", Json::Int(0)),
            ]),
        )]));
    }
    out
}

fn is_crawlable(artifacts: &Json, texts: &Texts) -> Result<Product, String> {
    let main = network::main_resource(artifacts)?;
    let robots_url = Url::join("/robots.txt", &main.url).ok_or("Invalid URL")?;
    let url = Url::parse(&main.url).ok_or("Invalid URL")?;
    let robots = artifacts
        .get("RobotsTxt")
        .and_then(|robots| robots.get_str("content"))
        .filter(|content| !content.is_empty())
        .map(|content| Robots::parse(content, &ROBOTS));
    let metas = items(artifacts, "MetaElements");
    let mut generic = Vec::new();
    let mut blocked = Vec::new();
    for robot in ROBOTS {
        let found = blocking(
            robot,
            &main,
            &url,
            metas,
            robots.as_ref(),
            &robots_url,
            &texts.zone,
        );
        if !found.is_empty() {
            blocked.push(robot);
        }
        if robot.is_none() {
            generic = found;
        }
    }
    // One robot that may read the page is enough.
    let passes = blocked.len() < ROBOTS.len();
    let mut warnings = Vec::new();
    if passes && !blocked.is_empty() {
        let names: Vec<&str> = blocked.into_iter().flatten().collect();
        warnings.push(string(format!(
            "The following bot user agents are blocked from crawling: {}. The audit is otherwise \
             passing, because at least one bot was explicitly allowed.",
            names.join(", ")
        )));
    }
    let label = texts.message(
        "core/audits/seo/is-crawlable.js | columnBlockingDirectiveSource",
        Vec::new(),
    );
    let shown = if passes { Vec::new() } else { generic };
    Ok(Product {
        warnings: Some(Json::Array(warnings)),
        details: Some(table(vec![heading("source", "code", label)], shown)),
        ..Product::new(passes)
    })
}

/// A text that is a whole URL says nothing about the link.
fn is_full_url(text: &str) -> bool {
    let lower = text.to_lowercase();
    !text.contains(js::is_space)
        && (lower.starts_with("http://") || lower.starts_with("https://"))
        && Url::parse(text).is_some()
}

fn link_text(artifacts: &Json, texts: &Texts) -> Product {
    let page = artifacts
        .get("URL")
        .and_then(|urls| urls.get_str("finalDisplayedUrl"))
        .unwrap_or_default();
    let words = texts.data.get("linkTexts").and_then(Json::as_object);
    let words = words.unwrap_or_default();
    let fails = |link: &Json| {
        let href = text(link, "href");
        let lower = href.to_lowercase();
        if href.is_empty()
            || text(link, "rel").contains("nofollow")
            || lower.starts_with("javascript:")
            || lower.starts_with("mailto:")
            || network::equal_without_fragments(href, page)
        {
            return false;
        }
        let said = js::trim(text(link, "text"));
        if is_full_url(said) {
            return true;
        }
        let said = said.to_lowercase();
        // The texts of the language of the link, or all of them.
        let lang = text(link, "textLang");
        let lang = (!lang.is_empty()).then(|| lang.split('-').next().unwrap_or_default());
        words
            .iter()
            .filter(|(name, _)| lang.is_none_or(|lang| lang == name))
            .flat_map(|(_, texts)| texts.as_array().unwrap_or_default())
            .any(|text| text.as_str() == Some(said.as_str()))
    };
    let failing: Vec<Json> = items(artifacts, "AnchorElements")
        .iter()
        .filter(|link| fails(link))
        .map(|link| {
            let mut item = vec![
                ("href".to_string(), string(text(link, "href"))),
                ("text".to_string(), string(js::trim(text(link, "text")))),
            ];
            let lang = link.get("textLang").cloned();
            item.extend(lang.map(|lang| ("textLang".to_string(), lang)));
            Json::Object(item)
        })
        .collect();
    let message = |name: &str, values: Vec<(String, Json)>| {
        texts.message(&format!("core/audits/seo/link-text.js | {name}"), values)
    };
    let count = failing.len();
    let headings = vec![
        heading("href", "url", message("columnLinkDestination", Vec::new())),
        heading("text", "text", message("columnLinkText", Vec::new())),
    ];
    Product {
        display: (count > 0).then(|| {
            message(
                "displayValue",
                vec![("itemCount".into(), Json::Int(count as i64))],
            )
        }),
        details: Some(table(headings, failing)),
        ..Product::new(count == 0)
    }
}

fn meta_description(artifacts: &Json, texts: &Texts) -> Product {
    let meta = items(artifacts, "MetaElements")
        .iter()
        .find(|meta| meta.get_str("name") == Some("description"));
    match meta {
        None => Product::new(false),
        Some(meta) if js::trim(text(meta, "content")).is_empty() => {
            Product::explained(texts.message(
                "core/audits/seo/meta-description.js | explanation",
                Vec::new(),
            ))
        }
        Some(_) => Product::new(true),
    }
}

/// `verifyDirective`: what is wrong with a line.
fn directive_error(name: &str, value: &str) -> Option<&'static str> {
    const KNOWN: [&str; 14] = [
        "user-agent",
        "disallow",
        "allow",
        "sitemap",
        "crawl-delay",
        "clean-param",
        "host",
        "request-rate",
        "visit-time",
        "noindex",
        "content-signal",
        "license",
        "agentmap",
        "schemamap",
    ];
    match name {
        _ if !KNOWN.contains(&name) => Some("Unknown directive"),
        "sitemap" => match Url::parse(value) {
            None => Some("Invalid sitemap URL"),
            Some(url) if !["https:", "http:", "ftp:"].contains(&url.protocol().as_str()) => {
                Some("Invalid sitemap URL protocol")
            }
            Some(_) => None,
        },
        "user-agent" if value.is_empty() => Some("No user-agent specified"),
        "allow" | "disallow" if !value.is_empty() && !value.starts_with(['/', '*']) => {
            Some("Pattern should either be empty, start with \"/\" or \"*\"")
        }
        "allow" | "disallow" if value.find('$').is_some_and(|at| at + 1 != value.len()) => {
            Some("\"$\" should only be used at the end of the pattern")
        }
        _ => None,
    }
}

fn robots_txt(artifacts: &Json, texts: &Texts) -> Product {
    let null = Json::Null;
    let robots = artifacts.get("RobotsTxt").unwrap_or(&null);
    let status = robots.get("status").and_then(Json::as_f64).unwrap_or(0.0) as i64;
    let content = robots.get_str("content");
    let message = |name: &str, values: Vec<(String, Json)>| {
        texts.message(&format!("core/audits/seo/robots-txt.js | {name}"), values)
    };
    if status >= 500 || status == 429 {
        let values = vec![("statusCode".into(), Json::Int(status))];
        return Product {
            display: Some(message("displayValueHttpBadCode", values)),
            ..Product::new(false)
        };
    }
    if status >= 400 || content == Some("") {
        return Product::not_applicable();
    }
    let error = text(robots, "errorMessage");
    if !error.is_empty() {
        let values = vec![("error".into(), string(error))];
        return Product::explained(message("explanationWithError", values));
    }
    let Some(content) = content.filter(|_| status != 0) else {
        return Product::explained(message("explanation", Vec::new()));
    };

    let mut errors = Vec::new();
    let mut in_group = false;
    for (at, line) in js::lines(content).into_iter().enumerate() {
        let rule = js::trim(line.split('#').next().unwrap_or_default());
        if rule.is_empty() {
            continue;
        }
        let error = match rule.split_once(':') {
            None => Some("Syntax not understood"),
            Some((name, value)) => {
                let name = js::trim(name).to_lowercase();
                let error = directive_error(&name, js::trim(value));
                if error.is_none() && name == "user-agent" {
                    in_group = true;
                }
                let is_member = name == "allow" || name == "disallow";
                error.or((is_member && !in_group).then_some("No user-agent specified"))
            }
        };
        if let Some(error) = error {
            errors.push(object([
                ("index", string((at + 1).to_string())),
                ("line", string(line)),
                ("message", string(error)),
            ]));
        }
    }
    let count = errors.len();
    let headings = vec![
        heading("index", "text", message("columnLineNumber", Vec::new())),
        heading("line", "code", message("columnContent", Vec::new())),
        heading("message", "code", message("columnError", Vec::new())),
    ];
    Product {
        display: (count > 0).then(|| {
            message(
                "displayValueValidationError",
                vec![("itemCount".into(), Json::Int(count as i64))],
            )
        }),
        details: Some(table(headings, errors)),
        ..Product::new(count == 0)
    }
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

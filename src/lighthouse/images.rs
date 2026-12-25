//! `ImageElements` (027 section 7.5). No audit that rush has reads it yet.
//!
//! Ported from Lighthouse 13.9.1 (`core/gather/gatherers/image-elements.js`), Apache-2.0,
//! Copyright 2016-2022 Google LLC; rewritten in Rust for rush.

use super::driver::{none, Error, COMMAND};
use super::navigation::{unless_fatal, Page};
use super::report::object;
use crate::ipc::Json;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// The time for the details of the images, after which the rest of them have none.
const BUDGET: Duration = Duration::from_secs(5);
/// How long the page waits for one image.
const NATURAL_SIZE: u64 = 250;
const CHUNK: usize = 16;
const AT_ONCE: usize = 4;

pub(super) fn collect(page: &mut Page) -> Result<Json, Error> {
    let program = page.driver.programs.program("images").to_string();
    let Json::Array(mut images) = page.driver.evaluate(&program)? else {
        return Err(Error::other("the images are not a list"));
    };
    let needs_rules = images.iter().any(needs_source_rules);
    // The largest ones first.
    images.sort_by(|a, b| area(b).total_cmp(&area(a)));
    let result = (|| {
        if needs_rules {
            // Official Lighthouse asks for the whole tree. Chrome needs the document only.
            let ids = ["DOM.enable", "CSS.enable", "DOM.getDocument"]
                .map(|method| (page.driver.send(method, none()), method));
            for (id, method) in ids {
                page.driver.answer(id, method, COMMAND)?;
            }
        }
        let skipped = details(page, &mut images)?;
        if skipped > 0 {
            let note = format!(
                "Reached gathering budget of 5s. Skipped extra details for {skipped}/{}",
                images.len()
            );
            page.say("ImageElements:warn", &note);
        }
        Ok::<_, Error>(())
    })();
    if needs_rules {
        unless_fatal(page.driver.call("CSS.disable", none()))?;
        unless_fatal(page.driver.call("DOM.disable", none()))?;
    }
    result?;
    Ok(Json::Array(images))
}

/// Ask for the natural sizes and the CSS rules, as far as the time goes: the number of
/// images that it did not get to.
fn details(page: &mut Page, images: &mut [Json]) -> Result<usize, Error> {
    let deadline = Instant::now() + BUDGET;
    let first: Vec<usize> = (0..images.len())
        .filter(|&at| {
            let image = &images[at];
            needs_natural_size(image) || (needs_source_rules(image) && !is_last(image))
        })
        .collect();
    let mut sizes = Sizes::default();
    let mut skipped = HashSet::new();
    for (at, chunk) in first.chunks(CHUNK).enumerate() {
        if Instant::now() >= deadline {
            skipped.extend(&first[at * CHUNK..]);
            break;
        }
        let unsized_ones: Vec<usize> = chunk
            .iter()
            .copied()
            .filter(|&at| needs_natural_size(&images[at]))
            .collect();
        sizes.fetch(page, images, &unsized_ones, deadline, &mut skipped)?;
        let ruled: Vec<usize> = chunk
            .iter()
            .copied()
            .filter(|&at| needs_source_rules(&images[at]) && !is_last(&images[at]))
            .collect();
        source_rules(page, images, &ruled, deadline, &mut skipped)?;
    }
    let last: Vec<usize> = (0..images.len())
        .filter(|&at| needs_source_rules(&images[at]) && is_last(&images[at]))
        .collect();
    source_rules(page, images, &last, deadline, &mut skipped)?;
    Ok(skipped.len())
}

/// The natural sizes that are known, and the URLs that were asked for.
#[derive(Default)]
struct Sizes {
    known: HashMap<String, Json>,
    asked: HashSet<String>,
}

impl Sizes {
    fn fetch(
        &mut self,
        page: &mut Page,
        images: &mut [Json],
        places: &[usize],
        deadline: Instant,
        skipped: &mut HashSet<usize>,
    ) -> Result<(), Error> {
        let src = |image: &Json| image.get_str("src").unwrap_or_default().to_string();
        let mut urls: Vec<(String, Vec<usize>)> = Vec::new();
        for &at in places {
            let url = src(&images[at]);
            if url.is_empty() {
                continue;
            }
            if let Some(size) = self.known.get(&url) {
                set(&mut images[at], "naturalDimensions", size.clone());
                continue;
            }
            if self.asked.contains(&url) {
                continue;
            }
            match urls.iter_mut().find(|(other, _)| *other == url) {
                Some((_, places)) => places.push(at),
                None => urls.push((url, vec![at])),
            }
        }
        for (at, batch) in urls.chunks(CHUNK).enumerate() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left < Duration::from_millis(NATURAL_SIZE) {
                let rest = urls[at * CHUNK..].iter().flat_map(|(_, places)| places);
                skipped.extend(rest);
                break;
            }
            let list = batch.iter().map(|(url, _)| Json::Str(url.clone()));
            let given = format!(
                "({},{NATURAL_SIZE})",
                Json::Array(list.collect()).to_json_string()
            );
            let program = page.driver.programs.program("naturalSizes");
            let program = program.replace("([\"URL\"],250)", &given);
            let limit = left.clamp(Duration::from_millis(1250), Duration::from_millis(2500));
            page.driver.deadline = Some(Instant::now() + limit);
            let answer = page.driver.evaluate(&program);
            page.driver.deadline = None;
            let answer = match answer {
                Ok(answer) => answer,
                Err(error @ Error::Chrome(_)) => return Err(error),
                Err(error) if error.is("TARGET_CRASHED") => return Err(error),
                Err(error) => {
                    // These images are taken for ones that nobody sees.
                    if !error.is("PROTOCOL_TIMEOUT") {
                        self.asked.extend(batch.iter().map(|(url, _)| url.clone()));
                    }
                    continue;
                }
            };
            let answer = answer.as_array().unwrap_or_default();
            for (at, (url, places)) in batch.iter().enumerate() {
                self.asked.insert(url.clone());
                let Some(found) = answer.get(at).filter(|size| **size != Json::Null) else {
                    continue;
                };
                let size = object([
                    ("width", found.get("naturalWidth").cloned()),
                    ("height", found.get("naturalHeight").cloned()),
                ]);
                self.known.insert(url.clone(), size.clone());
                for &place in places {
                    set(&mut images[place], "naturalDimensions", size.clone());
                }
            }
        }
        Ok(())
    }
}

/// The CSS rules that give each image its size.
fn source_rules(
    page: &mut Page,
    images: &mut [Json],
    places: &[usize],
    deadline: Instant,
    skipped: &mut HashSet<usize>,
) -> Result<(), Error> {
    for (at, chunk) in places.chunks(AT_ONCE).enumerate() {
        if Instant::now() >= deadline {
            skipped.extend(&places[at * AT_ONCE..]);
            break;
        }
        let places = chunk;
        let asked: Vec<i64> = places
            .iter()
            .map(|&at| {
                let node = images[at].get("node");
                let path = node.and_then(|node| node.get("devtoolsNodePath"));
                let params = object([("path", path.cloned())]);
                page.driver.send("DOM.pushNodeByPathToFrontend", params)
            })
            .collect();
        for (&at, id) in places.iter().zip(asked) {
            let found = gone_is_none(page.driver.answer(
                id,
                "DOM.pushNodeByPathToFrontend",
                COMMAND,
            ))?;
            let node = found.and_then(|found| found.get_i64("nodeId"));
            let Some(node) = node.filter(|node| *node != 0) else {
                continue;
            };
            let params = object([("nodeId", Some(Json::Int(node)))]);
            let matched = page.driver.call("CSS.getMatchedStylesForNode", params);
            if let Some(matched) = gone_is_none(matched)? {
                let rules = object([
                    ("width", Some(effective(&matched, "width"))),
                    ("height", Some(effective(&matched, "height"))),
                    ("aspectRatio", Some(effective(&matched, "aspect-ratio"))),
                ]);
                set(&mut images[at], "cssEffectiveRules", rules);
            }
        }
    }
    Ok(())
}

/// `/No node.*found/`: the node is not there any more.
fn gone_is_none(result: Result<Json, Error>) -> Result<Option<Json>, Error> {
    match result {
        Err(Error::Other(message, _))
            if message
                .split_once("No node")
                .is_some_and(|(_, rest)| rest.contains("found")) =>
        {
            Ok(None)
        }
        result => result.map(Some),
    }
}

/// The value that a style gives to a property.
fn declared<'a>(style: Option<&'a Json>, property: &str) -> Option<&'a str> {
    let found = style?.get("cssProperties")?.as_array()?;
    let found = found
        .iter()
        .find(|one| one.get_str("name") == Some(property))?;
    found.get_str("value").filter(|value| !value.is_empty())
}

/// The value of a property of the rule that wins: of the element, then of its attributes,
/// then of the most specific rule that names it.
fn effective(matched: &Json, property: &str) -> Json {
    let rules = matched.get("matchedCSSRules").and_then(Json::as_array);
    declared(matched.get("inlineStyle"), property)
        .or_else(|| declared(matched.get("attributesStyle"), property))
        .or_else(|| {
            let rules = rules.unwrap_or_default().iter().rev();
            rules
                .filter_map(|rule| declared(rule.get("rule")?.get("style"), property))
                .next()
        })
        .map_or(Json::Null, |value| Json::Str(value.into()))
}

fn set(image: &mut Json, name: &str, value: Json) {
    if let Json::Object(parts) = image {
        match parts.iter_mut().find(|(other, _)| other == name) {
            Some((_, part)) => *part = value,
            None => parts.push((name.into(), value)),
        }
    }
}

fn area(image: &Json) -> f64 {
    let number = |part: Option<&Json>| part.and_then(Json::as_f64).unwrap_or(0.0);
    match image.get("naturalDimensions") {
        Some(natural) => number(natural.get("height")) * number(natural.get("width")),
        None => number(image.get("displayedHeight")) * number(image.get("displayedWidth")),
    }
}

/// `doesHtmlAttrProvideExplicitSize`: a number that `parseInt` reads and that is not below 0.
fn is_size(value: Option<&str>) -> bool {
    let Some(value) = value else { return false };
    if value.starts_with('+') || value.contains('%') {
        return false;
    }
    let value = value.trim_start_matches(super::js::is_space);
    let (digits, is_negative) = match value.strip_prefix('-') {
        Some(rest) => (rest, true),
        None => (value.strip_prefix('+').unwrap_or(value), false),
    };
    let end = digits.find(|c: char| !c.is_ascii_digit());
    let digits = &digits[..end.unwrap_or(digits.len())];
    // `-0` is not below 0.
    !digits.is_empty() && !(is_negative && digits.contains(|c| c != '0'))
}

fn needs_source_rules(image: &Json) -> bool {
    let is = |name: &str| image.get_bool(name) == Some(true);
    !is("isInShadowDOM")
        && !is("isCss")
        && !(is_size(image.get_str("attributeWidth")) && is_size(image.get_str("attributeHeight")))
}

/// Images that do not move the page when they come are asked for last.
fn is_last(image: &Json) -> bool {
    let position = image
        .get("computedStyles")
        .and_then(|styles| styles.get_str("position"));
    if matches!(position, Some("fixed" | "absolute")) {
        return true;
    }
    let rect = image.get("node").and_then(|node| node.get("boundingRect"));
    let is_zero = |name: &str| rect.and_then(|rect| rect.get_f64(name)) == Some(0.0);
    is_zero("width") && is_zero("height")
}

fn needs_natural_size(image: &Json) -> bool {
    let is = |name: &str| image.get_bool(name) == Some(true);
    let has = |name: &str| !image.get_str(name).unwrap_or_default().is_empty();
    (is("isPicture") || is("isCss") || has("srcset")) && has("src")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_attribute_is_read_as_the_browser_reads_it() {
        for size in ["0", "10", " 10", "10px", "-0"] {
            assert!(is_size(Some(size)), "{size}");
        }
        for not in ["", "+1", "50%", "-1", "a", "px10"] {
            assert!(!is_size(Some(not)), "{not}");
        }
        assert!(!is_size(None));
    }

    #[test]
    fn the_rule_that_wins_gives_the_size() {
        let matched = Json::parse(
            r#"{"inlineStyle":{"cssProperties":[{"name":"width","value":""}]},
            "attributesStyle":{"cssProperties":[{"name":"height","value":"3px"}]},
            "matchedCSSRules":[{"rule":{"style":{"cssProperties":[{"name":"width","value":"1px"}]}}},
            {"rule":{"style":{"cssProperties":[{"name":"width","value":"2px"}]}}}]}"#,
        )
        .unwrap();
        for (property, wanted) in [("width", r#""2px""#), ("height", r#""3px""#), ("x", "null")] {
            assert_eq!(effective(&matched, property).to_json_string(), wanted);
        }
    }
}

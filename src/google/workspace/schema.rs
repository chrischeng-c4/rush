//! `gws schema`. Ported from gws (Apache-2.0, Copyright 2026 Google LLC):
//! crates/google-workspace-cli/src/schema.rs.
use super::discovery;
use super::execute::{shown, Stop};
use super::report::Failure;
use super::surface;
use super::value::Value;
use crate::google::{CliOutput, Env};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

type Fields = BTreeMap<String, Value>;

/// Copies the listed fields which are present, and the flags which are set.
fn copy(source: &Value, names: &[&str], flags: &[&str]) -> Fields {
    let present = names
        .iter()
        .filter_map(|k| Some((k.to_string(), source.get(k)?.clone())));
    let set = flags
        .iter()
        .filter(|k| source.flag(k))
        .map(|k| (k.to_string(), Value::Bool(true)));
    present.chain(set).collect()
}

fn schema_json(schema: &Value) -> Value {
    let mut out = copy(schema, &["type", "description"], &[]);
    let properties: Fields = schema
        .entries("properties")
        .map(|(name, property)| {
            let mut p = copy(
                property,
                &["type", "$ref", "description", "format"],
                &["readOnly"],
            );
            if let Some(items) = property.get("items") {
                p.insert(
                    "items".into(),
                    Value::Object(copy(items, &["type", "$ref"], &[])),
                );
            }
            (name.clone(), Value::Object(p))
        })
        .collect();
    if !properties.is_empty() {
        out.insert("properties".into(), Value::Object(properties));
    }
    Value::Object(out)
}

/// Puts each referenced type beside its `$ref`; a type inside itself stays a
/// reference.
fn resolve(value: &mut Value, doc: &Value, seen: &mut HashSet<String>) {
    match value {
        Value::Object(fields) => {
            let name = fields.get("$ref").and_then(Value::as_str);
            if let Some(name) = name.filter(|n| !seen.contains(*n)).map(str::to_string) {
                if let Some(schema) = doc.get("schemas").and_then(|s| s.get(&name)) {
                    seen.insert(name.clone());
                    let mut resolved = schema_json(schema);
                    resolve(&mut resolved, doc, seen);
                    seen.remove(&name);
                    if let Value::Object(resolved) = resolved {
                        for (k, v) in resolved {
                            fields.entry(k).or_insert(v);
                        }
                    }
                }
            }
            for item in fields.values_mut() {
                resolve(item, doc, seen);
            }
        }
        Value::Array(items) => {
            for item in items {
                resolve(item, doc, seen);
            }
        }
        _ => {}
    }
}

fn names(value: Option<&Value>) -> String {
    let names: Vec<&String> = value
        .and_then(Value::as_object)
        .map_or_else(Vec::new, |m| m.keys().collect());
    format!("{names:?}")
}

fn method<'a>(doc: &'a Value, path: &[&str], name: &str) -> Result<&'a Value, Failure> {
    let Some((first, rest)) = path.split_first() else {
        return Err(Failure::Validation("Resource path cannot be empty".into()));
    };
    let resources = doc.get("resources");
    let mut at = resources.and_then(|r| r.get(first)).ok_or_else(|| {
        Failure::Validation(format!(
            "Resource '{first}' not found. Available resources: {}",
            names(resources)
        ))
    })?;
    for sub in rest {
        let below = at.get("resources");
        at = below.and_then(|r| r.get(sub)).ok_or_else(|| {
            Failure::Validation(format!(
                "Sub-resource '{sub}' not found. Available: {}",
                names(below)
            ))
        })?;
    }
    let methods = at.get("methods");
    methods.and_then(|m| m.get(name)).ok_or_else(|| {
        Failure::Validation(format!(
            "Method '{name}' not found. Available methods: {}",
            names(methods)
        ))
    })
}

fn describe(doc: &Value, method: &Value) -> Value {
    let parameters: Fields = method
        .entries("parameters")
        .map(|(name, param)| {
            let mut p = copy(
                param,
                &["location", "description", "format", "default", "enum"],
                &["repeated", "deprecated"],
            );
            let kind = param.str_at("type").unwrap_or("string");
            p.insert("type".into(), Value::str(kind));
            p.insert("required".into(), Value::Bool(param.flag("required")));
            (name.clone(), Value::Object(p))
        })
        .collect();
    let scopes = method.get("scopes").cloned();
    let text = |key: &str| Value::str(method.str_at(key).unwrap_or_default());
    let mut out: Fields = [
        ("httpMethod", text("httpMethod")),
        ("path", text("path")),
        ("description", text("description")),
        ("parameters", Value::Object(parameters)),
        ("scopes", scopes.unwrap_or(Value::Array(Vec::new()))),
    ]
    .map(|(k, v)| (k.to_string(), v))
    .into();
    if let Some(order) = method.get("parameterOrder") {
        if order.as_array().is_some_and(|a| !a.is_empty()) {
            out.insert("parameterOrder".into(), order.clone());
        }
    }
    for (from, to) in [("request", "requestBody"), ("response", "response")] {
        let Some(name) = method.get(from).and_then(|r| r.str_at("$ref")) else {
            continue;
        };
        let mut entry: Fields = [("schemaRef".to_string(), Value::str(name))].into();
        if let Some(schema) = doc.get("schemas").and_then(|s| s.get(name)) {
            entry.insert("schema".into(), schema_json(schema));
        }
        out.insert(to.into(), Value::Object(entry));
    }
    Value::Object(out)
}

fn answer(doc: &Value, service: &str, parts: &[&str], refs: bool) -> Result<Value, Failure> {
    let mut seen = HashSet::new();
    let mut out = if let [_, name] = parts {
        let schemas = doc.get("schemas");
        match schemas.and_then(|s| s.get(name)) {
            Some(schema) => {
                seen.insert(name.to_string());
                schema_json(schema)
            }
            None if doc.get("resources").and_then(|r| r.get(name)).is_some() => {
                return Err(Failure::Validation(format!(
                    "'{name}' is a resource. To see its methods, try 'gws schema {service}.{name}.list' (or similar). To see a type definition, try 'gws schema {service}.<Type>'."
                )))
            }
            None => {
                return Err(Failure::Validation(format!(
                    "Schema or resource '{name}' not found. Available schemas: {}",
                    names(schemas)
                )))
            }
        }
    } else {
        let last = parts.len() - 1;
        describe(doc, method(doc, &parts[1..last], parts[last])?)
    };
    if refs {
        resolve(&mut out, doc, &mut seen);
    }
    Ok(out)
}

/// `words` are those of the command line, `schema` first.
pub(super) fn run(env: &Env<'_>, config: &Path, words: &[String]) -> Result<CliOutput, Stop> {
    let Some(path) = words.get(1) else {
        return Err(Failure::Validation("Usage: gws schema <service.resource.method> (e.g., gws schema drive.files.list) [--resolve-refs]".into()).into());
    };
    let refs = words.iter().any(|w| w == "--resolve-refs");
    let parts: Vec<&str> = path.split('.').collect();
    if parts.len() < 2 {
        return Err(Failure::Validation(format!(
            "Schema path must be at least 'service.Message' or 'service.resource.method', got '{path}'"
        ))
        .into());
    }
    let service = surface::service(parts[0]).map_err(Failure::Validation)?;
    let doc = discovery::load(env, config, service.api, service.version)?;
    let out = answer(&doc, parts[0], &parts, refs)?;
    Ok(crate::google::local(
        0,
        shown(out.pretty() + "\n"),
        String::new(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::google::workspace::value::parse;

    #[test]
    fn missing_names_list_what_there_is_in_order() {
        let doc = parse(
            r##"{"resources":{"b":{"methods":{"get":{}}},"a":{"resources":{"c":{}}}},"schemas":{"Z":{"properties":{"again":{"$ref":"Z"},"list":{"items":{"$ref":"Y"}}}},"Y":{"type":"object"}}}"##,
        )
        .unwrap();
        let error = |parts: &[&str]| answer(&doc, "drive", parts, false).unwrap_err();
        let text = |m: &str| Failure::Validation(m.into());
        assert_eq!(
            error(&["drive", "No"]),
            text(r#"Schema or resource 'No' not found. Available schemas: ["Y", "Z"]"#)
        );
        assert_eq!(
            error(&["drive", "x", "get"]),
            text(r#"Resource 'x' not found. Available resources: ["a", "b"]"#)
        );
        assert_eq!(
            error(&["drive", "a", "x", "get"]),
            text(r#"Sub-resource 'x' not found. Available: ["c"]"#)
        );
        assert_eq!(
            error(&["drive", "b", "x"]),
            text(r#"Method 'x' not found. Available methods: ["get"]"#)
        );
        assert_eq!(
            method(&doc, &[], "get").unwrap_err(),
            text("Resource path cannot be empty")
        );
        assert!(error(&["drive", "a"]) != text(""));
        let out = answer(&doc, "drive", &["drive", "Z"], true).unwrap();
        assert_eq!(
            out.compact(),
            r#"{"properties":{"again":{"$ref":"Z"},"list":{"items":{"$ref":"Y","type":"object"}}}}"#
        );
    }
}

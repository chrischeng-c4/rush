//! Offline method schemas. Only an unexpired cache is eligible, and no
//! credential is read for the local schema command.
use super::{config_dir, Env, Method, METHODS};
use crate::google::{field, local, pretty, CliOutput, Fields};
use crate::ipc::Json;

struct Target<'a> {
    method: &'static Method,
    message: Option<&'a str>,
    resolve: bool,
}

fn lookup(args: &[String]) -> Option<Target<'_>> {
    let (cmd, path, resolve) = match args {
        [cmd, path] => (cmd, path, false),
        [cmd, path, opt] if opt == "--resolve-refs" => (cmd, path, true),
        _ => return None,
    };
    if cmd != "schema" {
        return None;
    }
    let words = path.split('.').collect::<Vec<_>>();
    let (method, message) = match words.as_slice() {
        [service, typ]
            if typ.starts_with(|c: char| c.is_ascii_uppercase())
                && typ.len() <= 128
                && typ.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') =>
        {
            (
                METHODS.iter().find(|m| m.accepts_service(service))?,
                Some(*typ),
            )
        }
        _ => (METHODS.iter().find(|m| m.command(&words))?, None),
    };
    Some(Target {
        method,
        message,
        resolve,
    })
}

pub(crate) fn supported(args: &[String]) -> bool {
    lookup(args).is_some()
}

fn copy(source: &Json, names: &[&str]) -> Fields {
    names
        .iter()
        .filter_map(|k| source.get(k).map(|v| (k.to_string(), v.clone())))
        .collect()
}

fn response_type(schema: &Json) -> Option<Json> {
    let mut fields = copy(schema, &["type", "description"]);
    if let Some(properties) = schema.get("properties") {
        let mut out = Vec::new();
        for (name, item) in properties.as_object()? {
            let mut p = copy(item, &["type", "$ref", "description", "format"]);
            if item.get_bool("readOnly") == Some(true) {
                p.push(("readOnly".into(), Json::Bool(true)))
            }
            if let Some(children) = item.get("items") {
                p.push((
                    "items".into(),
                    Json::Object(copy(children, &["type", "$ref"])),
                ))
            }
            out.push((name.clone(), Json::Object(p)))
        }
        if !out.is_empty() {
            fields.push(("properties".into(), Json::Object(out)))
        }
    }
    Some(Json::Object(fields))
}

fn describe(doc: &Json, method: &Json) -> Option<Json> {
    let mut fields = copy(method, &["httpMethod", "path"]);
    field(
        &mut fields,
        "description",
        method.get_str("description").unwrap_or_default(),
    );
    fields.push((
        "scopes".into(),
        method
            .get("scopes")
            .cloned()
            .unwrap_or(Json::Array(Vec::new())),
    ));
    if let Some(order) = method
        .get("parameterOrder")
        .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
    {
        fields.push(("parameterOrder".into(), order.clone()));
    }
    let mut parameters = Vec::new();
    for (name, definition) in method
        .get("parameters")
        .map_or(Some(&[][..]), Json::as_object)?
    {
        let mut p = copy(
            definition,
            &["location", "description", "format", "default", "enum"],
        );
        field(
            &mut p,
            "type",
            definition.get_str("type").unwrap_or("string"),
        );
        p.push((
            "required".into(),
            Json::Bool(definition.get_bool("required").unwrap_or(false)),
        ));
        for flag in ["repeated", "deprecated"] {
            if definition.get_bool(flag) == Some(true) {
                p.push((flag.into(), Json::Bool(true)))
            }
        }
        parameters.push((name.clone(), Json::Object(p)));
    }
    fields.push(("parameters".into(), Json::Object(parameters)));
    if let Some(reference) = method.get("response").and_then(|v| v.get_str("$ref")) {
        let mut values = Vec::new();
        field(&mut values, "schemaRef", reference);
        if let Some(schema) = doc.get("schemas").and_then(|d| d.get(reference)) {
            values.push(("schema".into(), response_type(schema)?));
        }
        fields.push(("response".into(), Json::Object(values)));
    }
    Some(Json::Object(fields))
}

/// Resolve a local schema graph once per path. Never follow an external
/// reference. Limit both the nesting depth and the total copied schema data.
fn expand(
    value: &mut Json,
    doc: &Json,
    stack: &mut Vec<String>,
    bytes: &mut usize,
    depth: u8,
) -> Option<()> {
    if depth > 48 {
        return None;
    }
    match value {
        Json::Object(entries) => {
            let reference = entries
                .iter()
                .find(|(k, _)| k == "$ref")
                .and_then(|(_, v)| v.as_str());
            let mut pushed = false;
            if let Some(name) = reference {
                if stack.iter().any(|k| k == name) {
                    return None;
                }
                if let Some(definition) = doc.get("schemas").and_then(|m| m.get(name)) {
                    let Json::Object(fields) = response_type(definition)? else {
                        return None;
                    };
                    let cost = definition.to_json_string().len();
                    *bytes = bytes.checked_sub(cost)?;
                    stack.push(name.to_owned());
                    pushed = true;
                    for (key, value) in fields {
                        if !entries.iter().any(|(k, _)| *k == key) {
                            entries.push((key, value))
                        }
                    }
                }
            }
            for (_, child) in entries {
                expand(child, doc, stack, bytes, depth + 1)?;
            }
            if pushed {
                stack.pop();
            }
        }
        Json::Array(items) => {
            for child in items {
                expand(child, doc, stack, bytes, depth + 1)?;
            }
        }
        _ => {}
    }
    Some(())
}

pub(crate) fn run(args: &[String], env: &Env<'_>) -> Option<CliOutput> {
    let target = lookup(args)?;
    if super::custom_output(env) {
        return None;
    }
    let doc = target.method.cached(&config_dir(env)?)??;
    let mut seen = Vec::new();
    let mut result = if let Some(name) = target.message {
        target.method.origin(&doc)?;
        seen.push(name.to_owned());
        response_type(doc.get("schemas")?.get(name)?)?
    } else {
        let spec = target.method.definition(&doc)?;
        if spec.get("request").is_some() {
            return None;
        }
        describe(&doc, spec)?
    };
    if target.resolve {
        let mut budget = 4 * 1024 * 1024;
        expand(&mut result, &doc, &mut seen, &mut budget, 0)?;
    }
    let body = pretty(result);
    (body.len() <= crate::ipc::RPC_LIMIT).then(|| local(0, body, String::new()))
}

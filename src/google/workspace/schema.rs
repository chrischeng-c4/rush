//! Offline method schemas. Only an unexpired cache is eligible, and no
//! credential is read for the local schema command.
use super::{config_dir, Env, Method, METHODS};
use crate::google::{field, local, pretty, CliOutput, Fields};
use crate::ipc::Json;

fn lookup(args: &[String]) -> Option<&'static Method> {
    let [cmd, path] = args else { return None };
    if cmd != "schema" {
        return None;
    }
    let words = path.split('.').collect::<Vec<_>>();
    METHODS.iter().find(|m| m.command(&words))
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

pub(crate) fn run(args: &[String], env: &Env<'_>) -> Option<CliOutput> {
    let method = lookup(args)?;
    if super::custom_output(env) {
        return None;
    }
    let doc = method.cached(&config_dir(env)?)??;
    let spec = method.definition(&doc)?;
    if spec.get("request").is_some() {
        return None;
    }
    let body = pretty(describe(&doc, spec)?);
    Some(local(0, body, String::new()))
}

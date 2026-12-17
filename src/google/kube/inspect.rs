//! Additional read-only kubectl operations. The client sends a small set
//! of typed options. It never supplies a URL or an arbitrary HTTP method.
use super::{dns, field, resource, Args, Json, Resource};
use crate::google::Fields;

pub(super) struct Extra {
    pub resource: Option<&'static Resource>,
    pub all: bool,
    pub fields: Fields,
}

fn named<'a>(args: &[&'a str]) -> Option<(&'static Resource, &'a str)> {
    let (kind, name) = match args {
        [one] => one.split_once('/')?,
        [kind, name] => (*kind, *name),
        _ => return None,
    };
    dns(name).then_some((resource(kind)?, name))
}

fn csv(s: &str) -> bool {
    s.len() <= 1024
        && s.split(',')
            .all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

fn option_flag(a: &mut Args<'_>, fields: &mut Fields, flag: &str, name: &str) {
    if a.take(&[flag]).is_some() {
        fields.push((name.into(), Json::Bool(true)));
    }
}

pub(super) fn parse(words: &[&str], a: &mut Args<'_>, ns: Option<&str>) -> Option<Extra> {
    if ns.is_some_and(|n| !dns(n)) {
        return None;
    }
    let mut fields = Fields::new();
    let mut all = false;
    let res = match words {
        ["api-resources"] if ns.is_none() => {
            field(&mut fields, "format", "api-resources");
            if let Some(style) = a.take(&["-o", "--output"]) {
                if !matches!(style, "wide" | "name") {
                    return None;
                }
                field(&mut fields, "output", style);
            }
            if let Some(sort) = a.take(&["--sort-by"]) {
                if !matches!(sort, "name" | "kind") {
                    return None;
                }
                field(&mut fields, "sort", sort);
            }
            if let Some(group) = a.take(&["--api-group"]) {
                if !dns(group) {
                    return None;
                }
                field(&mut fields, "group", group);
            }
            if let Some(scope) = a.take(&["--namespaced"]) {
                fields.push(("namespaced".into(), Json::Bool(scope == "true")));
            }
            for key in ["--verbs", "--categories"] {
                if let Some(list) = a.take(&[key]) {
                    if !csv(list) {
                        return None;
                    }
                    field(&mut fields, &key[2..], list);
                }
            }
            option_flag(a, &mut fields, "--no-headers", "no_headers");
            None
        }
        ["cluster-info"] => {
            field(&mut fields, "format", "cluster-info");
            field(&mut fields, "namespace", ns.unwrap_or("kube-system"));
            all = true;
            Some(resource("services")?)
        }
        ["top", kind, rest @ ..] if rest.len() <= 1 => {
            let res = resource(kind)?;
            if !matches!(*kind, "pod" | "pods" | "po" | "node" | "nodes" | "no") {
                return None;
            }
            field(&mut fields, "format", "top");
            if let Some(key) = a.take(&["--sort-by"]) {
                if !matches!(key, "cpu" | "memory") {
                    return None;
                }
                field(&mut fields, "sort", key);
            }
            if res.kind == "Pod" {
                all = a.take(&["--all-namespaces", "-A"]).is_some();
                if all && ns.is_some() {
                    return None;
                }
                option_flag(a, &mut fields, "--containers", "containers");
                option_flag(a, &mut fields, "--sum", "sum");
            } else {
                option_flag(a, &mut fields, "--show-capacity", "capacity");
            }
            option_flag(a, &mut fields, "--no-headers", "no_headers");
            if let Some(name) = rest.first() {
                if all || !dns(name) {
                    return None;
                }
                field(&mut fields, "name", name);
            } else if let Some(expr) = a.take(&["--selector", "-l"]) {
                field(&mut fields, "selector", expr);
            }
            Some(res)
        }
        ["describe", rest @ ..] => {
            let (res, name) = named(rest)?;
            if !matches!(res.kind, "ConfigMap" | "Namespace") {
                return None;
            }
            field(&mut fields, "format", "describe");
            field(&mut fields, "name", name);
            if a.take(&["--show-events"]) == Some("false") {
                fields.push(("hide_events".into(), Json::Bool(true)));
            }
            Some(res)
        }
        ["wait", rest @ ..] => {
            let (res, name) = named(rest)?;
            if !matches!(a.take(&["--timeout"]), Some("0" | "0s")) {
                return None;
            }
            let wait = a.take(&["--for"])?;
            if !condition(wait) {
                return None;
            }
            if let Some(o) = a.take(&["-o", "--output"]) {
                if !matches!(o, "json" | "name") {
                    return None;
                }
                field(&mut fields, "output", o);
            }
            field(&mut fields, "format", "wait");
            field(&mut fields, "name", name);
            field(&mut fields, "condition", wait);
            Some(res)
        }
        _ => return None,
    };
    Some(Extra {
        resource: res,
        all,
        fields,
    })
}

pub(super) fn condition(raw: &str) -> bool {
    if let Some(text) = raw.strip_prefix("condition=") {
        let (key, desired) = text.split_once('=').unwrap_or((text, "True"));
        !key.is_empty()
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'/' | b'-' | b'_'))
            && matches!(
                desired.to_ascii_lowercase().as_str(),
                "true" | "false" | "unknown"
            )
    } else if let Some(text) = raw.strip_prefix("jsonpath={.status.") {
        text.split_once("}=").is_some_and(|(key, value)| {
            !key.is_empty()
                && key.bytes().all(|b| b.is_ascii_alphanumeric())
                && !value.is_empty()
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_typed_read_operations_and_zero_timeouts() {
        for cmd in [
            "describe secret/cert",
            "describe cm/../../outside",
            "describe ns/demo bad",
            "describe pod demo",
            "top node --containers",
            "top pod web -A",
            "top Pod",
            "top service",
            "top pod web -l a=b",
            "top pods --sort-by=name",
            "top pods -n test -A",
            "top pods --namespace=..",
            "top pods --sum --sum",
            "top pod bad/name",
            "cluster-info dump",
            "api-resources --output=json",
            "api-resources --api-group=../v1",
            "api-resources --sort-by=resource",
            "api-resources --namespaced=maybe",
            "api-resources --namespaced false",
            "api-resources --categories=foo,",
            "api-resources --verbs=,list",
            "api-resources --verbs=get/list",
            "api-resources --cached",
            "wait pod/web --for=condition=Ready",
            "wait pod/web --for=condition=Ready --timeout=1s",
            "wait pod/web --for=condition=Ready --timeout=0 -o yaml",
            "wait pods --all --for=condition=Ready --timeout=0",
            "wait pod/web --for=delete --timeout=0",
            "wait secret/cred --for=condition=Ready --timeout=0",
        ] {
            let args = cmd
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            assert!(super::super::parse(&args).is_none(), "{cmd}");
        }
        for invalid in [
            "condition=",
            "condition==True",
            "condition=Ready=yes",
            "condition=Ready=Unknown=False",
            "jsonpath={.status.phase}",
            "jsonpath={.status.a.b}=True",
            "jsonpath={.status.phase}=",
        ] {
            assert!(!condition(invalid), "{invalid}");
        }
        for valid in [
            "condition=Ready",
            "condition=Ready=False",
            "condition=service.io/test=unknown",
            "jsonpath={.status.readyReplicas}=3",
        ] {
            assert!(condition(valid), "{valid}");
        }
    }
}

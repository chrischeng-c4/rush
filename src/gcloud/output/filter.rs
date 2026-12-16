//! A bounded subset of Cloud SDK list expressions. Resource Manager uses
//! its own filter syntax on the wire. Compute, IAM and Run evaluate the
//! supported predicates locally on the rows returned by their APIs.
use super::{lookup, path, simple};
use crate::ipc::Json;

#[derive(Clone, Copy, PartialEq)]
enum Operator {
    Equal,
    NotEqual,
    Contains,
}

struct Clause {
    key: String,
    op: Operator,
    value: String,
}

pub(in crate::gcloud) struct Filter {
    any: bool,
    clauses: Vec<Clause>,
}

impl Filter {
    fn parse(raw: &str, projects: bool) -> Option<Self> {
        if raw.is_empty() || raw.len() > 4096 || raw.chars().any(char::is_control) {
            return None;
        }
        let mut fields = raw.split_ascii_whitespace();
        let mut clauses = Vec::new();
        let mut join = None;
        loop {
            if clauses.len() >= 8 {
                return None;
            }
            let item = fields.next()?;
            let (key, op, value) = if let Some((k, v)) = item.split_once("!=") {
                (k, Operator::NotEqual, v)
            } else if let Some((k, v)) = item.split_once('=') {
                (k, Operator::Equal, v)
            } else if projects {
                let (k, v) = item.split_once(':')?;
                (k, Operator::Contains, v)
            } else {
                return None;
            };
            if !path(key, false)
                || value.is_empty()
                || value.len() > 256
                || !value.bytes().all(|c| {
                    c.is_ascii_alphanumeric()
                        || matches!(c, b'-' | b'_' | b'.')
                        || (projects && c == b'*')
                        || (!projects && c == b'@')
                })
            {
                return None;
            }
            if projects {
                if !(matches!(
                    key,
                    "projectId"
                        | "id"
                        | "name"
                        | "projectNumber"
                        | "lifecycleState"
                        | "parent.type"
                        | "parent.id"
                ) || key.strip_prefix("labels.").is_some_and(simple))
                {
                    return None;
                }
            } else if matches!(key, "zone" | "machineType" | "selfLink")
                || value.parse::<f64>().is_ok()
            {
                // Compute can route a zone filter to a different endpoint,
                // and URL comparisons and numeric coercions can emit warnings.
                return None;
            }
            clauses.push(Clause {
                key: key.to_owned(),
                op,
                value: value.to_owned(),
            });
            let Some(connective) = fields.next() else {
                break;
            };
            if !matches!(connective, "AND" | "OR")
                || join
                    .replace(connective)
                    .is_some_and(|prev| prev != connective)
            {
                return None;
            }
        }
        Some(Self {
            any: join == Some("OR"),
            clauses,
        })
    }

    pub(in crate::gcloud) fn local(raw: &str) -> Option<Self> {
        Self::parse(raw, false)
    }

    pub(super) fn empty_warning(&self) -> String {
        let mut keys = self
            .clauses
            .iter()
            .map(|c| c.key.as_str())
            .collect::<Vec<_>>();
        keys.sort_unstable();
        keys.dedup();
        format!(
            "WARNING: The following filter keys were not present in any resource : {}\n",
            keys.join(", ")
        )
    }

    pub(super) fn compute_limit_page(&self) -> bool {
        !self.any
            && self
                .clauses
                .iter()
                .all(|c| matches!(c.key.as_str(), "name" | "status" | "networkInterfaces.name"))
    }

    pub(in crate::gcloud) fn matches(&self, row: &Json) -> Option<bool> {
        let mut selected = !self.any;
        for clause in &self.clauses {
            // Evaluate every key, even when a previous clause decided the
            // predicate. Missing columns have SDK-specific diagnostics.
            let matches = match lookup(row, &clause.key)? {
                Json::Str(s) if s.is_ascii() => s.eq_ignore_ascii_case(&clause.value),
                Json::Bool(value) => {
                    clause
                        .value
                        .eq_ignore_ascii_case(if *value { "true" } else { "false" })
                }
                _ => return None,
            };
            let ok = matches != (clause.op == Operator::NotEqual);
            if self.any {
                selected |= ok;
            } else {
                selected &= ok;
            }
        }
        Some(selected)
    }

    pub(super) fn apply(&self, rows: &mut Vec<Json>) -> Option<()> {
        let mut supported = true;
        rows.retain(|row| match self.matches(row) {
            Some(matched) => matched,
            None => {
                supported = false;
                false
            }
        });
        supported.then_some(())
    }
}

pub(in crate::gcloud) fn projects(raw: &str) -> Option<String> {
    let filter = Filter::parse(raw, true)?;
    let mut state = false;
    let mut terms = Vec::new();
    for clause in filter.clauses {
        let key = match clause.key.as_str() {
            "projectId" => "id",
            "lifecycleState" => {
                state = true;
                "lifecycleState"
            }
            other => other,
        };
        let op = if clause.op == Operator::Contains {
            ":"
        } else {
            "="
        };
        let value = if clause.value.contains('*') {
            format!("\"{}\"", clause.value)
        } else {
            clause.value
        };
        let term = format!("{key}{op}{value}");
        terms.push(if clause.op == Operator::NotEqual {
            format!("NOT ({term})")
        } else {
            term
        });
    }
    let query = terms.join(if filter.any { " OR " } else { " AND " });
    Some(if state {
        query
    } else {
        format!("lifecycleState:ACTIVE AND ({query})")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_filters_match_resource_manager_wire_names() {
        for (expression, want) in [
            ("projectId=demo", "lifecycleState:ACTIVE AND (id=demo)"),
            (
                "projectId:demo-*",
                "lifecycleState:ACTIVE AND (id:\"demo-*\")",
            ),
            (
                "name!=Dev AND labels.env=test",
                "lifecycleState:ACTIVE AND (NOT (name=Dev) AND labels.env=test)",
            ),
            (
                "parent.type=folder AND parent.id=42",
                "lifecycleState:ACTIVE AND (parent.type=folder AND parent.id=42)",
            ),
            (
                "id=demo OR projectNumber=42",
                "lifecycleState:ACTIVE AND (id=demo OR projectNumber=42)",
            ),
            (
                "lifecycleState:DELETE_REQUESTED",
                "lifecycleState:DELETE_REQUESTED",
            ),
            (
                "projectId=demo AND lifecycleState=ACTIVE",
                "id=demo AND lifecycleState=ACTIVE",
            ),
        ] {
            assert_eq!(projects(expression).as_deref(), Some(want));
        }
        for invalid in [
            "",
            "  ",
            "id=x\nname=y",
            "id=first OR id=x AND id=z",
            "name:x&foo=bar",
            "labels.a.b=foo",
            "unknown=abc",
            "labels.foo=",
            "id*",
            "id=.. AND",
            "id~~foo",
            "id=a AND (id=x)",
            "id=ab XOR name=c",
        ] {
            assert!(projects(invalid).is_none(), "{invalid}");
        }
        assert!(projects(&["id=a"; 9].join(" AND ")).is_none());
        assert!(projects(&format!("id={}", "x".repeat(257))).is_none());
        assert!(projects(&" ".repeat(4097)).is_none());
    }

    #[test]
    fn local_equality_sort_and_page_limits_have_explicit_boundaries() {
        let row=Json::parse(r#"{"name":"alpha","status":"RUNNING","labels":{"env":"dev"},"disabled":false,"score":1,"note":"報表"}"#).unwrap();
        for (raw, expected) in [
            ("name=ALPHA", true),
            ("name!=Alpha", false),
            ("status=running AND labels.env=Dev", true),
            ("name=beta OR disabled=FALSE", true),
            ("status=running OR name=beta", true),
            ("disabled=true", false),
        ] {
            assert_eq!(
                Filter::local(raw).unwrap().matches(&row),
                Some(expected),
                "{raw}"
            );
        }
        for unsupported in [
            "name=x OR missing=z",
            "name=alpha OR note=test",
            "score=one",
            "labels=dev",
        ] {
            assert!(
                Filter::local(unsupported).unwrap().matches(&row).is_none(),
                "{unsupported}"
            );
        }
        for raw in [
            "zone=us-central1-a",
            "machineType=e2-small",
            "name:alpha",
            "value=1",
            "name=",
            "name~regex",
            "name=a*",
            "name=x OR",
        ] {
            assert!(Filter::local(raw).is_none(), "{raw}");
        }
        for (raw, bounded) in [
            ("name=alpha AND status=RUNNING", true),
            ("name=alpha OR name=beta", false),
            ("labels.env=dev", false),
        ] {
            assert_eq!(Filter::local(raw).unwrap().compute_limit_page(), bounded);
        }
    }
}

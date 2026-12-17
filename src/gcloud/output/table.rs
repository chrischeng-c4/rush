//! The SDK's table printer applies command-specific default columns and
//! sorting. An explicitly requested projection does not inherit all defaults.
use super::{lookup, path, scalar, simple, Json, RPC_LIMIT};
use crate::editor::char_width;

#[derive(Copy, Clone, PartialEq)]
enum Kind {
    Projects,
    Compute,
    Run,
    Iam,
    Services,
    Other,
}

#[derive(Copy, Clone, PartialEq)]
pub(super) struct Spec {
    pub(super) implicit: bool,
    headers: bool,
    kind: Kind,
}

pub(super) fn column(raw: &str) -> Option<(&str, Option<&str>)> {
    let (key, label) = match raw.split_once(":label=") {
        None => (raw, None),
        Some((key, label)) if simple(label) && label.len() <= 64 => (key, Some(label)),
        _ => return None,
    };
    path(key.strip_suffix(".basename()").unwrap_or(key), true).then_some((key, label))
}

fn title(key: &str, kind: Kind) -> String {
    let leaf = key
        .strip_suffix(".basename()")
        .unwrap_or(key)
        .rsplit('.')
        .next()
        .unwrap_or(key);
    if leaf == "displayName" && kind == Kind::Iam {
        return "DISPLAY NAME".into();
    }
    let mut label = String::new();
    let mut lower = false;
    for c in leaf.chars() {
        if lower && c.is_ascii_uppercase() {
            label.push('_');
        }
        label.push(c.to_ascii_uppercase());
        lower = c.is_ascii_lowercase();
    }
    label
}

fn cell(obj: &Json, key: &str) -> Option<String> {
    let path = key.strip_suffix(".basename()").unwrap_or(key);
    let Some(value) = lookup(obj, path) else {
        return Some(String::new());
    };
    let text = scalar(value)?;
    if path != key {
        Some(text.rsplit('/').next()?.to_owned())
    } else {
        Some(text)
    }
}

fn compute(row: &Json) -> Option<Vec<String>> {
    let interfaces = row
        .get("networkInterfaces")
        .map_or(Some(&[][..]), Json::as_array)?;
    if interfaces.len() > 1 {
        return None;
    }
    let (mut internal, mut external) = (String::new(), String::new());
    if let Some(nic) = interfaces.first() {
        internal = cell(nic, "networkIP")?;
        let access = nic
            .get("accessConfigs")
            .map_or(Some(&[][..]), Json::as_array)?;
        if access.len() > 1 || nic.get("ipv6AccessConfigs").is_some() {
            return None;
        }
        if let Some(config) = access.first() {
            external = cell(config, "natIP")?;
        }
    }
    let preemptible = match lookup(row, "scheduling.preemptible") {
        Some(Json::Bool(true)) => "true",
        Some(Json::Bool(false)) | None => "",
        _ => return None,
    };
    Some(vec![
        cell(row, "name")?,
        cell(row, "zone.basename()")?,
        cell(row, "machineType.basename()")?,
        preemptible.into(),
        internal,
        external,
        cell(row, "status")?,
    ])
}

fn run(row: &Json) -> Option<Vec<String>> {
    let meta = row.get("metadata")?;
    let annotations = meta.get("annotations");
    if annotations.is_some_and(|a| a.get("run.googleapis.com/multi-region-regions").is_some()) {
        return None;
    }
    let modifier = annotations
        .and_then(|a| a.get_str("serving.knative.dev/lastModifier"))
        .unwrap_or_default();
    let region = meta
        .get("labels")?
        .get_str("cloud.googleapis.com/location")?;
    let status = row.get("status")?;
    let conditions = status
        .get("conditions")
        .map_or(Some(&[][..]), Json::as_array)?;
    let ready = conditions
        .iter()
        .find(|v| v.get_str("type") == Some("Ready"));
    let symbol = match ready.and_then(|v| v.get_str("status")) {
        Some("True") => "✔",
        Some("False")
            if status.get_str("latestReadyRevisionName").is_some_and(|v| {
                !v.is_empty() && Some(v) != status.get_str("latestCreatedRevisionName")
            }) =>
        {
            "!"
        }
        Some("False") => "X",
        Some("Unknown") | None => "…",
        _ => return None,
    };
    let time = ready
        .and_then(|v| v.get_str("lastTransitionTime"))
        .unwrap_or_default();
    Some(vec![
        symbol.into(),
        meta.get_str("name")?.into(),
        region.into(),
        cell(status, "url")?,
        modifier.into(),
        time.into(),
    ])
}

fn layout(rows: &[Vec<String>], out: &mut String) -> Option<()> {
    let mut widths = vec![0; rows.first()?.len()];
    for row in rows {
        if row.len() != widths.len() {
            return None;
        }
        for (width, text) in widths.iter_mut().zip(row) {
            if text.len() > 4096 || text.chars().any(char::is_control) {
                return None;
            }
            *width = (*width).max(text.chars().map(char_width).sum());
        }
    }
    for row in rows {
        let start = out.len();
        for (i, text) in row.iter().enumerate() {
            out.push_str(text);
            if i + 1 < row.len() {
                let n = widths[i] - text.chars().map(char_width).sum::<usize>() + 2;
                out.extend(std::iter::repeat_n(' ', n));
            }
        }
        let n = out[start..].trim_end_matches(' ').len();
        out.truncate(start + n);
        out.push('\n');
        if out.len() > RPC_LIMIT {
            return None;
        }
    }
    Some(())
}

impl Spec {
    pub(super) fn explicit(words: &[&str], headers: bool) -> Self {
        let kind = match words {
            ["projects", "list"] => Kind::Projects,
            ["compute", "instances", "list"] => Kind::Compute,
            ["run", "services", "list"] => Kind::Run,
            ["iam", "service-accounts", "list"] => Kind::Iam,
            ["services", "list"] => Kind::Services,
            _ => Kind::Other,
        };
        Self {
            kind,
            headers,
            implicit: false,
        }
    }
    pub(super) fn implicit(words: &[&str]) -> Option<Self> {
        let mut spec = Self::explicit(words, true);
        spec.implicit = true;
        (spec.kind != Kind::Other).then_some(spec)
    }
    fn default_columns(self) -> Option<&'static [&'static str]> {
        Some(match self.kind {
            Kind::Projects => &["PROJECT_ID", "NAME", "PROJECT_NUMBER", "ENVIRONMENT"],
            Kind::Compute => &[
                "NAME",
                "ZONE",
                "MACHINE_TYPE",
                "PREEMPTIBLE",
                "INTERNAL_IP",
                "EXTERNAL_IP",
                "STATUS",
            ],
            Kind::Run => &[
                "",
                "SERVICE",
                "REGION",
                "URL",
                "LAST DEPLOYED BY",
                "LAST DEPLOYED AT",
            ],
            Kind::Iam => &["DISPLAY NAME", "EMAIL", "DISABLED"],
            Kind::Services => &["NAME", "TITLE"],
            Kind::Other => return None,
        })
    }
    fn values(self, row: &Json) -> Option<Vec<String>> {
        let keys: &[&str] = match self.kind {
            Kind::Projects => &["projectId", "name", "projectNumber", "environment"],
            Kind::Services => &["config.name", "config.title"],
            Kind::Iam => &["displayName", "email", "disabled"],
            Kind::Compute => return compute(row),
            Kind::Run => return run(row),
            Kind::Other => return None,
        };
        keys.iter().map(|k| cell(row, k)).collect()
    }
    pub(super) fn render(
        self,
        cols: &[String],
        rows: &mut [Json],
        auto_order: bool,
        out: &mut String,
    ) -> Option<()> {
        if rows.is_empty() {
            return Some(());
        }
        let fields = cols.iter().map(|c| column(c)).collect::<Option<Vec<_>>>()?;
        if auto_order
            && self.kind == Kind::Projects
            && (self.implicit || fields.iter().any(|(k, _)| *k == "projectId"))
        {
            rows.sort_by(|a, b| a.get_str("projectId").cmp(&b.get_str("projectId")));
        }
        let mut data = Vec::new();
        if self.headers {
            let header = if self.implicit {
                self.default_columns()?
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            } else {
                fields
                    .iter()
                    .map(|(key, label)| label.map_or_else(|| title(key, self.kind), str::to_owned))
                    .collect()
            };
            data.push(header);
        }
        let mut budget = RPC_LIMIT;
        if rows.len().checked_mul(cols.len().max(7))? > 1_000_000 {
            return None;
        }
        for row in rows {
            let values = if self.implicit {
                self.values(row)?
            } else {
                fields
                    .iter()
                    .map(|(k, _)| cell(row, k))
                    .collect::<Option<Vec<_>>>()?
            };
            for v in &values {
                budget = budget.checked_sub(v.len())?;
            }
            data.push(values);
        }
        layout(&data, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gcloud::output::Display;

    fn output(words: &[&str], fmt: &str, raw: &str) -> Option<String> {
        let display = Display::parse(fmt, words, &mut crate::google::Args::default())?;
        String::from_utf8(display.render(raw.as_bytes())?).ok()
    }

    #[test]
    fn implicit_profiles_and_explicit_columns() {
        let sample = r#"[{"projectId":"z","name":"範例","projectNumber":"42"},{"projectId":"a","name":"X","projectNumber":"13"}]"#;
        let projects = &["projects", "list"];
        assert_eq!(output(projects,"",sample).unwrap(),"PROJECT_ID  NAME  PROJECT_NUMBER  ENVIRONMENT\na           X     13\nz           範例  42\n");
        assert_eq!(
            output(projects, "table(name,projectId)", sample).unwrap(),
            "NAME  PROJECT_ID\nX     a\n範例  z\n"
        );
        assert_eq!(
            output(projects, "table[no-heading](name,projectNumber)", sample).unwrap(),
            "範例  42\nX     13\n"
        );
        assert_eq!(
            output(projects, "table(projectId:label=PROJECT,name)", sample).unwrap(),
            "PROJECT  NAME\na        X\nz        範例\n"
        );
        assert_eq!(
            output(projects, "yaml(projectId)", sample).unwrap(),
            "---\nprojectId: z\n---\nprojectId: a\n"
        );
        assert_eq!(output(projects, "table(name)", "[]").unwrap(), "");
        assert_eq!(
            output(
                &["projects", "describe", "z"],
                "",
                r#"{"number":"42","name":"範例"}"#
            )
            .unwrap(),
            "name: 範例\nnumber: '42'\n"
        );
        assert_eq!(
            output(
                &["services", "list"],
                "",
                r#"[{"config":{"name":"cloud","title":"Cloud"}}]"#
            )
            .unwrap(),
            "NAME   TITLE\ncloud  Cloud\n"
        );
        assert_eq!(
            output(
                &["iam", "service-accounts", "list"],
                "table(displayName,disabled)",
                r#"[{"displayName":"App","disabled":true}]"#
            )
            .unwrap(),
            "DISPLAY NAME  DISABLED\nApp           True\n"
        );
        assert_eq!(
            output(
                &["iam", "service-accounts", "list"],
                "",
                r#"[{"displayName":"App","email":"x@example.invalid","disabled":false}]"#
            )
            .unwrap(),
            "DISPLAY NAME  EMAIL              DISABLED\nApp           x@example.invalid  False\n"
        );
        assert_eq!(
            title("networkInterfaces[0].networkIP", Kind::Compute),
            "NETWORK_IP"
        );
        for fmt in [
            "table()",
            "table(a:label=)",
            "table(a:label=x,y:sort=1)",
            "table(a.transform())",
            "table(a[].b)",
            "table[box](a)",
        ] {
            assert!(output(projects, fmt, sample).is_none(), "{fmt}");
        }
        assert!(output(projects, "table(name)", r#"[{"name":"a\tb"}]"#).is_none());
        assert!(output(projects, "table(name)", r#"[{"name":{}}]"#).is_none());
        assert!(layout(&[vec![String::new()], vec![]], &mut String::new()).is_none());
    }

    #[test]
    fn workload_status_and_networks_are_not_guessed() {
        let obj = r#"{"metadata":{"name":"demo","annotations":{"serving.knative.dev/lastModifier":"bot"},"labels":{"cloud.googleapis.com/location":"west"}},"status":{"conditions":[{"type":"Ready","status":"True","lastTransitionTime":"2026-06-01T01:23:45Z"}],"url":"https://test.invalid"}}"#;
        let words = &["run", "services", "list"];
        let result = output(words, "", obj).unwrap();
        assert_eq!(result,"   SERVICE  REGION  URL                   LAST DEPLOYED BY  LAST DEPLOYED AT\n✔  demo     west    https://test.invalid  bot               2026-06-01T01:23:45Z\n");
        for (status, symbol) in [("False", "X"), ("Unknown", "…")] {
            assert!(output(words, "", &obj.replace("True", status))
                .unwrap()
                .lines()
                .nth(1)
                .unwrap()
                .starts_with(symbol));
        }
        let stale = obj.replace("True", "False").replace(
            r#""conditions":"#,
            r#""latestReadyRevisionName":"a","latestCreatedRevisionName":"b","conditions":"#,
        );
        assert!(output(words, "", &stale).unwrap().contains("\n! "));
        assert!(output(words, "", &obj.replace("True", "Other")).is_none());
        assert!(output(
            words,
            "",
            &obj.replace(
                "serving.knative.dev/lastModifier",
                "run.googleapis.com/multi-region-regions"
            )
        )
        .is_none());
        assert!(output(words, "", r#"{"metadata":{"name":"demo"}}"#).is_none());

        let vm = r#"{"name":"server","zone":"zones/west","machineType":"types/m1","scheduling":{"preemptible":true},"networkInterfaces":[{"networkIP":"10.1.2.3","accessConfigs":[{"natIP":"192.0.2.1"}]}],"status":"RUNNING"}"#;
        let words = &["compute", "instances", "list"];
        assert_eq!(output(words,"",vm).unwrap(),"NAME    ZONE  MACHINE_TYPE  PREEMPTIBLE  INTERNAL_IP  EXTERNAL_IP  STATUS\nserver  west  m1            true         10.1.2.3     192.0.2.1    RUNNING\n");
        assert_eq!(
            output(words, "table(zone.basename())", vm).unwrap(),
            "ZONE\nwest\n"
        );
        assert!(output(words, "", &vm.replace("true", "false"))
            .unwrap()
            .contains("10.1.2.3"));
        for invalid in [
            r#"{"networkInterfaces":[{},{}]}"#,
            r#"{"networkInterfaces":[{"ipv6AccessConfigs":[{}]}]}"#,
            r#"{"scheduling":{"preemptible":"false"}}"#,
        ] {
            assert!(output(words, "", invalid).is_none());
        }
    }
}

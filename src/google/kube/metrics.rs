//! kubectl top for metrics.k8s.io/v1beta1. Add the Kubernetes quantities
//! before rounding CPU to millicores and displaying whole MiB.
use super::{dns, table, Json, Resource};
use crate::google::http::{self, Api, Error, Response};
use std::collections::BTreeMap;

const VERSION: &str = "metrics.k8s.io/v1beta1";
const MIB: u64 = 1024 * 1024;

fn quantity(raw: &str, cpu: bool) -> Option<u64> {
    let n = raw
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(raw.len());
    let (amount, suffix) = raw.split_at(n);
    let unit: u64 = match (cpu, suffix) {
        (true, "n") | (false, "") => 1,
        (true, "u") | (false, "k") => 1_000,
        (true, "m") | (false, "M") => 1_000_000,
        (true, "") | (false, "G") => 1_000_000_000,
        (false, "Ki") => 1024,
        (false, "Mi") => MIB,
        (false, "Gi") => 1 << 30,
        (false, "Ti") => 1 << 40,
        (false, "Pi") => 1 << 50,
        _ => return None,
    };
    let (whole, fraction) = amount.split_once('.').unwrap_or((amount, ""));
    let mut value = whole.parse::<u64>().ok()?.checked_mul(unit)?;
    if !fraction.is_empty() {
        if fraction.len() > 9 {
            return None;
        }
        let extra = (fraction.parse::<u128>().ok()?).checked_mul(unit.into())?;
        let scale = 10u128.pow(fraction.len() as u32);
        if extra % scale != 0 {
            return None;
        }
        value = value.checked_add(u64::try_from(extra / scale).ok()?)?;
    }
    Some(value)
}

#[derive(Default, Copy, Clone)]
struct Usage {
    cpu: u64,
    mem: u64,
}
impl Usage {
    fn parse(values: &Json) -> Option<Self> {
        Some(Self {
            cpu: quantity(values.get_str("cpu")?, true)?,
            mem: quantity(values.get_str("memory")?, false)?,
        })
    }
    fn add(&mut self, value: Self) -> Option<()> {
        self.cpu = self.cpu.checked_add(value.cpu)?;
        self.mem = self.mem.checked_add(value.mem)?;
        Some(())
    }
    fn millicores(self) -> u64 {
        self.cpu.div_ceil(1_000_000)
    }
    fn cpu(self) -> String {
        format!("{}m", self.millicores())
    }
    fn memory(self) -> String {
        format!("{}Mi", self.mem / MIB)
    }
}

struct Metric<'a> {
    name: &'a str,
    ns: &'a str,
    usage: Usage,
    containers: Vec<Metric<'a>>,
}
fn sort(metrics: &mut [Metric<'_>], by: Option<&str>) -> Option<()> {
    match by {
        None => metrics.sort_by(|a, b| (a.ns, a.name).cmp(&(b.ns, b.name))),
        Some("cpu") => metrics.sort_by_key(|v| std::cmp::Reverse(v.usage.millicores())),
        Some("memory") => metrics.sort_by_key(|v| std::cmp::Reverse(v.usage.mem)),
        _ => return None,
    }
    Some(())
}

fn records<'a>(req: &Json, doc: &'a Json, node: bool) -> Option<Vec<Metric<'a>>> {
    if doc.get_str("apiVersion")? != VERSION {
        return None;
    }
    let expected = req.get_str("name");
    let kind = match (node, expected.is_some()) {
        (true, true) => "NodeMetrics",
        (true, false) => "NodeMetricsList",
        (false, true) => "PodMetrics",
        (false, false) => "PodMetricsList",
    };
    if doc.get_str("kind")? != kind || !super::complete_list(doc) {
        return None;
    }
    let items = if expected.is_some() {
        std::slice::from_ref(doc)
    } else {
        doc.get("items")?.as_array()?
    };
    if items.is_empty() || items.len() > 100_000 {
        return None;
    }
    let mut metrics = Vec::new();
    let by = req.get_str("sort");
    for item in items {
        let meta = item.get("metadata")?;
        let name = meta.get_str("name").filter(|n| dns(n))?;
        if expected.is_some_and(|target| target != name) {
            return None;
        }
        let mut usage = Usage::default();
        let mut containers = Vec::new();
        let mut ns = "";
        if node {
            usage = Usage::parse(item.get("usage")?)?;
        } else {
            ns = meta.get_str("namespace").filter(|n| dns(n))?;
            if req.get_str("namespace").is_some_and(|n| ns != n) {
                return None;
            }
            for c in item.get("containers")?.as_array()? {
                let v = Usage::parse(c.get("usage")?)?;
                usage.add(v)?;
                containers.push(Metric {
                    name: c.get_str("name").filter(|s| dns(s))?,
                    ns,
                    usage: v,
                    containers: vec![],
                });
            }
            if containers.is_empty() {
                return None;
            }
            sort(&mut containers, by)?;
        }
        metrics.push(Metric {
            name,
            ns,
            usage,
            containers,
        });
    }
    sort(&mut metrics, by)?;
    Some(metrics)
}

fn pods(req: &Json, records: Vec<Metric<'_>>) -> Option<String> {
    let all = req.get("namespace").is_none();
    let split = req.get_bool("containers") == Some(true);
    let mut rows = Vec::new();
    let mut total = Usage::default();
    let mut head = Vec::new();
    if all {
        head.push("NAMESPACE".to_string());
    }
    if split {
        head.push("POD".to_string());
    }
    head.extend(["NAME".into(), "CPU(cores)".into(), "MEMORY(bytes)".into()]);
    let fields = head.len();
    if req.get_bool("no_headers") != Some(true) {
        rows.push(head);
    }
    for rec in records {
        total.add(rec.usage)?;
        let mut cols = Vec::new();
        if all {
            cols.push(rec.ns.to_string());
        }
        cols.push(rec.name.to_string());
        if split {
            for sub in rec.containers {
                let mut values = cols.clone();
                values.extend([sub.name.to_string(), sub.usage.cpu(), sub.usage.memory()]);
                rows.push(values);
            }
        } else {
            cols.extend([rec.usage.cpu(), rec.usage.memory()]);
            rows.push(cols);
        }
    }
    if req.get_bool("sum") == Some(true) {
        let mut bar = vec![String::new(); fields - 2];
        let mut values = bar.clone();
        bar.extend(["________".into(), "________".into()]);
        values.extend([total.cpu(), total.memory()]);
        rows.extend([bar, values]);
    }
    table::layout(rows, true)
}

fn ratio(used: u64, available: u64) -> Option<String> {
    let n = (100 * u128::from(used)).checked_div(available.into())?;
    Some(format!("{n}%"))
}

fn nodes(req: &Json, records: Vec<Metric<'_>>, doc: &Json) -> Option<String> {
    let single = req.get("name").is_some();
    if !super::complete_list(doc)
        || doc.get_str("apiVersion")? != "v1"
        || doc.get_str("kind")? != if single { "Node" } else { "NodeList" }
    {
        return None;
    }
    let items = if single {
        std::slice::from_ref(doc)
    } else {
        doc.get("items")?.as_array()?
    };
    let capacity = if req.get_bool("capacity") == Some(true) {
        "capacity"
    } else {
        "allocatable"
    };
    let mut values = BTreeMap::new();
    for item in items {
        let name = item.get("metadata")?.get_str("name")?;
        let total = Usage::parse(item.get("status")?.get(capacity)?)?;
        if values.insert(name, total).is_some() {
            return None;
        }
    }
    let mut rows = Vec::new();
    if req.get_bool("no_headers") != Some(true) {
        rows.push(
            ["NAME", "CPU(cores)", "CPU(%)", "MEMORY(bytes)", "MEMORY(%)"]
                .map(str::to_owned)
                .to_vec(),
        );
    }
    for rec in records {
        let total = values.remove(rec.name)?;
        let usage = rec.usage;
        rows.push(vec![
            rec.name.into(),
            usage.cpu(),
            ratio(usage.millicores(), total.millicores())?,
            usage.memory(),
            ratio(usage.mem, total.mem)?,
        ]);
    }
    if !values.is_empty() {
        return None;
    }
    table::layout(rows, true)
}

pub(super) fn request(
    api: &mut Api<'_>,
    req: &Json,
    res: &Resource,
    server: &str,
) -> Response<Json> {
    let node = res.kind == "Node";
    let groups = api.get(&format!("{server}/apis"))?;
    let groups = groups
        .get("groups")
        .and_then(Json::as_array)
        .ok_or_else(Error::invalid)?;
    let Some(metrics) = groups
        .iter()
        .find(|group| group.get_str("name") == Some("metrics.k8s.io"))
    else {
        return Ok(http::result(
            1,
            String::new(),
            "error: Metrics API not available\n".to_owned(),
        ));
    };
    if !metrics
        .get("versions")
        .and_then(Json::as_array)
        .is_some_and(|versions| {
            versions
                .iter()
                .any(|v| v.get_str("groupVersion") == Some(VERSION))
        })
    {
        return Err(Error::invalid());
    }
    let mut path = String::new();
    if let Some(ns) = req.get_str("namespace") {
        path += &format!("/namespaces/{ns}");
    }
    path.push('/');
    path += res.plural;
    if let Some(name) = req.get_str("name") {
        path.push('/');
        path += name;
    }
    if let Some(selector) = req.get_str("selector") {
        path += "?labelSelector=";
        path += &http::encode(selector).replace("%20", "+");
    }
    let response = api.get(&format!("{server}/apis/{VERSION}{path}"))?;
    let values = records(req, &response, node).ok_or_else(Error::invalid)?;
    let output = if node {
        nodes(req, values, &api.get(&format!("{server}/api/v1{path}"))?)
    } else {
        pods(req, values)
    }
    .ok_or_else(Error::invalid)?;
    Ok(http::result(0, output, String::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantities_are_exact_and_overflow_defers() {
        for (raw, expected) in [
            ("2", 2_000_000_000),
            ("0.5", 500_000_000),
            ("1.001m", 1_001_000),
            ("2u", 2000),
            ("1n", 1),
        ] {
            assert_eq!(quantity(raw, true), Some(expected), "{raw}");
        }
        for (raw, expected) in [
            ("8", 8),
            ("2k", 2000),
            ("3M", 3_000_000),
            ("1G", 1_000_000_000),
            ("1Ki", 1024),
            ("2Mi", 2 * MIB),
            ("0.5Gi", 1 << 29),
            ("1Ti", 1 << 40),
            ("1Pi", 1 << 50),
        ] {
            assert_eq!(quantity(raw, false), Some(expected), "{raw}");
        }
        for invalid in [
            "",
            "bad",
            "1.1n",
            "1.0123456789",
            "-1m",
            "1.2.3",
            "18446744073709551615m",
        ] {
            assert_eq!(quantity(invalid, true), None, "{invalid}");
        }
        assert_eq!(quantity("65536Pi", false), None);
        assert_eq!(ratio(5, 0), None);
        assert_eq!(ratio(u64::MAX, u64::MAX).as_deref(), Some("100%"));
        let mut full = Usage {
            cpu: u64::MAX,
            mem: 0,
        };
        assert!(full.add(Usage { cpu: 1, mem: 0 }).is_none());
        assert!(Usage::parse(&Json::parse(r#"{"cpu":"0"}"#).unwrap()).is_none());
    }

    #[test]
    fn require_matching_complete_metrics_and_capacity() {
        let req = Json::parse(r#"{"namespace":"team"}"#).unwrap();
        let raw = r#"{"kind":"PodMetricsList","apiVersion":"metrics.k8s.io/v1beta1","items":[{"metadata":{"name":"p","namespace":"team"},"containers":[{"name":"c","usage":{"cpu":"1n","memory":"1Mi"}}]}]}"#;
        for bad in [raw.replace("v1beta1","v2"),raw.replace("PodMetricsList","NodeMetricsList"),raw.replace("team","another"),raw.replace("1Mi","unknown"),raw.replace("containers","initContainers"),raw.replace(r#""name":"p""#,r#""name":"../bad""#),
            r#"{"kind":"PodMetricsList","apiVersion":"metrics.k8s.io/v1beta1","items":[]}"#.into(),
            r#"{"kind":"PodMetricsList","apiVersion":"metrics.k8s.io/v1beta1","items":[{"metadata":{"name":"p","namespace":"team"},"containers":[]}]}"#.into()]{
            assert!(records(&req,&Json::parse(&bad).unwrap(),false).is_none(),"{bad}");
        }
        let invalid = Json::parse(r#"{"namespace":"team","sort":"disk"}"#).unwrap();
        assert!(records(&invalid, &Json::parse(raw).unwrap(), false).is_none());
        let named = Json::parse(r#"{"name":"worker"}"#).unwrap();
        let wrong=Json::parse(r#"{"kind":"NodeMetrics","apiVersion":"metrics.k8s.io/v1beta1","metadata":{"name":"other"}}"#).unwrap();
        assert!(records(&named, &wrong, true).is_none());
        let list = Json::parse("{}").unwrap();
        let item =
            r#"{"metadata":{"name":"worker"},"status":{"allocatable":{"cpu":"1","memory":"1Gi"}}}"#;
        for bad in [
            format!(r#"{{"apiVersion":"v1","kind":"NodeList","items":[{item}]}}"#),
            format!(r#"{{"apiVersion":"v1","kind":"NodeList","items":[{item},{item}]}}"#),
            r#"{"apiVersion":"v2","kind":"NodeList","items":[]}"#.into(),
            r#"{"apiVersion":"v1","kind":"Node","items":[]}"#.into(),
        ] {
            assert!(
                nodes(&list, vec![], &Json::parse(&bad).unwrap()).is_none(),
                "{bad}"
            );
        }
    }
}

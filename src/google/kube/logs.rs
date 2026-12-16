//! One bounded, non-following Pod log request. Deployment and selector
//! expansion and multiple concurrent log streams stay with kubectl.
use super::{dns, field, Args, Json};
use crate::google::Fields;

fn decimal(text: &str) -> Option<i64> {
    if !text.bytes().all(|b| b.is_ascii_digit()) || (text.starts_with('0') && text.len() > 1) {
        return None;
    }
    text.parse().ok()
}

// Subset of time.ParseDuration used for --since. Preserve the Go
// nanosecond bound even though the PodLogOptions wire format is seconds.
fn seconds(mut text: &str) -> Option<i64> {
    let mut total = 0i64;
    if text.is_empty() {
        return None;
    }
    while !text.is_empty() {
        let index = text.find(|c: char| !c.is_ascii_digit())?;
        let n = decimal(&text[..index])?;
        let unit = match text.as_bytes()[index] {
            b'h' => 3600,
            b'm' => 60,
            b's' => 1,
            _ => return None,
        };
        total = total.checked_add(n.checked_mul(unit)?)?;
        text = &text[index + 1..];
    }
    (total <= i64::MAX / 1_000_000_000).then_some(total)
}

fn container(name: &str) -> bool {
    dns(name) && name.len() <= 63 && !name.contains('.')
}

pub(super) fn parse(words: &[&str], args: &mut Args<'_>) -> Option<Fields> {
    let (pod, requested) = match words {
        [name] => (*name, args.take(&["-c", "--container"])),
        [name, container] => (*name, Some(*container)),
        _ => return None,
    };
    let name = pod
        .strip_prefix("pod/")
        .or_else(|| pod.strip_prefix("pods/"))
        .unwrap_or(pod);
    if !dns(name) {
        return None;
    }
    let mut fields = Vec::new();
    field(&mut fields, "format", "logs");
    field(&mut fields, "name", name);
    if let Some(value) = requested {
        if !container(value) {
            return None;
        }
        field(&mut fields, "container", value);
    }
    if let Some(value) = args.take(&["--since"]) {
        let secs = seconds(value)?;
        if secs != 0 {
            fields.push(("sinceSeconds".into(), Json::Int(secs)));
        }
    }
    for (flag, key) in [("--limit-bytes", "limitBytes"), ("--tail", "tailLines")] {
        if let Some(value) = args.take(&[flag]) {
            let n = decimal(value)?;
            if n == 0 && key == "limitBytes" {
                return None;
            }
            fields.push((key.into(), Json::Int(n)));
        }
    }
    if args.take(&["--previous", "-p"]).is_some() {
        fields.push(("previous".into(), Json::Bool(true)));
    }
    for flag in ["--timestamps", "--prefix"] {
        if args.take(&[flag]).is_some() {
            fields.push((flag[2..].into(), Json::Bool(true)));
        }
    }
    Some(fields)
}

#[cfg(target_os = "macos")]
pub(super) use daemon::request;

#[cfg(target_os = "macos")]
mod daemon {
    use super::*;
    use crate::google::http::{self, Api, Error, Response};
    use crate::ipc::RPC_LIMIT;

    fn containers<'a>(pod: &'a Json, key: &str) -> Option<Vec<&'a str>> {
        let list = pod
            .get("spec")?
            .get(key)
            .map_or(Some(&[][..]), Json::as_array)?;
        list.iter()
            .map(|c| c.get_str("name").filter(|name| container(name)))
            .collect()
    }

    fn prefixed(text: &str, prefix: &str) -> Option<String> {
        let count = text.split_inclusive('\n').count();
        let len = text.len().checked_add(prefix.len().checked_mul(count)?)?;
        if len > RPC_LIMIT {
            return None;
        }
        let mut output = String::with_capacity(len);
        for line in text.split_inclusive('\n') {
            output.push_str(prefix);
            output.push_str(line);
        }
        Some(output)
    }

    pub(in crate::google::kube) fn request(
        api: &mut Api<'_>,
        req: &Json,
        server: &str,
        pod: &Json,
    ) -> Response<Json> {
        let meta = pod.get("metadata").ok_or_else(Error::invalid)?;
        let name = req.get_str("name").ok_or_else(Error::invalid)?;
        let ns = req.get_str("namespace").ok_or_else(Error::invalid)?;
        if meta.get_str("name") != Some(name) || meta.get_str("namespace") != Some(ns) {
            return Err(Error::invalid());
        }
        let normal = containers(pod, "containers").ok_or_else(Error::invalid)?;
        let init = containers(pod, "initContainers").ok_or_else(Error::invalid)?;
        let temp = containers(pod, "ephemeralContainers").ok_or_else(Error::invalid)?;
        // kubectl's presentation and ordering of ephemeral containers is
        // distinct. Do not guess a target or request any log data for these.
        if normal.is_empty() || !temp.is_empty() {
            return Err(Error::invalid());
        }
        let choices = || {
            normal
                .iter()
                .map(|s| s.to_string())
                .chain(init.iter().map(|s| format!("{s} (init)")))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut warning = String::new();
        let selected = if let Some(target) = req.get_str("container") {
            if !container(target) {
                return Err(Error::invalid());
            }
            if !normal.contains(&target) && !init.contains(&target) {
                return Ok(http::result(
                    1,
                    String::new(),
                    format!(
                        "error: container {target} is not valid for pod {name} out of: {}\n",
                        choices()
                    ),
                ));
            }
            target
        } else if let Some(target) = meta
            .get("annotations")
            .and_then(|a| a.get_str("kubectl.kubernetes.io/default-container"))
        {
            if !normal.contains(&target) {
                return Err(Error::invalid());
            }
            target
        } else {
            if normal.len() > 1 || !init.is_empty() {
                warning = format!(
                    "Defaulted container \"{}\" out of: {}\n",
                    normal[0],
                    choices()
                );
            }
            normal[0]
        };
        let mut url =
            format!("{server}/api/v1/namespaces/{ns}/pods/{name}/log?container={selected}");
        for key in [
            "limitBytes",
            "previous",
            "sinceSeconds",
            "tailLines",
            "timestamps",
        ] {
            if let Some(value) = req.get(key) {
                match (key, value) {
                    ("previous" | "timestamps", Json::Bool(true)) => url += &format!("&{key}=true"),
                    ("sinceSeconds" | "limitBytes" | "tailLines", Json::Int(v)) if *v >= 0 => {
                        url += &format!("&{key}={v}")
                    }
                    _ => return Err(Error::invalid()),
                }
            }
        }
        let text = api.pod_logs(&url)?;
        let out = if req.get_bool("prefix") == Some(true) {
            prefixed(&text, &format!("[pod/{name}/{selected}] ")).ok_or_else(Error::invalid)?
        } else {
            text
        };
        Ok(http::result(0, out, warning))
    }

    #[cfg(test)]
    #[test]
    fn prefix_preserves_line_endings_and_enforces_the_response_limit() {
        assert_eq!(prefixed("", "p").unwrap(), "");
        assert_eq!(prefixed("a\r\n\nb", "p").unwrap(), "pa\r\np\npb");
        assert!(prefixed(&"\n".repeat(100_000), &"p".repeat(200)).is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_log_options() {
        for (s, v) in [("10s", 10), ("2h3m1s", 7381), ("0s", 0), ("5m", 300)] {
            assert_eq!(seconds(s), Some(v))
        }
        for s in [
            "",
            "h",
            "4",
            "10.5m",
            "10ms",
            "2d",
            "04s",
            "-1s",
            "999999999999h",
            "9223372036854775807m",
        ] {
            assert_eq!(seconds(s), None)
        }
        for s in [
            "logs",
            "logs -f web",
            "logs deployment/web",
            "logs --follow web",
            "logs web --since 1d",
            "logs web --limit-bytes 0",
            "logs web --tail 010",
            "logs demo -c c d",
            "logs demo a b",
            "logs -A demo",
            "logs demo -c ../web",
            "logs --all-containers demo",
            "logs --prefix=true demo",
            "logs demo -n .",
        ] {
            let words = s.split_whitespace().map(String::from).collect::<Vec<_>>();
            assert!(super::super::parse(&words).is_none(), "{s}");
        }
    }
}

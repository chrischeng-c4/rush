use super::*;
use std::path::PathBuf;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lighthouse")
}

/// Cases that `scripts/lighthouse-unit-cases.mjs` recorded, or the random ones that its
/// `--random` made in `LIGHTHOUSE_UNIT_CASES`.
pub(super) fn unit_cases(name: &str) -> Vec<Json> {
    let dir = std::env::var_os("LIGHTHOUSE_UNIT_CASES")
        .map_or_else(|| fixtures().join("unit-cases"), PathBuf::from);
    let path = dir.join(name);
    match Json::parse(&std::fs::read_to_string(path).unwrap()) {
        Ok(Json::Array(cases)) if !cases.is_empty() => cases,
        other => panic!("{name}: {other:?}"),
    }
}

fn strings(v: Option<&Json>) -> Vec<String> {
    v.and_then(Json::as_array)
        .unwrap_or_default()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect()
}

/// Numbers compare by value, objects without order.
fn same(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Int(_) | Json::Float(_), Json::Int(_) | Json::Float(_)) => a.as_f64() == b.as_f64(),
        (Json::Array(a), Json::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Json::Object(a), Json::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.iter().any(|(j, w)| j == k && same(v, w)))
        }
        _ => a == b,
    }
}

fn kind(plan: &Plan) -> &'static str {
    match plan {
        Plan::Help => "help",
        Plan::Version => "version",
        Plan::ListAudits => "list-all-audits",
        Plan::ListLocales => "list-locales",
        Plan::ListTraceCategories => "list-trace-categories",
        Plan::Usage(_) => "error",
        Plan::Config(_) => "config-error",
        Plan::Refused(_) => "refused",
        Plan::Run(_) => "run",
    }
}

/// Official Lighthouse takes these as an array and goes wrong later, or ignores
/// the repetition; rush refuses them.
fn repeats_a_refused_flag(args: &[String]) -> bool {
    const FLAGS: &[&str] = &[
        "--max-wait-for-load",
        "--throttling-method",
        "--additional-trace-categories",
        "--port",
        "--hostname",
        "--extra-headers",
        "--precomputed-lantern-data-path",
        "--lantern-data-output-path",
    ];
    FLAGS.iter().any(|flag| {
        args.iter()
            .filter(|a| a.split('=').next() == Some(*flag))
            .count()
            > 1
    })
}

/// `scripts/lighthouse-cli-cases.mjs` recorded what official Lighthouse does.
#[test]
fn command_lines_resolve_as_official_lighthouse() {
    let text = std::fs::read_to_string(fixtures().join("official/cli/cases.json")).unwrap();
    let cases = Json::parse(&text).unwrap();
    let cwd = fixtures().join("cli-cases");
    let mut failures = Vec::new();
    for case in cases.as_array().unwrap() {
        let args = strings(case.get("args"));
        // D2: rush refuses plugins before it looks at their names.
        if args.iter().any(|a| a.starts_with("--plugins")) {
            continue;
        }
        let plan = plan(&args, &cwd);
        if repeats_a_refused_flag(&args) {
            match &plan {
                Plan::Refused(m) if m.contains("more than once") => {}
                other => failures.push(format!("{args:?}: {other:?}, want a refusal")),
            }
            continue;
        }
        let want = case.get_str("kind").unwrap();
        if kind(&plan) != want {
            failures.push(format!("{args:?}: {plan:?}, want {want} {case:?}"));
            continue;
        }
        match &plan {
            Plan::Usage(m) | Plan::Config(m) => {
                if Some(m.as_str()) != case.get_str("message") {
                    failures.push(format!("{args:?}: {m:?} != {:?}", case.get_str("message")));
                }
            }
            Plan::Run(run) => {
                if run.urls != strings(case.get("urls")) {
                    failures.push(format!("{args:?}: urls {:?}", run.urls));
                }
                // `--chrome-flags` absent is one empty string in yargs.
                let mut flags = strings(case.get("chromeFlags"));
                flags.retain(|f| !f.is_empty());
                if run.chrome_flags != flags {
                    failures.push(format!("{args:?}: chrome flags {:?}", run.chrome_flags));
                }
                let settings = case.get("settings").unwrap();
                for (key, value) in settings.as_object().unwrap() {
                    let got = run.settings.get(key);
                    if !got.is_some_and(|g| same(g, value)) {
                        failures.push(format!("{args:?}: {key} = {got:?}, want {value:?}"));
                    }
                }
                let extra = run.settings.as_object().unwrap().len();
                if extra != settings.as_object().unwrap().len() {
                    failures.push(format!("{args:?}: {extra} settings"));
                }
                let categories: Vec<(String, usize)> = case
                    .get("categories")
                    .and_then(Json::as_object)
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.as_u64().unwrap() as usize))
                    .collect();
                if run.categories != categories {
                    failures.push(format!("{args:?}: categories {:?}", run.categories));
                }
                if run.audits.len() as u64 != case.get_u64("audits").unwrap() {
                    failures.push(format!("{args:?}: {} audits", run.audits.len()));
                }
            }
            _ => {}
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The settings of the recorded runs are those of their reports, with `channel` `cli`.
#[test]
fn settings_match_the_recorded_reports() {
    for name in ["full", "devtools", "good", "notfound"] {
        let dir = fixtures().join("official/runs").join(name);
        let run_json =
            Json::parse(&std::fs::read_to_string(dir.join("run.json")).unwrap()).unwrap();
        let mut args = vec![run_json.get_str("url").unwrap().to_string()];
        args.extend(strings(run_json.get("flags")));
        let gz = std::process::Command::new("/usr/bin/gzip")
            .arg("-dc")
            .arg(dir.join("report.json.gz"))
            .output()
            .unwrap();
        let report = Json::parse(std::str::from_utf8(&gz.stdout).unwrap()).unwrap();
        let official = report.get("configSettings").unwrap();
        let Plan::Run(run) = plan(&args, &dir) else {
            panic!("{name}: {args:?}");
        };
        assert_eq!(run.settings.get_str("channel"), Some("cli"));
        let audits = report.get("audits").and_then(Json::as_object).unwrap();
        let order: Vec<&String> = audits.iter().map(|(id, _)| id).collect();
        assert_eq!(run.audits.iter().collect::<Vec<_>>(), order, "{name}");
        for (key, value) in official.as_object().unwrap() {
            // The report was made with `-A`; output and modes are those of that run.
            if ["output", "auditMode", "gatherMode"].contains(&key.as_str()) {
                continue;
            }
            let got = run.settings.get(key);
            assert!(
                got.is_some_and(|g| same(g, value)),
                "{name}: {key} = {got:?}, want {value:?}"
            );
        }
    }
}

#[test]
fn a_repeated_flag_is_refused_not_guessed() {
    let cwd = fixtures().join("cli-cases");
    for (args, needle) in [
        // Official Lighthouse would run these with an array as the value.
        (
            &[
                "u",
                "--form-factor=desktop",
                "--form-factor=desktop",
                "--screenEmulation.mobile=false",
            ][..],
            "--form-factor",
        ),
        (
            &[
                "u",
                "--config-path=desktop.json",
                "--config-path=desktop.json",
            ],
            "--config-path",
        ),
        (&["u", "--preset=perf", "--preset=perf"], "--preset"),
        (
            &[
                "u",
                "--cli-flags-path=flags.json",
                "--cli-flags-path=flags.json",
            ],
            "--cli-flags-path",
        ),
    ] {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        match plan(&args, &cwd) {
            Plan::Refused(m) => {
                assert!(
                    m.contains(needle) && m.contains("more than once"),
                    "{args:?}: {m}"
                )
            }
            other => panic!("{args:?}: {other:?}"),
        }
    }
}

#[test]
fn what_rush_refuses() {
    let cwd = fixtures().join("cli-cases");
    for (args, needle) in [
        (&["u", "--port=9222"][..], "--port"),
        (&["u", "--port=abc"], "--port"),
        (&["u", "--hostname=example.com"], "--hostname"),
        (&["u", "--debug-navigation"], "--debug-navigation"),
        (&["u", "--plugins=lighthouse-plugin-x"], "--plugins"),
        (&["u", "--config-path=x.js"], ".js"),
        (&["u", "--config-path=custom.json"], "audits"),
        (&["u", "--config-path=missing.json"], "missing.json"),
    ] {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        match plan(&args, &cwd) {
            Plan::Refused(m) => assert!(m.contains(needle), "{args:?}: {m}"),
            other => panic!("{args:?}: {other:?}"),
        }
    }
    for args in [
        &["u", "--port=0"][..],
        &["u", "--hostname=localhost"],
        &["u", "--hostname=a.localhost"],
        &["u", "--hostname=127.0.0.1"],
    ] {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        assert!(matches!(plan(&args, &cwd), Plan::Run(_)), "{args:?}");
    }
}

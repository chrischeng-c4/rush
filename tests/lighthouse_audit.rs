//! Issue #172: `lighthouse -A` for the 9 SEO audits that need no axe-core. The artifacts and
//! the expected reports are those of official Lighthouse 13.9.1. Chrome is not started.
#![cfg(target_os = "macos")]

mod common;

use common::{command, Fixture, RUSH};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/lighthouse");
const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/scripts/lighthouse-fixtures.py"
);
/// The changes that `scripts/lighthouse-audit-cases.mjs` makes to `full` for `changed`.
const CHANGES: &str = r#"
        a["Stacks"] = [{"detector": "js", "id": i, "name": i} for i in ["react", "x", "wordpress", "react"]]
        error = {"sentinel": "__ErrorSentinel"}
        a["MetaElements"] = {
            "sentinel": "__LighthouseErrorSentinel", "code": "NO_FCP",
            "stack": "LighthouseError: NO_FCP\n    at x", "properties": {},
            "cause": {**error, "message": "inner", "stack": "Error: inner\n    at y"}}
        a["AnchorElements"] = {
            **error, "message": 'Protocol error (Runtime.evaluate): "gone"', "stack": "Error: gone\n    at z"}
        del a["RobotsTxt"]
        a["Accessibility"] = {**error, "message": "axe", "stack": "Error: axe"}
        a["settings"]["disableFullPageScreenshot"] = True"#;
const RUNS: [&str; 6] = [
    "devtools", "full", "good", "insecure", "notfound", "redirect",
];
const NINE: &str = "canonical,crawlable-anchors,hreflang,http-status-code,is-crawlable,\
                    link-text,meta-description,robots-txt,structured-data";

/// The recorded artifacts in `dir`, with settings that ask for `audits`, and then `change`
/// (Python) on `a`, the artifacts.
fn artifacts(run: &str, dir: &Path, audits: &str, change: &str) {
    let program = format!(
        r#"
import gzip, json, os, sys
source, dir, audits = sys.argv[1:]
os.makedirs(dir)
for name in os.listdir(source):
    data = gzip.open(os.path.join(source, name)).read()
    if name == "artifacts.json.gz":
        a = json.loads(data)
        a["settings"]["onlyAudits"] = audits.split(",")
        {change}
        data = json.dumps(a).encode()
    open(os.path.join(dir, name[:-3]), "wb").write(data)
"#
    );
    let source = Path::new(FIXTURES)
        .join("official/runs")
        .join(run)
        .join("artifacts");
    python(&program, &[&source, dir, Path::new(audits)]);
}

#[track_caller]
fn python(program: &str, args: &[&Path]) {
    let out = command("/usr/bin/python3")
        .args(["-I", "-c", program])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The flags of the recorded run that change its settings.
fn flags(run: &str) -> &'static str {
    match run {
        "devtools" => "--throttling-method=devtools --preset=desktop",
        "changed" => "--disable-full-page-screenshot",
        _ => "",
    }
}

fn lighthouse(dir: &Path, args: &str) -> Output {
    command(RUSH)
        .args(["-c", &format!("lighthouse {args}")])
        .current_dir(dir)
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("TZ", "Asia/Taipei")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn setup(name: &str, run: &str, audits: &str) -> (Fixture, PathBuf) {
    let fx = Fixture::new(name);
    let dir = fx.dir.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let (run, change) = match run {
        "changed" => ("full", CHANGES),
        _ => (run, "pass"),
    };
    artifacts(run, &dir.join("artifacts"), audits, change);
    (fx, dir)
}

/// The whole report, with the order of its keys. Only what must differ is left out.
const SAME_REPORT: &str = r#"
import gzip, json, sys
official, actual, version = sys.argv[1:]
a, b = json.load(gzip.open(official)), json.load(open(actual))
assert b["environment"]["credits"].pop("rush-native") == version
assert b["timing"]["total"] > 0 and b["timing"]["entries"]
for r in (a, b):
    del r["timing"]
    for key in ("auditMode", "gatherMode", "output"):
        del r["configSettings"][key]
for key in a.keys() | b.keys():
    assert json.dumps(a.get(key)) == json.dumps(b.get(key)), \
        f"{key}\n{json.dumps(a.get(key), ensure_ascii=False)}\n{json.dumps(b.get(key), ensure_ascii=False)}"
assert list(a) == list(b), (list(a), list(b))
"#;

#[test]
fn reports_are_those_of_official_lighthouse() {
    for run in RUNS.into_iter().chain(["changed"]) {
        for locale in ["en-US", "zh-TW"] {
            let (_fx, dir) = setup("lh-report", run, NINE);
            let out = lighthouse(
                &dir,
                &format!(
                    "-A=artifacts --only-audits={NINE} --output=json --output=csv \
                     --output-path=out.html --locale={locale} --quiet {}",
                    flags(run)
                ),
            );
            let failed = i32::from(["notfound", "changed"].contains(&run));
            assert_eq!(
                out.status.code(),
                Some(failed),
                "{run}: {}",
                text(&out.stderr)
            );
            assert_eq!(text(&out.stdout), "");
            let official = Path::new(FIXTURES).join("official/seo");
            let json = official.join(format!("{run}.{locale}.json.gz"));
            let version = Path::new(env!("CARGO_PKG_VERSION"));
            for made in ["out.report.json", "artifacts/lhr.report.json"] {
                python(SAME_REPORT, &[&json, &dir.join(made), version]);
            }
            python(
                "import gzip, sys\n\
                 a, b = gzip.open(sys.argv[1]).read(), open(sys.argv[2], 'rb').read()\n\
                 assert a == b, (a, b)",
                &[
                    &official.join(format!("{run}.{locale}.csv.gz")),
                    &dir.join("out.report.csv"),
                ],
            );
            assert_eq!(
                names(&dir),
                ["artifacts", "out.report.csv", "out.report.json"]
            );
        }
    }
}

/// The recorded runs of all audits, with `compare --only-audits` (layer A of the spec).
#[test]
fn the_audits_agree_with_the_whole_official_report() {
    for run in RUNS {
        let (_fx, dir) = setup("lh-compare-a", run, NINE);
        lighthouse(
            &dir,
            &format!(
                "-A=artifacts --only-audits={NINE} --output=json --output-path=out.json --quiet {}",
                flags(run)
            ),
        );
        let out = command("python3")
            .args([
                SCRIPT,
                "compare",
                &format!("--only-audits={}", NINE),
                &format!("{FIXTURES}/official/runs/{run}/report.json.gz"),
                dir.join("out.json").to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{run}: {}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
    }
}

#[test]
fn a_runtime_error_is_reported_after_the_report() {
    let (_fx, dir) = setup("lh-runtime", "notfound", "canonical");
    let out = lighthouse(
        &dir,
        "-A=artifacts --only-audits=canonical --output=json --quiet",
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stdout).contains("\"code\": \"ERRORED_DOCUMENT_REQUEST\""));
    assert_eq!(
        text(&out.stderr),
        "Runtime error encountered: Lighthouse was unable to reliably load the page you \
         requested. Make sure you are testing the correct URL and that the server is properly \
         responding to all requests. (Status code: 404)\n"
    );
}

/// The name has the local time: the page was loaded at 16:50:58 UTC on December 20.
#[test]
fn where_the_reports_go() {
    let name = "127.0.0.1-full.html_2026-12-21_00-50-58.report";
    let run = |args: &str, zone: &str| {
        let (fx, dir) = setup("lh-output", "full", "canonical");
        std::fs::create_dir(dir.join("dir")).unwrap();
        let out = command(RUSH)
            .args([
                "-c",
                &format!("{zone} lighthouse -A=artifacts --only-audits=canonical --quiet {args}"),
            ])
            .current_dir(&dir)
            .env("PATH", "/usr/bin:/bin")
            .env("TZ", "Asia/Taipei")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{args}: {}", text(&out.stderr));
        assert_eq!(text(&out.stderr), "");
        let mut files = names(&dir);
        files.retain(|f| f != "artifacts" && f != "dir");
        files.extend(names(&dir.join("dir")).iter().map(|f| format!("dir/{f}")));
        drop(fx);
        (text(&out.stdout), files)
    };

    let (stdout, files) = run("--output=json", "");
    assert!(stdout.starts_with("{\n  \"lighthouseVersion\": \"13.9.1\""));
    assert!(stdout.ends_with("}\n"));
    assert!(files.is_empty(), "{files:?}");

    let (stdout, _) = run("--output=csv --output-path=stdout", "");
    assert!(stdout.starts_with("\"requestedUrl\",\"finalDisplayedUrl\""));

    for (args, zone, want) in [
        ("--output=csv", "", vec![format!("{name}.csv")]),
        (
            "--output=json,csv",
            "",
            vec![format!("{name}.csv"), format!("{name}.json")],
        ),
        (
            "--output=csv",
            "TZ=UTC",
            vec!["127.0.0.1-full.html_2026-12-20_16-50-58.report.csv".into()],
        ),
        (
            "--output=json --output-path=dir",
            "",
            vec![format!("dir/{name}.json")],
        ),
        (
            "--output=json --output-path=dir/x.txt",
            "",
            vec!["dir/x.txt".into()],
        ),
        (
            "--output=json --output=csv --output-path=./dir/x.txt",
            "",
            vec!["dir/x.report.csv".into(), "dir/x.report.json".into()],
        ),
    ] {
        let (stdout, files) = run(args, zone);
        assert_eq!((stdout.as_str(), files), ("", want), "{args}");
    }
}

#[test]
fn the_log_says_what_happens_unless_it_is_quiet() {
    let (_fx, dir) = setup("lh-log", "full", "canonical");
    let out = lighthouse(
        &dir,
        "http://x/ -A=artifacts --only-audits=canonical --output=csv --output-path=o.csv",
    );
    assert_eq!(out.status.code(), Some(0));
    let log = text(&out.stderr);
    for part in [
        "URL parameter is ignored if -A flag is used without -G flag",
        "Reading artifacts from disk: ",
        "Auditing: Document has a valid `rel=canonical`",
        "csv output written to ",
    ] {
        assert!(log.contains(part), "{part}: {log}");
    }
}

#[test]
fn artifacts_of_other_settings_or_none_are_an_error() {
    let (_fx, dir) = setup("lh-settings", "full", NINE);
    for (args, want) in [
        (
            "-A=artifacts --only-audits=canonical,hreflang",
            "Runtime error encountered: Cannot change settings between gathering and auditing…\n\
             Difference found at: `onlyAudits`: [\n  \"canonical\",\n",
        ),
        (
            &format!("-A=artifacts --only-audits={NINE} --form-factor=desktop --screenEmulation.mobile=false"),
            "Difference found at: `formFactor`: \"mobile\"\nvs: \"desktop\"\n",
        ),
        (
            "-A=nope --only-audits=canonical",
            "Runtime error encountered: No saved artifacts found at ",
        ),
        (
            "-A --only-audits=canonical",
            "/latest-run\n",
        ),
    ] {
        let out = lighthouse(&dir, &format!("{args} --output=json --quiet"));
        assert_eq!(out.status.code(), Some(1), "{args}");
        assert_eq!(text(&out.stdout), "");
        assert!(text(&out.stderr).contains(want), "{}", text(&out.stderr));
    }
    assert!(!dir.join("artifacts/lhr.report.json").exists());

    std::fs::write(dir.join("artifacts/artifacts.json"), "{").unwrap();
    let out = lighthouse(
        &dir,
        &format!("-A=artifacts --only-audits={NINE} --output=json"),
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("artifacts.json"));
}

/// D1: any other language makes a report in English that says so.
#[test]
fn another_language_makes_an_english_report() {
    let (_fx, dir) = setup("lh-language", "redirect", "canonical");
    let out = lighthouse(
        &dir,
        "-A=artifacts --only-audits=canonical --output=json --locale=fr --output-path=o.json",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    python(
        "import json, sys\n\
         r = json.load(open(sys.argv[1]))\n\
         assert r['audits']['canonical']['title'].startswith('Document has')\n\
         assert r['configSettings']['locale'] == 'en-US'\n\
         assert len(r['runWarnings']) == 3 and 'fr' in r['runWarnings'][0], r['runWarnings']",
        &[&dir.join("o.json")],
    );
}

#[test]
fn the_values_of_extra_headers_are_not_in_the_report() {
    let fx = Fixture::new("lh-headers");
    let dir = fx.dir.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    artifacts(
        "full",
        &dir.join("artifacts"),
        "canonical",
        "a['settings']['extraHeaders'] = {'Cookie': 'secret-value'}",
    );
    let out = lighthouse(
        &dir,
        "-A=artifacts --only-audits=canonical --output=json \
         --extra-headers='{\"Cookie\":\"secret-value\"}'",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let report = text(&out.stdout);
    assert!(report.contains("\"Cookie\": \"[REDACTED]\""), "{report}");
    // Also when they are not those that the page was loaded with.
    let other = lighthouse(
        &dir,
        "-A=artifacts --only-audits=canonical --output=json \
         --extra-headers='{\"Cookie\":\"other-value\"}'",
    );
    assert_eq!(other.status.code(), Some(1));
    let error = text(&other.stderr);
    assert!(error.contains("`extraHeaders`"), "{error}");
    assert!(!error.contains("-value"), "{error}");
    let saved = std::fs::read_to_string(dir.join("artifacts/lhr.report.json")).unwrap();
    for made in [report, saved, text(&out.stderr)] {
        assert!(!made.contains("secret-value"));
    }
}

/// Nothing is written when rush cannot make the whole report.
#[test]
fn what_is_not_supported_yet_writes_no_report() {
    let (_fx, dir) = setup("lh-unsupported", "full", "canonical");
    for (args, needle) in [
        ("-A=artifacts --only-audits=canonical", "html"),
        (
            "-A=artifacts --only-audits=canonical --output=json,html",
            "html",
        ),
        (
            "-A=artifacts --only-audits=canonical,image-alt --output=json",
            "image-alt",
        ),
        ("-A=artifacts --only-categories=seo --output=json", "seo"),
        (
            "-GA=artifacts http://127.0.0.1:1/ --only-audits=canonical --output=json",
            "-G",
        ),
        (
            "http://127.0.0.1:1/ http://127.0.0.1:2/ --only-audits=canonical --output=json",
            "more than one URL",
        ),
        (
            "-A=artifacts --only-audits=canonical --output=json --save-assets",
            "--save-assets",
        ),
        (
            "-A=artifacts --only-audits=canonical --output=json --lantern-data-output-path=x",
            "--lantern-data-output-path",
        ),
    ] {
        let out = lighthouse(&dir, args);
        assert_eq!(out.status.code(), Some(1), "{args}");
        assert_eq!(text(&out.stdout), "", "{args}");
        let stderr = text(&out.stderr);
        assert!(stderr.contains(needle), "{args}: {stderr}");
        assert!(stderr.contains("No report was written"), "{args}: {stderr}");
    }
    assert_eq!(names(&dir), ["artifacts"]);
    assert!(!dir.join("artifacts/lhr.report.json").exists());
}

/// Runs Python in the directory of the artifacts; `a` is `artifacts.json`, `log` the log.
fn damage(dir: &Path, change: &str) {
    let program = format!(
        r#"
import json, os, sys
os.chdir(sys.argv[1])
a, log = (json.load(open(n)) for n in ("artifacts.json", "devtoolslog.json"))
{change}
json.dump(a, open("artifacts.json", "w"))
if log is not None:
    json.dump(log, open("devtoolslog.json", "w"))
"#
    );
    python(&program, &[&dir.join("artifacts")]);
}

const CANONICAL: &str = "-A=artifacts --only-audits=canonical --output=json --output-path=o.json";

/// Official Lighthouse fails on these too. A report is whole or it is not written.
#[test]
fn damaged_artifacts_write_no_report() {
    for change in [
        "a = {}",
        "del a['URL']",
        "a['URL'] = None",
        "del a['GatherContext']",
        "log = {}",
        "log = [None]",
        "log = [{'method': 'Network.requestWillBeSent'}]",
        "log = [{'method': 'Network.requestWillBeSent', 'params': {'requestId': '1'}}]",
        "[e['params'].pop('initiator') for e in log if e['method'] == 'Network.requestWillBeSent']",
        "[e['params'].update(response=None) for e in log if e['method'] == 'Network.responseReceived']",
        "log += [{'method': 'Network.dataReceived', 'params': None}]",
        "log += [{'method': 'Runtime.executionContextCreated', 'params': {'context': {}}}]",
        "a['DevtoolsLog'] = {}; os.remove('devtoolslog.json'); log = None",
        "a['PageLoadError'] = {'sentinel': '__LighthouseErrorSentinel', 'code': 'FROM_THE_FUTURE'}",
        "a['X'] = {'y': [{'sentinel': '__LighthouseErrorSentinel', 'code': 'FROM_THE_FUTURE'}]}",
    ] {
        let (_fx, dir) = setup("lh-damaged", "full", "canonical");
        damage(&dir, change);
        let out = lighthouse(&dir, CANONICAL);
        assert_eq!(out.status.code(), Some(1), "{change}");
        assert!(
            text(&out.stderr).contains("Runtime error encountered: "),
            "{change}: {}",
            text(&out.stderr)
        );
        assert_eq!(names(&dir), ["artifacts"], "{change}");
        assert!(!dir.join("artifacts/lhr.report.json").exists(), "{change}");
    }
}

/// What official Lighthouse does not read in the log cannot stop the report. A server chooses
/// the names of its headers, so they can look like a saved error.
#[test]
fn a_log_with_unknown_events_is_read() {
    for change in [
        "log += [{'method': 'Network.policyUpdated'}, 'x', 1, [], {}]",
        "[e['params']['response']['headers'].update(sentinel='__LighthouseErrorSentinel', code='X') \
         for e in log if e['method'] == 'Network.responseReceived']",
    ] {
        let (_fx, dir) = setup("lh-events", "full", "canonical");
        damage(&dir, change);
        let out = lighthouse(&dir, CANONICAL);
        assert_eq!(out.status.code(), Some(0), "{change}: {}", text(&out.stderr));
    }
}

/// Without this a page could write over the start of a line of the log.
#[test]
fn a_message_cannot_return_to_the_start_of_its_line() {
    let (_fx, dir) = setup("lh-return", "full", "canonical");
    damage(
        &dir,
        "a['PageLoadError'] = {'sentinel': '__LighthouseErrorSentinel', 'code': 'NOT_HTML', \
         'stack': 's', 'properties': {'mimeType': 'x\\rFAKE'}}",
    );
    let out = lighthouse(&dir, CANONICAL);
    assert_eq!(out.status.code(), Some(1));
    let error = text(&out.stderr);
    assert!(
        error.contains("xFAKE") && !error.contains('\r'),
        "{error:?}"
    );
}

/// An artifact without what its audit reads: the audit is an error, as in official Lighthouse.
#[test]
fn an_audit_without_its_data_is_an_error() {
    let (_fx, dir) = setup("lh-fields", "full", NINE);
    damage(
        &dir,
        "del a['RobotsTxt']['content']; a['AnchorElements'] = None; a['LinkElements'] = {}; \
         a['MetaElements'] = 1; a['AgentResourceDiscovery'] = None; a['settings'] = None",
    );
    let out = lighthouse(
        &dir,
        &format!("-A=artifacts --only-audits={NINE} --output=json --output-path=o.json"),
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    python(
        "import json, sys\n\
         r = json.load(open(sys.argv[1]))\n\
         bad = {k for k, a in r['audits'].items() if a['scoreDisplayMode'] == 'error'}\n\
         assert bad == set(r['audits']) - {'http-status-code', 'structured-data'}, bad\n\
         assert 'ard' not in r['environment']['credits']",
        &[&dir.join("o.json")],
    );
}

/// Only `robots-txt` needs the content of robots.txt, and only after a good answer.
#[test]
fn a_missing_robots_txt_content_is_an_error_of_one_audit() {
    for (change, errors) in [
        ("", "{'robots-txt'}"),
        ("; a['RobotsTxt']['status'] = 404", "set()"),
        ("; a['RobotsTxt']['status'] = 503", "set()"),
        ("; a['RobotsTxt']['status'] = None", "set()"),
        ("; a['RobotsTxt']['errorMessage'] = 'x'", "set()"),
    ] {
        let (_fx, dir) = setup("lh-robots", "full", "is-crawlable,robots-txt");
        damage(
            &dir,
            &format!(
                "a['RobotsTxt'] = {{'status': 200}}; \
                 a['Timing'] = [{{'name': 'x', 'startTime': 0.125, 'duration': -0.125, \
                 'entryType': 'measure'}}]{change}"
            ),
        );
        let out = lighthouse(
            &dir,
            "-A=artifacts --only-audits=is-crawlable,robots-txt --output=json --output-path=o.json",
        );
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        python(
            &format!(
                "import json, sys\n\
                 r = json.load(open(sys.argv[1]))\n\
                 bad = {{k for k, a in r['audits'].items() if a['scoreDisplayMode'] == 'error'}}\n\
                 assert bad == {errors}, bad\n\
                 e = [e for e in r['timing']['entries'] if e['name'] == 'x'][0]\n\
                 assert (e['startTime'], e['duration']) == (0.13, -0.13), e"
            ),
            &[&dir.join("o.json")],
        );
    }
}

/// JavaScript can cut a character in two, and so can any page.
#[test]
fn half_a_character_does_not_stop_the_report() {
    let (_fx, dir) = setup("lh-surrogate", "full", "link-text");
    python(
        r#"
import json, sys
name = sys.argv[1]
a = json.load(open(name))
a["AnchorElements"] = [{"href": "http://x/", "rel": "", "text": t} for t in
    ["http://x/\ud83d", "http://x/\ude00\ud83d", "http://x/\U0001f600", "http://x/\\ud83d", "http://x/BYTE"]]
data = json.dumps(a).encode().replace(b"BYTE", b"\xff")
open(name, "wb").write(data)
"#,
        &[&dir.join("artifacts/artifacts.json")],
    );
    let out = lighthouse(
        &dir,
        "-A=artifacts --only-audits=link-text --output=json --output-path=o.json",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    python(
        r#"
import json, sys
items = json.load(open(sys.argv[1]))["audits"]["link-text"]["details"]["items"]
got = [i["text"] for i in items]
# A backslash is not in a URL that is a text of its own, but this one still parses.
want = ["\ufffd", "\ufffd\ufffd", "\U0001f600", "\\ud83d", "\ufffd"]
assert got == ["http://x/" + w for w in want], got
"#,
        &[&dir.join("o.json")],
    );
}

#[test]
fn compressed_artifacts_are_read_first() {
    for keep in [false, true] {
        let (_fx, dir) = setup("lh-gz", "full", "canonical");
        python(
            r#"
import gzip, os, sys
os.chdir(sys.argv[1])
for name in ("artifacts.json", "devtoolslog.json"):
    with gzip.open(name + ".gz", "wb") as f:
        f.write(open(name, "rb").read())
    os.remove(name)
    if sys.argv[2] == "true":
        open(name, "w").write("{")
"#,
            &[&dir.join("artifacts"), Path::new(&keep.to_string())],
        );
        let out = lighthouse(&dir, CANONICAL);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        python(
            "import json, sys\n\
             r = json.load(open(sys.argv[1]))\n\
             assert r['audits']['canonical']['scoreDisplayMode'] != 'error'\n\
             assert r['entities']",
            &[&dir.join("o.json")],
        );
    }
}

/// The file of `--extra-headers` can hold any JSON.
#[test]
fn headers_that_are_not_an_object_are_hidden_too() {
    for (value, shown) in [
        ("[\"Cookie: secret-value\"]", "{'0': '[REDACTED]'}"),
        ("\"se\"", "{'0': '[REDACTED]', '1': '[REDACTED]'}"),
        ("12345", "{}"),
        ("null", "None"),
    ] {
        let fx = Fixture::new("lh-headers-file");
        let dir = fx.dir.join("work");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("h.json"), value).unwrap();
        let change = format!("a['settings']['extraHeaders'] = json.loads('{value}')");
        artifacts("full", &dir.join("artifacts"), "canonical", &change);
        let out = lighthouse(&dir, &format!("{CANONICAL} --extra-headers=h.json"));
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        python(
            &format!(
                "import json, sys\n\
                 h = json.load(open(sys.argv[1]))['configSettings']['extraHeaders']\n\
                 assert h == {shown}, h"
            ),
            &[&dir.join("o.json")],
        );
        std::fs::write(dir.join("h.json"), "[\"other-value\"]").unwrap();
        let out = lighthouse(&dir, &format!("{CANONICAL} --extra-headers=h.json"));
        assert_eq!(out.status.code(), Some(1));
        let error = text(&out.stderr);
        assert!(
            !error.contains("-value") && !error.contains("12345"),
            "{error}"
        );
    }
}

/// On a terminal, what a page wrote cannot control it; the JSON has the same meaning.
#[test]
fn a_terminal_gets_no_control_characters() {
    use std::io::Read;
    use std::os::fd::{FromRawFd, OwnedFd};
    let (_fx, dir) = setup("lh-control", "full", "link-text");
    damage(
        &dir,
        "a['AnchorElements'] = [{'href': 'http://x/', 'rel': '', 'text': 'http://x/\\x9b2J\\x7f\\u202e'}]",
    );
    for output in ["json", "csv"] {
        let (mut leader, mut follower) = (0, 0);
        let null = std::ptr::null_mut();
        // SAFETY: `openpty` writes two descriptors, which are owned from here on.
        let (leader, follower) = unsafe {
            assert_eq!(
                libc::openpty(&mut leader, &mut follower, null, null.cast(), null.cast()),
                0
            );
            (OwnedFd::from_raw_fd(leader), OwnedFd::from_raw_fd(follower))
        };
        let mut child = command(RUSH)
            .args([
                "-c",
                &format!(
                    "lighthouse -A=artifacts --only-audits=link-text --output={output} \
                     --output-path=stdout --quiet"
                ),
            ])
            .current_dir(&dir)
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(follower)
            .spawn()
            .unwrap();
        let mut out = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut leader = std::fs::File::from(leader);
        while let Ok(n @ 1..) = leader.read(&mut chunk) {
            out.extend_from_slice(&chunk[..n]);
        }
        assert!(child.wait().unwrap().success());
        let out = text(&out);
        let bad = |c: char| (c.is_control() && !"\r\n".contains(c)) || c == '\u{202e}';
        assert!(!out.contains(bad), "{output}");
        if output == "json" {
            assert!(out.contains(r"http://x/\u009b2J\u007f\u202e"));
        }
    }
}

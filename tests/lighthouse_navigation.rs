//! Issue #172: `lighthouse <url>` for the 9 SEO audits that need no axe-core
//! (docs/issues/027-lighthouse-native.md section 7.5). Whole reports of official Lighthouse
//! 13.9.1 are the expected ones. The pages come from a server on this machine, and Chrome is
//! always headless: no test may open a window.
#![cfg(target_os = "macos")]

mod common;

use common::{command, Fixture, RUSH};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::time::{Duration, Instant};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/lighthouse");
const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/scripts/lighthouse-fixtures.py"
);
const CHROME: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";

/// The pages, at a port that was free.
struct Server {
    child: Child,
    /// The server ends when this closes.
    stdin: Option<ChildStdin>,
    port: String,
}

impl Server {
    fn start() -> Server {
        Server::with(&[])
    }

    fn with(flags: &[&str]) -> Server {
        let mut child = command("python3")
            .args([SCRIPT, "serve"])
            .args(flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut port = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut port)
            .unwrap();
        Server {
            stdin: child.stdin.take(),
            child,
            port: port.trim().to_string(),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

struct Env {
    fx: Fixture,
}

impl Env {
    /// None without Chrome.
    fn new(name: &str) -> Option<Env> {
        if !Path::new(CHROME).exists() {
            common::skipped("Chrome is not installed");
            return None;
        }
        let fx = Fixture::new(name);
        for dir in ["tmp", "work"] {
            std::fs::create_dir_all(fx.dir.join(dir)).unwrap();
        }
        Some(Env { fx })
    }

    fn tmp(&self) -> PathBuf {
        self.fx.dir.join("tmp").canonicalize().unwrap()
    }

    fn work(&self) -> PathBuf {
        self.fx.dir.join("work")
    }

    fn lighthouse(&self, args: &[&str]) -> Command {
        assert!(
            args.contains(&"--chrome-flags=--headless"),
            "real Chrome only with --headless"
        );
        let quoted: Vec<String> = args
            .iter()
            .map(|a| format!("'{}'", a.replace('\'', r"'\''")))
            .collect();
        let mut cmd = command(RUSH);
        cmd.args(["-c", &format!("lighthouse {}", quoted.join(" "))])
            .current_dir(self.work())
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.fx.dir)
            .env("TMPDIR", self.tmp())
            .env("TZ", "UTC")
            .env("CHROME_PATH", CHROME)
            .env_remove("HEADLESS")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// No process with this temporary directory in its arguments, and nothing in it.
    #[track_caller]
    fn assert_clean(&self) {
        assert_eq!(processes(&self.tmp()), Vec::<String>::new());
        assert_eq!(names(&self.tmp()), Vec::<String>::new());
    }
}

fn processes(dir: &Path) -> Vec<String> {
    let out = command("/bin/ps")
        .args(["-axww", "-o", "pid=,command="])
        .output()
        .unwrap();
    text(&out.stdout)
        .lines()
        .filter(|l| l.contains(dir.to_str().unwrap()))
        .map(str::to_string)
        .collect()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn python(args: &[&str]) -> Output {
    command("python3").arg(SCRIPT).args(args).output().unwrap()
}

/// The arguments that `navigation` prints: a JSON list of strings.
fn arguments(name: &str, port: &str) -> Vec<String> {
    let program = "import json, sys\nfor a in json.load(sys.stdin): print(a, end='\\0')";
    let made = python(&["navigation", name, port]);
    assert!(made.status.success(), "{}", text(&made.stderr));
    let mut child = command("/usr/bin/python3")
        .args(["-I", "-c", program])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&made.stdout).unwrap();
    let out = child.wait_with_output().unwrap();
    text(&out.stdout)
        .split_terminator('\0')
        .map(str::to_string)
        .collect()
}

/// A run of rush gives the report that official Lighthouse gave for the same page.
#[track_caller]
fn same_as_official(name: &str) {
    let Some(e) = Env::new(&format!("lhn-{name}")) else {
        return;
    };
    let server = Server::start();
    let args = arguments(name, &server.port);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = e.lighthouse(&args).output().unwrap();
    let stdout = text(&out.stdout);
    assert!(
        stdout.starts_with('{'),
        "{name}: no report: {}",
        text(&out.stderr)
    );
    let run = e.fx.dir.join("run.json");
    let mut stderr = String::from("\"");
    for c in text(&out.stderr).chars() {
        match c {
            '"' | '\\' => stderr.extend(['\\', c]),
            '\n' => stderr.push_str("\\n"),
            c => stderr.push(c),
        }
    }
    let status = out.status.code().unwrap_or(-1);
    std::fs::write(
        &run,
        format!("{{\"status\":{status},\"stderr\":{stderr}\",\"report\":{stdout}}}"),
    )
    .unwrap();
    let compared = python(&[
        "compare-navigation",
        &format!("--port={}", server.port),
        &format!("{FIXTURES}/official/navigation/{name}.json.gz"),
        run.to_str().unwrap(),
    ]);
    assert!(
        compared.status.success(),
        "{name}:\n{}",
        text(&compared.stderr)
    );
    // Only the report: no artifacts and no other files.
    assert_eq!(names(&e.work()), Vec::<String>::new(), "{name}");
    e.assert_clean();
}

macro_rules! same_as_official {
    ($($test:ident: $name:literal,)*) => {
        $(
            #[test]
            fn $test() {
                same_as_official($name);
            }
        )*
        const COMPARED: &[&str] = &[$($name),*];
    };
}

same_as_official! {
    a_clean_page: "good",
    a_page_with_problems: "full",
    links_dialogs_frames_and_shadow_roots: "links",
    links_in_chinese: "links-zh-TW",
    links_on_a_desktop_with_throttling: "links-devtools",
    links_with_other_options: "links-options",
    a_page_without_https: "insecure",
    a_redirect: "redirect",
    a_page_that_is_not_there: "notfound",
    a_page_that_is_not_there_but_wanted: "notfound-ignored",
    a_server_that_refuses: "limited",
    a_page_that_is_not_html: "not-html",
    a_page_in_xhtml: "xhtml",
    a_port_that_chrome_refuses: "unsafe-port",
    a_host_that_is_not_there: "no-host",
    a_page_that_paints_nothing: "blank",
    a_page_that_stops_to_answer: "hung",
    a_page_that_never_ends_to_load: "pending",
    a_request_that_becomes_important: "late",
    the_browser_that_a_page_sees_on_a_desktop: "late-desktop",
    frames_in_frames: "nested",
    a_frame_that_is_attached_again: "moving",
}

/// `HTTPServer` looks up the name of the address that it listens on. On the macOS machines
/// of CI that lookup takes about 35 seconds, and every test here starts a server.
#[test]
fn the_server_of_the_pages_starts_without_a_name_lookup() {
    let program = r#"
import socket, sys
def lookup(*a): raise SystemExit("the server looked up a name")
socket.getfqdn = socket.gethostbyaddr = lookup
script = {"__name__": "fixtures", "__file__": sys.argv[1]}
exec(compile(open(sys.argv[1]).read(), sys.argv[1], "exec"), script)
with script["serve"](0) as port:
    socket.create_connection(("127.0.0.1", port), timeout=5).close()
"#;
    let out = command("python3")
        .args(["-c", program, SCRIPT])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
}

#[test]
fn every_recorded_run_is_compared() {
    let mut recorded = names(&Path::new(FIXTURES).join("official/navigation"));
    recorded.retain(|name| name.ends_with(".json.gz"));
    let mut compared: Vec<String> = COMPARED.iter().map(|n| format!("{n}.json.gz")).collect();
    compared.sort();
    assert_eq!(recorded, compared);
}

#[test]
fn a_url_that_is_not_one_of_a_page_starts_no_chrome() {
    let fx = Fixture::new("lhn-invalid");
    let work = fx.dir.join("work");
    std::fs::create_dir(&work).unwrap();
    let chrome = work.join("chrome");
    std::fs::write(&chrome, "#!/bin/sh\necho > \"$HOME/started\"\n").unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&chrome, mode).unwrap();
    for url in [
        "ftp://127.0.0.1/",
        "nonsense",
        "about:blank",
        "file:///x",
        "javascript:1",
    ] {
        let out = command(RUSH)
            .args([
                "-c",
                &format!("lighthouse {url} --only-audits=canonical --output=json --chrome-flags=--headless"),
            ])
            .current_dir(&work)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &work)
            .env("CHROME_PATH", &chrome)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(
            (out.status.code(), text(&out.stdout), text(&out.stderr)),
            (
                Some(1),
                String::new(),
                "Runtime error encountered: The URL you have provided appears to be invalid.\n"
                    .to_string()
            ),
            "{url}"
        );
    }
    assert_eq!(names(&work), ["chrome"]);
}

#[test]
fn reports_go_to_files() {
    let Some(e) = Env::new("lhn-files") else {
        return;
    };
    let server = Server::start();
    std::fs::create_dir(e.work().join("out")).unwrap();
    let out = e
        .lighthouse(&[
            &format!("http://127.0.0.1:{}/good.html", server.port),
            "--chrome-flags=--headless",
            "--only-audits=meta-description",
            "--output=json",
            "--output=csv",
            "--output-path=out/page.html",
        ])
        .output()
        .unwrap();
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert_eq!(text(&out.stdout), "");
    assert_eq!(names(&e.work()), ["out"]);
    assert_eq!(
        names(&e.work().join("out")),
        ["page.report.csv", "page.report.json"]
    );
    for line in [
        "  LH:status Navigating to http://127.0.0.1:",
        "  LH:status Getting artifact: MetaElements\n",
        "  LH:status Auditing: Document has a meta description\n",
        "  LH:Printer csv output written to ",
    ] {
        assert!(stderr.contains(line), "no {line:?} in {stderr}");
    }
    // What no chosen audit needs is not collected.
    for name in ["AnchorElements"].iter().chain(ONLY_FOR_LATER) {
        assert!(!stderr.contains(name), "{name}: {stderr}");
    }
    e.assert_clean();
}

/// Ctrl-C while the page loads: no report, and Chrome and its files are gone.
#[test]
fn an_interrupted_run_leaves_nothing() {
    let Some(e) = Env::new("lhn-signal") else {
        return;
    };
    let server = Server::start();
    let child = e
        .lighthouse(&[
            &format!("http://127.0.0.1:{}/pending.html", server.port),
            "--chrome-flags=--headless",
            "--only-audits=canonical",
            "--output=json",
        ])
        .spawn()
        .unwrap();
    let start = Instant::now();
    while processes(&e.tmp()).len() < 3 {
        assert!(start.elapsed() < Duration::from_secs(30), "no Chrome");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_secs(3));
    let start = Instant::now();
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let out = child.wait_with_output().unwrap();
    assert!(start.elapsed() < Duration::from_secs(10));
    assert!(!out.status.success());
    assert_eq!(text(&out.stdout), "");
    assert_eq!(names(&e.work()), Vec::<String>::new());
    e.assert_clean();
}

#[test]
fn what_is_not_supported_yet_starts_no_chrome() {
    let fx = Fixture::new("lhn-unsupported");
    let work = fx.dir.join("work");
    std::fs::create_dir(&work).unwrap();
    for (name, value) in [("debug.json", "true"), ("debug-1.json", "1")] {
        let config = format!(
            r#"{{"extends":"lighthouse:default","settings":{{"debugNavigation":{value}}}}}"#
        );
        std::fs::write(fx.dir.join(name), config).unwrap();
    }
    for (args, what) in [
        ("http://a.test/ http://b.test/", "more than one URL"),
        ("http://a.test/ -G=saved", "-G"),
        ("http://a.test/ -GA=saved", "-G"),
        ("http://a.test/ --port=9222", "--port"),
        (
            "http://a.test/ --config-path=../debug.json",
            "debugNavigation",
        ),
        (
            "http://a.test/ --config-path=../debug-1.json",
            "debugNavigation",
        ),
    ] {
        let out = command(RUSH)
            .args([
                "-c",
                &format!("lighthouse {args} --only-audits=canonical --output=json --chrome-flags=--headless"),
            ])
            .current_dir(&work)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &work)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{args}: {stderr}");
        assert!(
            stderr.starts_with("rush: lighthouse: ") && stderr.contains(what),
            "{args}: {stderr}"
        );
        assert_eq!(names(&work), Vec::<String>::new());
    }
}

/// The artifacts that no audit of rush needs yet (027 section 7.5).
const ONLY_FOR_LATER: &[&str] = &[
    "BFCacheFailures",
    "CSSUsage",
    "ConsoleMessages",
    "Doctype",
    "IFrameElements",
    "ImageElements",
    "Inputs",
    "InspectorIssues",
    "JsUsage",
    "MainDocumentContent",
    "Stylesheets",
    "ViewportDimensions",
];

/// Load the page of a recorded run of official Lighthouse with the test switch that collects
/// every artifact that needs no trace, and compare them with the recorded ones.
#[track_caller]
fn same_artifacts(run: &str) {
    let Some(e) = Env::new(&format!("lha-{}", run.replace('/', "-"))) else {
        return;
    };
    let server = Server::with(&["--no-font"]);
    let dir = format!("{FIXTURES}/official/{run}");
    let program = r#"
import json, sys
about = json.load(open(sys.argv[1]))
url = about["url"].replace(":8317", ":" + sys.argv[2])
for a in [url, *about["flags"]]: print(a, end="\0")
"#;
    let made = command("/usr/bin/python3")
        .args(["-I", "-c", program])
        .args([&format!("{dir}/run.json"), &server.port])
        .output()
        .unwrap();
    assert!(made.status.success(), "{}", text(&made.stderr));
    let mut args: Vec<String> = text(&made.stdout)
        .split_terminator('\0')
        .map(str::to_string)
        .collect();
    args.extend(
        [
            "--only-audits=canonical,crawlable-anchors,hreflang,http-status-code,is-crawlable,\
             link-text,meta-description,robots-txt,structured-data",
            "--output=json",
        ]
        .map(str::to_string),
    );
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let artifacts = e.fx.dir.join("artifacts.json");
    let out = e
        .lighthouse(&args)
        .env("RUSH_TEST_LIGHTHOUSE_ARTIFACTS", &artifacts)
        .output()
        .unwrap();
    assert!(
        artifacts.is_file(),
        "{run}: no artifacts: {}",
        text(&out.stderr)
    );
    let compared = python(&[
        "compare-artifacts",
        &format!("--port={}", server.port),
        &format!("{dir}/artifacts/artifacts.json.gz"),
        artifacts.to_str().unwrap(),
    ]);
    assert!(
        compared.status.success(),
        "{run}:\n{}",
        text(&compared.stderr)
    );
    e.assert_clean();
}

macro_rules! same_artifacts {
    ($($test:ident: $run:literal,)*) => {
        $(
            #[test]
            fn $test() {
                same_artifacts($run);
            }
        )*
        const ARTIFACTS_COMPARED: &[&str] = &[$($run),*];
    };
}

same_artifacts! {
    artifacts_of_a_clean_page: "runs/good",
    artifacts_of_a_page_with_problems: "runs/full",
    artifacts_on_a_desktop_with_throttling: "runs/devtools",
    artifacts_of_a_page_without_https: "runs/insecure",
    artifacts_of_a_redirect: "runs/redirect",
    artifacts_of_a_page_that_is_not_there: "runs/notfound",
    images_forms_frames_messages_and_the_way_back: "gatherers/gatherers",
    one_gatherer_that_fails: "gatherers/clobber",
}

#[test]
fn every_artifact_of_this_issue_is_compared_or_has_a_reason() {
    let mut recorded: Vec<String> = ["runs", "gatherers"]
        .iter()
        .flat_map(|kind| {
            let dir = Path::new(FIXTURES).join("official").join(kind);
            names(&dir).into_iter().map(move |n| format!("{kind}/{n}"))
        })
        .collect();
    let mut compared: Vec<String> = ARTIFACTS_COMPARED.iter().map(|n| n.to_string()).collect();
    recorded.sort();
    compared.sort();
    assert_eq!(recorded, compared);

    let table = std::fs::read_to_string(format!("{FIXTURES}/coverage.tsv")).unwrap();
    let mut owned: Vec<&str> = table
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            (parts.next()? == "artifact").then_some(())?;
            let name = parts.next()?;
            (parts.next()? == "#172").then_some(name)
        })
        .collect();
    let listed = text(&python(&["artifacts"]).stdout);
    let mut listed: Vec<&str> = listed.lines().collect();
    owned.sort();
    listed.sort();
    assert_eq!(owned, listed);
    for name in ONLY_FOR_LATER {
        assert!(owned.contains(name), "{name}");
    }
}

/// What `compare-artifacts` says of a recorded run and a copy that `change` (Python, on
/// `text`, the JSON) made of it.
fn compared_with(name: &str, change: &str) -> Output {
    let fx = Fixture::new(name);
    let recorded = format!("{FIXTURES}/official/gatherers/gatherers/artifacts/artifacts.json.gz");
    let copy = fx.dir.join("copy.json");
    let program = format!(
        "import gzip, re, sys\ntext = gzip.open(sys.argv[1], 'rt').read()\nnew = {change}\n\
         assert new != text\nopen(sys.argv[2], 'w').write(new)"
    );
    let made = command("/usr/bin/python3")
        .args(["-I", "-c", &program, &recorded])
        .arg(&copy)
        .output()
        .unwrap();
    assert!(made.status.success(), "{}", text(&made.stderr));
    python(&["compare-artifacts", &recorded, copy.to_str().unwrap()])
}

/// The Chrome of a machine can be newer than the recorded one.
#[test]
fn artifacts_of_a_newer_chrome_compare_equal() {
    let out = compared_with("lha-newer", "text.replace('Chrome/159.', 'Chrome/160.')");
    assert!(out.status.success(), "{}", text(&out.stderr));
}

/// The values of ids differ from run to run; that there are ids does not.
#[test]
fn artifacts_without_their_ids_compare_different() {
    for key in ["lhId", "scriptId", "styleSheetId", "nodeId"] {
        let out = compared_with(
            "lha-ids",
            &format!("re.sub(r'\"{key}\":', '\"uniqueId\":', text)"),
        );
        assert!(!out.status.success(), "{key}");
    }
}

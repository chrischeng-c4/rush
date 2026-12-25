//! Issue #171: how `lighthouse` starts Chrome, talks to it over a pipe and cleans up
//! (docs/issues/027-lighthouse-native.md section 6).
//!
//! The URLs here need audits that rush does not have, so a run does not start Chrome. A debug
//! build does with `RUSH_TEST_LIGHTHOUSE_LAUNCH=<ms>`: it starts Chrome, prints its version,
//! cleans up and ends; `<ms>,hold` waits after the connection. Most tests use a stand-in for Chrome.
//! Real Chrome starts only through `Env::real_chrome`, which demands `--headless`: no test
//! may open a window.
#![cfg(all(target_os = "macos", debug_assertions))]

mod common;

use common::{command, Fixture, RUSH};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const CHROME: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";

/// Writes its arguments, its environment and the processes that it starts to `$FAKE_LOG.*`.
/// One of those processes leaves the process group, like Chrome's crash handler, and has the
/// profile in its arguments. Then it does what `$FAKE_MODE` says; without it, it answers each
/// message until the pipe closes. `alone`: it answers, and starts no process.
const FAKE: &str = r##"#!/bin/bash
for a in "$@"; do case $a in --user-data-dir=*) dir=${a#*=};; esac; done
/usr/bin/env > "$FAKE_LOG.env"
/usr/bin/stat -f '%Lp' "$dir" > "$FAKE_LOG.mode"
if [ "$FAKE_MODE" = alone ]; then printf '%s\0' "$@" > "$FAKE_LOG.args"; else
sleep 300 3<&- 4>&- & pids="$$ $!"
/usr/bin/perl -MPOSIX -e 'exit if fork; setsid(); open F, ">", $ARGV[1]; print F $$; close F; sleep 300' -- "--database=$dir/Crashpad" "$FAKE_LOG.away" 3<&- 4>&-
until [ -s "$FAKE_LOG.away" ]; do sleep 0.01; done
echo "$pids $(cat "$FAKE_LOG.away")" > "$FAKE_LOG.pids"
printf '%s\0' "$@" > "$FAKE_LOG.tmp"; mv "$FAKE_LOG.tmp" "$FAKE_LOG.args"
fi
case $FAKE_MODE in
  # A process that is still there keeps the pipe open.
  exit) sleep 300 & echo "first line" >&2; echo "no display here" >&2; exit 3;;
  silent) sleep 300;;
  close) exec 3<&- 4>&-; sleep 300;;
  garbage) printf 'not json\0' >&4; sleep 300;;
  error) printf '{"id":1,"error":{"code":-32601,"message":"no such method"}}\0' >&4; sleep 300;;
esac
while IFS= read -r -d '' m <&3; do
  [[ $m =~ \"id\":([0-9]+) ]]
  # An event, and an answer that arrives in two parts.
  printf '{"method":"Target.targetCreated","params":{}}\0{"id":%s,"res' "${BASH_REMATCH[1]}" >&4
  sleep 0.02
  printf 'ult":{"product":"Fake/1.0"}}\0' >&4
done
"##;

struct Env {
    fx: Fixture,
}

impl Env {
    fn new(name: &str) -> Env {
        let fx = Fixture::new(name);
        std::fs::create_dir_all(fx.dir.join("tmp")).unwrap();
        let env = Env { fx };
        env.program("chrome", FAKE);
        env
    }

    fn program(&self, name: &str, text: &str) -> PathBuf {
        let path = self.fx.dir.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn tmp(&self) -> PathBuf {
        self.fx.dir.join("tmp").canonicalize().unwrap()
    }

    fn log(&self, kind: &str) -> PathBuf {
        self.fx.dir.join(format!("log.{kind}"))
    }

    /// `lighthouse` starts the stand-in, unless a test sets another `CHROME_PATH`.
    fn command(&self, launch: &str, script: &str) -> Command {
        let mut cmd = command(RUSH);
        cmd.args(["-c", script])
            .current_dir(&self.fx.dir)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.fx.dir)
            .env("TMPDIR", self.tmp())
            .env("CHROME_PATH", self.fx.dir.join("chrome"))
            .env("FAKE_LOG", self.fx.dir.join("log"))
            .env_remove("FAKE_MODE")
            .env_remove("HEADLESS")
            .env_remove("LIGHTHOUSE_CHROMIUM_PATH")
            .env("RUSH_TEST_LIGHTHOUSE_LAUNCH", launch)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn sh(&self, script: &str) -> Output {
        self.command("20000", script).output().unwrap()
    }

    fn mode(&self, mode: &str, launch: &str) -> Output {
        self.command(launch, "lighthouse http://a.test/; echo after")
            .env("FAKE_MODE", mode)
            .output()
            .unwrap()
    }

    /// The installed Chrome. Its flags must ask for headless: a test opens no window.
    fn real_chrome(&self, launch: &str, chrome_flags: &str, then: &str) -> Option<Command> {
        assert!(
            chrome_flags.split(' ').any(|f| f == "--headless"),
            "real Chrome only with --headless"
        );
        if !Path::new(CHROME).exists() {
            common::skipped("Chrome is not installed");
            return None;
        }
        let script = format!("lighthouse about:blank --chrome-flags='{chrome_flags}'{then}");
        let mut cmd = self.command(launch, &script);
        cmd.env("CHROME_PATH", CHROME);
        Some(cmd)
    }

    /// The arguments of the stand-in, with the profile directory as `<DIR>`.
    fn argv(&self) -> Vec<String> {
        let args = std::fs::read_to_string(self.log("args")).expect("Chrome did not start");
        args.split_terminator('\0')
            .map(|a| match a.strip_prefix("--user-data-dir=") {
                Some(dir) => {
                    let name = Path::new(dir)
                        .strip_prefix(self.tmp())
                        .unwrap()
                        .to_str()
                        .unwrap();
                    assert!(name.starts_with("lighthouse."), "{dir}");
                    "--user-data-dir=<DIR>".to_string()
                }
                None => a.to_string(),
            })
            .collect()
    }

    /// No process that has the temporary directory in its arguments, none that the stand-in
    /// started, and nothing in the temporary directory.
    #[track_caller]
    fn assert_clean(&self) {
        assert_eq!(processes(&self.tmp()), Vec::<String>::new());
        let pids = std::fs::read_to_string(self.log("pids")).unwrap_or_default();
        for pid in pids.split_whitespace() {
            assert!(!alive(pid.parse().unwrap()), "{pid} of {pids} is alive");
        }
        assert_eq!(names(&self.tmp()), Vec::<String>::new());
    }
}

impl Drop for Env {
    /// After a failed test: end what the stand-in started, by its pid.
    fn drop(&mut self) {
        let pids = std::fs::read_to_string(self.log("pids")).unwrap_or_default();
        for pid in pids.split_whitespace().filter_map(|p| p.parse().ok()) {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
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

#[track_caller]
fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < until, "no {what} after 30 s");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[track_caller]
fn fails(out: &Output, needle: &str) {
    let stderr = text(&out.stderr);
    assert_eq!(text(&out.stdout), "after\n", "{stderr}");
    assert!(
        stderr.starts_with("Runtime error encountered: "),
        "{stderr}"
    );
    assert!(stderr.contains(needle), "{stderr}");
}

/// Chrome makes a copy of its app that it removes only when it closes by itself, so rush adds
/// this to the `--disable-features` that counts: the last one.
const NO_CLONE: &str = ",MacAppCodeSignClone";

/// `DEFAULT_FLAGS` of chrome-launcher 1.2.3, and the feature of `NO_CLONE`.
const DEFAULTS: &[&str] = &[
    "--disable-features=Translate,OptimizationHints,MediaRouter,DialMediaRouteProvider,CalculateNativeWinOcclusion,InterestFeedContentSuggestions,CertificateTransparencyComponentUpdater,AutofillServerCommunication,PrivacySandboxSettings4,MacAppCodeSignClone",
    "--disable-extensions",
    "--disable-component-extensions-with-background-pages",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-client-side-phishing-detection",
    "--disable-sync",
    "--metrics-recording-only",
    "--disable-default-apps",
    "--mute-audio",
    "--no-default-browser-check",
    "--no-first-run",
    "--disable-backgrounding-occluded-windows",
    "--disable-renderer-backgrounding",
    "--disable-background-timer-throttling",
    "--disable-ipc-flooding-protection",
    "--password-store=basic",
    "--use-mock-keychain",
    "--force-fieldtrials=*BackgroundTracing/default/",
    "--disable-hang-monitor",
    "--disable-prompt-on-repost",
    "--disable-domain-reliability",
    "--propagate-iph-for-testing",
];

fn with_defaults(rest: &[&str]) -> Vec<String> {
    DEFAULTS
        .iter()
        .chain(&["--remote-debugging-pipe", "--user-data-dir=<DIR>"])
        .chain(rest)
        .chain(&["about:blank"])
        .map(|s| s.to_string())
        .collect()
}

const WEBMCP: &str = "--enable-features=DevToolsWebMCPSupport";

#[test]
fn a_window_is_the_default_and_headless_only_on_request() {
    let e = Env::new("lhc-headless");
    for (script, rest) in [
        ("lighthouse http://a.test/", &[WEBMCP][..]),
        ("HEADLESS= lighthouse http://a.test/", &[WEBMCP]),
        (
            "HEADLESS=1 lighthouse http://a.test/",
            &["--headless", WEBMCP],
        ),
        (
            "export HEADLESS=1; lighthouse http://a.test/",
            &["--headless", WEBMCP],
        ),
        (
            "lighthouse http://a.test/ --chrome-flags=--headless",
            &["--headless", WEBMCP],
        ),
        (
            "lighthouse http://a.test/ --chrome-flags=--headless=new",
            &["--headless=new", WEBMCP],
        ),
        (
            "lighthouse http://a.test/ --chrome-flags=--headless --chrome-flags='--host-resolver-rules=\"MAP a.test 127.0.0.1\"'",
            &[
                "--headless",
                "--host-resolver-rules=MAP a.test 127.0.0.1",
                WEBMCP,
            ],
        ),
    ] {
        let out = e.sh(script);
        assert_eq!(
            (out.status.code(), text(&out.stdout), text(&out.stderr)),
            (Some(0), "Fake/1.0\n".to_string(), String::new()),
            "{script}"
        );
        assert_eq!(e.argv(), with_defaults(rest), "{script}");
        e.assert_clean();
    }
}

#[test]
fn the_default_flags_can_be_left_out() {
    let e = Env::new("lhc-no-defaults");
    e.sh("lighthouse http://a.test/ --chrome-ignore-default-flags --chrome-flags=--a");
    assert_eq!(
        e.argv(),
        [
            "--remote-debugging-pipe",
            "--user-data-dir=<DIR>",
            "--disable-features=MacAppCodeSignClone",
            "--a",
            WEBMCP,
            "about:blank"
        ]
    );
    // A flag of the user hides the one of rush from Chrome, also without a value.
    e.sh("lighthouse u --chrome-flags=--disable-features");
    assert!(e
        .argv()
        .contains(&"--disable-features=MacAppCodeSignClone".to_string()));
}

/// `chrome-flags.json` was recorded from official Lighthouse with
/// `scripts/lighthouse-cli-cases.mjs --chrome-flags`.
#[test]
fn chrome_flags_are_split_as_official_lighthouse_does() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/lighthouse/official/cli/chrome-flags.json"
    );
    let script = "import json,sys\nfor c in json.load(open(sys.argv[1])):\n  sys.stdout.write('\\x1f'.join(c['values']) + '\\x1e' + '\\x1f'.join(c['flags']) + '\\x1d')";
    let out = command("python3")
        .args(["-I", "-c", script, file])
        .output()
        .unwrap();
    let list = |s: &str| -> Vec<String> {
        s.split('\x1f')
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect()
    };
    let e = Env::new("lhc-split");
    let recorded = text(&out.stdout);
    let cases: Vec<(Vec<String>, Vec<String>)> = recorded
        .split_terminator('\x1d')
        .map(|c| c.split_once('\x1e').unwrap())
        .map(|(values, flags)| (list(values), list(flags)))
        .collect();
    assert!(cases.len() > 70, "{}", cases.len());
    // One shell for all cases, each with its own log.
    let mut script = String::new();
    for (i, (values, _)) in cases.iter().enumerate() {
        script.push_str(&format!("FAKE_LOG=$PWD/case{i} lighthouse u"));
        for value in values {
            // yargs removes one pair of quotes around the value, before the split does.
            script.push_str(&format!(
                " --chrome-flags='\"{}\"'",
                value.replace('\'', "'\\''")
            ));
        }
        script.push('\n');
    }
    // rush gives a process that left the group a second to end: too long for so many runs.
    let out = e
        .command("20000", &script)
        .env("FAKE_MODE", "alone")
        .output()
        .unwrap();
    assert_eq!(text(&out.stderr), "");
    let mut failures = Vec::new();
    for (i, (values, flags)) in cases.iter().enumerate() {
        let args =
            std::fs::read_to_string(e.fx.dir.join(format!("case{i}.args"))).unwrap_or_default();
        let args: Vec<&str> = args.split_terminator('\0').collect();
        let from = args.iter().position(|a| a.starts_with("--user-data-dir="));
        let got = from.map(|from| &args[from + 1..args.len() - 1]);
        let last = args
            .iter()
            .rfind(|a| a.starts_with("--disable-features"))
            .is_some_and(|a| a.ends_with(NO_CLONE));
        let plain = got.map(|g| {
            g.iter()
                .map(|a| a.strip_suffix(NO_CLONE).unwrap_or(a).to_string())
                .collect::<Vec<_>>()
        });
        if !last || plain != Some(flags.clone()) {
            failures.push(format!("{values:?}: {got:?}, want {flags:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// With and without the switch of the tests: the refusal comes before anything starts.
#[test]
fn dangerous_flags_are_refused_and_nothing_starts() {
    let e = Env::new("lhc-refused");
    let marker = e.fx.dir.join("ran");
    let evil = e.program("evil", &format!("#!/bin/sh\ntouch {}\n", marker.display()));
    let evil = evil.display();
    for (flags, name) in [
        (
            format!("--renderer-cmd-prefix={evil}"),
            "--renderer-cmd-prefix",
        ),
        (
            format!("--renderer-cmd-prefix {evil}"),
            "--renderer-cmd-prefix",
        ),
        (
            format!("--headless --utility-cmd-prefix='{evil} x'"),
            "--utility-cmd-prefix",
        ),
        (format!("--zygote-cmd-prefix={evil}"), "--zygote-cmd-prefix"),
        (format!("--gpu-launcher={evil}"), "--gpu-launcher"),
        (
            format!("--browser-subprocess-path={evil}"),
            "--browser-subprocess-path",
        ),
        ("--type=relauncher".into(), "--type"),
        (
            "--native-messaging-connect-host=x".into(),
            "--native-messaging-connect-host",
        ),
        (
            "--native-messaging-connect-extension=x".into(),
            "--native-messaging-connect-extension",
        ),
        (
            "--native-messaging-connect-id=x".into(),
            "--native-messaging-connect-id",
        ),
        (
            "--clear-key-cdm-path-for-testing=x".into(),
            "--clear-key-cdm-path-for-testing",
        ),
        (
            "--translate-kit-binary-path=x".into(),
            "--translate-kit-binary-path",
        ),
        ("--user-data-dir=/x".into(), "--user-data-dir"),
        ("--user-data-dir".into(), "--user-data-dir"),
        ("--profile-directory=../x".into(), "--profile-directory"),
        (
            "--remote-debugging-port=1".into(),
            "--remote-debugging-port",
        ),
        (
            "--remote-debugging-pipe=cbor".into(),
            "--remote-debugging-pipe",
        ),
        ("-headless".into(), "-headless"),
        ("--a.b=c".into(), "--a.b"),
    ] {
        let script = format!(
            "lighthouse u --chrome-flags=--a --chrome-flags='{}'",
            flags.replace('\'', "'\\''")
        );
        for launch in ["20000", ""] {
            let out = e.command(launch, &script).output().unwrap();
            let stderr = text(&out.stderr);
            assert_eq!(out.status.code(), Some(1), "{flags}: {stderr}");
            assert_eq!(text(&out.stdout), "", "{flags}");
            assert!(
                stderr.starts_with("rush: lighthouse: ") && stderr.contains(&format!("{name} ")),
                "{flags}: {stderr}"
            );
        }
        assert!(!e.log("args").exists(), "{flags}: Chrome started");
    }
    assert!(!marker.exists());
    assert_eq!(names(&e.tmp()), Vec::<String>::new());
}

/// A run that needs audits that rush does not have must not start Chrome.
#[test]
fn a_run_that_cannot_audit_starts_no_chrome() {
    let e = Env::new("lhc-none");
    let out = e.command("", "lighthouse http://a.test/").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("cannot run"));
    assert!(!e.log("args").exists());
}

#[test]
fn everything_of_chrome_is_in_a_private_temporary_directory() {
    let e = Env::new("lhc-private");
    e.sh("FOO=bar lighthouse http://a.test/");
    let env = std::fs::read_to_string(e.log("env")).unwrap();
    let value = |name: &str| {
        env.lines()
            .find_map(|l| l.strip_prefix(&format!("{name}=")))
            .unwrap_or_else(|| panic!("no {name} in {env}"))
            .to_string()
    };
    let args = std::fs::read_to_string(e.log("args")).unwrap();
    let dir = args
        .split('\0')
        .find_map(|a| a.strip_prefix("--user-data-dir="))
        .unwrap();
    // Else Chrome opens the crash database of the user's own profile.
    assert_eq!(value("BREAKPAD_DUMP_LOCATION"), format!("{dir}/Crashpad"));
    // Else Chrome leaves its socket directory in the temporary directory of the system.
    assert_eq!(value("MAC_CHROMIUM_TMPDIR"), dir);
    assert_eq!(value("FOO"), "bar");
    assert_eq!(
        std::fs::read_to_string(e.log("mode")).unwrap().trim(),
        "700"
    );
    e.assert_clean();
}

#[test]
fn chrome_that_ends_early_is_reported_at_once() {
    let e = Env::new("lhc-exit");
    let start = Instant::now();
    let out = e.mode("exit", "25000");
    fails(&out, "no display here");
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "{:?}",
        start.elapsed()
    );
    e.assert_clean();
    // It is gone before rush writes to it: no SIGPIPE.
    for _ in 0..5 {
        let out = e
            .command(
                "25000",
                "CHROME_PATH=/usr/bin/false lighthouse u; echo after",
            )
            .output()
            .unwrap();
        fails(&out, "Chrome");
        assert_eq!(names(&e.tmp()), Vec::<String>::new());
    }
}

#[test]
fn chrome_that_does_not_answer_is_given_up() {
    let e = Env::new("lhc-silent");
    let start = Instant::now();
    fails(
        &e.mode("silent", "1500"),
        "Waiting for DevTools protocol response has exceeded the allotted time. (Method: Browser.getVersion)",
    );
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "{:?}",
        start.elapsed()
    );
    e.assert_clean();
}

#[test]
fn bad_answers_are_errors() {
    let e = Env::new("lhc-bad");
    fails(&e.mode("garbage", "20000"), "Chrome");
    e.assert_clean();
    fails(&e.mode("close", "20000"), "Chrome");
    e.assert_clean();
    fails(&e.mode("error", "20000"), "no such method");
    e.assert_clean();
}

#[test]
fn chrome_that_cannot_start_is_an_error() {
    let e = Env::new("lhc-cannot");
    let plain = e.fx.dir.join("plain");
    std::fs::write(&plain, "text").unwrap();
    let out = e.sh("CHROME_PATH=$PWD/plain lighthouse u; echo after");
    fails(&out, plain.to_str().unwrap());
    assert_eq!(names(&e.tmp()), Vec::<String>::new());
    let out = e.sh("TMPDIR=$PWD/missing lighthouse u; echo after");
    fails(&out, "missing");
    assert!(!e.log("args").exists());
}

/// The shell can have another `TMPDIR` than its own process. Without one, macOS says where.
#[test]
fn without_tmpdir_the_directory_of_the_system_is_used() {
    let e = Env::new("lhc-no-tmpdir");
    let system = command("/usr/bin/getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .output()
        .unwrap();
    let system = Path::new(text(&system.stdout).trim())
        .canonicalize()
        .unwrap();
    for script in ["unset TMPDIR; lighthouse u", "TMPDIR= lighthouse u"] {
        e.sh(script);
        let args = std::fs::read_to_string(e.log("args")).unwrap();
        let dir = args
            .split('\0')
            .find_map(|a| a.strip_prefix("--user-data-dir="))
            .unwrap();
        assert_eq!(Path::new(dir).parent(), Some(&*system), "{script}");
        assert!(!Path::new(dir).exists(), "{script}");
    }
}

/// `--headless` in case the search reaches an installed Chrome.
#[test]
fn a_chrome_path_that_does_not_exist_is_passed_over() {
    let e = Env::new("lhc-find");
    let out = e.sh("CHROME_PATH=/nonexistent LIGHTHOUSE_CHROMIUM_PATH=$PWD/chrome lighthouse u --chrome-flags=--headless");
    assert_eq!(text(&out.stdout), "Fake/1.0\n", "{}", text(&out.stderr));
    e.assert_clean();
}

fn stop(mut child: Child, signal: i32) -> Output {
    unsafe { libc::kill(child.id() as i32, signal) };
    let until = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > until {
            child.kill().unwrap();
            panic!("rush did not end after signal {signal}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

#[test]
fn a_signal_ends_chrome_and_removes_its_files() {
    let e = Env::new("lhc-signal");
    for (signal, status) in [
        (libc::SIGINT, 130),
        (libc::SIGTERM, 143),
        (libc::SIGHUP, 129),
        (libc::SIGQUIT, 131),
    ] {
        // While rush waits for the first answer, and after it.
        for mode in ["silent", ""] {
            let _ = std::fs::remove_file(e.log("args"));
            let child = e
                .command("20000,hold", "lighthouse http://a.test/; echo after")
                .env("FAKE_MODE", mode)
                .spawn()
                .unwrap();
            wait_for("Chrome", || e.log("args").exists());
            if mode.is_empty() {
                std::thread::sleep(Duration::from_millis(300));
            }
            let out = stop(child, signal);
            assert_eq!(
                (out.status.code(), text(&out.stdout)),
                (Some(status), String::new()),
                "{signal} {mode}: {:?} {}",
                out.status,
                text(&out.stderr)
            );
            e.assert_clean();
        }
    }
}

/// A shell that stands for zsh has handlers of its own for the hangup and SIGQUIT.
#[test]
fn a_signal_ends_chrome_when_rush_is_zsh() {
    let e = Env::new("lhc-zsh");
    for (signal, trap, want) in [
        (libc::SIGHUP, "", (Some(129), "")),
        (libc::SIGQUIT, "", (Some(131), "")),
        // the `EXIT` trap runs, and the status is the one of zsh after a hangup
        (libc::SIGHUP, "trap 'echo bye' EXIT; ", (Some(1), "bye\n")),
    ] {
        for mode in ["silent", ""] {
            let _ = std::fs::remove_file(e.log("args"));
            let script = format!("{trap}lighthouse http://a.test/; echo after");
            let child = e
                .command("20000,hold", &script)
                .arg0("zsh")
                .env("FAKE_MODE", mode)
                .spawn()
                .unwrap();
            wait_for("Chrome", || e.log("args").exists());
            if mode.is_empty() {
                std::thread::sleep(Duration::from_millis(300));
            }
            let out = stop(child, signal);
            assert_eq!(
                (out.status.code(), &*text(&out.stdout)),
                want,
                "{signal} {trap} {mode}: {}",
                text(&out.stderr)
            );
            e.assert_clean();
        }
    }
}

/// A trap of the shell runs after the cleanup, and the shell goes on.
#[test]
fn a_trapped_signal_ends_lighthouse_and_not_the_shell() {
    let e = Env::new("lhc-trap");
    let child = e
        .command(
            "20000,hold",
            "trap 'echo trap' INT; lighthouse u; echo status $?",
        )
        .spawn()
        .unwrap();
    wait_for("Chrome", || e.log("args").exists());
    let out = stop(child, libc::SIGINT);
    let mut lines: Vec<String> = text(&out.stdout).lines().map(str::to_string).collect();
    lines.sort();
    assert_eq!(lines, ["status 130", "trap"], "{}", text(&out.stderr));
    e.assert_clean();
}

#[test]
fn a_panic_cleans_up_too() {
    let e = Env::new("lhc-panic");
    let out = e
        .command("20000,panic", "lighthouse http://a.test/")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(e.log("args").exists());
    e.assert_clean();
}

/// Ends the process when the test ends, also when it fails.
struct Reader(Child);

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Only processes of the Chrome that rush started end, not one that reads its log.
#[test]
fn a_process_that_only_reads_the_log_is_left_alone() {
    let e = Env::new("lhc-reader");
    let child = e
        .command("20000,hold", "lighthouse http://a.test/")
        .spawn()
        .unwrap();
    wait_for("Chrome", || e.log("args").exists());
    let log = e.tmp().join(&names(&e.tmp())[0]).join("chrome-err.log");
    let mut reader = Reader(
        command("/usr/bin/tail")
            .arg("-f")
            .arg(&log)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let out = stop(child, libc::SIGINT);
    let running = reader.0.try_wait().unwrap().is_none();
    drop(reader);
    assert_eq!(out.status.code(), Some(130));
    assert!(running, "the reader ended");
    e.assert_clean();
}

#[test]
fn an_ignored_signal_stays_ignored() {
    let e = Env::new("lhc-ignored");
    let child = e
        .command("6000,hold", "trap '' TERM; lighthouse u; echo after")
        .spawn()
        .unwrap();
    wait_for("Chrome", || e.log("args").exists());
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let out = child.wait_with_output().unwrap();
    assert_eq!(text(&out.stdout), "Fake/1.0\nafter\n");
    e.assert_clean();
}

/// After SIGKILL nothing can clean up: the next run does. It removes only what a run of rush
/// left behind.
#[test]
fn the_next_run_removes_what_a_killed_one_left() {
    let e = Env::new("lhc-stale");
    let mut child = e
        .command("20000,hold", "lighthouse http://a.test/")
        .spawn()
        .unwrap();
    wait_for("Chrome", || e.log("args").exists());
    let left = names(&e.tmp());
    assert_eq!(left.len(), 1, "{left:?}");
    child.kill().unwrap();
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
    let pids = std::fs::read_to_string(e.log("pids")).unwrap();

    let make = |name: &str, mode: u32, pid: Option<String>| {
        let dir = e.tmp().join(name);
        std::fs::create_dir(&dir).unwrap();
        if let Some(pid) = pid {
            std::fs::write(dir.join("rush.pid"), pid).unwrap();
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let dead = child.id().to_string();
    make("lighthouse.official", 0o700, None);
    make(
        "lighthouse.running",
        0o700,
        Some(std::process::id().to_string()),
    );
    make("lighthouse.garbage", 0o700, Some("x".into()));
    make("lighthouse.zero", 0o700, Some("0".into()));
    make("lighthouse.open", 0o755, Some(dead.clone()));
    make("other", 0o700, Some(dead.clone()));
    std::os::unix::fs::symlink("other", e.tmp().join("lighthouse.link")).unwrap();
    let kept = [
        "lighthouse.garbage",
        "lighthouse.link",
        "lighthouse.official",
        "lighthouse.open",
        "lighthouse.running",
        "lighthouse.zero",
        "other",
    ];

    // The process that left the group still names the directory: not yet.
    e.sh("FAKE_LOG=$PWD/second lighthouse http://a.test/");
    let mut with_left: Vec<&str> = kept.to_vec();
    with_left.push(&left[0]);
    with_left.sort();
    assert_eq!(names(&e.tmp()), with_left);

    for pid in pids.split_whitespace() {
        unsafe { libc::kill(pid.parse().unwrap(), libc::SIGKILL) };
    }
    wait_for("end of the stand-in", || processes(&e.tmp()).is_empty());
    e.sh("FAKE_LOG=$PWD/second lighthouse http://a.test/");
    assert_eq!(names(&e.tmp()), kept);
}

#[test]
fn real_chrome_answers_and_leaves_nothing() {
    let e = Env::new("lhc-real");
    let Some(mut cmd) = e.real_chrome("25000", "--headless", "; echo status $?") else {
        return;
    };
    let out = cmd.output().unwrap();
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains("Chrome/") && stdout.ends_with("status 0\n"),
        "{stdout}{}",
        text(&out.stderr)
    );
    e.assert_clean();
}

/// The copies of the app are in one directory for all of the machine, and any other Chrome
/// adds to it. So one run of three without a new copy is enough, and where another Chrome may
/// be busy, three with one prove nothing. The flag itself is checked with the stand-in.
#[test]
fn real_chrome_leaves_no_copy_of_the_app() {
    let e = Env::new("lhc-real-copy");
    let base = command("/usr/bin/getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .output()
        .unwrap();
    let copies =
        Path::new(text(&base.stdout).trim()).join("../X/com.google.Chrome.code_sign_clone");
    let list = || match copies.exists() {
        true => names(&copies),
        false => Vec::new(),
    };
    for flags in ["--headless", "--headless --disable-features=Translate"] {
        let clean = (0..3).any(|_| {
            let Some(mut cmd) = e.real_chrome("25000", flags, "") else {
                return true;
            };
            let before = list();
            assert!(cmd.output().unwrap().status.success());
            list().iter().all(|name| before.contains(name))
        });
        if !clean && std::env::var_os("CI").is_none() {
            common::skipped("new copies of Chrome, maybe of another one that runs");
            return;
        }
        assert!(clean, "{flags}: a copy stays in {}", copies.display());
    }
}

#[test]
fn a_signal_ends_real_chrome() {
    let e = Env::new("lhc-real-signal");
    let Some(mut cmd) = e.real_chrome("25000,hold", "--headless", "") else {
        return;
    };
    let child = cmd.spawn().unwrap();
    let dir = || names(&e.tmp()).first().map(|n| e.tmp().join(n));
    wait_for("profile", || {
        dir().is_some_and(|d| d.join("SingletonSocket").symlink_metadata().is_ok())
    });
    let dir = dir().unwrap();
    // The crash database and the socket are inside, not in the user's profile.
    let database = format!("--database={}/Crashpad", dir.display());
    wait_for("crash handler", || {
        processes(&dir).iter().any(|p| p.contains(&database))
    });
    let socket = std::fs::read_link(dir.join("SingletonSocket")).unwrap();
    assert!(socket.starts_with(&dir), "{}", socket.display());
    let out = stop(child, libc::SIGTERM);
    assert_eq!(out.status.code(), Some(143), "{}", text(&out.stderr));
    e.assert_clean();
}

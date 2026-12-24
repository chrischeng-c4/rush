//! Issue #169: coverage table, fixed pages, official Lighthouse results and compare scripts.
//!
//! Neither Node nor Chrome is needed: the checks read the committed fixtures, and the
//! tests of the recorder use stand-in programs.

mod common;

use common::{command, Fixture};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/scripts/lighthouse-fixtures.py"
);
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/lighthouse");

fn script(args: &[&str]) -> Output {
    command("python3").arg(SCRIPT).args(args).output().unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[track_caller]
fn passes(out: Output) {
    assert!(out.status.success(), "{}", text(&out));
}

/// The command failed, and it said why.
#[track_caller]
fn fails_with(out: Output, needle: &str) {
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains(needle), "{needle:?}: {}", text(&out));
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A copy of the fixtures that a test can damage.
fn damaged(fx: &Fixture) -> PathBuf {
    let dir = fx.dir.join("lighthouse");
    copy(Path::new(FIXTURES), &dir);
    dir
}

fn verify(part: &str, dir: &Path) -> Output {
    script(&["verify", part, "--dir", dir.to_str().unwrap()])
}

fn gunzip(path: &Path) -> String {
    let out = command("/usr/bin/gzip")
        .arg("-dc")
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn committed_fixtures_pass_every_check() {
    passes(script(&["verify"]));
}

#[test]
fn coverage_table_fails_on_a_missing_or_unowned_item() {
    let fx = Fixture::new("lh-coverage");
    let dir = damaged(&fx);
    let table = dir.join("coverage.tsv");
    let good = std::fs::read_to_string(&table).unwrap();
    passes(verify("coverage", &dir));

    for kind in ["flag", "audit", "artifact"] {
        let line = good
            .lines()
            .find(|l| l.starts_with(&format!("{kind}\t")))
            .unwrap();
        let name = line.split('\t').nth(1).unwrap();
        let cases = [
            (String::new(), "missing"),
            (format!("{kind}\t{name}\t\n"), "no owner"),
            (format!("{kind}\t{name}\t#999\n"), "no owner"),
            (format!("{line}\n{line}\n"), "listed twice"),
            (format!("{line}\n{kind}\tnot-there\t#170\n"), "unknown"),
        ];
        for (replacement, needle) in cases {
            let bad = good.replacen(&format!("{line}\n"), &replacement, 1);
            std::fs::write(&table, bad).unwrap();
            fails_with(verify("coverage", &dir), needle);
        }
    }
}

#[test]
fn coverage_rejects_a_truncated_inventory() {
    let fx = Fixture::new("lh-inventory");
    let dir = damaged(&fx);
    std::fs::write(
        dir.join("official/inventory.json"),
        r#"{"flag":[],"audit":[],"artifact":[]}"#,
    )
    .unwrap();
    std::fs::write(dir.join("coverage.tsv"), "").unwrap();
    fails_with(verify("coverage", &dir), "inventory");
}

#[test]
fn inventory_must_agree_with_the_official_listings() {
    let fx = Fixture::new("lh-listings");
    let dir = damaged(&fx);
    for (file, old, new) in [
        (
            "help.txt",
            "      --verbose ",
            "      --not-a-flag\n      --verbose ",
        ),
        ("help.txt", "      --verbose ", "      "),
        ("list-all-audits.json", "\"redirects\"", "\"not-an-audit\""),
    ] {
        let path = dir.join("official/cli").join(file);
        let good = std::fs::read_to_string(&path).unwrap();
        assert!(good.contains(old), "{file}: {old}");
        std::fs::write(&path, good.replacen(old, new, 1)).unwrap();
        fails_with(verify("coverage", &dir), file);
        std::fs::write(&path, good).unwrap();
    }
    passes(verify("coverage", &dir));
}

#[test]
fn local_paths_and_secrets_are_rejected() {
    let fx = Fixture::new("lh-privacy");
    let dir = damaged(&fx);
    passes(verify("privacy", &dir));

    let planted = dir.join("official/planted.txt");
    for leak in [
        "/Users/someone/project",
        "/private/var/folders/ab/c",
        "/home/someone/x",
        "file:///tmp/work/a.json",
    ] {
        std::fs::write(&planted, leak).unwrap();
        fails_with(verify("privacy", &dir), "planted.txt");
    }
    // Compressed files are read too.
    std::fs::write(&planted, "/Users/someone").unwrap();
    let gz = command("/usr/bin/gzip").arg(&planted).output().unwrap();
    assert!(gz.status.success());
    fails_with(verify("privacy", &dir), "planted.txt.gz");

    std::fs::remove_file(dir.join("official/planted.txt.gz")).unwrap();

    // Built from parts, so that no scanner takes this file for a leaked secret.
    for leak in [
        format!("by someone.real{}example.org", "@"),
        format!("ghp_{}", "a1".repeat(18)),
        format!("github_pat_{}", "a1".repeat(30)),
        format!("AKIA{}", "Z7".repeat(8)),
        format!("sk-ant-{}", "a1".repeat(20)),
        format!("eyJ{0}.eyJ{0}.{0}", "a1".repeat(10)),
        format!("-----BEGIN {} KEY-----", "OPENSSH PRIVATE"),
    ] {
        std::fs::write(&planted, &leak).unwrap();
        fails_with(verify("privacy", &dir), "planted.txt");
    }

    // A name of this machine can be an ordinary word of the fixtures, so only the
    // recorder, or an explicit flag, looks for it.
    std::fs::write(&planted, "built by zz-planted-user").unwrap();
    let with_user = |extra: &[&str]| {
        command("python3")
            .args([SCRIPT, "verify", "privacy", "--dir"])
            .arg(&dir)
            .args(extra)
            .env("USER", "zz-planted-user")
            .output()
            .unwrap()
    };
    passes(with_user(&[]));
    fails_with(with_user(&["--local-names"]), "planted.txt");
}

#[test]
fn every_scenario_of_the_spec_must_show_in_the_official_result() {
    let fx = Fixture::new("lh-scenarios");
    let dir = damaged(&fx);
    passes(verify("scenarios", &dir));

    // The result of the clean page cannot stand in for any other scenario.
    let runs = dir.join("official/runs");
    for name in ["full", "devtools", "redirect", "notfound", "insecure"] {
        let report = runs.join(name).join("report.json.gz");
        let keep = std::fs::read(&report).unwrap();
        std::fs::copy(runs.join("good/report.json.gz"), &report).unwrap();
        fails_with(verify("scenarios", &dir), name);
        std::fs::write(&report, keep).unwrap();
    }
}

#[test]
fn chrome_only_starts_headless() {
    let check = |args: &[&str]| {
        let mut all = vec!["check-argv", "--", "lighthouse", "http://127.0.0.1:1/"];
        all.extend_from_slice(args);
        script(&all)
    };
    passes(check(&["--chrome-flags=--headless"]));
    passes(check(&["--chrome-flags=--headless=new --no-first-run"]));
    passes(check(&[
        "--chrome-flags=--no-first-run",
        "--chrome-flags=--headless",
    ]));
    // Audit-only runs start no Chrome.
    passes(check(&["-A=artifacts"]));

    for args in [
        &[][..],
        &["--headless"],
        &["--chrome-flags", "--headless"],
        &["--chrome-flags=--no-first-run"],
        &["--chrome-flags=--user-agent=--headless"],
        &["--chrome-flags=--headless-shell-not"],
        &["-A=artifacts", "-G=artifacts"],
    ] {
        fails_with(check(args), "headless");
    }
}

fn program(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Stand-ins for Lighthouse and Chrome. Each one appends its arguments to `log`.
struct Fakes {
    lighthouse: PathBuf,
    chrome: PathBuf,
    log: PathBuf,
}

impl Fakes {
    fn new(dir: &Path, lighthouse_version: &str, chrome_version: &str) -> Fakes {
        let log = dir.join("argv.log");
        let lighthouse = dir.join("lighthouse");
        let chrome = dir.join("chrome");
        let report = gunzip(&Path::new(FIXTURES).join("official/runs/good/report.json.gz"));
        std::fs::write(dir.join("report.json"), report).unwrap();
        program(
            &lighthouse,
            &format!(
                "#!/bin/sh\necho \"lighthouse $*\" >> '{log}'\n\
                 if [ \"$1\" = --version ]; then echo {lighthouse_version}; exit 0; fi\n\
                 cat '{report}'\n",
                log = log.display(),
                report = dir.join("report.json").display(),
            ),
        );
        program(
            &chrome,
            &format!(
                "#!/bin/sh\necho \"chrome $*\" >> '{}'\necho 'Google Chrome {chrome_version} '\n",
                log.display()
            ),
        );
        Fakes {
            lighthouse,
            chrome,
            log,
        }
    }

    fn script(&self, args: &[&str]) -> Output {
        command("python3")
            .arg(SCRIPT)
            .args(args)
            .env("LIGHTHOUSE", &self.lighthouse)
            .env("CHROME_PATH", &self.chrome)
            .output()
            .unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

#[test]
fn record_stops_on_another_version_before_it_runs_anything() {
    for (name, lighthouse, chrome, needle) in [
        ("lh-version", "13.0.0", "159.0.8154.110", "13.9.1"),
        ("lh-chrome", "13.9.1", "160.0.0.1", "159.0.8154.110"),
    ] {
        let fx = Fixture::new(name);
        let fakes = Fakes::new(&fx.dir, lighthouse, chrome);
        let out = fx.dir.join("out");
        fails_with(
            fakes.script(&["record", "--out", out.to_str().unwrap()]),
            needle,
        );
        for line in fakes.log().lines() {
            assert!(line.ends_with(" --version"), "{line}");
        }
        assert!(!out.exists());
    }
}

#[test]
fn end_to_end_runs_both_sides_headless_five_times() {
    let fx = Fixture::new("lh-e2e");
    let fakes = Fakes::new(&fx.dir, "13.9.1", "159.0.8154.110");
    let candidate = fx.dir.join("candidate");
    std::fs::copy(&fakes.lighthouse, &candidate).unwrap();
    passes(fakes.script(&[
        "e2e",
        "--candidate",
        candidate.to_str().unwrap(),
        "--scenario",
        "good",
    ]));
    let log = fakes.log();
    let runs: Vec<&str> = log.lines().filter(|l| l.contains("http://")).collect();
    assert_eq!(runs.len(), 10, "{log}");
    for run in runs {
        assert!(run.contains(" --chrome-flags=--headless"), "{run}");
    }
}

/// `report` with one value of one audit changed, written to `path`.
fn edited(report: &str, path: &Path, python: &str) {
    let code = format!(
        "import json,sys\nr=json.load(open(sys.argv[1]))\n{python}\njson.dump(r,open(sys.argv[1],'w'))"
    );
    std::fs::write(path, report).unwrap();
    let out = command("python3")
        .args(["-I", "-c", &code])
        .arg(path)
        .output()
        .unwrap();
    passes(out);
}

#[test]
fn compare_reports_the_same_artifacts() {
    let fx = Fixture::new("lh-compare");
    let official = Path::new(FIXTURES).join("official/runs/full/report.json.gz");
    let report = gunzip(&official);
    let other = fx.dir.join("other.json");
    let compare = |python: &str| {
        edited(&report, &other, python);
        script(&[
            "compare",
            official.to_str().unwrap(),
            other.to_str().unwrap(),
        ])
    };
    let lcp = "a=r['audits']['largest-contentful-paint']\n";

    passes(compare("pass"));
    passes(compare("r['fetchTime']='x'; r['timing']={}"));
    passes(compare(&format!("{lcp}a['numericValue']*=1.0009")));
    fails_with(
        compare(&format!("{lcp}a['numericValue']*=1.002")),
        "largest-contentful-paint",
    );
    for change in [
        "a['score']=0.123",
        "a['scoreDisplayMode']='manual'",
        "a['displayValue']='1 s'",
        "a['details']={}",
    ] {
        fails_with(
            compare(&format!("{lcp}{change}")),
            "largest-contentful-paint",
        );
    }
    fails_with(compare("del r['audits']['is-on-https']"), "is-on-https");
    fails_with(compare("r['categories']['seo']['score']=0.01"), "seo");
    fails_with(compare("r['runWarnings']=['x']"), "runWarnings");
    fails_with(
        compare("r['configSettings']['formFactor']='desktop'"),
        "configSettings",
    );
    // Where the files were read and written does not change a result.
    passes(compare(
        "c=r['configSettings']; c['auditMode']='a'; c['gatherMode']='b'; c['output']=['json']; \
         c['precomputedLanternData']={}; c['precomputedLanternDataPath']='c'; \
         c['lanternDataOutputPath']='d'",
    ));
    // Official Lighthouse on the command line always says `cli`.
    fails_with(
        compare("r['configSettings']['channel']='node'"),
        "configSettings: channel",
    );
    // `true` is not the number 1, on either side.
    fails_with(
        compare("r['audits']['is-on-https']['score']=True"),
        "is-on-https",
    );
}

#[test]
fn compare_medians_uses_the_tolerances_of_the_spec() {
    let fx = Fixture::new("lh-medians");
    let official = Path::new(FIXTURES).join("official/runs/full/report.json.gz");
    let report = gunzip(&official);
    let other = fx.dir.join("other.json");
    let compare = |python: &str| {
        edited(&report, &other, python);
        script(&[
            "compare-medians",
            "--expected",
            official.to_str().unwrap(),
            "--actual",
            other.to_str().unwrap(),
        ])
    };
    let change =
        |audit: &str, delta: f64| format!("r['audits']['{audit}']['numericValue']+={delta}");

    passes(compare(&change("total-blocking-time", 49.0)));
    fails_with(
        compare(&change("total-blocking-time", 51.0)),
        "total-blocking-time",
    );
    fails_with(
        compare(&change("cumulative-layout-shift", 0.02)),
        "cumulative-layout-shift",
    );
    fails_with(
        compare(&change("first-contentful-paint", 100000.0)),
        "first-contentful-paint",
    );
    fails_with(
        compare("r['categories']['performance']['score']+=0.05"),
        "performance",
    );
    fails_with(
        compare("r['audits']['meta-description']['score']=1"),
        "meta-description",
    );
}

/// #172: rush audits a part of a report first.
#[test]
fn compare_can_look_at_some_audits_only() {
    let fx = Fixture::new("lh-compare-only");
    let official = Path::new(FIXTURES).join("official/runs/full/report.json.gz");
    let report = gunzip(&official);
    let other = fx.dir.join("other.json");
    let compare_with = |only: &str, python: &str| {
        // What a run with `--only-audits=canonical,link-text` has.
        let part = "keep=['canonical','link-text']\n\
            r['audits']={k:v for k,v in r['audits'].items() if k in keep}\n\
            seo=r['categories']['seo']; seo['score']=0.5\n\
            seo['auditRefs']=[a for a in seo['auditRefs'] if a['id'] in keep]\n\
            r['categories']={'seo':seo}\n\
            r['configSettings']['onlyAudits']=keep\n";
        edited(&report, &other, &format!("{part}{python}"));
        script(&[
            "compare",
            &format!("--only-audits={only}"),
            official.to_str().unwrap(),
            other.to_str().unwrap(),
        ])
    };
    let compare = |python: &str| compare_with("canonical,link-text", python);

    passes(compare("pass"));
    passes(compare(
        "c=r['configSettings']; c['onlyCategories']=['seo']; c['skipAudits']=['x']",
    ));
    for (change, needle) in [
        ("r['audits']['canonical']['score']=1", "canonical: score"),
        (
            "r['audits']['link-text']['details']={}",
            "link-text: details",
        ),
        (
            "del r['audits']['link-text']",
            "link-text: only on one side",
        ),
        (
            "r['categories']['seo']['auditRefs'][0]['weight']=9",
            "category seo: auditRefs",
        ),
        ("del r['categories']['seo']", "category seo"),
        (
            "r['categories']['pwa']={'auditRefs':[{'id':'canonical'}]}",
            "category pwa",
        ),
        ("r['runWarnings']=['x']", "runWarnings"),
        (
            "r['configSettings']['formFactor']='desktop'",
            "configSettings",
        ),
        ("r['finalDisplayedUrl']='x'", "finalDisplayedUrl"),
    ] {
        fails_with(compare(change), needle);
    }
    // A name that neither side has is a mistake, not a success.
    fails_with(
        compare_with("canonical,no-such-audit", "pass"),
        "no-such-audit",
    );
    fails_with(compare_with("", "pass"), "--only-audits");
}

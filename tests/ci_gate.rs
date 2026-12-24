//! Issue #316: the decisions of `.github/workflows/ci.yml` (docs/ci.md).
//!
//! `scripts/ci/gate.sh` decides the required check `gate`. `scripts/ci/reuse.sh`
//! decides whether a push to `main` can skip the macOS tests. Both run here with
//! fixed input: `gh` is a stub that answers from files and reaches no network.
//! Every doubt of `reuse.sh` must end in "run the tests".
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A new empty folder for one run of a script.
fn temp_dir() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "rush-ci-gate-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    dir
}

// ---------------------------------------------------------------- gate.sh

const RESULTS: [&str; 4] = ["success", "failure", "cancelled", "skipped"];

#[derive(Clone, Copy, Debug)]
struct Event {
    name: &'static str,
    reference: &'static str,
    draft: &'static str,
}

const DRAFT: Event = Event {
    name: "pull_request",
    reference: "refs/pull/1/merge",
    draft: "true",
};
const READY: Event = Event {
    name: "pull_request",
    reference: "refs/pull/1/merge",
    draft: "false",
};
/// A pull request whose payload does not say whether it is a draft.
const UNKNOWN_DRAFT: Event = Event {
    name: "pull_request",
    reference: "refs/pull/1/merge",
    draft: "",
};
const PUSH_MAIN: Event = Event {
    name: "push",
    reference: "refs/heads/main",
    draft: "",
};
const PUSH_OTHER: Event = Event {
    name: "push",
    reference: "refs/heads/other",
    draft: "",
};
const MANUAL: Event = Event {
    name: "workflow_dispatch",
    reference: "refs/heads/main",
    draft: "",
};
const EVENTS: [Event; 6] = [DRAFT, READY, UNKNOWN_DRAFT, PUSH_MAIN, PUSH_OTHER, MANUAL];

fn needs(lint: &str, plan: &str, skip: &str, macos: &str, linux: &str) -> String {
    format!(
        r#"{{"lint":{{"result":"{lint}","outputs":{{}}}},
"plan":{{"result":"{plan}","outputs":{{"skip":"{skip}"}}}},
"test-macos":{{"result":"{macos}","outputs":{{}}}},
"test-linux-build":{{"result":"{linux}","outputs":{{}}}}}}"#
    )
}

fn gate(event: Event, results: &str) -> bool {
    let out = common::command("/bin/bash")
        .arg(root().join("scripts/ci/gate.sh"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("EVENT_NAME", event.name)
        .env("REF", event.reference)
        .env("DRAFT", event.draft)
        .env("RESULTS", results)
        .output()
        .expect("run gate.sh");
    match out.status.code() {
        Some(0) => true,
        Some(1) => false,
        code => panic!(
            "gate.sh ended with {code:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        ),
    }
}

/// Every result of every job, for every event: only the listed cases pass.
#[test]
fn gate_passes_only_the_listed_results() {
    let mut cases = Vec::new();
    for event in EVENTS {
        for lint in RESULTS {
            for plan in RESULTS {
                for macos in RESULTS {
                    for linux in RESULTS {
                        cases.push((event, lint, plan, macos, linux));
                    }
                }
            }
        }
    }
    let wrong: Vec<String> = std::thread::scope(|s| {
        let workers: Vec<_> = cases
            .chunks(cases.len().div_ceil(4))
            .map(|chunk| {
                s.spawn(move || {
                    let mut wrong = Vec::new();
                    for &(event, lint, plan, macos, linux) in chunk {
                        // "true" is the value that could open the gate by mistake
                        let got = gate(event, &needs(lint, plan, "true", macos, linux));
                        let draft = event.name == "pull_request" && event.draft != "false";
                        let tested = macos == "success" && matches!(plan, "success" | "skipped");
                        let reused = event.name == "push"
                            && event.reference == "refs/heads/main"
                            && plan == "success"
                            && macos == "skipped";
                        let want = !draft
                            && lint == "success"
                            && linux == "success"
                            && (tested || reused);
                        if got != want {
                            wrong.push(format!(
                                "{event:?} lint={lint} plan={plan} macos={macos} linux={linux}: {got}"
                            ));
                        }
                    }
                    wrong
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect()
    });
    assert!(
        wrong.is_empty(),
        "{} wrong, first: {:?}",
        wrong.len(),
        wrong.first()
    );
}

#[test]
fn gate_needs_the_skip_of_the_plan_for_a_skipped_macos_job() {
    for skip in ["false", "", "TRUE", "1"] {
        let results = needs("success", "success", skip, "skipped", "success");
        assert!(!gate(PUSH_MAIN, &results), "skip={skip:?}");
    }
}

/// A job that is added to `needs` without a change of the script still counts.
#[test]
fn gate_counts_a_job_that_it_does_not_know() {
    let known = needs("success", "success", "false", "success", "success");
    let known = known.strip_suffix('}').unwrap();
    for event in [READY, PUSH_MAIN, MANUAL] {
        for result in RESULTS {
            let results = format!(r#"{known},"new-job":{{"result":"{result}","outputs":{{}}}}}}"#);
            assert_eq!(
                gate(event, &results),
                result == "success",
                "{event:?} new-job={result}"
            );
        }
    }
}

#[test]
fn gate_fails_without_a_result() {
    for results in [
        "",
        "null",
        "{}",
        "not json",
        r#"{"lint":{"result":"success"},"test-linux-build":{"result":"success"}}"#,
    ] {
        for event in [READY, PUSH_MAIN, MANUAL] {
            assert!(!gate(event, results), "{event:?} {results:?}");
        }
    }
}

// ---------------------------------------------------------------- reuse.sh

const SHA: &str = "1111111111111111111111111111111111111111";
const BEFORE: &str = "2222222222222222222222222222222222222222";
const HEAD: &str = "3333333333333333333333333333333333333333";
const TREE: &str = "4444444444444444444444444444444444444444";
const OTHER_TREE: &str = "5555555555555555555555555555555555555555";
const REPO: &str = "owner/repo";

/// The answer of each request of `reuse.sh`; `None` makes the request fail.
#[derive(Clone)]
struct Answers {
    pulls: Option<String>,
    commit: Option<String>,
    compare: Option<String>,
    checks: Option<String>,
    annotations: Option<String>,
}

fn pull(merge: &str, merged_at: &str, base: &str, base_repo: &str, head_repo: &str) -> String {
    format!(
        r#"{{"number":7,"title":"t $(exit 9)","merge_commit_sha":"{merge}","merged_at":{merged_at},
"base":{{"ref":"{base}","repo":{{"full_name":"{base_repo}"}}}},
"head":{{"ref":"b; exit 9","sha":"{HEAD}","repo":{head_repo}}}}}"#
    )
}

fn own_repo() -> String {
    format!(r#"{{"full_name":"{REPO}"}}"#)
}

fn good_pull() -> String {
    pull(SHA, "\"2026-01-01T00:00:00Z\"", "main", REPO, &own_repo())
}

fn check(id: u64, app: u64, status: &str, conclusion: &str) -> String {
    format!(
        r#"{{"id":{id},"name":"test: macOS","app":{{"id":{app}}},"status":"{status}","conclusion":{conclusion}}}"#
    )
}

fn checks(runs: &[String]) -> String {
    format!(
        r#"{{"total_count":{},"check_runs":[{}]}}"#,
        runs.len(),
        runs.join(",")
    )
}

fn passed(id: u64) -> String {
    check(id, 15368, "completed", "\"success\"")
}

fn notice(title: &str, message: &str) -> String {
    format!(r#"{{"annotation_level":"notice","title":"{title}","message":"{message}"}}"#)
}

fn compare(files: &[&str]) -> String {
    let files: Vec<String> = files
        .iter()
        .map(|f| format!(r#"{{"filename":"{f}"}}"#))
        .collect();
    format!(r#"{{"files":[{}]}}"#, files.join(","))
}

fn good() -> Answers {
    Answers {
        pulls: Some(format!("[{}]", good_pull())),
        commit: Some(format!(r#"{{"sha":"{SHA}","tree":{{"sha":"{TREE}"}}}}"#)),
        compare: Some(compare(&["src/main.rs", "docs/ci.md"])),
        checks: Some(checks(&[passed(77)])),
        annotations: Some(format!(
            "[{},{}]",
            notice("", "capacity notice"),
            notice("tested-tree", TREE)
        )),
    }
}

/// Runs `reuse.sh` with a stub `gh`. Returns the value of its `skip` output and
/// what it printed, which names the check that refused.
fn reuse_with(
    answers: &Answers,
    event: &str,
    reference: &str,
    sha: &str,
    before: &str,
) -> (String, String) {
    let dir = temp_dir();
    for (name, body) in [
        ("pulls", &answers.pulls),
        ("commit", &answers.commit),
        ("compare", &answers.compare),
        ("checks", &answers.checks),
        ("annotations", &answers.annotations),
    ] {
        if let Some(body) = body {
            std::fs::write(dir.join(name), body).unwrap();
        }
    }
    let gh = dir.join("gh");
    std::fs::write(
        &gh,
        format!(
            r#"#!/bin/sh
[ "$1" = api ] || exit 9
case "$2" in
  "repos/{REPO}/commits/{SHA}/pulls") f=pulls ;;
  "repos/{REPO}/git/commits/{SHA}") f=commit ;;
  "repos/{REPO}/compare/{BEFORE}...{SHA}") f=compare ;;
  "repos/{REPO}/commits/{HEAD}/check-runs?check_name=test%3A%20macOS&filter=all&per_page=100") f=checks ;;
  "repos/{REPO}/check-runs/77/annotations?per_page=100") f=annotations ;;
  *) echo "unexpected request: $2" >&2; exit 9 ;;
esac
exec /bin/cat '{}'/"$f"
"#,
            dir.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let output = dir.join("output");
    let out = common::command("/bin/bash")
        .arg(root().join("scripts/ci/reuse.sh"))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
        .env("EVENT_NAME", event)
        .env("REF", reference)
        .env("SHA", sha)
        .env("BEFORE", before)
        .env("REPO", REPO)
        .env("GITHUB_OUTPUT", &output)
        .output()
        .expect("run reuse.sh");
    // a failed step here would not stop the tests, but the plan job itself must be green
    assert!(
        out.status.success(),
        "reuse.sh ended with {:?}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let written = std::fs::read_to_string(&output).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    let printed = String::from_utf8_lossy(&out.stdout).into_owned();
    (written.trim().to_string(), printed)
}

fn reuse(answers: &Answers) -> String {
    reuse_with(answers, "push", "refs/heads/main", SHA, BEFORE).0
}

#[track_caller]
fn runs(change: impl FnOnce(&mut Answers)) {
    let mut answers = good();
    change(&mut answers);
    assert_eq!(reuse(&answers), "skip=false");
}

#[test]
fn reuse_skips_tested_content() {
    assert_eq!(reuse(&good()), "skip=true");
}

#[test]
fn reuse_takes_the_newest_check_run() {
    let mut answers = good();
    answers.checks = Some(checks(&[
        check(12, 15368, "completed", "\"failure\""),
        passed(77),
    ]));
    assert_eq!(reuse(&answers), "skip=true");
    // a later run of the same head that did not pass wins over an earlier success
    for (status, conclusion) in [
        ("completed", "\"failure\""),
        ("completed", "\"cancelled\""),
        ("completed", "\"skipped\""),
        ("in_progress", "null"),
        ("queued", "null"),
    ] {
        runs(|a| {
            a.checks = Some(checks(&[passed(77), check(90, 15368, status, conclusion)]));
        });
    }
}

#[test]
fn reuse_runs_for_another_event_or_ref() {
    for (event, reference) in [
        ("pull_request", "refs/pull/1/merge"),
        ("workflow_dispatch", "refs/heads/main"),
        ("push", "refs/heads/other"),
        ("push", "refs/tags/v1.0.0"),
    ] {
        assert_eq!(
            reuse_with(&good(), event, reference, SHA, BEFORE).0,
            "skip=false",
            "{event} {reference}"
        );
    }
}

#[test]
fn reuse_runs_for_a_commit_id_that_is_not_one() {
    let zero = "0000000000000000000000000000000000000000";
    for (sha, before) in [
        ("", BEFORE),
        ("main", BEFORE),
        (SHA, ""),
        (SHA, zero),
        (SHA, "x y"),
    ] {
        let (skip, printed) = reuse_with(&good(), "push", "refs/heads/main", sha, before);
        assert_eq!(skip, "skip=false", "{sha:?} {before:?}");
        assert!(
            printed.contains("no commit ids"),
            "{sha:?} {before:?}: {printed}"
        );
    }
    // the head of the pull request goes into a request too
    let mut answers = good();
    answers.pulls = Some(format!("[{}]", good_pull().replace(HEAD, "main")));
    let (skip, printed) = reuse_with(&answers, "push", "refs/heads/main", SHA, BEFORE);
    assert_eq!(skip, "skip=false");
    assert!(printed.contains("no head commit"), "{printed}");
}

#[test]
fn reuse_runs_when_a_request_fails_or_answers_nonsense() {
    for bad in [
        None,
        Some(""),
        Some("not json"),
        Some("{}"),
        Some("[]"),
        Some("null"),
    ] {
        let bad = bad.map(str::to_string);
        runs(|a| a.pulls = bad.clone());
        runs(|a| a.commit = bad.clone());
        runs(|a| a.compare = bad.clone());
        runs(|a| a.checks = bad.clone());
        runs(|a| a.annotations = bad.clone());
    }
}

#[test]
fn reuse_runs_for_a_commit_without_its_pull_request() {
    let merged = "\"2026-01-01T00:00:00Z\"";
    for other in [
        // a direct push: an open pull request that happens to contain the commit
        pull(HEAD, "null", "main", REPO, &own_repo()),
        pull(SHA, "null", "main", REPO, &own_repo()),
        pull(HEAD, merged, "main", REPO, &own_repo()),
        pull(SHA, merged, "release", REPO, &own_repo()),
        pull(SHA, merged, "main", "other/repo", &own_repo()),
    ] {
        runs(|a| a.pulls = Some(format!("[{other}]")));
    }
    runs(|a| a.pulls = Some(format!("[{},{}]", good_pull(), good_pull())));
}

#[test]
fn reuse_runs_for_a_pull_request_of_a_fork() {
    for head_repo in [r#"{"full_name":"fork/repo"}"#, "null"] {
        let fork = pull(SHA, "\"2026-01-01T00:00:00Z\"", "main", REPO, head_repo);
        runs(|a| a.pulls = Some(format!("[{fork}]")));
    }
}

#[test]
fn reuse_runs_without_a_passed_check() {
    runs(|a| a.checks = Some(checks(&[])));
    runs(|a| a.checks = Some(checks(&[check(77, 1, "completed", "\"success\"")])));
    // More check runs than one page: the newest may be missing. jq sorts null and a
    // missing value below every number.
    for total in [
        "\"total_count\":101,",
        "\"total_count\":null,",
        "\"total_count\":\"1\",",
        "",
    ] {
        runs(|a| a.checks = Some(checks(&[passed(77)]).replace("\"total_count\":1,", total)));
    }
}

#[test]
fn reuse_runs_unless_the_tested_tree_is_the_tree_on_main() {
    for annotations in [
        "[]".to_string(),
        format!("[{}]", notice("", TREE)),
        format!("[{}]", notice("tested-tree", OTHER_TREE)),
        format!("[{}]", notice("tested-tree", "")),
        format!(
            "[{},{}]",
            notice("tested-tree", TREE),
            notice("tested-tree", OTHER_TREE)
        ),
    ] {
        runs(|a| a.annotations = Some(annotations));
    }
    runs(|a| a.commit = Some(r#"{"tree":{"sha":null}}"#.to_string()));
}

#[test]
fn reuse_runs_when_the_push_changes_a_cache_key() {
    for file in [
        "Cargo.lock",
        "Cargo.toml",
        "rust-toolchain.toml",
        ".github/workflows/ci.yml",
    ] {
        runs(|a| a.compare = Some(compare(&["src/main.rs", file])));
    }
    // a file that was renamed away
    runs(|a| {
        a.compare = Some(r#"{"files":[{"filename":"x","previous_filename":"Cargo.lock"}]}"#.into());
    });
    // the list of the API stops at 300 files
    let many: Vec<String> = (0..300).map(|i| format!("docs/{i}.md")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    runs(|a| a.compare = Some(compare(&many)));
}

// ---------------------------------------------------------------- ci.yml

/// The lines of one job of the workflow.
fn job(workflow: &str, name: &str) -> String {
    let head = format!("\n  {name}:\n");
    let start = workflow
        .find(&head)
        .unwrap_or_else(|| panic!("no job {name}"))
        + head.len();
    workflow[start..]
        .lines()
        .take_while(|l| l.is_empty() || l.starts_with("    "))
        .collect::<Vec<_>>()
        .join("\n")
}

fn workflow() -> String {
    std::fs::read_to_string(Path::new(&root()).join(".github/workflows/ci.yml")).unwrap()
}

#[test]
fn workflow_starts_on_ready_and_by_hand() {
    let text = workflow();
    // without converted_to_draft, a green gate and a running macOS job stay on a draft
    assert!(text
        .contains("types: [opened, synchronize, reopened, ready_for_review, converted_to_draft]"));
    assert!(text.contains("\n  workflow_dispatch:\n"));
    // only the runs of a pull request cancel each other
    assert!(text.contains(
        "group: ci-${{ github.event_name == 'pull_request' && github.ref || github.run_id }}"
    ));
    assert!(text.contains("cancel-in-progress: ${{ github.event_name == 'pull_request' }}"));
}

#[test]
fn workflow_skips_macos_for_a_draft_and_for_tested_content() {
    let macos = job(&workflow(), "test-macos");
    for part in [
        // reuse.sh asks for the check run of this name
        "    name: \"test: macOS\"\n",
        "needs: [lint, plan]",
        "!cancelled()",
        "needs.lint.result == 'success'",
        "github.event.pull_request.draft != true",
        "needs.plan.outputs.skip != 'true'",
    ] {
        assert!(macos.contains(part), "test-macos lacks {part}");
    }
    // The record of the tested tree comes before anything of the pull request runs.
    // HEAD is the merge of the head into the base: the content that is tested.
    let record = macos
        .find(r#"run: echo "::notice title=tested-tree::$(git rev-parse 'HEAD^{tree}')""#)
        .expect("no record");
    assert!(record < macos.find("cargo ").expect("no cargo step"));
}

#[test]
fn workflow_gate_uses_the_script_and_keeps_its_name() {
    let text = workflow();
    let gate = job(&text, "gate");
    for part in [
        "name: ${{ github.event_name == 'workflow_dispatch' && 'gate (manual)' || 'gate' }}",
        "if: always()",
        "needs: [lint, plan, test-macos, test-linux-build]",
        "RESULTS: ${{ toJSON(needs) }}",
        "EVENT_NAME: ${{ github.event_name }}",
        "REF: ${{ github.ref }}",
        "DRAFT: ${{ github.event.pull_request.draft }}",
        "scripts/ci/gate.sh",
    ] {
        assert!(gate.contains(part), "gate lacks {part}");
    }
}

#[test]
fn workflow_grants_the_read_access_to_the_plan_job_only() {
    let text = workflow();
    let plan = job(&text, "plan");
    for part in [
        "if: github.event_name == 'push'",
        "contents: read",
        "pull-requests: read",
        "checks: read",
        "scripts/ci/reuse.sh",
        "id: reuse\n",
        "skip: ${{ steps.reuse.outputs.skip }}",
        "GH_TOKEN: ${{ github.token }}",
        "EVENT_NAME: ${{ github.event_name }}",
        "REF: ${{ github.ref }}",
        "REPO: ${{ github.repository }}",
        "SHA: ${{ github.sha }}",
        "BEFORE: ${{ github.event.before }}",
    ] {
        assert!(plan.contains(part), "plan lacks {part}");
    }
    assert!(!text.contains(": write"));
    assert_eq!(text.matches("pull-requests:").count(), 1);
    assert_eq!(text.matches("checks: read").count(), 1);
}

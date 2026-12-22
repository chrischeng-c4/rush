//! Issue 001: Anonymized command-form classifier and `rush --agent-coverage`.
//!
//! Verifies:
//! 1. Zero child spawns (succeeds with empty `PATH=""` and `RUSH_TOOL_STRICT=1`).
//! 2. Route matches `RUSH_AGENT_TRACE` for rush, sh, zsh, and blocked invocations.
//! 3. Zero literal/secret leakage (`ghp_SECRET123`, paths, tokens never appear in output).
//! 4. Anonymized forms for shell tools, pipelines (with fusible indicator), and `git`/`gh`/`gcloud`.

mod common;
use common::{run_in, Fixture, RUSH};
use std::path::PathBuf;

struct CovEnv {
    fx: Fixture,
    snapshot: PathBuf,
}

impl CovEnv {
    fn new(name: &str) -> CovEnv {
        let fx = Fixture::new(name);
        let dir = fx.dir.join("shell-snapshots");
        std::fs::create_dir_all(&dir).unwrap();
        let snapshot = dir.join("snapshot-zsh-1-cov.sh");
        std::fs::write(
            &snapshot,
            "# Snapshot file\nunalias -a 2>/dev/null || true\nexport PATH='/usr/bin:/bin'\n",
        )
        .unwrap();
        CovEnv { fx, snapshot }
    }

    fn inv(&self, cmd: &str) -> String {
        format!(
            "source {} 2>/dev/null || true && \\builtin setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL \
             NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES NO_EQUALS 2>/dev/null || true && \
             {{ \\builtin unalias -- 'which'; \\builtin unset -f -- 'which'; }} >/dev/null 2>&1 || true && \
             {{ \\builtin unalias -- 'unsetenv'; \\builtin unset -f -- 'unsetenv'; }} >/dev/null 2>&1 || true && \
             eval '{}' < /dev/null && pwd -P >| {}",
            self.snapshot.display(),
            cmd.replace('\'', "'\"'\"'"),
            self.fx.dir.join("cwd-out").display()
        )
    }

    fn coverage(&self, inv: &str) -> common::Out {
        // Empty PATH + RUSH_TOOL_STRICT=1 proves zero external child spawns!
        run_in(
            &self.fx.dir,
            RUSH,
            &["--agent-coverage", inv],
            None,
            &[("PATH", ""), ("RUSH_TOOL_STRICT", "1")],
        )
    }
}

#[test]
fn agent_coverage_spawns_zero_children_and_matches_routes() {
    let e = CovEnv::new("001-routes");

    // 1. Normal rush-eligible command
    let o = e.coverage(&e.inv("grep -n foo f.txt | head -n 5"));
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
    assert!(o.stdout.contains("route=rush\n"), "stdout={:?}", o.stdout);
    assert!(o.stdout.contains("fusible=true\n"), "stdout={:?}", o.stdout);

    // 2. Non-bash invocation -> sh
    let o = e.coverage("echo hello from hook");
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
    assert!(o.stdout.contains("route=sh\n"), "stdout={:?}", o.stdout);

    // 3. Guard-blocked command -> blocked
    let o = e.coverage(&e.inv("sudo rm -rf /"));
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
    assert!(
        o.stdout.contains("route=blocked\n"),
        "stdout={:?}",
        o.stdout
    );

    // 4. Zsh-specific syntax -> zsh (process substitution stays zsh fallback per 003a)
    let o = e.coverage(&e.inv("cat <(echo hi)"));
    assert_eq!(o.code, 0, "stderr={:?}", o.stderr);
    assert!(o.stdout.contains("route=zsh\n"), "stdout={:?}", o.stdout);
}

#[test]
fn agent_coverage_never_leaks_secrets_tokens_or_paths() {
    let e = CovEnv::new("001-no-leak");
    let secret_cmds = [
        "gh api -X POST /repos/acme/private-repo -H 'Authorization: Bearer ghp_SECRET123'",
        "gh pr view 42 --repo acme/private-repo",
        "git commit -m 'leak ghp_SECRET123'",
        "grep -rn ghp_SECRET123 /Users/alice/secret_project/credentials.json | head -n 5",
        "gcloud compute instances list --project secret-proj-ghp_SECRET123",
        "gcloud projects list --filter='projectId=private-repo OR labels.credentials=alice' --format=json",
        "gcloud iam service-accounts list --filter=email=alice@acme.invalid --sort-by=displayName,email --format=json",
        r#"gws drive files list --params '{"q":"private-repo alice"}'"#,
        "gws gmail users messages get --SECRET=credentials",
        "gws sheets +read --spreadsheet secret_project --range credentials",
        "gsutil ls gs://secret_project/credentials",
        "kubectl --kubeconfig secret_project/credentials --token=SECRET -n alice get pods -o json",
        "kubectl logs alice -c credentials --tail=10 --prefix",
        "kubectl top pods --sort-by=cpu -l app=alice -n credentials",
        r#"kubectl get pods -o 'jsonpath={.items[?(@.metadata.name=="alice")].metadata.labels.credentials}'"#,
        "kubectl wait --for=condition=credentials pod/alice --timeout=0s",
        "kubectl api-resources --api-group=private-repo.acme --categories=credentials",
        "kubectl describe cm/credentials -n alice --show-events=false",
        "kubectl get cj --field-selector metadata.name=alice --chunk-size=42 -o name",
        "kustomize build /Users/alice/secret_project",
        "glab api -X POST projects/acme%2Fprivate-repo/issues -H 'PRIVATE-TOKEN: glpat-SECRET123'",
        "glab mr view 42 -R acme/private-repo",
    ];
    for cmd in secret_cmds {
        let o = e.coverage(&e.inv(cmd));
        assert_eq!(
            o.code, 0,
            "coverage failed for `{cmd}`: stderr={:?}",
            o.stderr
        );
        let combined = format!("{}\n{}", o.stdout, o.stderr);
        for forbidden in [
            "ghp_SECRET123",
            "glpat-SECRET123",
            "SECRET",
            "alice",
            "credentials",
            "secret_project",
            "private-repo",
            "acme",
        ] {
            assert!(
                !combined.contains(forbidden),
                "LEAKED {forbidden:?} in coverage output for `{cmd}`:\n{combined}"
            );
        }
    }
}

#[test]
fn dry_run_distinguishes_literal_and_mutable_pipeline_commands() {
    let e = CovEnv::new("021-dynamic");
    for (cmd, expected) in [
        (r#"q=jq; "$q" -r .name data/*.json | grep ^a"#, "rush"),
        (r#"q=jq; command "$q" . config.json"#, "rush"),
        (
            r#"q=jq; if [[ -f config.json ]]; then echo ok; fi; "$q" . config.json"#,
            "rush",
        ),
        (
            r#"q=jq; if true; then echo "${q:?missing}"; fi; "$q" . data/*.json"#,
            "rush",
        ),
        (
            r#"q=jq; if true; then echo "${q:=grep}"; fi; "$q" . data/*.json"#,
            "zsh",
        ),
        (
            r#"q=jq; key=q; if true; then unset "$key"; fi; "$q" . data/*.json"#,
            "zsh",
        ),
        (
            r#"q=jq; if true; then while false; do q=grep; done; fi; "$q" . data/*.json"#,
            "zsh",
        ),
        (r#"q=which; "$q" jq"#, "zsh"),
        ("$ZSH_NAME -c true", "zsh"),
        (
            "trap 'set -o pipefail' EXIT; jq -r .name data/*.json",
            "rush",
        ),
        ("echo ${a:=$(xargs -0 rm)}", "blocked"),
        ("echo ${a:?$(xargs -0 unlink)}", "blocked"),
    ] {
        let out = e.coverage(&e.inv(cmd));
        assert_eq!(out.code, 0);
        assert!(
            out.stdout.starts_with(&format!("route={expected}\n")),
            "{cmd} {}",
            out.stdout
        );
        assert!(!out.stdout.contains("config.json"));
        assert!(!out.stdout.contains("data/"));
    }
    assert!(!e.fx.dir.join("cwd-out").exists());
}

#[test]
fn dry_run_separates_unknown_filters_and_nonfusible_stages_from_shell_fallback() {
    let e = CovEnv::new("021-stages");
    for cmd in [
        "jq -r .name \"$file\" | awk 'ENDX {print NR}'",
        "jq -r .name data/*.json | awk 'END {print NR} {print}'",
        "jq -r .name data/*.json | awk 'END {print(NR)}'",
        "jq -r .name data/*.json | awk '/a/{NF++} END{print NF}'",
        "jq -r .name data/*.json | awk '/a/{$1++} END{print $1}'",
        "jq -r .name data/*.json | awk '/a/{n++} END{print(n)}'",
        "jq -r .name data/*.json | awk '/a/{n++} END{print n} END{print NR}'",
        "jq -r .name data/*.json | awk 'NR==999999999999999999999999'",
        "find data -print0 | xargs -0 -n 1 jq -r .name",
        "jq --arg key name '.[$key]' config.json | grep needle",
    ] {
        let out = e.coverage(&e.inv(cmd));
        assert!(out.stdout.starts_with("route=rush\nreason=ok\n"), "{cmd}");
        assert!(
            out.stdout.contains("status=external"),
            "{cmd} {}",
            out.stdout
        );
        assert!(out.stdout.contains("fusible=false"));
    }
    for cmd in [
        "cat f.txt | xargs -n 1 echo | head -1",
        "cat f.txt | (grep needle; echo done)",
    ] {
        let out = e.coverage(&e.inv(cmd));
        assert!(out.stdout.starts_with("route=rush\n"));
        assert!(out.stdout.contains("fusible=false"));
    }
    assert!(!e.fx.dir.join("cwd-out").exists());
}

#[test]
fn agent_coverage_classifies_git_gh_gcloud_and_pipelines() {
    let e = CovEnv::new("001-forms");

    let o = e.coverage(&e.inv("gh api -X POST /repos/a/b"));
    assert_eq!(o.code, 0);
    assert!(
        o.stdout.contains("gh api -X"),
        "expected `gh api -X` form, got:\n{}",
        o.stdout
    );

    let o = e.coverage(&e.inv("git status --short"));
    assert_eq!(o.code, 0);
    assert!(
        o.stdout.contains("git status"),
        "expected `git status` form, got:\n{}",
        o.stdout
    );

    let o = e.coverage(&e.inv("gcloud auth list"));
    assert_eq!(o.code, 0);
    assert!(
        o.stdout.contains("gcloud auth list"),
        "expected `gcloud auth list` form, got:\n{}",
        o.stdout
    );
}

#[test]
fn agent_coverage_classifies_proven_and_fallback_statuses() {
    let e = CovEnv::new("001-statuses");

    let cases = [
        // git read/write proven -> in-process, non-proven -> external
        (
            "git status --short",
            "cmd=git\tform=git status --short\tstatus=in-process",
        ),
        (
            "git commit -m 'msg'",
            "cmd=git\tform=git commit -m\tstatus=external",
        ),
        // left to git for now (issue 194)
        (
            "git switch main",
            "cmd=git\tform=git switch\tstatus=external",
        ),
        (
            "git checkout -b new",
            "cmd=git\tform=git checkout -b\tstatus=external",
        ),
        (
            "git fetch origin",
            "cmd=git\tform=git fetch\tstatus=external",
        ),
        (
            "git worktree remove ../wt",
            "cmd=git\tform=git worktree remove\tstatus=external",
        ),
        (
            "git worktree add ../wt",
            "cmd=git\tform=git worktree add\tstatus=in-process",
        ),
        ("git add a.txt", "cmd=git\tform=git add\tstatus=in-process"),
        (
            "git push origin main",
            "cmd=git\tform=git push\tstatus=in-process",
        ),
        ("git commit", "cmd=git\tform=git commit\tstatus=external"),
        (
            "git rebase main",
            "cmd=git\tform=git rebase\tstatus=external",
        ),
        (
            "git log --show-signature",
            "cmd=git\tform=git log --show-signature\tstatus=external",
        ),
        // gh read/write proven -> daemon, non-proven -> external
        (
            "gh api -X POST /repos/a/b",
            "cmd=gh\tform=gh api -X\tstatus=daemon",
        ),
        (
            "gh pr view 42 --json title",
            "cmd=gh\tform=gh pr view --json\tstatus=daemon",
        ),
        (
            "gh pr merge 42 --squash",
            "cmd=gh\tform=gh pr merge --squash\tstatus=daemon",
        ),
        (
            "gh issue comment 42 --body hi",
            "cmd=gh\tform=gh issue comment --body\tstatus=daemon",
        ),
        (
            "gh issue close 42",
            "cmd=gh\tform=gh issue close\tstatus=daemon",
        ),
        (
            "gh repo delete a/b",
            "cmd=gh\tform=gh repo delete\tstatus=external",
        ),
        (
            "gh pr view 42 --web",
            "cmd=gh\tform=gh pr view --web\tstatus=external",
        ),
        // glab read/write proven -> daemon, non-proven -> external
        (
            "glab api projects/1/issues",
            "cmd=glab\tform=glab api\tstatus=daemon",
        ),
        (
            "glab api -X POST projects/1/issues",
            "cmd=glab\tform=glab api -X\tstatus=daemon",
        ),
        (
            "glab mr view 42 -F json",
            "cmd=glab\tform=glab mr view -F\tstatus=daemon",
        ),
        (
            "glab mr list -F json --state opened",
            "cmd=glab\tform=glab mr list -F --state\tstatus=daemon",
        ),
        (
            "glab mr create --title hi --description desc",
            "cmd=glab\tform=glab mr create --title --description\tstatus=daemon",
        ),
        (
            "glab mr create --title hi",
            "cmd=glab\tform=glab mr create --title\tstatus=external",
        ),
        (
            "glab mr merge 42 --squash",
            "cmd=glab\tform=glab mr merge --squash\tstatus=daemon",
        ),
        (
            "glab issue view 7 -F json",
            "cmd=glab\tform=glab issue view -F\tstatus=daemon",
        ),
        (
            "glab issue list --state closed",
            "cmd=glab\tform=glab issue list --state\tstatus=daemon",
        ),
        (
            "glab issue create --title bug --description details",
            "cmd=glab\tform=glab issue create --title --description\tstatus=daemon",
        ),
        (
            "glab issue close 7",
            "cmd=glab\tform=glab issue close\tstatus=daemon",
        ),
        (
            "glab issue note 7 -m 'looks good'",
            "cmd=glab\tform=glab issue note -m\tstatus=daemon",
        ),
        (
            "glab issue note 7",
            "cmd=glab\tform=glab issue note\tstatus=external",
        ),
        (
            "glab repo delete a/b",
            "cmd=glab\tform=glab repo delete\tstatus=external",
        ),
        (
            "glab mr view 42 --web",
            "cmd=glab\tform=glab mr view --web\tstatus=external",
        ),
        // gcloud proven -> in-process / daemon, others -> external
        (
            "gcloud config get-value project",
            "cmd=gcloud\tform=gcloud config get-value\tstatus=in-process",
        ),
        (
            "gcloud config list",
            "cmd=gcloud\tform=gcloud config list\tstatus=in-process",
        ),
        (
            "gcloud container clusters list",
            "cmd=gcloud\tform=gcloud container clusters list\tstatus=external",
        ),
        (
            "gcloud auth print-access-token",
            "cmd=gcloud\tform=gcloud auth print-access-token\tstatus=daemon",
        ),
        (
            "gcloud config get project",
            "form=gcloud config get\tstatus=in-process",
        ),
        (
            "gcloud container clusters list --format=json",
            "form=gcloud container clusters list --format\tstatus=daemon",
        ),
        (
            "gcloud storage buckets describe gs://bucket --format=json",
            "status=external",
        ),
        (
            "gcloud projects list",
            "form=gcloud projects list\tstatus=daemon",
        ),
        (
            "gcloud run services list",
            "form=gcloud run services list\tstatus=daemon",
        ),
        (
            "gcloud compute instances list",
            "form=gcloud compute instances list\tstatus=daemon",
        ),
        (
            "gcloud projects list --format=json",
            "form=gcloud projects list --format\tstatus=daemon",
        ),
        (
            "gsutil ls gs://example-bucket/",
            "form=gsutil ls\tstatus=daemon",
        ),
        (
            "gsutil rm gs://example-bucket/key",
            "form=gsutil rm\tstatus=external",
        ),
        (
            "kubectl -n demo get pods -o json",
            "form=kubectl -n get pods -o\tstatus=daemon",
        ),
        (
            "kubectl logs example -c web --since 5m --prefix",
            "form=kubectl logs -c --since --prefix\tstatus=daemon",
        ),
        ("kubectl logs -f example", "status=external"),
        (
            "kubectl api-resources --namespaced=false --api-group=apps -o wide",
            "form=kubectl api-resources --namespaced --api-group -o\tstatus=daemon",
        ),
        (
            "kubectl top pods --containers -A --sort-by=cpu",
            "form=kubectl top pods --containers -A --sort-by\tstatus=daemon",
        ),
        (
            "kubectl wait --for=condition=Ready pod/demo --timeout=0s",
            "form=kubectl wait --for --timeout\tstatus=daemon",
        ),
        (
            "kubectl describe cm/demo --show-events=false",
            "form=kubectl describe --show-events\tstatus=daemon",
        ),
        (
            "kubectl cluster-info",
            "form=kubectl cluster-info\tstatus=daemon",
        ),
        (
            "kubectl wait --for=condition=Ready pod/demo --timeout=30s",
            "status=external",
        ),
        ("kubectl describe secret/demo", "status=external"),
        (
            "kubectl get cronjobs.batch --chunk-size=10 -o json",
            "form=kubectl get cronjobs.batch --chunk-size -o\tstatus=daemon",
        ),
        (
            "kubectl config current-context",
            "form=kubectl config current-context\tstatus=in-process",
        ),
        (
            "kubectl kustomize overlay",
            "form=kubectl kustomize\tstatus=in-process",
        ),
        (
            "kustomize build overlay",
            "form=kustomize build\tstatus=in-process",
        ),
        (
            "gws drive files list --params '{}'",
            "form=gws drive files list --params\tstatus=daemon",
        ),
        // jq proven -> in-process, unsupported -> external
        (
            "jq -rc '.items[] | .name'",
            "cmd=jq\tform=jq -rc\tstatus=in-process",
        ),
        ("jq '.endpoint'", "cmd=jq\tform=jq\tstatus=in-process"),
        (
            "jq --stream '.[]'",
            "cmd=jq\tform=jq --stream\tstatus=external",
        ),
        (
            "jq 'reduce .[] as $x (0; . + $x)'",
            "cmd=jq\tform=jq\tstatus=external",
        ),
    ];

    for (cmd, expected) in cases {
        let o = e.coverage(&e.inv(cmd));
        assert_eq!(o.code, 0, "cmd={cmd} stderr={:?}", o.stderr);
        assert!(
            o.stdout.contains(expected),
            "for `{cmd}`, expected {expected:?}, got:\n{}",
            o.stdout
        );
    }
}

#[test]
fn coverage_counts_only_internal_edges_and_never_discloses_the_arguments() {
    let e = CovEnv::new("023-groups");
    for (cmd, whole, edges) in [
        ("cat secret.txt | grep secret | wc -l", true, 2),
        ("cat secret.txt | grep secret | /usr/bin/wc -l", false, 1),
        ("/bin/cat secret.txt | grep secret | sort", false, 1),
        (
            "cat secret.txt | grep secret | /bin/cat | sort | uniq",
            false,
            2,
        ),
        ("cat secret.txt | grep -m1 secret | sort | uniq", false, 1),
        ("cat secret.txt | grep secret | wc -m", false, 1),
        (
            "cat secret.txt | grep secret | sort -k 1 | uniq | wc -l",
            false,
            2,
        ),
        ("cat secret.txt | grep foo secret.txt | sort", false, 1),
        ("cat secret.txt | xargs echo | head -1", true, 2),
        (
            "find data -print0 | xargs -0 jq -r .name | grep secret | sort",
            true,
            3,
        ),
        ("jq --arg key secret . data | grep secret | sort", false, 1),
        ("printf '%s' secret | cat | grep s", true, 2),
        ("echo secret | (cat) | sort", false, 0),
        ("cat secret.txt | LC_ALL=C grep secret | wc -l", false, 0),
        ("cat secret.txt | grep secret > out | wc -l", false, 0),
        ("grep x foo | sort; echo secret | wc -c", true, 2),
    ] {
        let out = e.coverage(&e.inv(cmd));
        assert_eq!(out.code, 0, "{cmd}");
        assert!(
            out.stdout.contains(&format!("fusible={whole}\n")),
            "{cmd} {}",
            out.stdout
        );
        assert!(
            out.stdout.contains(&format!("fusible_edges={edges}\n")),
            "{cmd} {}",
            out.stdout
        );
        assert!(!out.stdout.contains("secret"), "{}", out.stdout);
    }
    assert!(!e.fx.dir.join("out").exists());
    assert!(!e.fx.dir.join("cwd-out").exists());
}

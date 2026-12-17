//! API errors must preserve the CLI's exit status and both streams, even
//! when a successful page preceded the error. No real CLI or login involved.
use super::*;

const AUTH: &str = concat!(
    "This command is authenticated with an access token from the ",
    "CLOUDSDK_AUTH_ACCESS_TOKEN environment variable"
);
const FORBIDDEN: &str = r#"{"error":{"code":403,"message":"Denied","status":"PERMISSION_DENIED"}}"#;
const ABSENT: &str = r#"{"error":{"code":404,"message":"Absent","status":"NOT_FOUND"}}"#;

fn cloud(target: &str) -> (u16, String) {
    let path = target.split('?').next().unwrap();
    if target.contains("pageToken=second") {
        return (403, FORBIDDEN.into());
    }
    let body = match path {
        "/v1/projects" => r#"{"projects":[{"name":"one"}],"nextPageToken":"second"}"#,
        "/compute/v1/projects/empty/zones/west/instances" => r#"{"items":[]}"#,
        "/v1/projects/empty/serviceAccounts" => r#"{"accounts":[]}"#,
        "/v1/projects/demo-proj/serviceAccounts" => r#"{"accounts":[{"email":"one@test.invalid"}],"nextPageToken":"second"}"#,
        "/v1/projects/demo-proj/locations/-/clusters" => r#"{"clusters":[{"name":"orig","zone":"north"},{"name":"orig","zone":"east"}]}"#,
        "/v1/projects/demo-proj/locations/west/clusters/orig"
        | "/v1/projects/demo-proj/locations/west/clusters/other"
        | "/apis/serving.knative.dev/v1/namespaces/demo-proj/services/other" => return (404, ABSENT.into()),
        "/compute/v1/projects/demo-proj/aggregated/instances" => r#"{"items":{"zones/west":{"instances":[{"name":"vm","selfLink":"id"}]}},"nextPageToken":"second"}"#,
        "/compute/v1/projects/empty/aggregated/instances" => r#"{"items":{}}"#,
        "/v1/projects/expired" => return (401, r#"{"error":{"code":401,"message":"Expired.","status":"UNAUTHENTICATED"}}"#.into()),
        "/v1/projects/detail" => return (403, r#"{"error":{"code":403,"message":"Denied","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","domain":"test","metadata":{"resource":"synthetic"},"reason":"NO_ACCESS"}]}}"#.into()),
        "/v1/projects/demo-proj/locations/east/repositories" => return (403, r#"{"error": {"code": 403, "message": "nested \u006fpaque-token", "errors": [{"domain": "global", "message": "opaque-token", "reason": "forbidden"}], "details": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "metadata": {"opaque-token": "ya29.evicted"}}]}}"#.into()),
        "/v1/projects/demo-proj/locations/west/repositories" => return (403, "{\n  \"error\": {\n    \"code\": 403,\n    \"message\": \"Denied\"\n  }\n}\n".into()),
        "/v1/projects/demo-proj/locations/unknown/repositories" => return (403, r#"{"error":{"code":403,"message":"Denied","headers":{"x-test":"private"}}}"#.into()),
        _ => return (403, FORBIDDEN.into()),
    };
    (200, body.into())
}

#[test]
fn cloud_service_failures_and_previous_pages_are_formatted_independently() {
    let Some(m) = Mock::with_replies("022-error-rows", cloud) else {
        return;
    };
    let projects = format!("ERROR: (gcloud.projects.list) PERMISSION_DENIED: Denied. {AUTH}\n");
    for (args, output) in [
        ("--format='value(name)'", "one\n"),
        ("--format='csv(name)'", "name\none\n"),
        ("--format=json", "[\n  {\n    \"name\": \"one\"\n  }\n]\n"),
        ("--sort-by=name --format=json", ""),
    ] {
        assert_eq!(
            m.run(&format!("gcloud projects list {args}")),
            (1, output.into(), projects.clone())
        );
    }
    let project = format!(
        "[None] does not have permission to access projects instance [demo-proj] (or it may not exist): Denied. {AUTH}\n"
    );
    assert_eq!(
        m.run("gcloud iam service-accounts list --format='value(email)'"),
        (
            1,
            "one@test.invalid\n".into(),
            format!("ERROR: (gcloud.iam.service-accounts.list) {project}")
        )
    );
    assert_eq!(
        m.run("gcloud compute instances list --format='value(name)'"),
        (
            0,
            "vm\n".into(),
            "WARNING: Some requests did not succeed.\n - Denied\n\n".into()
        )
    );
    assert_eq!(
        m.run("gcloud compute instances list --zones=west --format=json"),
        (
            0,
            "[]\n".into(),
            concat!(
                "WARNING: Some requests did not succeed.\n - Denied\n\n",
                "WARNING: The following filter keys were not present in any resource : zone\n"
            )
            .into()
        )
    );
    assert_eq!(
        m.run("gcloud compute instances list --project=empty --filter='status=RUNNING AND name=vm' --format=json"),
        (0,"[]\n".into(),"WARNING: The following filter keys were not present in any resource : name, status\n".into())
    );
    assert_eq!(
        m.run("gcloud compute instances list --project=empty --zones=west --format=json"),
        (
            0,
            "[]\n".into(),
            "WARNING: The following filter keys were not present in any resource : zone\n".into()
        )
    );
    assert_eq!(
        m.success("gcloud iam service-accounts list --project=empty --format='csv(email)'"),
        ""
    );
    let before = m.log.lock().unwrap().len();
    assert_eq!(
        m.run("gcloud projects describe expired --format=json"),
        (
            1,
            String::new(),
            format!("ERROR: (gcloud.projects.describe) UNAUTHENTICATED: Expired. {AUTH}.\n")
        )
    );
    assert_eq!(m.log.lock().unwrap().len(), before + 1);
    let (_, _, err) = m.run("gcloud projects describe detail --format=json");
    assert!(err.ends_with("- '@type': type.googleapis.com/google.rpc.ErrorInfo\n  domain: test\n  metadata:\n    resource: synthetic\n  reason: NO_ACCESS\n"), "{err}");
    let events = m.log.lock().unwrap();
    assert!(events
        .iter()
        .all(|line| line.contains("Authorization: Bearer ya29.fake_cloud")));
    assert_eq!(
        events
            .iter()
            .filter(|line| line.contains("pageToken=second"))
            .count(),
        6
    );
}

#[test]
fn clusters_and_services_report_the_right_resource_and_location() {
    let Some(m) = Mock::with_replies("022-error-hints", cloud) else {
        return;
    };
    for (name, hint) in [
        (
            "orig",
            "Could not find [orig] in [west].\nDid you mean [orig] in [north]?\n",
        ),
        ("other", "No cluster named 'other' in demo-proj.\n"),
    ] {
        let cmd = format!("gcloud container clusters describe {name} --zone=west --format=json");
        let text = format!("ERROR: (gcloud.container.clusters.describe) ResponseError: code=404, message=Absent. {AUTH}\n{hint}");
        assert_eq!(m.run(&cmd), (1, String::new(), text));
    }
    assert_eq!(m.log.lock().unwrap().len(), 4);
    for (cmd, expected) in [
        ("run services describe other --region=west", "(gcloud.run.services.describe) Cannot find service [other]\n"),
        ("sql instances describe orig", "(gcloud.sql.instances.describe) There was no instance found at projects/demo-proj/instances/orig or you are not authorized to access it.\n"),
        ("functions describe orig --region=west", "(gcloud.functions.describe) ResponseError: status=[403], code=[], message=[Denied]\n"),
        ("compute instances describe vm --zone=west", "(gcloud.compute.instances.describe) Could not fetch resource:\n - Denied\n\n"),
    ] {
        assert_eq!(m.run(&format!("gcloud {cmd} --format=json")), (1, String::new(), format!("ERROR: {expected}")));
    }
    for cmd in [
        "functions list --v2",
        "secrets versions list orig",
        "scheduler jobs list --location=west",
        "dns managed-zones list",
        "logging read severity=INFO",
    ] {
        let (code, out, err) = m.run(&format!("gcloud {cmd} --format=json"));
        assert_eq!(code, 1, "{cmd}: {err}");
        assert_eq!(out, "[]\n", "{cmd}");
        assert!(err.ends_with(&format!("Denied. {AUTH}\n")), "{cmd}: {err}");
    }
}

#[test]
fn repository_errors_preserve_layout_but_never_reflect_the_token_or_unknown_fields() {
    let Some(m) = Mock::with_replies("022-error-repo", cloud) else {
        return;
    };
    for loc in ["east", "west", "unknown", "south"] {
        let cmd = format!("CLOUDSDK_AUTH_ACCESS_TOKEN=opaque-token gcloud artifacts repositories list --location={loc} --format=json");
        let (code, out, err) = m.run(&cmd);
        assert_eq!(code, 1);
        assert!(out.is_empty());
        assert!(
            !err.contains("opaque-token") && !err.contains("ya29.") && !err.contains("private")
        );
        let heading = format!("Listing items under project demo-proj, location {loc}.\n\nERROR: (gcloud.artifacts.repositories.list) ");
        let text = err.strip_prefix(&heading).unwrap();
        match loc {
            "east" => {
                assert!(
                    text.starts_with(r#"{"error": {"code": 403, "message": "nested [REDACTED]""#)
                );
                assert!(text.contains(r#""metadata": {"[REDACTED]": "[REDACTED]"}"#));
            }
            "west" => assert_eq!(
                text,
                "{\n  \"error\": {\n    \"code\": 403,\n    \"message\": \"Denied\"\n  }\n}\n\n"
            ),
            "unknown" => assert_eq!(text, format!("HTTPError 403: Denied. {AUTH}\n")),
            _ => assert_eq!(text, format!("{FORBIDDEN}\n")),
        }
    }
    let status = m.daemon.as_ref().unwrap().rpc(r#"{"op":"status"}"#);
    assert!(
        !status.contains("opaque-token")
            && !status.contains("ya29.")
            && !status.contains("private")
    );
}

fn kube(target: &str) -> (u16, String) {
    let path = target.split('?').next().unwrap();
    match path {
        "/api/v1" | "/apis/apps/v1" => answer(target),
        "/apis" => (200, r#"{"groups":[]}"#.into()),
        "/api/v1/namespaces/team/pods" if target.contains("continue=second") => {
            (403, r#"{"reason":"Forbidden","message":"Denied"}"#.into())
        }
        "/api/v1/namespaces/team/pods" => (
            200,
            r#"{"items":[{"metadata":{"name":"one","namespace":"team"}}],"metadata":{"continue":"second"}}"#.into()
        ),
        "/api/v1/namespaces/expired/pods" => (401, r#"{"reason":"Unauthorized","message":"Expired"}"#.into()),
        "/api/v1/namespaces/empty/configmaps" => (200, r#"{"items":[]}"#.into()),
        "/api/v1/namespaces/gone" => (404, r#"{"reason":"NotFound","message":"Namespace absent"}"#.into()),
        "/api/v1/namespaces/team" | "/api/v1/namespaces/empty" => (403, r#"{"reason":"Forbidden","message":"No access"}"#.into()),
        _ => (404, r#"{"reason":"NotFound","message":"Absent"}"#.into()),
    }
}

#[test]
fn kubectl_lists_preserve_printers_and_separate_namespace_errors() {
    let Some(m) = Mock::with_replies("022-error-kube", kube) else {
        return;
    };
    let (code, out, err) = m.run("kubectl get pods -n expired -o json");
    assert_eq!(code, 1);
    assert_eq!(out, "{\n    \"apiVersion\": \"v1\",\n    \"items\": [],\n    \"kind\": \"List\",\n    \"metadata\": {\n        \"resourceVersion\": \"\"\n    }\n}\n");
    assert_eq!(
        err,
        "error: You must be logged in to the server (Expired)\n"
    );
    assert_eq!(
        m.run("kubectl get pods -o name"),
        (
            1,
            "pod/one\n".into(),
            "Error from server (Forbidden): Denied\n".into()
        )
    );
    let (code, out, err) = m.run("kubectl get pods -o 'jsonpath={.items[*].metadata.name}'");
    assert_eq!(code, 1);
    assert_eq!(out, "one");
    assert_eq!(err, "Error from server (Forbidden): Denied\n");
    for (cmd, diagnostic) in [
        ("get pods -n dev -o name -l app=api --field-selector=metadata.name=test",
         "Error from server (NotFound): Unable to find \"/v1, Resource=pods\" that match label selector \"app=api\", field selector \"metadata.name=test\": Absent\n"),
        ("get deployments -n dev -o name",
         "Error from server (NotFound): Unable to list \"apps/v1, Resource=deployments\": Absent\n"),
        ("get pod orig -n gone -o name", "Error from server (NotFound): Namespace absent\n"),
        ("get pod orig -n team -o name", "Error from server (NotFound): Absent\n"),
        ("describe configmap orig -n empty","Error from server (NotFound): Absent\n"),
        ("describe configmap orig -n team","Error from server (NotFound): Unable to list \"/v1, Resource=configmaps\": Absent\n"),
        ("logs orig -n gone", "error: error from server (NotFound): Namespace absent in namespace \"gone\"\n"),
        ("logs orig -n default", "error: error from server (NotFound): Absent in namespace \"default\"\n"),
        ("top pods", "error: Metrics API not available\n"),
    ] {
        assert_eq!(m.run(&format!("kubectl {cmd}")), (1, String::new(), diagnostic.into()), "{cmd}");
    }
    let (code, out, err) = m.run("kubectl cluster-info");
    assert_eq!(code, 1);
    assert_eq!(
        out,
        "\nTo further debug and diagnose cluster problems, use 'kubectl cluster-info dump'.\n"
    );
    assert_eq!(err, "Error from server (NotFound): Unable to find \"/v1, Resource=services\" that match label selector \"kubernetes.io/cluster-service=true\", field selector \"\": Absent\n");
    let calls = m.log.lock().unwrap();
    assert!(!calls
        .iter()
        .any(|s| s.starts_with("GET /api/v1/namespaces/default ")));
    assert_eq!(
        calls
            .iter()
            .filter(|s| s.starts_with("GET /api/v1/namespaces/gone "))
            .count(),
        2
    );
}

#[test]
fn storage_reports_an_absent_bucket_separately_from_an_absent_object() {
    let Some(m) = Mock::with_replies("022-error-storage", |target| {
        if target.starts_with("/storage/v1/b/exists/o?") {
            return (200, r#"{"items":[]}"#.into());
        }
        if target.starts_with("/storage/v1/b/locked/") {
            return (403, FORBIDDEN.into());
        }
        (404, ABSENT.into())
    }) else {
        return;
    };
    for (cmd, err) in [
        ("gsutil ls gs://locked/", "AccessDeniedException: 403 Denied\n"),
        ("gsutil stat gs://locked/x", "You aren't authorized to read gs://locked/x - skipping\nNo URLs matched: gs://locked/x\n"),
        ("gsutil cat gs://locked/x", "AccessDeniedException: 403 Denied\n"),
        ("gsutil ls gs://gone/","BucketNotFoundException: 404 gs://gone bucket does not exist.\n"),
        ("gsutil cat gs://gone/x","BucketNotFoundException: 404 gs://gone bucket does not exist.\n"),
        ("gsutil cat gs://exists/x","CommandException: No URLs matched: gs://exists/x\n"),
        ("gsutil stat gs://exists/x","No URLs matched: gs://exists/x\n"),
        ("gcloud storage ls gs://gone/", "ERROR: (gcloud.storage.ls) gs://gone not found: 404.\n"),
        ("gcloud storage objects describe gs://exists/x --format=json","ERROR: (gcloud.storage.objects.describe) gs://exists/x not found: 404.\n"),
    ] {
        assert_eq!(m.run(cmd), (1, String::new(),err.into()),"{cmd}");
    }
    let (rc, out, err) = m.run("gcloud storage ls gs://locked/");
    assert_eq!(rc, 1);
    assert!(out.is_empty());
    assert_eq!(err,format!("ERROR: (gcloud.storage.ls) [None] does not have permission to access b instance [locked] (or it may not exist): Denied. {AUTH}\n"));
    let log = m.log.lock().unwrap();
    assert_eq!(log.iter().filter(|s| s.contains("prefix=x&")).count(), 3);
    assert!(log.iter().all(|s| !s.contains("alt=media")));
}

#[test]
fn storage_partial_pages_retain_only_printed_rows_without_the_final_totals() {
    let Some(m) = Mock::with_replies("022-error-pages", |target| {
        if target.contains("pageToken=second") {
            return (403, FORBIDDEN.into());
        }
        let first = if target.starts_with("/storage/v1/b?") {
            r#"{"name":"example-bucket","id":"example-bucket","storageClass":"STANDARD","metageneration":"3"}"#
        } else {
            OBJECT
        };
        (
            200,
            format!(r#"{{"items":[{first}],"nextPageToken":"second"}}"#),
        )
    }) else {
        return;
    };
    for (cmd,expected) in [
        ("gsutil ls", "gs://example-bucket/\n"),
        ("gcloud storage ls", "gs://example-bucket/\n"),
        ("gsutil ls gs://example-bucket/", "gs://example-bucket/example.txt\n"),
        ("gsutil du gs://example-bucket/", "7            gs://example-bucket/example.txt\n"),
        ("gsutil ls -l gs://example-bucket/", "         7  2026-01-02T03:04:05Z  gs://example-bucket/example.txt\n"),
        ("gcloud storage ls -l gs://example-bucket/", "         7  2026-01-02T03:04:05Z  gs://example-bucket/example.txt\n"),
        ("gcloud storage buckets list --format=json", "[\n  {\n    \"default_storage_class\": \"STANDARD\",\n    \"metageneration\": 3,\n    \"name\": \"example-bucket\",\n    \"storage_url\": \"gs://example-bucket/\"\n  }\n]\n"),
        ("gcloud storage buckets list --raw --format=json", "[\n  {\n    \"id\": \"example-bucket\",\n    \"metageneration\": \"3\",\n    \"name\": \"example-bucket\",\n    \"storageClass\": \"STANDARD\"\n  }\n]\n"),
    ] {
        let (code,out,err) = m.run(cmd);
        assert_eq!(code,1,"{cmd} {err}");
        assert_eq!(out,expected,"{cmd}");
        if cmd.starts_with("gsutil") {
            assert_eq!(err,"AccessDeniedException: 403 Denied\n");
        } else {
            assert!(err.ends_with(&format!("Denied. {AUTH}\n")), "{cmd} {err}");
        }
    }
    let log = m.log.lock().unwrap();
    assert_eq!(log.len(), 16);
    assert!(log
        .as_chunks::<2>()
        .0
        .iter()
        .all(|q| !q[0].contains("pageToken=") && q[1].contains("pageToken=second")));
}

#[test]
fn kubectl_table_rows_and_columns_survive_an_http_failure_only() {
    let Some(m) = Mock::with_replies("022-error-table", |target| {
        if target.contains("continue=second") {
            return (403, r#"{"reason":"Forbidden","message":"Denied"}"#.into());
        }
        if target.contains("continue=broken") {
            return (200, "incomplete".into());
        }
        if !target.contains("/namespaces/partial/") {
            return answer(target);
        }
        if target.contains("labelSelector=none") {
            return (404, r#"{"reason":"NotFound","message":"Absent"}"#.into());
        }
        let page = r#"{"kind":"Table","apiVersion":"meta.k8s.io/v1","metadata":{"continue":"second"},"columnDefinitions":[{"name":"Name"},{"name":"Node","priority":1}],"rows":[{"cells":["one","east"]}]}"#;
        (
            200,
            if target.contains("broken") {
                page.replace("second", "broken")
            } else {
                page.into()
            },
        )
    }) else {
        return;
    };
    for (opts, expected) in [
        ("", "NAME\none\n"),
        ("-o wide", "NAME   NODE\none    east\n"),
        ("--no-headers", "one\n"),
    ] {
        assert_eq!(
            m.run(&format!("kubectl get pods -n partial {opts}")),
            (
                1,
                expected.into(),
                "Error from server (Forbidden): Denied\n".into()
            )
        );
    }
    let (rc, out, err) = m.run("kubectl get pods -n partial -l none");
    assert_eq!(rc, 1);
    assert!(out.is_empty());
    assert!(err.contains("Unable to find"));
    let (rc, out, _) = m.run("kubectl get pods -n partial -l broken");
    assert_eq!(rc, 125);
    assert!(out.is_empty());
    assert_eq!(m.log.lock().unwrap().len(), 14);
}

#[test]
fn run_service_list_uses_the_sdk_single_response_even_with_cursor_fields() {
    let Some(m) = Mock::with_replies("022-error-service-list", |_| {
        (200,r#"{"items":[{"metadata":{"name":"ok"}}],"metadata":{"continue":"ignored"},"nextPageToken":"ignored"}"#.into())
    }) else {
        return;
    };
    for opts in ["", "--region=west"] {
        assert_eq!(
            m.success(&format!(
                "gcloud run services list {opts} --format='value(metadata.name)'"
            )),
            "ok\n"
        );
    }
    assert_eq!(m.log.lock().unwrap().len(), 2);
}

#[test]
fn rate_limited_projects_keep_the_printer_without_exposing_filters_and_page_tokens() {
    let Some(m) = Mock::with_replies("022-error-quota", |target| {
        if target.contains("labels.env%3Dinternal") && !target.contains("pageToken=") {
            return (
                200,
                r#"{"projects":[{"name":"visible"}],"nextPageToken":"private-cursor"}"#.into(),
            );
        }
        (
            429,
            r#"{"error":{"code":429,"message":"Quota reached","status":"RESOURCE_EXHAUSTED"}}"#
                .into(),
        )
    }) else {
        return;
    };
    // The mock also returns Connection: close, outside the header allowlist.
    let diagnostic = "ERROR: (gcloud.projects.list) HTTPError 429: Quota reached\n";
    assert_eq!(
        m.run("gcloud projects list --format=json"),
        (1, "[]\n".into(), diagnostic.into())
    );
    assert_eq!(
        m.run("gcloud projects list --filter=labels.env=internal --format='value(name)'"),
        (1, "visible\n".into(), diagnostic.into())
    );
    assert_eq!(
        m.run("gcloud container clusters list --format=json"),
        (1, String::new(), "ERROR: (gcloud.container.clusters.list) ResponseError: code=429, message=Quota reached\n".into())
    );
    assert_eq!(m.log.lock().unwrap().len(), 4);
    let status = m.daemon.as_ref().unwrap().rpc(r#"{"op":"status"}"#);
    for hidden in [
        "private-cursor",
        "internal",
        "labels.env",
        "visible",
        "ya29.",
        "Quota reached",
    ] {
        assert!(!status.contains(hidden));
    }
}

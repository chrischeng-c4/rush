//! Multi-page lists distinguish upstream limits from client-side sort and
//! filter. Assert the exact API query as well as the final stdout.
use super::*;

pub(super) fn answer(path: &str, target: &str) -> Option<String> {
    Some(match path {
        "/v1/projects" if target.contains("labels.env%3Ddev") => {
            if target.contains("pageToken=next%2B%2F") {
                r#"{"projects":[{"projectId":"a","name":"Alpha"}]}"#.into()
            } else {
                r#"{"projects":[{"projectId":"b","name":"Bravo"},{"projectId":"c","name":"Alpha"}],"nextPageToken":"next+/"}"#.into()
            }
        }
        "/v1/projects" if target.contains("lifecycleState%3DDELETE_REQUESTED") => {
            r#"{"projects":[]}"#.into()
        }
        "/v1/projects" if target.contains("id%3A%22demo%2A%22") => {
            r#"{"projects":[{"projectId":"demo-x"}]}"#.into()
        }
        "/v1/projects/multi/serviceAccounts" => {
            if target.contains("pageToken=next") {
                r#"{"accounts":[{"email":"a@test.invalid","disabled":true}],"nextPageToken":"unwanted"}"#.into()
            } else if target.contains("pageToken=unwanted") {
                r#"{"accounts":[{"email":"c@test.invalid","disabled":false}]}"#.into()
            } else {
                r#"{"accounts":[{"email":"b@test.invalid","disabled":false}],"nextPageToken":"next"}"#.into()
            }
        }
        "/compute/v1/projects/multi/aggregated/instances" => {
            if target.contains("pageToken=next") {
                r#"{"items":{"zones/a":{"instances":[{"selfLink":"vm1","name":"vm1","status":"RUNNING","labels":{"env":"dev"}},{"selfLink":"vm10","name":"vm10","status":"RUNNING","labels":{"env":"test"}}]}}}"#.into()
            } else {
                r#"{"items":{"zones/a":{"instances":[{"selfLink":"vm2","name":"vm2","status":"STOPPED","labels":{"env":"test"}}]}},"nextPageToken":"next"}"#.into()
            }
        }
        _ => return None,
    })
}

#[test]
fn projects_send_rewritten_filters_and_bound_subsequent_pages() {
    let Some(m) = Mock::start("022-project-filter") else {
        return;
    };
    assert_eq!(m.success("gcloud projects list --filter='labels.env=dev AND projectId!=old' --limit=3 --sort-by='name,~projectId' --format='value(projectId)'"),"c\na\nb\n");
    assert_eq!(
        m.success("gcloud projects list --filter=lifecycleState=DELETE_REQUESTED --format=json"),
        "[]\n"
    );
    assert_eq!(
        m.success("gcloud projects list --filter='projectId:demo*' --format='value(projectId)'"),
        "demo-x\n"
    );
    let queries = m
        .log
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.split_whitespace().nth(1).unwrap().to_string())
        .collect::<Vec<_>>();
    let base="/v1/projects?alt=json&filter=lifecycleState%3AACTIVE+AND+%28labels.env%3Ddev+AND+NOT+%28id%3Dold%29%29";
    assert_eq!(queries,[
        format!("{base}&pageSize=3"),
        format!("{base}&pageSize=1&pageToken=next%2B%2F"),
        "/v1/projects?alt=json&filter=lifecycleState%3DDELETE_REQUESTED&pageSize=500".into(),
        "/v1/projects?alt=json&filter=lifecycleState%3AACTIVE+AND+%28id%3A%22demo%2A%22%29&pageSize=500".into()
    ]);
    let daemon = m.daemon.as_ref().unwrap();
    let stats = daemon.rpc(r#"{"op":"status"}"#);
    assert!(!stats.contains("labels.env") && !stats.contains("demo-x"));
    for bad in [
        r#"{"op":"gcloud_read","kind":"projects_filtered","project_filter":"name=x&pageSize=30"}"#,
        r#"{"op":"gcloud_read","kind":"projects_filtered"}"#,
        r#"{"op":"gcloud_read","kind":"projects_list","limit":-1}"#,
        r#"{"op":"gcloud_read","kind":"compute.instances.list","project":"multi","compute_page_size":0}"#,
    ] {
        assert!(daemon.rpc(bad).contains(r#""fallback":true"#), "{bad}");
    }
    assert_eq!(m.log.lock().unwrap().len(), 4);
}

#[test]
fn iam_limits_before_filter_but_compute_and_run_limit_after_transform() {
    let Some(m) = Mock::start("022-row-limits") else {
        return;
    };
    let iam = |flags: &str| {
        m.success(&format!(
            "gcloud iam service-accounts list --project=multi --format='value(email)' {flags}"
        ))
    };
    assert_eq!(iam("--limit=1 --filter=disabled=true"), "");
    assert_eq!(iam("--limit=2 --filter=disabled=true"), "a@test.invalid\n");
    assert_eq!(iam("--limit=1 --sort-by=email"), "b@test.invalid\n");
    let queries = m.log.lock().unwrap().clone();
    assert_eq!(queries.len(), 4);
    assert!(queries[1].contains("/serviceAccounts?alt=json&pageSize=2 "));
    assert!(queries[2].contains("/serviceAccounts?alt=json&pageSize=1&pageToken=next "));
    assert!(queries.iter().all(|r| !r.contains("pageToken=unwanted")));
    let compute = |flags: &str| {
        m.success(&format!(
            "gcloud compute instances list --project=multi --format='value(name)' {flags}"
        ))
    };
    assert_eq!(compute("--filter=status=running --limit=1"), "vm1\n");
    let queries = m.log.lock().unwrap().clone();
    assert!(queries[4].contains("maxResults=1 "));
    assert!(queries[5].contains("maxResults=1&pageToken=next "));
    assert_eq!(
        compute("--filter='status=running AND labels.env=TEST' --limit=1"),
        "vm10\n"
    );
    assert_eq!(compute("--sort-by='status,~name'"), "vm10\nvm1\nvm2\n");
    assert_eq!(
        compute("--filter='name=VM10 OR name=vm1' --sort-by='~name' --limit=1"),
        "vm10\n"
    );
    assert!(m
        .log
        .lock()
        .unwrap()
        .iter()
        .skip(6)
        .all(|r| r.contains("maxResults=500")));
    assert_eq!(m.success("gcloud run services list --format='value(metadata.name)' --filter=metadata.name=Z --limit=1"),"z\n");
    let before = m.log.lock().unwrap().len();
    for unsupported in [
        "projects list --filter='labels.env=dev AND name=a OR name=b'",
        "projects list --filter='name:demo&token=foo'",
        "projects list --filter='unknown=abc'",
        "compute instances list --filter=zone=us-central1-a",
        "compute instances list --zones=us-central1-a --filter=name=abc",
        "compute instances list --filter=machineType=e2-medium",
        "compute instances list --filter='name:abc'",
        "compute instances list --sort-by=name,~name",
        "iam service-accounts list --sort-by='name,'",
    ] {
        assert_eq!(
            m.run(&format!("gcloud {unsupported} --format=json")).0,
            125,
            "{unsupported}"
        );
    }
    assert_eq!(m.log.lock().unwrap().len(), before);
}

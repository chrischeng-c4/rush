//! Only the loopback server below receives fake tokens. The command client
//! has no installed Google CLI on PATH. Requests and responses exercise both
//! the real daemon RPC and the real system libcurl.
use super::*;
use std::fs;

#[path = "cloud_filter.rs"]
mod cloud_filter;
#[cfg(target_os = "macos")]
#[path = "credentials.rs"]
mod credentials;
#[path = "dotenv.rs"]
mod dotenv;
#[path = "entry.rs"]
mod entry;
#[path = "errors.rs"]
mod errors;
#[path = "inspect.rs"]
mod inspect;
#[path = "media.rs"]
mod media;

const OBJECT: &str = r#"{"kind":"storage#object","name":"example.txt","bucket":"example-bucket","storageClass":"STANDARD","etag":"YWJj","timeCreated":"2026-01-02T03:04:05.000Z","updated":"2026-01-02T03:04:05.000Z","size":"7","generation":"42","metageneration":"1","contentType":"text/plain","crc32c":"abcd","md5Hash":"jn1r5p61iJnRHtwFHOHVvA=="}"#;
const STAT: &str = "gs://example-bucket/example.txt:
    Creation time:          Fri, 02 Jan 2026 03:04:05 GMT
    Update time:            Fri, 02 Jan 2026 03:04:05 GMT
    Storage class:          STANDARD
    Content-Length:         7
    Content-Type:           text/plain
    Hash (crc32c):          abcd
    Hash (md5):             jn1r5p61iJnRHtwFHOHVvA==
    ETag:                   YWJj
    Generation:             42
    Metageneration:         1
";
const DESCRIBE: &str = r#"{
  "bucket": "example-bucket",
  "content_type": "text/plain",
  "crc32c_hash": "abcd",
  "creation_time": "2026-01-02T03:04:05+0000",
  "etag": "YWJj",
  "generation": "42",
  "md5_hash": "jn1r5p61iJnRHtwFHOHVvA==",
  "metageneration": 1,
  "name": "example.txt",
  "size": 7,
  "storage_class": "STANDARD",
  "storage_url": "gs://example-bucket/example.txt#42",
  "update_time": "2026-01-02T03:04:05+0000"
}
"#;

fn answer(target: &str) -> (u16, String) {
    let path = target.split('?').next().unwrap();
    if target.contains("large-error") {
        return (
            403,
            format!(r#"{{"error":{{"message":"{}"}}}}"#, "E".repeat(128 * 1024)),
        );
    }
    if target.contains("reflected") {
        return (429, r#"{"error":{"code":429,"message":"rejected opaque-fixture-token","errors":[{"reason":"invalid opaque-fixture-token"}]}}"#.into());
    }
    if target.contains("denied") {
        return (
            403,
            r#"{"error":{"code":403,"message":"not permitted","errors":[{"reason":"forbidden"}]}}"#
                .into(),
        );
    }
    if target.contains("missing") {
        return (404, r#"{"message":"missing","reason":"NotFound"}"#.into());
    }
    if target.contains("busy") {
        return (429, r#"{"error":{"message":"quota"}}"#.into());
    }
    if target.contains("invalid-token") {
        return (401, r#"{"error":{"message":"login required"}}"#.into());
    }
    if target.contains("redirect") {
        return (302, "{}".into());
    }
    if let Some(data) = cloud_filter::answer(path, target) {
        return (200, data);
    }
    if let Some(data) = inspect::answer(path, target) {
        return (200, data);
    }
    let body=match path {
        "/discovery/v1/apis/sheets/v4/rest"=>r#"{"name":"sheets","version":"v4","rootUrl":"https://sheets.googleapis.com/","baseUrl":"https://sheets.googleapis.com/","resources":{"spreadsheets":{"methods":{"get":{"path":"v4/spreadsheets/{spreadsheetId}","httpMethod":"GET","parameters":{"ranges":{"repeated":true}}}},"resources":{"values":{"methods":{"get":{"path":"v4/spreadsheets/{spreadsheetId}/values/{range}","httpMethod":"GET"}}}}}}}"#.into(),
        "/discovery/v1/apis/gmail/v1/rest"=>r#"{"name":"gmail","version":"v1","rootUrl":"https://gmail.googleapis.com/","baseUrl":"https://gmail.googleapis.com/","resources":{"users":{"resources":{"messages":{"methods":{"list":{"path":"gmail/v1/users/{userId}/messages","httpMethod":"GET"},"get":{"path":"gmail/v1/users/{userId}/messages/{id}","httpMethod":"GET"}}}}}}}"#.into(),
        "/discovery/v1/apis/calendar/v3/rest"=>r#"{"name":"calendar","version":"v3","rootUrl":"https://www.googleapis.com/","baseUrl":"https://www.googleapis.com/calendar/v3/","resources":{"events":{"methods":{"list":{"path":"calendars/{calendarId}/events","httpMethod":"GET"}}}}}"#.into(),
        "/apis/batch/v1"=>r#"{"groupVersion":"batch/v1","resources":[{"name":"cronjobs","kind":"CronJob","namespaced":true,"verbs":["get","list"]},{"name":"jobs","kind":"Job","namespaced":false,"verbs":["get","list"]}]}"#.into(),
        "/apis/batch/v1/namespaces/team/cronjobs"=>r#"{"items":[{"metadata":{"name":"batch-demo"}}]}"#.into(),
        "/apis/batch/v1/namespaces/team/cronjobs/wrong"=>r#"{"kind":"Job","metadata":{"name":"wrong"}}"#.into(),
        "/apis/storage.k8s.io/v1"=>r#"{"groupVersion":"storage.k8s.io/v1","resources":[{"name":"storageclasses","kind":"StorageClass","namespaced":false,"verbs":["list"]}]}"#.into(),
        "/apis/storage.k8s.io/v1/storageclasses"=>r#"{"items":[{"metadata":{"name":"standard","namespace":"bad"}}]}"#.into(),
        "/apis/apps/v1"=>r#"{"groupVersion":"apps/v1","resources":[{"name":"deployments","kind":"Deployment","namespaced":true,"verbs":["list","get"]}]}"#.into(),
        "/compute/v1/projects/demo-proj/aggregated/instances" if target.contains("pageToken=compute2")=>r#"{"items":{"zones/central-a":{"instances":[{"selfLink":"vm/A","name":"ignored-duplicate"},{"selfLink":"vm/B","name":"B"}]}}}"#.into(),
        "/compute/v1/projects/demo-proj/aggregated/instances"=>r#"{"items":{"zones/central-a":{"instances":[{"selfLink":"vm/A","name":"A"}]},"zones/east-b":{"warning":{"code":"NO_RESULTS_ON_PAGE"}}},"nextPageToken":"compute2"}"#.into(),
        "/compute/v1/projects/demo-proj/zones/us-central1-a/instances"=>r#"{"items":[{"name":"one"}]}"#.into(),
        "/compute/v1/projects/demo-proj/zones/us-central1-a/instances/one"=>r#"{"name":"one"}"#.into(),
        "/v1/projects/demo-proj/locations/global/builds"=>{
            let start=if target.contains("pageToken=page3"){40}else if target.contains("pageToken=page2"){20}else{0};
            let items=(start..start+20).map(|n|format!(r#"{{"id":"b{n}"}}"#)).collect::<Vec<_>>().join(",");
            format!(r#"{{"builds":[{items}],"nextPageToken":"page{}"}}"#,start/20+2)
        }
        "/v1/projects/demo-proj/locations/west/builds/b01"=>r#"{"id":"b01"}"#.into(),
        "/v1/projects/demo-proj/serviceAccounts"=>r#"{"accounts":[{"name":"sa-one"},{"name":"sa-two"}]}"#.into(),
        "/v1beta2/projects/demo-proj/locations"=>r#"{"locations":[{"locationId":"east"},{"locationId":"west"}]}"#.into(),
        "/v1/projects/demo-proj/locations/east/repositories"=>r#"{"repositories":[{"name":"repo-east"}]}"#.into(),
        "/v1/projects/demo-proj/locations/west/repositories"=>r#"{"repositories":[{"name":"repo-west"}]}"#.into(),
        "/v2/entries:list" => r#"{"entries":[{"textPayload":"log first"}],"nextPageToken":"logs+next"}"#.into(),
        "/sql/v1beta4/projects/demo-proj/instances"=>r#"{"items":[{"name":"db"}]}"#.into(),
        "/v1/projects/demo-proj/topics"=>r#"{"topics":[{"name":"topic"}]}"#.into(),
        "/v1/projects/demo-proj/subscriptions"=>r#"{"subscriptions":[{"name":"sub"}]}"#.into(),
        "/v1/projects/demo-proj/secrets"=>r#"{"secrets":[{"name":"metadata"}]}"#.into(),
        "/v1/projects/demo-proj/secrets/data/versions"=>r#"{"versions":[{"name":"data/versions/1"}]}"#.into(),
        "/dns/v1/projects/demo-proj/managedZones"=>r#"{"managedZones":[{"name":"dev"}]}"#.into(),
        "/v1/projects/demo-proj/locations/west/jobs"=>r#"{"jobs":[{"name":"job"}]}"#.into(),
        "/v1/projects/demo-proj/locations/west/models"=>r#"{"models":[{"name":"model"}]}"#.into(),
        "/v1/projects/demo-proj/services"=>r#"{"services":[{"name":"api"}]}"#.into(),
        "/v1/projects/demo-proj/locations"=>r#"{"locations":[{"locationId":"west"}]}"#.into(),
        "/v1/projects/demo-proj/locations/west/functions"|"/v1/projects/demo-proj/locations/-/functions"=>r#"{"functions":[{"name":"one"}]}"#.into(),
        "/v2/projects/demo-proj/locations/west/functions"|"/v2/projects/demo-proj/locations/-/functions"=>r#"{"functions":[{"name":"two"}]}"#.into(),
        "/v2/projects/demo-proj/locations/east/functions"=>r#"{"unreachable":["east"],"functions":[]}"#.into(),
        "/v2/projects/demo-proj/locations/west/functions/one"=>r#"{"environment":"GEN_1"}"#.into(),
        "/v2/projects/demo-proj/locations/west/functions/two"=>r#"{"environment":"GEN_2","name":"two"}"#.into(),
        "/v1/projects/demo-proj/locations/west/functions/one"=>r#"{"name":"one"}"#.into(),
        "/v1/projects/demo-proj/secrets/data"|"/dns/v1/projects/demo-proj/managedZones/data"|"/v1/projects/demo-proj/locations/west/jobs/data"|"/v1/projects/demo-proj/subscriptions/data"|"/v1/projects/demo-proj/topics/data"|"/sql/v1beta4/projects/demo-proj/instances/data"=>r#"{"name":"data"}"#.into(),
        "/v1/projects" => r#"{"projects":[{"projectId":"example","name":"Example"}]}"#.into(),
        "/v1/projects/demo-proj"=>r#"{"projectId":"demo-proj"}"#.into(),
        "/v1/projects/demo-proj/locations/-/services" |"/apis/serving.knative.dev/v1/namespaces/demo-proj/services"=>r#"{"items":[{"metadata":{"name":"z"}},{"metadata":{"name":"a"}}]}"#.into(),
        "/apis/serving.knative.dev/v1/namespaces/demo-proj/services/demo"=>r#"{"metadata":{"name":"demo"}}"#.into(),
        "/v1/projects/demo-proj/locations/us-central1-a/clusters/demo"=>r#"{"name":"demo","status":"RUNNING"}"#.into(),
        "/v1/projects/demo-proj/locations/-/clusters"=>r#"{"clusters":[{"name":"demo"}]}"#.into(),
        "/storage/v1/b" if target.contains("projection=noAcl")=>{
            if target.contains("pageToken=next%2B%2F%3D") {
                r#"{"items":[{"name":"b","id":"b"}]}"#.into()
            } else {
                r#"{"items":[{"name":"a","id":"a"}],"nextPageToken":"next+/="}"#.into()
            }
        }
        "/storage/v1/b/globs/o" if target.contains("prefix=logs%2F")=>r#"{"items":[{"name":"logs/xyz.txt","size":"1024"}]}"#.into(),
        "/storage/v1/b/globs/o" if target.contains("prefix=log")=>r#"{"prefixes":["logs/"]}"#.into(),
        "/storage/v1/b/globs/o" if target.contains("prefix=no")=>"{}".into(),
        "/storage/v1/b/globs/o" if target.contains("pageToken=next%2B%2F%3D")=>r#"{"items":[{"name":"報.txt","size":"2"}]}"#.into(),
        "/storage/v1/b/globs/o" if target.contains("delimiter=")=>r#"{"items":[{"name":"a.txt","size":"1"}],"prefixes":["logs/"],"nextPageToken":"next+/="}"#.into(),
        "/storage/v1/b/globs/o"=>r#"{"items":[{"name":"a.txt","size":"1"},{"name":"logs/xyz.txt","size":"1024"}],"nextPageToken":"next+/="}"#.into(),
        "/storage/v1/b"=>{
            if target.contains("project=cycle"){return (200,r#"{"nextPageToken":"repeat"}"#.into())}
            let n=target.split("pageToken=").nth(1).and_then(|v|v.parse::<usize>().ok()).unwrap_or(1);
            let token=if n<51{format!(",\"nextPageToken\":\"{}\"",n+1)}else{String::new()};
            format!(r#"{{"items":[{{"name":"p{n}"}}]{token}}}"#)
        }
        "/storage/v1/b/example-bucket/o/abc"|"/storage/v1/b/example-bucket/o/abc%2F"|"/storage/v1/b/example-bucket/o/empty"|"/storage/v1/b/example-bucket/o/empty%2F"=>return (404,r#"{"error":{"code":404}}"#.into()),
        "/storage/v1/b/example-bucket/o" if target.contains("prefix=empty")=>"{}".into(),
        "/storage/v1/b/example-bucket/o" if target.contains("prefix=abc%2F")=>r#"{"items":[{"name":"abc/file"}]}"#.into(),
        "/storage/v1/b/example-bucket/o" if target.contains("prefix=abc")=>r#"{"prefixes":["abc/"]}"#.into(),
        "/storage/v1/b/example-bucket/o" if target.contains("prefix=demo%2F")=>format!(r#"{{"items":[{}]}}"#,OBJECT.replace("example.txt","demo/new")),
        "/storage/v1/b/example-bucket/o" if target.contains("prefix=xyz%2F")=>format!(r#"{{"items":[{}]}}"#,OBJECT.replace("example.txt","xyz/new")),
        "/storage/v1/b/example-bucket/o" if target.contains("pageToken=a%2Fb%3D")=>r#"{"prefixes":["demo/","xyz/"]}"#.into(),
        "/storage/v1/b/example-bucket/o"=>format!(r#"{{"items":[{OBJECT}],"nextPageToken":"a/b="}}"#),
        "/storage/v1/b/example-bucket/o/example.txt"=>OBJECT.into(),
        "/storage/v1/b/example-bucket/o/a%2F%2Fhello%20world"=>r#"{"name":"a//hello world","generation":"11"}"#.into(),
        "/drive/v3/files" if target.contains("pageSize=8")=>format!(r#"{{"files":[{{"name":"{}"}}]}}"#,"臺灣工作表".repeat(100_000)),
        "/drive/v3/files" if target.contains("pageSize=9")=>r#"{"files":[{"id":18446744073709551616}]}"#.into(),
        "/drive/v3/files" if target.contains("pageSize=3")=>r#"{"files":[],"nextPageToken":"repeat"}"#.into(),
        "/drive/v3/files" if target.contains("pageToken=abc%2B%2F%3D")=>r#"{"files":[{"id":"two"}]}"#.into(),
        "/drive/v3/files" if target.contains("pageSize=2")=>r#"{"nextPageToken":"abc+/=","files":[{"id":"one"}]}"#.into(),
        "/drive/v3/files" if target.contains("pageSize=4")=>r#"{"files":[],"nextPageToken":"denied"}"#.into(),
        "/drive/v3/files" =>r#"{"files":[{"name":"報表","id":"1"}]}"#.into(),
        "/drive/v3/files/1"=>r#"{"id":"1"}"#.into(),
        "/v4/spreadsheets/ID"=>r#"{"spreadsheetId":"ID"}"#.into(),
        "/v4/spreadsheets/ID/values/A1%3AB5"=>r#"{"values":[["a","b"]]}"#.into(),
        "/gmail/v1/users/me/messages"=>r#"{"messages":[]}"#.into(),
        "/gmail/v1/users/me/messages/msg"=>r#"{"id":"msg"}"#.into(),
        "/calendar/v3/calendars/primary/events"=>r#"{"items":[]}"#.into(),
        "/api/v1/namespaces/team/pods/web" => r#"{"metadata":{"name":"web","namespace":"team"},"spec":{"containers":[{"name":"main"}]}}"#.into(),
        "/api/v1/namespaces/team/pods/multi" => r#"{"metadata":{"name":"multi","namespace":"team"},"spec":{"containers":[{"name":"main"},{"name":"second"}],"initContainers":[{"name":"prep"}]}}"#.into(),
        "/api/v1/namespaces/team/pods/chosen" => r#"{"metadata":{"name":"chosen","namespace":"team","annotations":{"kubectl.kubernetes.io/default-container":"second"}},"spec":{"containers":[{"name":"main"},{"name":"second"}]}}"#.into(),
        "/api/v1/namespaces/team/pods/other" => r#"{"metadata":{"name":"other","namespace":"different"},"spec":{"containers":[{"name":"main"}]}}"#.into(),
        "/api/v1/namespaces/team/pods/transient" => r#"{"metadata":{"name":"transient","namespace":"team"},"spec":{"containers":[{"name":"main"}],"ephemeralContainers":[{"name":"extra"}]}}"#.into(),
        "/api/v1/namespaces/team/pods/bad" => r#"{"metadata":{"name":"bad","namespace":"team","annotations":{"kubectl.kubernetes.io/default-container":"absent"}},"spec":{"containers":[{"name":"main"}]}}"#.into(),
        "/api/v1/namespaces/team/pods/web/log"|"/api/v1/namespaces/team/pods/multi/log"|"/api/v1/namespaces/team/pods/chosen/log" => "第一行\n\nlast".into(),
        "/api/v1/namespaces/default/pods" if target.contains("continue=more%2B")=>r#"{"metadata":{},"items":[{"metadata":{"name":"p2"}}]}"#.into(),
        "/api/v1/namespaces/default/pods"=>r#"{"metadata":{"continue":"more+"},"items":[{"metadata":{"name":"p1","managedFields":[{"manager":"remove_me"}]}}]}"#.into(),
        "/api/v1/namespaces/default/pods/huge"=>format!(r#"{{"metadata":{{"name":"huge","annotations":{{"test":"{}"}}}}}}"#, "<".repeat(3*1024*1024)),
        "/api/v1/namespaces/default/pods/p1"=>r#"{"metadata":{"name":"p1","labels":{"a":"<x>&"}}}"#.into(),
        "/api/v1/namespaces"|"/api/v1/services"|"/apis/apps/v1/namespaces/team/deployments"=>r#"{"items":[]}"#.into(),
        _=>return (418,format!(r#"{{"message":"unexpected {target}"}}"#))
    };
    (200, body)
}

struct Mock {
    dir: PathBuf,
    daemon: Option<DaemonGuard>,
    log: Arc<Mutex<Vec<String>>>,
    running: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Mock {
    fn start(tag: &str) -> Option<Self> {
        Self::with_replies(tag, answer)
    }

    fn with_replies(tag: &str, reply: fn(&str) -> (u16, String)) -> Option<Self> {
        let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
            eprintln!("SKIPPED (nothing was compared): loopback unavailable");
            return None;
        };
        let addr = listener.local_addr().unwrap();
        if std::net::TcpStream::connect(addr).is_err() {
            eprintln!("SKIPPED: no loopback connection");
            return None;
        }
        let _ = listener.accept();
        let base = format!("http://{addr}");
        let dir = create_test_gcloud_config(tag);
        fs::write(dir.join("kube"),format!("apiVersion: v1\nkind: Config\ncurrent-context: test\ncontexts:\n- name: test\n  context:\n    cluster: demo\n    namespace: team\nclusters:\n- name: demo\n  cluster:\n    server: {base}\n")).unwrap();
        let daemon = DaemonGuard::start(
            &dir,
            &[
                ("RUSH_GCLOUD_API_BASE", &base),
                ("RUSH_GWS_API_BASE", &base),
                ("NO_PROXY", "127.0.0.1"),
                ("no_proxy", "127.0.0.1"),
                ("PATH", ""),
            ],
        );
        let log = Arc::new(Mutex::new(Vec::new()));
        let running = Arc::new(AtomicBool::new(true));
        let records = log.clone();
        let serve = running.clone();
        listener.set_nonblocking(true).unwrap();
        let thread = thread::spawn(move || {
            while serve.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                };
                // Darwin may inherit O_NONBLOCK from the listening socket.
                // A slow instrumented client can connect before writing.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let mut request = String::new();
                let mut reader = BufReader::new(&stream);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    request.push_str(&line);
                }
                if let Some(len) = request.lines().find_map(|s| {
                    s.to_ascii_lowercase()
                        .strip_prefix("content-length:")?
                        .trim()
                        .parse::<usize>()
                        .ok()
                }) {
                    let mut data = vec![0; len];
                    reader.read_exact(&mut data).unwrap();
                    request.push_str(&String::from_utf8(data).unwrap());
                }
                let Some(target) = request.split_whitespace().nth(1) else {
                    continue;
                };
                if target.starts_with("/storage/v1/b/binary/o/") {
                    records.lock().unwrap().push(request.clone());
                    media::serve(&mut stream, target, &request);
                    continue;
                }
                let (status, body) = if request.contains("as=Table;v=v1")
                    && target.contains("/pods")
                    && !target.contains("/namespaces/partial/")
                {
                    let first = r#"{"apiVersion":"meta.k8s.io/v1","kind":"Table","metadata":{"continue":"next+"},"columnDefinitions":[{"name":"Name"},{"name":"Count"},{"name":"Node","priority":1}],"rows":[{"cells":["web",2,"node-a"],"object":{"metadata":{"namespace":"dev"}}}]}"#;
                    let last = r#"{"apiVersion":"meta.k8s.io/v1","kind":"Table","metadata":{},"columnDefinitions":null,"rows":[{"cells":["worker",1,"node-b"],"object":{"metadata":{"namespace":"prod"}}}]}"#;
                    let data = if target.contains("empty") {
                        r#"{"apiVersion":"meta.k8s.io/v1","kind":"Table","columnDefinitions":[{"name":"Name"}],"rows":[]}"#.to_string()
                    } else if target.contains("continue=next%2B") {
                        last.into()
                    } else if target.contains("/pods/web") {
                        first.replace(r#""continue":"next+""#, "")
                    } else {
                        first.into()
                    };
                    (200, data)
                } else if request.contains(r#""pageToken":"logs+next""#) {
                    (200, r#"{"entries":[{"textPayload":"log second"}]}"#.into())
                } else {
                    reply(target)
                };
                records.lock().unwrap().push(request);
                let redirect = if status == 302 {
                    "Location: /v1/projects/demo-proj\r\n"
                } else {
                    ""
                };
                let _=write!(stream,"HTTP/1.1 {status} Response\r\n{redirect}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
            }
        });
        Some(Mock {
            dir,
            daemon: Some(daemon),
            log,
            running,
            thread: Some(thread),
        })
    }

    fn client(&self, bin: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut c = Command::new(bin);
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("RUSH_TOOL_STRICT", "1")
            .env("HOME", &self.dir)
            .env("CLOUDSDK_CONFIG", &self.dir)
            .env("KUBECONFIG", self.dir.join("kube"))
            .env("CLOUDSDK_AUTH_ACCESS_TOKEN", "ya29.fake_cloud")
            .env("GOOGLE_WORKSPACE_CLI_TOKEN", "fake_workspace")
            .env("GOOGLE_WORKSPACE_PROJECT_ID", "quota-demo")
            .env("RUSH_DAEMON_DIR", &self.dir);
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            c.env("LLVM_PROFILE_FILE", profile);
        }
        c.current_dir(&self.dir);
        c
    }
    fn run(&self, cmd: &str) -> (i32, String, String) {
        let out = self.client(rush_bin()).args(["-c", cmd]).output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    }
    fn success(&self, cmd: &str) -> String {
        let (code, out, err) = self.run(cmd);
        assert_eq!(code, 0, "{cmd}: {err} {out}");
        assert!(err.is_empty(), "{cmd}: {err}");
        out
    }
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.daemon.take();
        self.running.store(false, Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn cloud_json_storage_metadata_and_complete_pages() {
    let Some(m) = Mock::start("022-cloud") else {
        return;
    };
    assert_eq!(
        m.success("gcloud projects list --format=json"),
        "[\n  {\n    \"name\": \"Example\",\n    \"projectId\": \"example\"\n  }\n]\n"
    );
    assert!(m
        .success("gcloud projects describe demo-proj --format json")
        .contains("demo-proj"));
    assert_eq!(
        m.success("gcloud container clusters list --format=json | jq '.[].name'"),
        "\"demo\"\n"
    );
    for cmd in [
        "gcloud run services list --format=json",
        "gcloud run services list --region=us-central1 --format=json",
    ] {
        let got = m.success(cmd);
        assert!(got.find("\"a\"").unwrap() < got.find("\"z\"").unwrap());
    }
    assert!(m
        .success("gcloud --format=json run services describe demo --region us-central1")
        .contains("demo"));
    assert!(m
        .success("gcloud container clusters describe demo --format=json")
        .contains("RUNNING"));
    for cli in ["gsutil", "gcloud storage"] {
        assert_eq!(m.success(&format!("{cli} ls gs://example-bucket/")),"gs://example-bucket/example.txt\ngs://example-bucket/demo/\ngs://example-bucket/xyz/\n");
        assert_eq!(
            m.success(&format!("{cli} ls gs://example-bucket/abc/")),
            "gs://example-bucket/abc/file\n"
        );
    }
    assert_eq!(
        m.success("gsutil stat gs://example-bucket/example.txt"),
        STAT
    );
    assert_eq!(
        m.success("gcloud storage objects describe gs://example-bucket/example.txt --format=json"),
        DESCRIBE
    );
    assert!(m.success("gcloud storage objects describe 'gs://example-bucket/a//hello world' --raw --format=json").contains("a//hello world"));
    assert_eq!(
        m.run("gsutil stat gs://example-bucket/missing"),
        (
            1,
            String::new(),
            "No URLs matched: gs://example-bucket/missing\n".into()
        )
    );
    assert_eq!(m.run("gsutil stat gs://example-bucket/denied").0, 1);
    for error in ["busy", "invalid-token", "denied"] {
        assert_eq!(
            m.run(&format!("gcloud projects describe {error} --format=json"))
                .0,
            1
        );
    }
    let full = m.success("gcloud storage buckets list --format=json");
    assert_eq!(full.matches("\"name\"").count(), 51);
    assert!(full.contains("p51"));
    let (code, out, _) = m.run("gcloud storage buckets list --project=cycle --format=json");
    assert_eq!(code, 1);
    assert!(out.is_empty());
    let records = m.log.lock().unwrap();
    assert!(records.iter().all(|r| r.starts_with("GET ")
        && r.contains("Bearer ya29.fake_cloud")
        && !r.contains("fake_workspace")));
    assert_eq!(
        records
            .iter()
            .filter(|r| r.contains("project=cycle"))
            .count(),
        2
    );
}

#[test]
fn workspace_methods_parameters_and_identity() {
    let Some(m) = Mock::start("022-workspace") else {
        return;
    };
    let cache = m.dir.join(".config/gws/cache");
    fs::create_dir_all(&cache).unwrap();
    let doc = r#"{"name":"drive","version":"v3","rootUrl":"https://www.googleapis.com/","servicePath":"drive/v3/","resources":{"files":{"methods":{"list":{"httpMethod":"GET","path":"files","parameters":{"pageSize":{"location":"query","type":"integer"}}},"get":{"httpMethod":"GET","path":"files/{fileId}"}}}}}"#;
    fs::write(cache.join("drive_v3.json"), doc).unwrap();
    let commands = [
        (
            r#"gws drive files list --params '{"pageSize":10,"q":"private search"}'"#,
            "報表",
        ),
        (r#"gws drive files get --params '{"fileId":"1"}'"#, "\"id\""),
        (
            r#"gws sheets spreadsheets get --params '{"spreadsheetId":"ID","ranges":["A","B"]}'"#,
            "spreadsheetId",
        ),
        (
            r#"gws sheets spreadsheets values get --params '{"spreadsheetId":"ID","range":"A1:B5"}'"#,
            "\"values\"",
        ),
        (
            "gws sheets +read --spreadsheet ID --range A1:B5",
            "\"values\"",
        ),
        (
            "gws sheets +read --spreadsheet=ID --range=A1:B5 --format=csv",
            "\"values\"",
        ),
        (
            r#"gws gmail users messages list --params '{"userId":"me"}'"#,
            "\"messages\"",
        ),
        (
            r#"gws gmail users messages get --params '{"userId":"me","id":"msg"}'"#,
            "\"msg\"",
        ),
        (
            r#"gws calendar events list --params '{"calendarId":"primary"}'"#,
            "\"items\"",
        ),
    ];
    for (cmd, needle) in commands {
        assert!(m.success(cmd).contains(needle), "{cmd}")
    }
    let (rc, out, err) = m.run(r#"gws drive files get --params '{"fileId":"denied"}'"#);
    assert_eq!(rc, 1);
    assert!(out.contains("\"reason\": \"forbidden\""));
    assert_eq!(err, "error[api]: not permitted\n");
    let records = m.log.lock().unwrap().clone();
    assert_eq!(records.len(), 13);
    let (discovery, api): (Vec<_>, Vec<_>) = records
        .iter()
        .partition(|r| r.starts_with("GET /discovery/"));
    assert_eq!(
        discovery.len(),
        3,
        "one anonymous fetch per service, reuse cached Drive schema"
    );
    assert!(discovery
        .iter()
        .all(|r| !r.contains("Bearer ") && !r.contains("quota-demo")));
    assert_eq!(api.len(), 10);
    assert!(api[3..=5]
        .iter()
        .all(|r| r.starts_with("GET /v4/spreadsheets/ID/values/A1%3AB5")));
    assert!(api[0].contains("pageSize=10&q=private+search"));
    assert!(api[2].contains("ranges=A&ranges=B"));
    assert!(api.iter().all(|r| r.starts_with("GET ")
        && r.contains("Bearer fake_workspace")
        && r.contains("X-Goog-User-Project: quota-demo")
        && !r.contains("ya29.fake_cloud")));
    for cmd in [
        "gws sheets +read --spreadsheet ID",
        "gws sheets +read --spreadsheet ID --range 'A1' --dry-run",
        "gws sheets +read --spreadsheet ID --range A1 extra",
        "gws sheets +read --spreadsheet .. --range A1",
        "gws sheets +append --spreadsheet ID --range A1",
        "GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE=force gws sheets +read --spreadsheet ID --range A1",
        "GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE=force gws drive files list",
        "GOOGLE_WORKSPACE_CLI_TOKEN='' gws drive files list",
        "gws drive files get --params '{}'",
        "gws drive files list --api-version=v2",
        "gws drive files list --params '{\"alt\":\"media\"}'",
        "gws drive files list --output response",
        "gws drive files list --params '{\"pageSize\":10,\"pageSize\":1}'",
        "gws drive files list --format=xml",
        "gws drive files list --params '[]'",
        "gws drive files get --params '{\"fileId\":\"..\"}'",
        "gws drive files list --params '{}' --json '{}'",
        "gws drive files delete --params '{\"fileId\":\"123\"}'",
    ] {
        assert_eq!(m.run(cmd).0, 125, "{cmd}")
    }
    for bad_doc in [
        doc.replace("GET", "POST"),
        doc.replace("www.googleapis.com", "example.invalid"),
        doc.replace("v3", "v9"),
    ] {
        fs::write(cache.join("drive_v3.json"), bad_doc).unwrap();
        assert_eq!(m.run("gws drive files list").0, 125);
    }
    assert_eq!(m.log.lock().unwrap().len(), records.len());
    let stats = m.daemon.as_ref().unwrap().rpc(r#"{"op":"status"}"#);
    for secret in [
        "fake_workspace",
        "private search",
        "ya29.fake_cloud",
        "報表",
    ] {
        assert!(!stats.contains(secret))
    }
}

#[test]
fn kube_json_list_selector_and_pagination() {
    let Some(m) = Mock::start("022-kube") else {
        return;
    };
    let json = m.success("kubectl get pods -n default -o json");
    assert!(json.contains("\"kind\": \"List\""));
    assert!(json.contains("\"resourceVersion\": \"\""));
    assert_eq!(json.matches("\"kind\": \"Pod\"").count(), 2);
    assert!(!json.contains("managedFields"));
    assert_eq!(
        m.success("kubectl get pods -n default -o json | jq '.items[].metadata.name'"),
        "\"p1\"\n\"p2\"\n"
    );
    assert_eq!(
        m.success("kubectl --context test -n default get po -l app=demo -o name"),
        "pod/p1\npod/p2\n"
    );
    assert_eq!(
        m.success("kubectl get pod/p1 -n default -o name"),
        "pod/p1\n"
    );
    assert!(m
        .success("kubectl get pod p1 -n default -o json")
        .contains(r#"\u003cx\u003e\u0026"#));
    for cmd in [
        "kubectl get svc -A -o json",
        "kubectl get deployments --output=json",
        "kubectl get namespaces -o json",
    ] {
        assert!(m.success(cmd).contains("\"items\": []"));
    }
    let (rc, _, err) = m.run("kubectl get pod missing -o json");
    assert_eq!(rc, 1);
    assert!(err.contains("NotFound"));
    let requests = m.log.lock().unwrap().clone();
    assert!(requests
        .iter()
        .any(|r| r.contains("labelSelector=app%3Ddemo")));
    assert!(requests
        .iter()
        .all(|r| !r.to_ascii_lowercase().contains("authorization:")));
    for cmd in [
        "kubectl config set-context test",
        "kubectl get pods --context=bad -o json",
        "kubectl get pods -n team -A -o json",
        "kubectl get pods/.. -o json",
        "kubectl get pods --token abc -o json",
        "kubectl get deployments -o json --insecure-skip-tls-verify",
        "kubectl get pods -A -o json pod",
        "BOTO_CONFIG=custom gsutil ls gs://example-bucket/",
        "BOTO_PATH=a:b gsutil ls gs://example-bucket/",
        "CLOUDSDK_AUTH_IMPERSONATE_SERVICE_ACCOUNT=special gcloud projects list --format=json",
    ] {
        assert_eq!(m.run(cmd).0, 125, "{cmd}")
    }
    assert_eq!(m.log.lock().unwrap().len(), requests.len());
}

#[test]
fn no_cross_origin_redirect_or_invalid_auth_replay() {
    let Some(m) = Mock::start("022-auth") else {
        return;
    };
    for cmd in [
        "gsutil ls gs://busy/",
        "gcloud storage objects describe gs://example-bucket/missing --format=json",
        "gsutil stat gs://example-bucket/invalid-token",
        "gcloud projects describe redirect --format=json",
        "gcloud projects describe invalid-token --format=json",
    ] {
        let before = m.log.lock().unwrap().len();
        let (rc, out, err) = m.run(cmd);
        assert_eq!(rc, 1, "{cmd} {err}");
        assert!(out.is_empty());
        assert!(!err.contains("fake_cloud"));
        assert_eq!(m.log.lock().unwrap().len(), before + 1);
    }
    let before = m.log.lock().unwrap().len();
    let (rc, _, err) =
        m.run("CLOUDSDK_AUTH_ACCESS_TOKEN='invalid\nheader' gcloud projects list --format=json");
    assert_eq!(rc, 1);
    assert!(!err.contains("invalid\nheader"));
    assert_eq!(m.log.lock().unwrap().len(), before);
    assert_eq!(
        m.run("CLOUDSDK_CORE_PASS_CREDENTIALS_TO_GSUTIL=false gsutil ls gs://example-bucket/")
            .0,
        125
    );
    fs::write(m.dir.join(".boto"), "[Credentials]\n").unwrap();
    assert_eq!(m.run("gsutil ls gs://example-bucket/").0, 125);
    assert_eq!(m.log.lock().unwrap().len(), before);
    let req = |s| m.daemon.as_ref().unwrap().rpc(s);
    assert!(req(r#"{"op":"kubectl_read","server":"https://127.0.0.1:1","resource":"pods","ca":"invalid PEM"}"#).contains("\"fallback\":true"));
    assert!(req(
        r#"{"op":"kubectl_read","server":"https://127.0.0.1:1","resource":"pods","token":"fake"}"#
    )
    .contains("\"exit_code\":1"));
    assert!(req(r#"{"op":"gcloud_read","kind":"service_describe","name":"demo","location":"..","project":"demo"}"#).contains("\"fallback\":true"));
    assert!(req(
        r#"{"op":"gcloud_read","kind":"services_list","location":"a.b","project":"demo"}"#
    )
    .contains("\"fallback\":true"));
}

#[test]
fn gke_helper_and_static_credentials_never_downgrade_tls() {
    use std::os::unix::fs::PermissionsExt;
    let Some(m) = Mock::start("022-gke") else {
        return;
    };
    let sdk = m.dir.join("google-cloud-sdk/bin");
    fs::create_dir_all(&sdk).unwrap();
    let helper = sdk.join("gke-gcloud-auth-plugin");
    fs::write(&helper,r#"#!/bin/sh
test -n "$KUBERNETES_EXEC_INFO" || exit 2
echo x >> calls
echo '{"kind":"ExecCredential","apiVersion":"client.authentication.k8s.io/v1beta1","status":{"token":"fake-plugin-only"}}'
"#).unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    let exec=format!("exec:\n      command: {}\n      apiVersion: client.authentication.k8s.io/v1beta1\n      provideClusterInfo: true",helper.display());
    let invalid_ca =
        "LS0tLS1CRUdJTiBDRVJUSUZJQ0FURS0tLS0tClptRnJaUT09Ci0tLS0tRU5EIENFUlRJRklDQVRFLS0tLS0K";
    let file = m.dir.join("kube");
    // No valid TLS server listens here. The invalid CA must never be
    // bypassed and neither credential may appear in output or telemetry.
    let server = fs::read_to_string(&file)
        .unwrap()
        .lines()
        .find_map(|s| s.trim().strip_prefix("server: "))
        .unwrap()
        .replace("http:", "https:");
    // Use a closed loopback port so failure is immediate and deterministic.
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    drop(socket);
    let server = format!("{}:{port}", server.rsplit_once(':').unwrap().0);
    for auth in [&exec[..], "token: fake-bearer"] {
        fs::write(&file,format!("apiVersion: v1\nkind: Config\ncurrent-context: test\ncontexts:\n- name: test\n  context: {{cluster: dev, user: test}}\nclusters:\n- name: dev\n  cluster:\n    server: {server}\n    certificate-authority-data: {invalid_ca}\nusers:\n- name: test\n  user:\n    {auth}\n")).unwrap();
        let (rc, out, err) = m.run("kubectl get pods -o json");
        assert_eq!(rc, 1, "{err}");
        assert!(out.is_empty());
        assert!(!err.contains("fake-"));
    }
    assert_eq!(fs::read_to_string(m.dir.join("calls")).unwrap(), "x\n");
    assert!(m.log.lock().unwrap().is_empty());
    let status = m.daemon.as_ref().unwrap().rpc(r#"{"op":"status"}"#);
    assert!(!status.contains("fake-plugin-only") && !status.contains("fake-bearer"));
}

#[test]
fn one_sdk_helper_per_profile_across_concurrent_commands() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Barrier;
    let dir = create_test_gcloud_config("022-cold");
    let bin = dir.join("bin");
    fs::create_dir(&bin).unwrap();
    let helper = bin.join("gcloud");
    fs::write(
        &helper,
        r#"#!/bin/sh
test "$1 $2" = "auth print-access-token" || exit 2
test -z "$CLOUDSDK_AUTH_ACCESS_TOKEN" || exit 3
echo called >> "$CLOUDSDK_CONFIG/calls"
/bin/sleep 0.06
echo "token-$CLOUDSDK_CORE_ACCOUNT"
"#,
    )
    .unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    let daemon = DaemonGuard::start(
        &dir,
        &[
            ("PATH", bin.to_str().unwrap()),
            ("CLOUDSDK_AUTH_ACCESS_TOKEN", "daemon-identity"),
        ],
    );
    let env = [
        ("PATH", ""),
        ("RUSH_TOOL_STRICT", "1"),
        ("RUSH_DAEMON_DIR", dir.to_str().unwrap()),
    ];
    let run = |cmd| run_rush_gcloud(cmd, &dir, &env);
    let together = Barrier::new(8);
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                together.wait();
                let (rc, out, err) = run("gcloud auth print-access-token");
                assert_eq!(
                    (rc, out.as_str(), err.as_str()),
                    (0, "token-alice@example.com\n", "")
                );
            });
        }
    });
    let launches = || {
        fs::read_to_string(dir.join("calls"))
            .unwrap()
            .lines()
            .count()
    };
    assert_eq!(launches(), 1);
    assert_eq!(
        run("gcloud auth print-access-token second@example.com").1,
        "token-second@example.com\n"
    );
    assert_eq!(launches(), 2);
    assert_eq!(
        run("CLOUDSDK_AUTH_ACCESS_TOKEN=one-off gcloud auth print-access-token").1,
        "one-off\n"
    );
    assert_eq!(
        run("gcloud auth print-access-token").1,
        "token-alice@example.com\n"
    );
    assert_eq!(launches(), 2);
    fs::write(dir.join("credentials.db"), "rotated").unwrap();
    assert_eq!(
        run("gcloud auth print-access-token").1,
        "token-alice@example.com\n"
    );
    assert_eq!(launches(), 3);
    let stats = daemon.rpc(r#"{"op":"status"}"#);
    assert!(!stats.contains("example.com"));
    assert!(!stats.contains("one-off"));
    daemon.stop();
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn workspace_ndjson_pipes_limits_errors_and_substitutions() {
    let Some(m) = Mock::start("022-pages") else {
        return;
    };
    drive_cache(&m.dir);
    let call = r#"gws drive files list --params '{"pageSize":2}' --page-all --page-delay=0"#;
    let first = "{\"files\":[{\"id\":\"one\"}],\"nextPageToken\":\"abc+/=\"}\n";
    let expected = format!("{first}{{\"files\":[{{\"id\":\"two\"}}]}}\n");
    assert_eq!(
        m.success("gws drive files list --format csv"),
        "id,name\n1,報表\n\n"
    );
    assert_eq!(
        m.success(&format!("{call} --format csv")),
        "id\none\n\ntwo\n\n"
    );
    assert_eq!(m.success(call), expected);
    assert_eq!(m.success(&format!("{call} --page-limit 1")), first);
    assert_eq!(
        m.success(&format!("{call} | jq -r '.files[].id'")),
        "one\ntwo\n"
    );
    assert_eq!(
        m.success(&format!("printf '%s\\n' \"$({call})\"")),
        expected
    );
    let bad = call.replace(":2", ":3");
    let (rc, out, err) = m.run(&bad);
    assert_eq!(rc, 1);
    assert_eq!(out.lines().count(), 1);
    assert!(err.contains("repeated Workspace page"));
    let (rc, out, err) = m.run(&call.replace(":2", ":4"));
    assert_eq!(rc, 1);
    assert_eq!(err, "error[api]: not permitted\n");
    assert!(out.starts_with("{\"files\":[],\"nextPageToken\":\"denied\"}\n"));
    assert!(out.contains("\"reason\": \"forbidden\""));
    let records = m.log.lock().unwrap().clone();
    assert_eq!(records.len(), 14);
    assert_eq!(
        records
            .iter()
            .filter(|r| r.contains("pageToken=abc%2B%2F%3D"))
            .count(),
        4
    );
    for bad in [
        "--page-limit 2",
        "--page-all --page-limit 0",
        "--page-all --page-delay 60001",
        "--page-all --page-limit nope",
        "--page-all --params '{\"pageToken\":\"start\"}'",
    ] {
        assert_eq!(m.run(&format!("gws drive files list {bad}")).0, 125);
    }
    assert_eq!(m.log.lock().unwrap().len(), records.len());
}

#[test]
fn storage_listing_modes_and_generation_selection() {
    let Some(m) = Mock::start("022-listing") else {
        return;
    };
    let bucket = "gs://example-bucket";
    let file = format!("{bucket}/example.txt");
    let detailed = format!("         7  2026-01-02T03:04:05Z  {file}\n");
    let listed = format!(
        "{detailed}{:33}{bucket}/demo/\n{:33}{bucket}/xyz/\nTOTAL: 1 objects, 7 bytes (7 B)\n",
        "", ""
    );
    assert_eq!(m.success(&format!("gsutil ls -l {bucket}/")), listed);
    assert_eq!(
        m.success(&format!("gsutil ls -h -l {bucket}")),
        listed.replacen("         7 ", "       7 B ", 1)
    );
    assert_eq!(m.success(&format!("gsutil ls -lr {bucket}/")),format!("{detailed}{bucket}/demo/:\n         7  2026-01-02T03:04:05Z  {bucket}/demo/new\n\n{bucket}/xyz/:\n         7  2026-01-02T03:04:05Z  {bucket}/xyz/new\nTOTAL: 3 objects, 21 bytes (21 B)\n"));
    assert_eq!(
        m.success(&format!("gsutil ls -r {bucket}/")),
        format!("{file}\n{bucket}/demo/:\n{bucket}/demo/new\n\n{bucket}/xyz/:\n{bucket}/xyz/new\n")
    );
    assert_eq!(m.success(&format!("gsutil du {bucket}/")),format!("7            {file}\n7            {bucket}/demo/new\n7            {bucket}/demo/\n7            {bucket}/xyz/new\n7            {bucket}/xyz/\n"));
    assert_eq!(
        m.success(&format!("gsutil stat '{file}#42'")),
        STAT.replace("txt:", "txt#42:")
    );
    assert_eq!(
        m.success(&format!(
            "gcloud storage objects describe '{file}#42' --format=json"
        )),
        DESCRIBE
    );
    let raw = m.success(&format!(
        "gcloud storage objects describe '{file}' --format=json --raw"
    ));
    assert!(raw.contains("2026-01-02T03:04:05+00:00"));
    assert!(!raw.contains("storage_url"));
    assert_eq!(
        m.log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.contains("generation=42"))
            .count(),
        2
    );
    for (tool, error) in [
        ("gsutil", "CommandException:"),
        ("gcloud storage", "ERROR: (gcloud.storage.ls)"),
    ] {
        assert_eq!(m.success(&format!("{tool} ls {file}")), format!("{file}\n"));
        assert_eq!(
            m.run(&format!("{tool} ls {bucket}/empty/")),
            (
                1,
                String::new(),
                format!("{error} One or more URLs matched no objects.\n")
            )
        );
    }
    for bad in [
        "gsutil ls -m",
        "gsutil ls -l -l",
        "gsutil ls -l --bad",
        "gsutil du -a",
        "gsutil ls -rx",
        "gsutil stat -r",
    ] {
        assert_eq!(m.run(&format!("{bad} {bucket}/")).0, 125, "{bad}");
    }
}

fn drive_cache(dir: &Path) {
    let cache = dir.join(".config/gws/cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("drive_v3.json"),r#"{"name":"drive","version":"v3","rootUrl":"https://www.googleapis.com/","baseUrl":"https://www.googleapis.com/drive/v3/","resources":{"files":{"methods":{"list":{"httpMethod":"GET","path":"files"}}}}}"#).unwrap();
}

#[test]
fn all_five_tools_via_agent_and_shim_do_not_log_arguments() {
    use std::os::unix::fs::symlink;
    let Some(mut m) = Mock::start("022-telemetry") else {
        return;
    };
    drive_cache(&m.dir);
    let shim = m.dir.join("zsh");
    symlink(rush_bin(), &shim).unwrap();
    let trace = m.dir.join("agent.trace");
    let runtime = m.daemon.as_ref().unwrap();
    assert!(runtime
        .rpc(r#"{"op":"set_debug","session_id":"agent022","enabled":true}"#)
        .contains("\"ok\":true"));
    fs::write(m.dir.join("kustomization.yaml"), "resources: [file.yaml]").unwrap();
    fs::write(
        m.dir.join("file.yaml"),
        "apiVersion: v1\nkind: Service\nmetadata: {name: never-log-resource}\n",
    )
    .unwrap();
    for cmd in [
        "gcloud projects list --format=json",
        "gsutil ls gs://example-bucket/",
        r#"gws drive files list --params '{"q":"account-private-query"}'"#,
        "kubectl get pods -n default -o yaml",
        "kustomize build .",
    ] {
        let expected = m.success(cmd);
        assert!(!expected.is_empty());
        let inv = entry::invocation(&m.dir, cmd);
        for (bin, args) in [
            (rush_bin(), ["--agent-prefix", inv.as_str()]),
            (shim.to_str().unwrap(), ["-c", cmd]),
        ] {
            let out = m
                .client(bin)
                .env("RUSH_AGENT_TRACE", &trace)
                .env("HANGAR_SESSION_ID", "agent022")
                .env("RUSH_SHIM_DIR", &m.dir)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{bin}: {cmd}: {out:?}");
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                expected,
                "{bin}: {cmd}"
            );
            assert!(out.stderr.is_empty(), "{out:?}");
        }
    }
    let status = runtime.rpc(r#"{"op":"status"}"#);
    m.daemon.take().unwrap().stop();
    let logs = [
        status,
        fs::read_to_string(trace).unwrap(),
        fs::read_to_string(m.dir.join("debug-agent022.log")).unwrap(),
        fs::read_to_string(m.dir.join("stats.json")).unwrap(),
    ];
    for text in logs {
        assert!(!text.trim().is_empty());
        for private in [
            "fake_workspace",
            "fake_cloud",
            "account-private-query",
            "example-bucket",
            "報表",
            "never-log-resource",
            "quota-demo",
        ] {
            assert!(!text.contains(private), "leaked {private} into {text}");
        }
    }
}

#[test]
fn interrupted_page_delay_stops_before_next_request() {
    use std::os::unix::process::ExitStatusExt;
    let Some(m) = Mock::start("022-int") else {
        return;
    };
    drive_cache(&m.dir);
    let cmd = r#"gws drive files list --params '{"pageSize":2}' --page-all --page-delay 60000"#;
    let mut child = m
        .client(rush_bin())
        .args(["-c", cmd])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.contains("nextPageToken"), "{line}");
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > Duration::from_secs(3) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("gws ignored SIGINT");
        }
        thread::sleep(Duration::from_millis(5));
    };
    assert!(
        status.signal() == Some(libc::SIGINT) || status.code() == Some(130),
        "{status}"
    );
    assert_eq!(m.log.lock().unwrap().len(), 1);
    assert!(m
        .success("gcloud projects list --format=json")
        .contains("Example"));
}

#[test]
fn oversized_pretty_print_is_not_a_truncated_success() {
    let Some(m) = Mock::start("022-size") else {
        return;
    };
    let (rc, out, err) = m.run("kubectl get pods huge -n default -o json");
    assert_eq!(rc, 1, "{err}");
    assert!(out.is_empty());
    assert_eq!(err, "rush: API result exceeds daemon response limit\n");
    assert_eq!(m.log.lock().unwrap().len(), 2);
    assert_eq!(
        m.success("kubectl get pods -n default -o name"),
        "pod/p1\npod/p2\n"
    );
}

#[test]
fn cloud_service_limits_filters_and_locations() {
    let Some(m) = Mock::start("022-cloud-2") else {
        return;
    };
    let count = |s: &str| {
        m.log
            .lock()
            .unwrap()
            .iter()
            .filter(|record| record.contains(s))
            .count()
    };
    let all = m.success("gcloud compute instances list --format=json");
    assert!(all.contains("\"A\"") && all.contains("\"B\"") && !all.contains("ignored-duplicate"));
    let one = m.success("gcloud compute instances list --limit 1 --format=json");
    assert!(one.contains("\"A\"") && !one.contains("\"B\""));
    // The SDK consumes the first additional unique row, even across pages.
    assert_eq!(count("/aggregated/instances"), 4);
    assert_eq!(count("maxResults=1"), 2);
    assert!(m
        .success("gcloud compute instances list --zones=us-central1-a --format=json")
        .contains("one"));
    assert!(m
        .success("gcloud compute instances describe one --format=json")
        .contains("one"));
    assert_eq!(
        m.success(
            "gcloud compute instances list --sort-by='~name' --limit=1 --format='value(name)'"
        ),
        "B\n"
    );
    assert_eq!(
        m.success("gcloud compute instances list --filter=name=B --format='value(name)'"),
        "B\n"
    );
    assert_eq!(m.success("gcloud run services list --sort-by=metadata.name --limit=1 --format='value(metadata.name)'"),"a\n");
    assert_eq!(
        m.success("gcloud projects list --limit=1 --format='csv(projectId,name)'"),
        "project_id,name\nexample,Example\n"
    );
    assert_eq!(
        m.success("echo \"$(gcloud projects describe demo-proj --format='value(projectId)')\""),
        "demo-proj\n"
    );
    let builds = m.success("gcloud builds list --format=json");
    assert_eq!(builds.matches("\"id\"").count(), 50);
    assert!(builds.contains("\"b49\"") && !builds.contains("\"b50\""));
    assert_eq!(count("/global/builds?alt=json&pageSize=20"), 3);
    let builds = m.success("gcloud builds list --format=json --limit 21");
    assert_eq!(builds.matches("\"id\"").count(), 21);
    assert_eq!(count("/global/builds?alt=json&pageSize=20"), 5);
    assert!(m
        .success("CLOUDSDK_BUILDS_REGION=west gcloud builds describe b01 --format=json")
        .contains("b01"));
    let (rc, out, err) = m.run("gcloud artifacts repositories list --format=json");
    assert_eq!(rc, 0, "{err}");
    assert_eq!(
        err,
        "Listing items under project demo-proj, across all locations.\n\n"
    );
    assert!(out.find("repo-east").unwrap() < out.find("repo-west").unwrap());
    let (rc, out, err) = m.run("gcloud artifacts repositories list --location=west --format=json");
    assert_eq!(rc, 0, "{err}");
    assert_eq!(
        err,
        "Listing items under project demo-proj, location west.\n\n"
    );
    assert!(!out.contains("repo-east"));
    let accounts = m.success("gcloud iam service-accounts list --limit=1 --format=json");
    assert!(accounts.contains("sa-one") && !accounts.contains("sa-two"));
    assert_eq!(count("/serviceAccounts?alt=json&pageSize=1"), 1);

    let result = m.success(
        "gcloud logging read 'textPayload:private-phrase' --freshness 2h --limit=2 --format=json",
    );
    assert!(result.contains("log first") && result.contains("log second"));
    assert_eq!(count("POST /v2/entries:list?alt=json "), 2);
    let records = m.log.lock().unwrap().clone();
    let logs = records
        .iter()
        .filter(|s| s.starts_with("POST "))
        .collect::<Vec<_>>();
    for msg in &logs {
        assert!(msg.contains("Content-Type: application/json"));
        assert!(msg.contains("Authorization: Bearer ya29.fake_cloud"));
        assert!(msg.contains(r#""resourceNames":["projects/demo-proj"]"#));
        assert!(msg.contains(r#""orderBy":"timestamp desc""#));
        assert!(msg.contains(" AND textPayload:private-phrase"));
        assert!(!msg.lines().next().unwrap().contains("private-phrase"));
    }
    assert_eq!(
        logs[0]
            .split(r#""filter":"timestamp>="#)
            .nth(1)
            .unwrap()
            .split(" AND ")
            .next(),
        logs[1]
            .split(r#""filter":"timestamp>="#)
            .nth(1)
            .unwrap()
            .split(" AND ")
            .next()
    );
    assert!(logs[1].contains(r#""pageSize":1,"pageToken":"logs+next""#));
    let result = m.success("gcloud logging read severity=INFO --order=asc --limit=1 --format=json");
    assert!(!result.contains("log second"));
    assert_eq!(
        count(r#""filter":"severity=INFO","orderBy":"timestamp asc""#),
        1
    );
    assert!(!m
        .daemon
        .as_ref()
        .unwrap()
        .rpc(r#"{"op":"status"}"#)
        .contains("private-phrase"));
    let before = m.log.lock().unwrap().len();
    for bad in [
        "compute instances list --zones=x,y",
        "compute instances describe ../bad",
        "compute instances delete one",
        "builds list --limit=0",
        "builds describe abc --limit=2",
        "builds submit",
        "logging read --freshness=weird",
        "logging read --order=bad",
        "logging read --limit=x",
        "logging read a b",
        "logging read --bucket=mylogs",
        "logging write test hello",
        "artifacts repositories delete one",
        "iam service-accounts keys list",
    ] {
        assert_eq!(
            m.run(&format!("gcloud {bad} --format=json")).0,
            125,
            "{bad}"
        );
    }
    assert_eq!(m.log.lock().unwrap().len(), before);
}

#[test]
fn metadata_catalog_routes_only_known_resources() {
    let Some(m) = Mock::start("022-cloud-3") else {
        return;
    };
    for (args, expected) in [
        ("sql instances list", "db"),
        ("pubsub topics list", "topic"),
        ("pubsub subscriptions list", "sub"),
        ("secrets list --limit=2", "metadata"),
        ("secrets versions list data", "data/versions/1"),
        ("dns managed-zones list", "dev"),
        ("scheduler jobs list --location=west", "job"),
        ("services list", "api"),
        ("services list --enabled", "api"),
        ("services list --available", "api"),
        ("functions describe one --region=west", "one"),
        ("functions describe two --region=west", "two"),
    ] {
        let output = m.success(&format!("gcloud {args} --format=json"));
        assert!(output.contains(expected), "{args} {output}");
    }
    for resource in [
        "sql instances",
        "pubsub topics",
        "pubsub subscriptions",
        "secrets",
        "dns managed-zones",
        "scheduler jobs --location=west",
    ] {
        let cmd = format!("gcloud {resource} describe data --format=json");
        assert!(m.success(&cmd).contains("data"), "{cmd}");
    }
    for flag in ["", "--regions=west"] {
        let both = m.success(&format!("gcloud functions list {flag} --format=json"));
        assert!(both.find("two").unwrap() < both.find("one").unwrap());
    }
    for flag in ["--v2", "--limit=1"] {
        let second = m.success(&format!("gcloud functions list {flag} --format=json"));
        assert!(second.contains("two") && !second.contains("one"));
    }
    let (rc, out, err) = m.run("CLOUDSDK_AI_REGION=west gcloud ai models list --format=json");
    assert_eq!(rc, 0);
    assert!(out.contains("model") && err.starts_with("Using endpoint [http://127.0.0.1:"));
    let (rc, out, _) = m.run("gcloud functions list --regions=east --format=json");
    assert_eq!(rc, 125);
    assert!(
        out.is_empty(),
        "unreachable region must not be silently ignored"
    );

    let requests = m.log.lock().unwrap().clone();
    assert!(requests
        .iter()
        .all(|s| s.starts_with("GET ") && !s.contains(":access")));
    assert_eq!(
        requests
            .iter()
            .filter(|s| s.contains("filter=state%3AENABLED"))
            .count(),
        2
    );
    assert!(requests
        .iter()
        .any(|s| s.contains("/secrets?alt=json&pageSize=2 ")));
    for args in [
        "secrets versions access latest --secret=data",
        "secrets versions destroy latest --secret=data",
        "secrets describe ../private",
        "scheduler jobs list",
        "functions list --regions=west,east",
        "functions describe demo --region=../../west",
        "ai models list --region=west.example.invalid",
        "services list --available --enabled",
        "services enable compute.googleapis.com",
        "sql instances describe demo --limit=1",
        "pubsub subscriptions pull my-sub",
        "pubsub topics publish hello",
        "dns managed-zones delete demo",
    ] {
        assert_eq!(
            m.run(&format!("gcloud {args} --format=json")).0,
            125,
            "{args}"
        );
    }
    for s in [
        "CLOUDSDK_FUNCTIONS_GEN2=true gcloud functions list --format=json",
        "CLOUDSDK_COMPUTE_ZONE='../outside' gcloud compute instances describe vm --format=json",
        "CLOUDSDK_API_ENDPOINT_OVERRIDES_SQL=http://example.invalid gcloud sql instances list --format=json",
    ]{
        assert_eq!(m.run(s).0,125,"{s}");
    }
    assert_eq!(m.log.lock().unwrap().len(), requests.len());
}

#[test]
fn workspace_large_utf8_pages_and_lossless_fallback() {
    let Some(m) = Mock::start("022-unicode") else {
        return;
    };
    drive_cache(&m.dir);
    let result = m.success(r#"gws drive files list --params '{"pageSize":8}' --page-all"#);
    let name = "臺灣工作表".repeat(100_000);
    assert_eq!(
        result.len(),
        name.len() + "{\"files\":[{\"name\":\"\"}]}\n".len()
    );
    assert!(result.contains(&name));
    let (rc, out, _) = m.run(r#"gws drive files list --params '{"pageSize":9}'"#);
    assert_eq!(rc, 125);
    assert!(out.is_empty());
    assert_eq!(m.log.lock().unwrap().len(), 2);
}

#[test]
fn server_tables_and_jsonpath_across_continue_tokens() {
    let Some(m) = Mock::start("022-table") else {
        return;
    };
    assert_eq!(
        m.success("kubectl get pods"),
        "NAME     COUNT\nweb      2\nworker   1\n"
    );
    assert_eq!(
        m.success("kubectl get pod/web -o wide"),
        "NAME   COUNT   NODE\nweb    2       node-a\n"
    );
    assert_eq!(
        m.success("kubectl get po -A --no-headers -o wide"),
        "dev    web      2     node-a\nprod   worker   1     node-b\n"
    );
    assert_eq!(
        m.run("kubectl get pods -l empty"),
        (
            0,
            String::new(),
            "No resources found in team namespace.\n".into()
        )
    );
    assert_eq!(
        m.run("kubectl get pods -A -l empty"),
        (0, String::new(), "No resources found\n".into())
    );
    assert_eq!(
        m.success("kubectl get pods -n default -o 'jsonpath={.items[*].metadata.name}'"),
        "p1 p2"
    );
    let cmd =
        r#"kubectl get pods -n default -o 'jsonpath={range .items[*]}{.metadata.name}{"\n"}{end}'"#;
    assert_eq!(m.success(cmd), "p1\np2\n");
    assert_eq!(
        m.success("kubectl get pods -n default -o 'jsonpath-as-json={.items[*].metadata.name}'"),
        "[\n    \"p1\",\n    \"p2\"\n]\n"
    );
    let count = m.log.lock().unwrap().len();
    for bad in [
        "-o table",
        "-o jsonpath={..name}",
        "--output=go-template",
        "-o wide --watch",
        "--no-headers -o json",
    ] {
        assert_eq!(m.run(&format!("kubectl get pods {bad}")).0, 125, "{bad}");
    }
    let logs = m.log.lock().unwrap();
    assert_eq!(logs.len(), count);
    assert_eq!(logs.iter().filter(|r| r.contains("as=Table")).count(), 7);
    assert!(!logs
        .iter()
        .any(|r| r.starts_with("GET /api/v1 ") && r.contains("as=Table")));
}

#[test]
fn reflected_access_tokens_are_removed_before_formatting_errors() {
    let Some(m) = Mock::start("022-reflected") else {
        return;
    };
    drive_cache(&m.dir);
    for cmd in [
        "gcloud projects describe reflected --format=json",
        "gcloud container clusters list --project=reflected --format=json",
        "gcloud container node-pools list --cluster=reflected --zone=us-central1-a --format=json",
        "gsutil ls gs://reflected/",
        r#"gws drive files list --params '{"q":"reflected"}'"#,
    ] {
        let (rc, out, err) = m.run(&format!("GOOGLE_WORKSPACE_CLI_TOKEN=opaque-fixture-token CLOUDSDK_AUTH_ACCESS_TOKEN=opaque-fixture-token {cmd}"));
        assert_eq!(rc, 1, "{cmd} {err} {out}");
        assert!(
            !out.contains("opaque-fixture-token") && !err.contains("opaque-fixture-token"),
            "{cmd}"
        );
        assert!(
            out.contains("[REDACTED]") || err.contains("[REDACTED]"),
            "{cmd} {err} {out}"
        );
        if cmd.starts_with("gws ") {
            assert!(out.contains("invalid [REDACTED]"));
        }
    }
    assert_eq!(m.log.lock().unwrap().len(), 5);
    assert_eq!(
        m.success("CLOUDSDK_AUTH_ACCESS_TOKEN=opaque-fixture-token gcloud auth print-access-token"),
        "opaque-fixture-token\n"
    );
}

#[test]
fn kubernetes_groups_scope_and_selectors_survive_pagination() {
    let Some(m) = Mock::start("022-kube-groups") else {
        return;
    };
    assert_eq!(
        m.success("kubectl get cj -o name"),
        "cronjob.batch/batch-demo\n"
    );
    assert_eq!(
        m.success("kubectl get cronjobs.batch -o name"),
        "cronjob.batch/batch-demo\n"
    );
    let cls = m.success("kubectl get sc -o json");
    assert!(cls.contains(r#""kind": "StorageClass""#));
    assert!(cls.contains("storage.k8s.io/v1"));
    assert!(!cls.contains("namespace"));
    assert_eq!(
        m.success("kubectl get storageclass.storage.k8s.io -o name"),
        "storageclass.storage.k8s.io/standard\n"
    );
    let page = m.success("kubectl get pods -n default --show-managed-fields -o json -l app=demo --field-selector=metadata.name=p1 --chunk-size=2");
    assert!(page.contains("managedFields"));
    let no_limit = m.success("kubectl get po -n default -o name --chunk-size=0");
    assert_eq!(no_limit, "pod/p1\npod/p2\n");
    let log = m.log.lock().unwrap().clone();
    for req in [
        "GET /api/v1/namespaces/default/pods?fieldSelector=metadata.name%3Dp1&labelSelector=app%3Ddemo&limit=2 ",
        "GET /api/v1/namespaces/default/pods?continue=more%2B&fieldSelector=metadata.name%3Dp1&labelSelector=app%3Ddemo&limit=2 ",
        "GET /api/v1/namespaces/default/pods ",
        "GET /api/v1/namespaces/default/pods?continue=more%2B ",
    ] {
        assert!(log.iter().any(|r| r.starts_with(req)), "{req}");
    }
    for invalid in [
        "kubectl get job --output=json",
        "kubectl get cronjobs.batch/wrong -o json",
        "kubectl get secret -o json",
        "kubectl get .apps -o json",
        "kubectl get pods.v1 -o json",
        "kubectl get sc --chunk-size=01 -o json",
        "kubectl get pods/demo --field-selector=foo=bar -o name",
        "kubectl get po --show-managed-fields -o name",
    ] {
        assert_eq!(m.run(invalid).0, 125, "{invalid}");
    }
}

#[test]
fn kubernetes_logs_validate_container_and_namespace_before_reading_bytes() {
    let Some(m) = Mock::start("022-log") else {
        return;
    };
    let text = "第一行\n\nlast";
    assert_eq!(m.success("kubectl logs web"), text);
    assert_eq!(m.success("kubectl logs pods/web main -p --since=1h30m5s --tail 12 --limit-bytes=1024 --timestamps"),text);
    assert_eq!(
        m.success("kubectl logs pod/multi -c prep --prefix"),
        "[pod/multi/prep] 第一行\n[pod/multi/prep] \n[pod/multi/prep] last"
    );
    assert_eq!(m.success("kubectl logs chosen --since=0s --tail=0"), text);
    assert_eq!(
        m.run("kubectl logs multi"),
        (
            0,
            text.into(),
            "Defaulted container \"main\" out of: main, second, prep (init)\n".into()
        )
    );
    assert_eq!(m.run("kubectl logs multi --container invalid"),(1,String::new(),"error: container invalid is not valid for pod multi out of: main, second, prep (init)\n".into()));
    for cmd in [
        "kubectl logs transient",
        "kubectl logs bad",
        "kubectl logs other",
        "kubectl logs -f web",
        "kubectl logs web --tail=-1",
        "kubectl logs web --all-containers",
        "kubectl logs web -c x --container y",
        "kubectl logs -l app=demo",
    ] {
        assert_eq!(m.run(cmd).0, 125, "{cmd}");
    }
    let records = m.log.lock().unwrap().clone();
    let logs = records
        .iter()
        .filter_map(|r| {
            r.split_whitespace()
                .nth(1)?
                .strip_prefix("/api/v1/namespaces/team/pods/")
                .filter(|p| p.contains("/log?"))
        })
        .collect::<Vec<_>>();
    assert_eq!(logs, [
        "web/log?container=main",
        "web/log?container=main&limitBytes=1024&previous=true&sinceSeconds=5405&tailLines=12&timestamps=true",
        "multi/log?container=prep",
        "chosen/log?container=second&tailLines=0",
        "multi/log?container=main",
    ]);
    let stats = m.daemon.as_ref().unwrap().rpc(r#"{"op":"status"}"#);
    assert!(!stats.contains("第一行"));
}

#[test]
fn storage_wildcards_expand_only_verified_levels_and_keep_page_order() {
    let Some(m) = Mock::start("022-wild") else {
        return;
    };
    for cli in ["gsutil", "gcloud storage"] {
        for flag in ["", " -l"] {
            assert_eq!(m.success(&format!("{cli} ls{flag}")), "gs://a/\ngs://b/\n");
        }
        let ls = |key: &str| m.success(&format!("{cli} ls 'gs://globs/{key}'"));
        assert_eq!(ls("?.txt"), "gs://globs/a.txt\ngs://globs/報.txt\n");
        assert_eq!(ls("[ab].txt"), "gs://globs/a.txt\n");
        assert_eq!(ls("log*"), "gs://globs/logs/xyz.txt\n");
        assert_eq!(
            ls("*"),
            "gs://globs/a.txt\n\ngs://globs/logs/:\ngs://globs/logs/xyz.txt\ngs://globs/報.txt\n"
        );
        for pattern in ["**", "**/*.txt"] {
            assert_eq!(
                ls(pattern),
                "gs://globs/a.txt\ngs://globs/logs/xyz.txt\ngs://globs/報.txt\n"
            );
        }
        assert_eq!(ls("**/xyz.txt"), "gs://globs/logs/xyz.txt\n");
        let (code, out, err) = m.run(&format!("{cli} ls 'gs://globs/no*'"));
        assert_eq!(code, 1);
        assert!(out.is_empty());
        assert!(err.contains("matched no objects"));
    }
    assert_eq!(
        m.success("gsutil du -h 'gs://globs/log*'"),
        "1 KiB        gs://globs/logs/xyz.txt\n1 KiB        gs://globs/logs/\n"
    );
    let long = m.success("gcloud storage ls -l gs://example-bucket/");
    assert!(long.contains("TOTAL: 1 objects, 7 bytes (7.00B)"));
    assert!(long.contains(&format!("{:34}gs://example-bucket/demo/\n", "")));
    let detailed =
        m.success("gcloud storage ls --long --readable-sizes --recursive gs://example-bucket/");
    assert!(detailed.starts_with("gs://example-bucket/:\n     7.00B  "));
    assert!(detailed.contains("TOTAL: 3 objects, 21 bytes (21.00B)"));
    let seen = m.log.lock().unwrap().clone();
    assert!(seen
        .iter()
        .any(|r| r.contains("fields=items%2Fid") && r.contains("project=demo-proj")));
    assert!(seen
        .iter()
        .any(|r| r.contains("fields=items%2Fname") && r.contains("pageToken=next%2B%2F%3D")));
    for cmd in [
        "gcloud storage ls -lh gs://globs/",
        "gcloud storage ls -l --long gs://globs/",
        "gcloud storage ls -r",
        "gsutil ls 'gs://bad*/a'",
        "gsutil stat 'gs://globs/*'",
        "gsutil cat 'gs://globs/**'",
        "gsutil ls 'gs://globs/a*/subdir'",
    ] {
        assert_eq!(m.run(cmd).0, 125, "{cmd}");
    }
    assert_eq!(m.log.lock().unwrap().len(), seen.len());
}

#[test]
fn rpc_routes_honor_temporary_directories_and_reject_custom_transport() {
    let Some(a) = Mock::start("022-route-a") else {
        return;
    };
    let Some(b) = Mock::start("022-route-b") else {
        return;
    };
    drive_cache(&a.dir);
    for invoke in [
        "gcloud projects list --format=json",
        "gsutil ls gs://example-bucket/",
        "gws drive files list",
    ] {
        assert!(!a
            .success(&format!("RUSH_DAEMON_DIR={} {invoke}", b.dir.display()))
            .is_empty());
        assert!(a.log.lock().unwrap().is_empty());
    }
    assert_eq!(b.log.lock().unwrap().len(), 4);
    assert!(a
        .success("gcloud projects list --format=json")
        .contains("Example"));
    assert_eq!(a.log.lock().unwrap().len(), 1);
    let runtime = a.dir.join(format!("rush-{}", unsafe { libc::geteuid() }));
    fs::create_dir(&runtime).unwrap();
    let isolated = DaemonGuard::start(
        &runtime,
        &[("PATH", ""), ("RUSH_GCLOUD_API_BASE", "http://127.0.0.1:1")],
    );
    let temp = format!("RUSH_DAEMON_DIR='' TMPDIR={}/", a.dir.display());
    assert_eq!(
        a.success(&format!("{temp} gcloud auth print-access-token")),
        "ya29.fake_cloud\n"
    );
    isolated.stop();
    assert_eq!(
        a.run(&format!("{temp} gcloud auth print-access-token")).0,
        125
    );
    for cmd in [
        "http_proxy=http://127.0.0.1:1 gws drive files list",
        "HTTPS_PROXY=http://127.0.0.1:1 gcloud projects list --format=json",
        "ALL_PROXY=http://127.0.0.1:1 gsutil ls gs://example-bucket/",
        "SSL_CERT_FILE=custom kubectl get pods -n default -o name",
        "REQUESTS_CA_BUNDLE=custom gcloud config get project --bogus",
        "CURL_CA_BUNDLE=custom gsutil cat gs://example-bucket/example.txt",
        "KUBERC=preferences kubectl config current-context",
    ] {
        assert_eq!(a.run(cmd).0, 125, "{cmd}");
    }
    assert_eq!(
        a.success("HTTP_PROXY=http://127.0.0.1:1 gcloud config get project"),
        "demo-proj\n"
    );
    assert_eq!(
        a.success("SSL_CERT_FILE=custom kubectl config current-context"),
        "test\n"
    );
    fs::create_dir_all(a.dir.join(".kube")).unwrap();
    fs::write(a.dir.join(".kube/kuberc"), "kind: Preference\n").unwrap();
    assert_eq!(a.run("kubectl config current-context").0, 125);
    assert_eq!(
        a.success("KUBECTL_KUBERC=false kubectl config current-context"),
        "test\n"
    );
    assert_eq!(a.log.lock().unwrap().len(), 1);
    let proxy = DaemonGuard::start(
        &runtime,
        &[("PATH", ""), ("ALL_PROXY", "http://127.0.0.1:1")],
    );
    assert_eq!(
        a.run(&format!("{temp} gcloud auth print-access-token")).0,
        125
    );
    proxy.stop();
}

#[test]
fn sdk_default_table_yaml_and_custom_output_preferences() {
    let Some(m) = Mock::start("022-cloud-output") else {
        return;
    };
    assert_eq!(
        m.success("gcloud projects list"),
        "PROJECT_ID  NAME     PROJECT_NUMBER  ENVIRONMENT\nexample     Example\n"
    );
    assert_eq!(
        m.success("gcloud projects describe demo-proj"),
        "projectId: demo-proj\n"
    );
    assert_eq!(
        m.success("gcloud projects list --format='table[no-heading](projectId,name)'"),
        "example  Example\n"
    );
    assert_eq!(
        m.success("gcloud compute instances list --format='table(name)'"),
        "NAME\nA\nB\n"
    );
    assert_eq!(
        m.success("gcloud projects list --format=yaml"),
        "---\nname: Example\nprojectId: example\n"
    );
    assert_eq!(
        m.run("gcloud compute instances list --filter=name=absent"),
        (0, String::new(), "Listed 0 items.\n".into())
    );
    assert_eq!(
        m.run("gcloud compute instances list --filter=name=absent --format='table(name)'"),
        (0, String::new(), String::new())
    );
    let before = m.log.lock().unwrap().len();
    for unsupported in [
        "CLOUDSDK_CORE_FORMAT=value gcloud projects list",
        "CLOUDSDK_CORE_DEFAULT_FORMAT=csv gcloud projects list",
        "CLOUDSDK_CORE_LOG_HTTP=true gcloud projects list",
        "CLOUDSDK_CORE_USER_OUTPUT_ENABLED=false gcloud projects list",
        "CLOUDSDK_CORE_TRACE_TOKEN=redacted gcloud projects list",
        "gcloud projects list --format='table(name:sort=1)'",
        "gcloud compute instances list --flatten='networkInterfaces[]'",
        "gcloud projects list --format='yaml(name:label=title)'",
        "gcloud run services describe demo --region=us-central1",
    ] {
        assert_eq!(m.run(unsupported).0, 125, "{unsupported}");
    }
    assert_eq!(m.log.lock().unwrap().len(), before);
}

#[test]
fn bounded_descriptors_are_reused_across_pages_and_merged_stderr() {
    let Some(m) = Mock::start("022-fds") else {
        return;
    };
    let root = m.dir.join("capped");
    fs::create_dir(&root).unwrap();
    let config = fs::read_to_string(m.dir.join("kube")).unwrap();
    let base = config.split_once("server: ").unwrap().1.trim();
    let capped = DaemonGuard::start_limited(
        &root,
        &[
            ("RUSH_GCLOUD_API_BASE", base),
            ("RUSH_GWS_API_BASE", base),
            ("PATH", ""),
            ("NO_PROXY", "127.0.0.1"),
        ],
        Some(64),
    );
    drive_cache(&m.dir);
    let run = |cmd: &str| {
        m.client(rush_bin())
            .env("RUSH_DAEMON_DIR", &root)
            .args(["-c", cmd])
            .output()
            .unwrap()
    };
    // 96 iterations x (two pages + metadata + one data range). With even
    // one unreleased connection per iteration the low FD limit is exhausted.
    let output = run(r#"i=0
while [ "$i" -lt 96 ]; do
  gws drive files list --params '{"pageSize":2}' --page-all --page-delay=0 >/dev/null || exit 31
  gsutil cat gs://binary/tiny >/dev/null || exit 32
  i=$((i+1))
done
echo "$i""#);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"96\n");
    assert!(output.stderr.is_empty());
    assert_eq!(m.log.lock().unwrap().len(), 384);

    let cmd = "gcloud projects describe large-error --format=json";
    let direct = run(cmd);
    assert_eq!(direct.status.code(), Some(1));
    assert!(direct.stderr.len() > 128 * 1024);
    let piped = run(&format!("set -o pipefail; {cmd} 2>&1 | cat"));
    assert_eq!(piped.status.code(), Some(1));
    assert!(piped.stderr.is_empty());
    assert_eq!(piped.stdout.len(), direct.stderr.len());
    assert_eq!(piped.stdout, direct.stderr);
    assert!(capped.rpc(r#"{"op":"status"}"#).contains("\"ok\":true"));
    capped.stop();
}

#[test]
fn ctrl_c_during_gke_login_stops_the_group_before_discovery() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let Some(m) = Mock::start("022-gke-stop") else {
        return;
    };
    let sdk = m.dir.join("google-cloud-sdk/bin");
    fs::create_dir_all(&sdk).unwrap();
    let helper = sdk.join("gke-gcloud-auth-plugin");
    fs::write(
        &helper,
        r#"#!/bin/sh
test -n "$KUBERNETES_EXEC_INFO" || exit 2
echo "$$" >> plugin-started
exec /bin/sleep 8
"#,
    )
    .unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    let base = fs::read_to_string(m.dir.join("kube")).unwrap();
    let addr = base
        .split_once("server: ")
        .unwrap()
        .1
        .trim()
        .replace("http:", "https:");
    let config = format!(
        r#"apiVersion: v1
kind: Config
current-context: demo
contexts:
- name: demo
  context: {{cluster: cluster, user: user}}
clusters:
- name: cluster
  cluster:
    server: {addr}
users:
- name: user
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1
      command: {}
      provideClusterInfo: true
      interactiveMode: Never
"#,
        helper.display()
    );
    fs::write(m.dir.join("kube"), config).unwrap();
    let marker = m.dir.join("plugin-started");
    let mut child = m
        .client(rush_bin())
        .args(["-c", "kubectl get pods -o json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let group = child.id() as libc::pid_t;
    let end = Instant::now() + Duration::from_secs(3);
    let plugin = loop {
        if let Some(pid) = fs::read_to_string(&marker)
            .ok()
            .and_then(|s| s.trim().parse::<libc::pid_t>().ok())
        {
            break pid;
        }
        if Instant::now() >= end || child.try_wait().unwrap().is_some() {
            let _ = child.kill();
            let _ = child.wait();
            panic!("isolated GKE helper did not start");
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(unsafe { libc::getpgid(plugin) }, group);
    // As with terminal Ctrl-C, send SIGINT only to this test's new process
    // group. The runner and the simulated API server are outside the group.
    assert_eq!(unsafe { libc::kill(-group, libc::SIGINT) }, 0);
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.signal() == Some(libc::SIGINT) || result.status.code() == Some(130),
        "{result:?}"
    );
    assert!(result.stdout.is_empty());
    let end = Instant::now() + Duration::from_secs(2);
    while unsafe { libc::getpgid(plugin) } == group && Instant::now() < end {
        thread::sleep(Duration::from_millis(10));
    }
    assert_ne!(unsafe { libc::getpgid(plugin) }, group);
    assert_eq!(fs::read_to_string(marker).unwrap().lines().count(), 1);
    assert!(m.log.lock().unwrap().is_empty());
}

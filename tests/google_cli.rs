//! Offline differential tests for 022a/f/g. Native commands run with no
//! Google programs on PATH. Only the reference side may execute them.
mod common;
#[path = "google/entry.rs"]
mod entry;
use common::{Fixture, RUSH};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::{Command, Output};

const CORE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/google/core-gke"
);
const GOLD: &[u8] = include_bytes!("fixtures/google/core-gke/expected.yaml");
const CONFIG: &str = r#"apiVersion: v1
kind: Config
current-context: west
contexts:
- name: west
  context:
    user: example
    cluster: test
    namespace: team
- name: east
  context:
    user: example
    cluster: test
clusters:
- name: test
  cluster:
    server: https://example.invalid
users:
- name: example
  user:
    exec:
      command: never-run-this
      apiVersion: client.authentication.k8s.io/v1beta1
"#;

fn env(dir: &Path, bin: &str) -> Command {
    let mut c = common::command(bin);
    c.env_clear()
        .env("HOME", dir)
        .env("PWD", dir)
        .env("LC_ALL", "C")
        .env("KUBECONFIG", dir.join("config"))
        .env("CLOUDSDK_CONFIG", dir.join("sdk"))
        .env("RUSH_DAEMON_DIR", dir.join("daemon"))
        // Not a loopback address, so no gws request can leave the test.
        .env("RUSH_GWS_API_BASE", "refused")
        .current_dir(dir);
    if let Some(prof) = std::env::var_os("LLVM_PROFILE_FILE") {
        c.env("LLVM_PROFILE_FILE", prof);
    }
    c
}
fn native(dir: &Path) -> Command {
    let mut c = env(dir, RUSH);
    c.env("PATH", "").env("RUSH_TOOL_STRICT", "1");
    c
}

fn assert_native(dir: &Path, cmd: &str, expected: &[u8]) {
    let out = native(dir).args(["-c", cmd]).output().unwrap();
    assert!(out.status.success(), "{cmd}: {out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(expected),
        "{cmd}"
    );
    assert!(out.stderr.is_empty(), "{out:?}");
}

fn reference_path_without_gcloud(dir: &Path) -> (String, std::path::PathBuf) {
    let trap_dir = dir.join(".rush-test-google-trap");
    let log = trap_dir.join("trapped.log");
    fs::create_dir_all(&trap_dir).unwrap();
    for name in ["gcloud", "gsutil", "bq"] {
        let p = trap_dir.join(name);
        if !p.exists() {
            let script = format!(
                "#!/bin/sh\nprintf '%s %s\\n' \"$0\" \"$*\" >> '{}'\nprintf 'ERROR: non-stub %s executed during test\\n' \"$0\" >&2\nexit 99\n",
                log.display()
            );
            fs::write(&p, script).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let inherited = std::env::var("PATH").unwrap_or_default();
    let shim_dir = std::env::var("RUSH_SHIM_DIR").ok();
    let without_shims = common::without(
        &inherited,
        &common::shim_dirs(&inherited, shim_dir.as_deref()),
    );
    let safe: Vec<&str> = without_shims
        .split(':')
        .filter(|d| {
            !d.is_empty()
                && !["gcloud", "gsutil", "bq"]
                    .iter()
                    .any(|b| Path::new(d).join(b).exists())
        })
        .collect();
    let joined = if safe.is_empty() {
        trap_dir.display().to_string()
    } else {
        format!("{}:{}", trap_dir.display(), safe.join(":"))
    };
    (joined, log)
}

fn parity(dir: &Path, cmd: &str) {
    let mut args = cmd.split_ascii_whitespace();
    let bin = args.next().unwrap();
    assert!(
        !matches!(bin, "gcloud" | "gsutil" | "bq"),
        "reference parity must not invoke {bin} implicitly from PATH"
    );
    static TRAP_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = TRAP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let trap_fx = Fixture::new(&format!("022-trap-{seq}"));
    let (safe_path, trap_log) = reference_path_without_gcloud(&trap_fx.dir);
    for locale in ["C", "en_US.UTF-8"] {
        let mut real = env(dir, bin);
        let result = real
            .env("LC_ALL", locale)
            .env("PATH", &safe_path)
            .args(args.clone())
            .output();
        assert!(
            !trap_log.exists(),
            "reference {cmd} executed non-stub gcloud/gsutil/bq:\n{}",
            fs::read_to_string(&trap_log).unwrap_or_default()
        );
        let before = match result {
            Ok(o) => o,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                common::skipped(&format!("{bin} is not installed"));
                return;
            }
            Err(e) => panic!("reference {cmd}: {e}"),
        };
        let after = native(dir)
            .env("LC_ALL", locale)
            .args(["-c", cmd])
            .output()
            .unwrap();
        assert_ne!(after.status.code(), Some(125), "{cmd} fell back");
        assert_eq!(after, before, "{locale} {cmd}");
    }
}

#[test]
fn contexts_and_substitution() {
    let fx = Fixture::new("022-contexts");
    let dir = &fx.dir;
    fs::write(dir.join("config"), CONFIG).unwrap();
    assert_native(dir, "kubectl config get-contexts -o name", b"east\nwest\n");
    assert_native(dir, "echo \"$(kubectl config current-context)\"", b"west\n");
    assert_native(
        dir,
        "kubectl config current-context > out; read ctx < out; echo \"$ctx\"",
        b"west\n",
    );
    assert_native(
        dir,
        "echo \"$(gcloud config get-value project --project=inline)\"",
        b"inline\n",
    );
    for cmd in [
        "kubectl config current-context",
        "kubectl config get-contexts",
        "kubectl config get-contexts --no-headers",
        "kubectl config get-contexts east",
        "kubectl config get-contexts missing",
        "kubectl --kubeconfig=config config get-contexts -o name",
    ] {
        parity(dir, cmd)
    }
    fs::write(dir.join("second"),r#"{"apiVersion":"v1","kind":"Config","current-context":"elsewhere","contexts":[{"name":"new","context":{"cluster":"x"}}]}"#).unwrap();
    assert_native(
        dir,
        "KUBECONFIG=config:second kubectl config get-contexts --output=name",
        b"east\nnew\nwest\n",
    );
    assert_native(
        dir,
        "KUBECONFIG=config:second kubectl config current-context",
        b"west\n",
    );
    fs::write(dir.join("config"), "").unwrap();
    parity(dir, "kubectl config current-context");
    parity(dir, "kubectl config get-contexts");
}

#[test]
fn render_core_and_local_overlay() {
    for verb in ["kustomize build", "kubectl kustomize"] {
        assert_native(Path::new(CORE), verb, GOLD);
        parity(Path::new(CORE), &format!("{verb} ."));
    }
    let fx = Fixture::new("022-overlay");
    let dir = &fx.dir;
    fs::create_dir_all(dir.join("overlays/dev")).unwrap();
    fs::create_dir(dir.join("base")).unwrap();
    fs::write(
        dir.join("base/kustomization.yaml"),
        "resources: [objects.yaml]\n",
    )
    .unwrap();
    fs::write(
        dir.join("base/objects.yaml"),
        r#"apiVersion: apps/v1
kind: Deployment
metadata: {name: api}
spec:
  template:
    spec:
      initContainers:
      - image: setup:v1
        name: init
      containers:
      - name: web
        image: nginx:latest
        args: ["--foo", "ok"]
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: flags
data:
  count: '42'
  enabled: "true"
  value: 'a: b'
  msg: 'hello # world'  # comment
  apostrophe: 'it''s fine'
---
kind: Namespace
apiVersion: v1
metadata: {name: original}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("overlays/dev/kustomization.yml"),
        r#"resources:
  - ../../base
namespace: dev
images:
- name: nginx
  newName: registry.local:5555/sample
  newTag: "2.0"
- name: setup
  digest: sha256:abcdef
"#,
    )
    .unwrap();
    for verb in ["kustomize build", "kubectl kustomize"] {
        parity(dir, &format!("{verb} overlays/dev"));
    }
    let out = native(dir)
        .args(["-c", "kustomize build overlays/dev"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(
        s.contains("image: registry.local:5555/sample:2.0")
            && s.contains("image: setup@sha256:abcdef")
            && s.contains("namespace: dev"),
        "{s}"
    );
}

#[test]
fn preserve_command_resolution_and_safe_fallbacks() {
    let fx = Fixture::new("022-fallback");
    let dir = &fx.dir;
    fs::write(dir.join("config"), CONFIG).unwrap();
    for name in ["kubectl", "kustomize", "gws", "gcloud", "gsutil"] {
        let path = dir.join(name);
        fs::write(&path, "#!/bin/sh\nprintf 'wrapper %s\\n' \"$*\"\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    for cmd in [
        "gcloud config get project",
        "kubectl config current-context",
        "gws drive files list",
        "gsutil ls gs://bucket/",
        "kustomize build",
    ] {
        for call in [
            format!("PATH=. {cmd}"),
            format!("./{cmd}"),
            format!("RUSH_EXTERNAL=1 PATH=. {cmd}"),
        ] {
            let out = native(dir).args(["-c", &call]).output().unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                format!("wrapper {}\n", cmd.split_once(' ').map_or("", |v| v.1)),
                "{call}: {out:?}"
            );
        }
    }
    assert_native(
        dir,
        "kubectl() { echo func; }; kubectl config current-context",
        b"func\n",
    );
    // An empty PATH element searches cwd, so move the wrappers out of it.
    for name in ["kubectl", "kustomize", "gws", "gcloud", "gsutil"] {
        fs::rename(dir.join(name), dir.join("sub").join(name)).unwrap();
    }
    for cmd in [
        "kubectl apply -f private",
        "kubectl get pods -o json",
        "kubectl get secrets -o json",
        "kubectl get pods -o json --watch",
        "gcloud run deploy new",
        "gsutil cp a b",
        "gws gmail users messages send",
        "gws modelarmor +sanitize-prompt",
        "gws chat spaces messages create",
        "kustomize build --enable-helm",
        "kustomize build https://example.invalid/repo",
    ] {
        let out = native(dir).args(["-c", cmd]).output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{cmd}: {out:?}");
        assert!(out.stdout.is_empty());
    }
    for data in [
        "resources: [../f.txt]",
        "resources: [./]",
        "resources: [test.yaml]\npatches: []",
        "resources: [link.yaml]",
        "resources: &anchor []",
        "resources: [a]\nresources: [b]",
    ] {
        fs::write(dir.join("sub/kustomization.yaml"), data).unwrap();
        if !dir.join("sub/link.yaml").exists() {
            symlink("../f.txt", dir.join("sub/link.yaml")).unwrap();
        }
        let Output { status, stdout, .. } = native(dir)
            .args(["-c", "kustomize build sub"])
            .output()
            .unwrap();
        assert_eq!(status.code(), Some(125), "{data}");
        assert!(stdout.is_empty());
    }
}

#[test]
fn agent_and_shim_routes() {
    let fx = Fixture::new("022-entry");
    let dir = &fx.dir;
    fs::write(dir.join("config"), CONFIG).unwrap();
    let shim = dir.join("zsh");
    symlink(RUSH, &shim).unwrap();
    for (cmd, expected) in [
        ("kubectl config current-context", "west\n"),
        ("gcloud config get project --project=cli", "cli\n"),
    ] {
        let inv = entry::invocation(dir, cmd);
        for (binary, args) in [
            (RUSH, ["--agent-prefix", inv.as_str()]),
            (shim.to_str().unwrap(), ["-c", cmd]),
        ] {
            let out = env(dir, binary)
                .env("PATH", "/usr/bin:/bin")
                .env("RUSH_SHIM_DIR", dir)
                .env("RUSH_TOOL_STRICT", "1")
                .args(args)
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                expected,
                "{cmd} {binary} {out:?}"
            );
            assert!(out.status.success());
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn missing_daemon_falls_back_but_a_lost_reply_is_not_replayed() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    let fx = Fixture::new("022-rpc");
    let dir = &fx.dir;
    let daemon = dir.join("daemon");
    fs::create_dir(&daemon).unwrap();
    // The document is cached, and nothing listens where the request would go.
    let cache = dir.join(".config/gws/cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("drive_v3.json"), r#"{"name":"drive","version":"v3","rootUrl":"https://www.googleapis.com/","servicePath":"drive/v3/","resources":{"files":{"methods":{"list":{"httpMethod":"GET","path":"files"}}}}}"#).unwrap();
    let ask = || {
        native(dir)
            .env_remove("RUSH_TOOL_STRICT")
            .env("RUSH_GWS_API_BASE", "http://127.0.0.1:1")
            .env("GOOGLE_WORKSPACE_CLI_TOKEN", "synthetic")
            .args(["-c", "gws drive files list"])
            .output()
            .unwrap()
    };
    // Without a daemon the read is sent directly.
    let out = ask();
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    let Ok(listener) = UnixListener::bind(daemon.join("rpc.sock")) else {
        common::skipped("local sockets unavailable");
        return;
    };
    let worker = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let mut req = String::new();
        BufReader::new(socket).read_line(&mut req).unwrap();
        assert!(req.contains("/drive/v3/files"));
    });
    let out = ask();
    worker.join().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stderr, b"rush: incomplete daemon reply\n");
    assert!(out.stdout.is_empty());
}

#[test]
fn large_render_redirect_and_early_pipe_close() {
    let fx = Fixture::new("022-large");
    let dir = &fx.dir;
    fs::write(dir.join("Kustomization"), "resources: [large.yaml]").unwrap();
    // Exceed both the kernel pipe capacity and the 32 KiB head read-ahead.
    let docs = (0..5000)
        .map(|i| format!("apiVersion: v1\nkind: Service\nmetadata:\n  name: item-{i:04}\n"))
        .collect::<Vec<_>>()
        .join("---\n");
    fs::write(dir.join("large.yaml"), &docs).unwrap();
    assert_native(dir, "kustomize build", docs.as_bytes());
    let run = |s: &str| {
        native(dir)
            .env("PATH", "/usr/bin:/bin")
            .args(["-c", s])
            .output()
            .unwrap()
    };
    let out = run("kustomize build | cat");
    assert!(out.status.success(), "{:?}", out.stderr);
    assert_eq!(out.stdout.len(), docs.len());
    assert_eq!(out.stdout, docs.as_bytes());
    let out = run("kubectl kustomize | head -n 1");
    assert!(out.status.success());
    assert_eq!(out.stdout, b"apiVersion: v1\n");
    let out = run("set -o pipefail; kustomize build | head -n 1");
    assert_eq!(out.status.code(), Some(141), "{out:?}");
    let out = run("kubectl kustomize > built; echo done");
    assert_eq!(out.stdout, b"done\n");
    assert_eq!(fs::read(dir.join("built")).unwrap(), docs.as_bytes());
    assert_native(
        dir,
        "result=$(kustomize build); printf '%s\\n' \"$result\"",
        docs.as_bytes(),
    );
}

// Resource names, workload selectors, annotations and references must move
// together. Neither a dangling serviceName nor a stale secret is acceptable.
#[test]
fn overlay_names_labels_selectors_and_references() {
    let fx = Fixture::new("022-transform");
    let dir = &fx.dir;
    fs::write(
        dir.join("kustomization.yaml"),
        r#"apiVersion: kustomize.config.k8s.io/v1beta1
kind: Kustomization
namespace: demo
namePrefix: stage-
nameSuffix: -green
resources:
- resources.yaml
replicas:
- name: drill
  count: 2
labels:
- pairs:
    team: platform
  includeSelectors: true
- pairs:
    category: example
  includeTemplates: true
- pairs:
    revision: stable
commonAnnotations:
  ops: "yes"
images:
- name: core
  newName: registry.invalid/new
  newTag: v3
"#,
    )
    .unwrap();
    let cases = [
        (
            include_str!("fixtures/google/core-gke/resources.yaml"),
            &[
                "serviceName: stage-drill-headless-green",
                "replicas: 2",
                "image: registry.invalid/new:v3",
            ][..],
        ),
        (
            r#"apiVersion: v1
kind: ConfigMap
metadata: {name: cfg}
data:
  name: untouched
---
apiVersion: v1
kind: Secret
metadata: {name: secret}
---
apiVersion: v1
kind: ServiceAccount
metadata: {name: app}
imagePullSecrets: [{"name":"secret"}]
secrets: [{"name":"secret"}]
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: drill}
spec:
  template:
    spec:
      serviceAccountName: app
      imagePullSecrets:
      - name: secret
      containers:
      - name: web
        image: core
        envFrom:
        - configMapRef: {name: cfg}
        - secretRef: {name: secret}
      volumes:
      - name: v
        secret: {secretName: secret}
      - name: p
        projected:
          sources:
          - secret: {name: secret}
          - configMap: {name: cfg}
"#,
            &[
                "secretName: stage-secret-green",
                "name: stage-cfg-green",
                "serviceAccountName: stage-app-green",
                "name: untouched",
            ][..],
        ),
    ];
    for (docs, lines) in cases {
        fs::write(dir.join("resources.yaml"), docs).unwrap();
        let got = native(dir)
            .args(["-c", "kustomize build"])
            .output()
            .unwrap();
        assert!(got.status.success(), "{got:?}");
        let text = String::from_utf8(got.stdout).unwrap();
        for needle in lines {
            assert!(text.contains(needle), "{needle} missing: {text}");
        }
        assert!(text.contains("namespace: demo"));
        assert!(text.matches("team: platform").count() >= 4);
        assert!(
            text.matches("category: example").count() > text.matches("revision: stable").count()
        );
        parity(dir, "kustomize build .");
        parity(dir, "kubectl kustomize .");
    }
}

#[test]
fn local_gsutil_md5_requires_no_daemon_and_respects_progress() {
    let fx = Fixture::new("022-md5");
    let dir = &fx.dir;
    fs::write(dir.join("abc.bin"), b"abc").unwrap();
    assert_native(
        dir,
        "gsutil -q hash -m abc.bin",
        b"Hashes [base64] for abc.bin:\n\tHash (md5):\t\tkAFQmDzST7DWlj99KOF/cg==\n",
    );
    assert_native(
        dir,
        "gsutil -q hash -mh abc.bin",
        b"Hashes [hex] for abc.bin:\n\tHash (md5):\t\t900150983cd24fb0d6963f7d28e17f72\n",
    );
    let run = |cmd: &str| native(dir).args(["-c", cmd]).output().unwrap();
    let out = run("gsutil hash -m abc.bin");
    assert!(out.status.success());
    assert_eq!(out.stderr.len(), 245);
    assert!(String::from_utf8(out.stderr)
        .unwrap()
        .contains("objects/3.0 B."));
    fs::write(dir.join("empty"), b"").unwrap();
    let out = run("gsutil hash -h -m empty");
    assert_eq!(
        out.stdout,
        b"Hashes [hex] for empty:\n\tHash (md5):\t\td41d8cd98f00b204e9800998ecf8427e\n"
    );
    fs::write(dir.join("large"), vec![0; 1048577]).unwrap();
    for cmd in [
        "gsutil hash -m large",
        "gsutil hash -m .",
        "gsutil hash -m missing",
        "gsutil hash -c abc.bin",
        "gsutil hash abc.bin",
        "BOTO_CONFIG=special gsutil hash -m abc.bin",
    ] {
        let out = run(cmd);
        assert!(out.stdout.is_empty());
        assert_eq!(out.status.code(), Some(125), "{cmd}");
    }
}

#[test]
fn modern_patch_sources_are_atomic_and_rooted() {
    const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/google/patches");
    let dir = Path::new(DIR);
    let golden = include_bytes!("fixtures/google/patches/expected.yaml");
    for cmd in ["kustomize build .", "kubectl kustomize ."] {
        assert_native(dir, cmd, golden);
        parity(dir, cmd)
    }

    let fx = Fixture::new("022-patch-root");
    let dir = fx.dir.join("sub");
    fs::write(
        dir.join("deployment.yaml"),
        include_str!("fixtures/google/patches/deployment.yaml"),
    )
    .unwrap();
    fs::write(dir.join("bad.json"),r#"[{"op":"remove","path":"/spec/replicas"},{"op":"test","path":"/metadata/name","value":"other"}]"#).unwrap();
    symlink("../f.txt", dir.join("escape")).unwrap();
    for entry in [
        "path: ../f.txt",
        "path: /tmp/anything",
        "path: escape",
        "path: bad.json",
        "path: https://unknown.invalid/patches",
        "path: bad.json\n  patch: '[]'",
        "patch: '[]'",
        "patch: 3",
        "unknown: value",
    ] {
        fs::write(dir.join("kustomization.yaml"),format!("resources: [deployment.yaml]\npatches:\n- {entry}\n  target: {{name: web, kind: Deployment}}\n")).unwrap();
        let out = native(&dir)
            .args(["-c", "kustomize build"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(125), "{entry} {out:?}");
        assert!(out.stdout.is_empty(), "{entry}");
    }
}

#[test]
fn generated_configmaps_and_secrets_use_the_final_overlay_name() {
    let fixture = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/google/generators"
    ));
    let expected = include_bytes!("fixtures/google/generators/expected.yaml");
    for cmd in ["kustomize build .", "kubectl kustomize ."] {
        assert_native(fixture, cmd, expected);
        parity(fixture, cmd);
    }
    let fx = Fixture::new("022-generate");
    let dir = &fx.dir;
    fs::write(
        dir.join("sub/kustomization.yaml"),
        "configMapGenerator:\n- name: foo\n  literals: [abc=xyz]\n",
    )
    .unwrap();
    fs::write(
        dir.join("kustomization.yaml"),
        "resources: [sub]\nnamePrefix: p-\n",
    )
    .unwrap();
    assert_native(dir,"kustomize build .",b"apiVersion: v1\ndata:\n  abc: xyz\nkind: ConfigMap\nmetadata:\n  name: p-foo-m44bbmkgtt\n");
    parity(dir, "kustomize build .");
    fs::write(
        dir.join("kustomization.yaml"),
        r#"generatorOptions:
  disableNameSuffixHash: true
secretGenerator:
- name: testing
  namespace: dev
  type: Opaque
  literals: [sample=fake]
"#,
    )
    .unwrap();
    assert_native(dir,"kustomize build .",b"apiVersion: v1\ndata:\n  sample: ZmFrZQ==\nkind: Secret\nmetadata:\n  name: testing\n  namespace: dev\ntype: Opaque\n");
    parity(dir, "kubectl kustomize .");
    symlink("../f.txt", dir.join("sub/linked")).unwrap();
    fs::write(dir.join("sub/bad.env"), "USE_HOST_ENV\n").unwrap();
    for source in [
        "files: [linked]",
        "files: [../../outside]",
        "files: [https://example.invalid/x]",
        "literals: [duplicate=1, duplicate=2]",
        "envs: [bad.env]",
        "type: Unsupported",
        "behavior: merge",
        "literals: [unbound]",
    ] {
        fs::write(
            dir.join("sub/kustomization.yaml"),
            format!("configMapGenerator:\n- name: test\n  {source}\n"),
        )
        .unwrap();
        let out = native(dir)
            .args(["-c", "kustomize build sub"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(125), "{source} {out:?}");
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn mixed_resource_order_and_fixture_limits() {
    let fx = Fixture::new("022-order");
    let dir = &fx.dir;
    let manifest = dir.join("resources.yaml");
    let k = dir.join("kustomization.yaml");
    let mut docs = Vec::new();
    for (group,kinds) in [
        ("v1","PersistentVolumeClaim PersistentVolume Service ServiceAccount Pod Secret ConfigMap Namespace"),
        ("apps/v1","Deployment StatefulSet DaemonSet"),
        ("batch/v1","Job CronJob"),
        ("networking.k8s.io/v1","Ingress NetworkPolicy"),
        ("policy/v1","PodDisruptionBudget"),
        ("autoscaling/v2","HorizontalPodAutoscaler"),
        ("rbac.authorization.k8s.io/v1","Role ClusterRole"),
    ]{
        for kind in kinds.split_whitespace(){
            docs.push(format!("apiVersion: {group}\nkind: {kind}\nmetadata: {{name: resource}}\n"))
        }
    }
    fs::write(&manifest, docs.join("---\n")).unwrap();
    fs::write(&k, "resources: [resources.yaml]").unwrap();
    for cmd in ["kubectl kustomize .", "kustomize build ."] {
        parity(dir, cmd);
    }
    let build = || {
        native(dir)
            .args(["-c", "kustomize build ."])
            .output()
            .unwrap()
    };
    let types = String::from_utf8(build().stdout).unwrap();
    let kinds = types
        .lines()
        .filter_map(|s| s.strip_prefix("kind: "))
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(kinds,"Namespace ServiceAccount Role ClusterRole ConfigMap Secret Service PersistentVolume PersistentVolumeClaim Deployment StatefulSet CronJob PodDisruptionBudget DaemonSet HorizontalPodAutoscaler Job Ingress NetworkPolicy Pod");

    let shelved = || {
        let out = build();
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        assert!(out.stdout.is_empty());
    };
    fs::write(dir.join("Kustomization"), "resources: []").unwrap();
    shelved();
    fs::remove_file(dir.join("Kustomization")).unwrap();
    for config in [
        "apiVersion: unknown/v1\nresources: [resources.yaml]",
        "kind: Component\nresources: [resources.yaml]",
        "resources: [https://example.invalid/base]",
        "resources: [/etc/passwd]",
        "resources: []\npatches: {bad: input}",
    ] {
        fs::write(&k, config).unwrap();
        shelved();
    }
    let many = (0..100)
        .map(|n| format!("apiVersion: v1\nkind: Service\nmetadata: {{name: svc-{n}}}\n"))
        .collect::<Vec<_>>()
        .join("---\n");
    fs::write(&manifest, many).unwrap();
    fs::write(
        &k,
        format!(
            "resources: [resources.yaml]\ncommonAnnotations:\n  repeated: {}",
            "X".repeat(50000)
        ),
    )
    .unwrap();
    shelved();
    fs::write(
        &k,
        format!(
            "resources: [resources.yaml]\nnamePrefix: {}",
            "x".repeat(253)
        ),
    )
    .unwrap();
    shelved();
    fs::write(
        &manifest,
        r#"{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"demo"}}"#,
    )
    .unwrap();
    fs::write(&k, "resources: [resources.yaml]").unwrap();
    assert_native(
        dir,
        "kustomize build .",
        b"apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: demo\n",
    );
}

#[test]
fn workspace_method_schema_uses_a_fresh_disk_cache_without_auth() {
    use std::time::{Duration, SystemTime};
    let fx = Fixture::new("022-schema");
    let dir = &fx.dir;
    let cache = dir.join(".config/gws/cache");
    fs::create_dir_all(&cache).unwrap();
    let file = cache.join("drive_v3.json");
    let spec = r##"{
        "name":"drive","version":"v3","rootUrl":"https://www.googleapis.com/","baseUrl":"https://www.googleapis.com/drive/v3/",
        "schemas":{
        "File":{"type":"object","description":"A file","properties":{"id":{"type":"string","readOnly":true}}},
        "FileList":{"type":"object","description":"A page","properties":{
            "files":{"type":"array","readOnly":true,"items":{"$ref":"File"}},
            "nextPageToken":{"type":"string","description":"Continuation token"}
        }}},
        "resources":{"files":{"methods":{"list":{"id":"drive.files.list","httpMethod":"GET",
           "description":"List files","path":"files","parameterOrder":["pageSize"],
           "scopes":["https://www.googleapis.com/auth/drive.readonly"],
           "parameters":{"pageSize":{"type":"integer","location":"query","format":"int32","default":"100"},
               "labels":{"location":"query","enum":["alpha","beta"],"repeated":true,"deprecated":true}},
           "response":{"$ref":"FileList"}
        }}}}
    }"##;
    fs::write(&file, spec).unwrap();
    let run = |cmd: &str| native(dir).args(["-c", cmd]).output().unwrap();
    let cmd = "gws schema drive.files.list";
    let output = run(cmd);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    for field in [
        r#""required": false"#,
        r#""schemaRef": "FileList""#,
        r#""$ref": "File""#,
        r#""readOnly": true"#,
        r#""format": "int32""#,
        r#""repeated": true"#,
    ] {
        assert!(text.contains(field), "{text}");
    }
    parity(dir, cmd);
    for spec_cmd in [
        "gws schema drive.File",
        "gws schema drive.FileList",
        "gws schema drive.FileList --resolve-refs",
        "gws schema drive.files.list --resolve-refs",
    ] {
        parity(dir, spec_cmd);
        let out = run(spec_cmd);
        assert!(out.status.success(), "{out:?}");
        if spec_cmd.ends_with("--resolve-refs") {
            let text = String::from_utf8(out.stdout).unwrap();
            assert!(
                text.contains("A file")
                    && text.contains("A page")
                    && text.contains("\"$ref\": \"File\""),
                "{text}"
            );
        }
    }
    fs::write(
        &file,
        spec.replace("\"$ref\":\"File\"", "\"$ref\":\"FileList\""),
    )
    .unwrap();
    // A type which contains itself stays a reference.
    assert!(run("gws schema drive.FileList --resolve-refs")
        .status
        .success());
    fs::write(&file, spec).unwrap();
    for (missing, code) in [
        ("gws schema drive.FileMissing", 3),
        ("gws schema unverified.File", 3),
        ("gws schema drive.files.delete", 3),
        ("gws schema drive", 3),
    ] {
        assert_eq!(run(missing).status.code(), Some(code), "{missing}");
    }
    fs::File::open(&file)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(86401))
        .unwrap();
    assert_eq!(run(cmd).status.code(), Some(125));
    fs::write(&file, spec).unwrap();
    #[cfg(target_os = "macos")]
    {
        let legacy = dir.join("Library/Application Support/gws");
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::rename(dir.join(".config/gws"), &legacy).unwrap();
        fs::write(legacy.join("cache/drive_v3.json"), spec).unwrap();
        assert_native(dir, cmd, text.as_bytes());
    }
}

#[test]
fn snapshot_aliases_and_functions_take_priority_over_native_forms() {
    if !Path::new("/bin/zsh").is_file() {
        common::skipped("agent snapshot requires zsh");
        return;
    }
    let fx = Fixture::new("022-snapshot");
    let dir = &fx.dir;
    fs::write(dir.join("config"), CONFIG).unwrap();
    let cmd =
        "kubectl config current-context; echo \"$(gcloud config get project --project=inline)\"";
    let inv = entry::invocation(dir, cmd);
    fs::write(
        dir.join("shell-snapshots/snapshot-zsh-1-google.sh"),
        "# Snapshot file\nalias -- kubectl='echo intercepted'\ngcloud () {\n  echo function \"$@\"\n}\n",
    )
    .unwrap();
    let out = native(dir)
        .env("PATH", "/usr/bin:/bin")
        .args(["--agent-prefix", &inv])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        out.stdout,
        b"intercepted config current-context\nfunction config get project --project=inline\n"
    );
    assert!(out.stderr.is_empty(), "{out:?}");
}

#[test]
fn external_override_bypasses_native_direct_and_substitution_paths() {
    let fx = Fixture::new("022-external");
    let dir = &fx.dir;
    fs::write(dir.join("config"), CONFIG).unwrap();
    for cmd in [
        "kubectl config current-context > out",
        "ctx=$(kubectl config current-context) > out",
        "gcloud config get project --project=inline > out",
        "ctx=$(gcloud config get-value project --project=inline) > out",
    ] {
        let out = native(dir)
            .env("RUSH_EXTERNAL", "1")
            .args(["-c", cmd])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(127), "{cmd} {out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(fs::read(dir.join("out")).unwrap().is_empty());
    }
    assert_native(
        dir,
        "RUSH_EXTERNAL=0 kubectl config current-context",
        b"west\n",
    );
}

#[test]
fn sdk_reads_reject_invalid_profiles_without_selecting_a_different_account() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let fx = Fixture::new("022-ini");
    let dir = &fx.dir;
    let sdk = dir.join("sdk");
    let ini = sdk.join("configurations/config_default");
    let active = sdk.join("active_config");
    fs::create_dir_all(ini.parent().unwrap()).unwrap();
    let cmd = "gcloud config get-value project";
    let declines = || {
        let out = native(dir).args(["-c", cmd]).output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        assert!(out.stdout.is_empty());
    };
    for bad in [
        "unscoped=true",
        "[core]\nproject = ignored\n: missing-key",
        "[core]\nproject = a\nPROJECT=b",
        "[core]\nproject = a\n[core]\nproject=b",
        "[]\nproject = x",
        "[core \nproject=x",
        "[core]\nproject=a\n  continuation",
        "[core]\nproject=bad\0",
        "[core]\nproject=ignored\nmissing-equals",
    ] {
        fs::write(&ini, bad).unwrap();
        declines();
    }
    fs::write(&ini, vec![b' '; 1024 * 1024 + 1]).unwrap();
    declines();
    fs::write(&ini, "[core]\nproject = ok\n").unwrap();
    assert_native(dir, cmd, b"ok\n");
    for file in [active, ini] {
        if file.exists() {
            fs::remove_file(&file).unwrap();
        }
        let path = CString::new(file.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        declines();
        fs::remove_file(&file).unwrap();
    }
}

#[test]
fn components_and_replacements_use_the_parent_and_reject_partial_results() {
    let fixture = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/google/components"
    ));
    let expected = include_bytes!("fixtures/google/components/expected.yaml");
    for cmd in ["kustomize build .", "kubectl kustomize ."] {
        assert_native(fixture, cmd, expected);
        parity(fixture, cmd);
    }
    let fx = Fixture::new("022-component");
    let dir = fx.dir.join("sub");
    fs::create_dir_all(dir.join("settings")).unwrap();
    for name in [
        "workload.yaml",
        "settings/settings.yaml",
        "copy.yaml",
        "settings/kustomization.yaml",
    ] {
        fs::copy(fixture.join(name), dir.join(name)).unwrap();
    }
    let base = include_str!("fixtures/google/components/kustomization.yaml");
    let decline = |input: &str| {
        fs::write(dir.join("kustomization.yaml"), input).unwrap();
        let out = native(&dir)
            .args(["-c", "kustomize build ."])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(125), "{input}: {out:?}");
        assert!(out.stdout.is_empty(), "{input}");
    };
    symlink("../f.txt", dir.join("outside")).unwrap();
    for replacement in [
        base.replace("copy.yaml", "outside"),
        base.replace("copy.yaml", "../f.txt"),
        base.replace("copy.yaml", "https://example.invalid/patch"),
        base.replace("- settings\n", "- ..\n"),
        base.replace("- settings\n", "- /tmp\n"),
        base.replace("- settings\n", "- https://example.invalid/test\n"),
        base.replace("- settings\n", "- settings\n- settings\n"),
        base.replace("kind: Service", "kind: ServiceAccount"),
        base.replace("metadata.annotations.backend", "metadata.name"),
        base.replace("name=SERVICE", "name=.*"),
        base.replace("name=SERVICE", "name=absent"),
        base.replace("index: 1", "index: 5"),
        base.replace("create: true", "create: false"),
        base.replace("create: true", "create: true\n      encoding: base64"),
        base.replace("spec.replicas", "spec.template.spec.containers"),
        base.replace("spec.replicas", "spec.template.spec.containers.01.image"),
        base.replace("spec.replicas", "spec.template.spec.containers.0.unknown"),
    ] {
        decline(&replacement);
    }
    for bad in [
        "kind: Kustomization",
        "kind: Component",
        "apiVersion: kustomize.config.k8s.io/v1alpha1\nkind: Component\ncomponents: ['.']",
    ] {
        fs::write(dir.join("settings/kustomization.yaml"), bad).unwrap();
        decline(base);
    }
}

#[test]
fn unsupported_login_and_writes_run_one_external_command_even_with_compare() {
    let fx = Fixture::new("022-once");
    let dir = &fx.dir;
    let bin = dir.join("google-cloud-sdk/bin");
    let gws = dir.join(".config/gws");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&gws).unwrap();
    fs::write(
        gws.join("credentials.enc"),
        "synthetic-encrypted-placeholder",
    )
    .unwrap();
    fs::write(gws.join("token_cache.json"), "synthetic-private-cache").unwrap();
    let count = dir.join("launches");
    let compare = dir.join("compare.log");
    let trace = dir.join("trace");
    let marker = "private-fixture";
    for name in ["gcloud", "kubectl", "gsutil", "gws", "kustomize"] {
        let path = bin.join(name);
        fs::write(
            &path,
            r#"#!/bin/sh
echo running >> "$HOME/launches"
echo "$1"
echo "fixture returned a failure" >&2
exit 9
"#,
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let forms = [
        "gcloud run deploy private-fixture",
        "gcloud projects delete private-fixture",
        "gcloud projects add-iam-policy-binding private-fixture",
        "gcloud storage rm gs://private-fixture/key",
        "gsutil cp private-fixture gs://private-fixture/key",
        "gsutil -m rsync -r private-fixture gs://private-fixture/",
        "gsutil rm gs://private-fixture/key",
        // A write: a read would report the unreadable credentials itself and
        // keep them, instead of starting the original (issue #38).
        "gws drive files delete --params private-fixture",
        "gws gmail users messages send --json private-fixture",
        "gws sheets spreadsheets values update --json private-fixture",
        "gws drive permissions create --json private-fixture",
        "kubectl apply -f private-fixture",
        "kubectl patch deployment private-fixture",
        "kubectl scale deployment private-fixture",
        "kubectl delete pod private-fixture",
        "kubectl exec private-fixture -- echo test",
        "kubectl port-forward private-fixture 3000",
        "kustomize edit set namespace private-fixture",
    ];
    for (i, cmd) in forms.iter().enumerate() {
        let inv = entry::invocation(dir, cmd);
        fs::write(
            dir.join("shell-snapshots/snapshot-zsh-1-google.sh"),
            format!(
                "# Snapshot file\nexport PATH='{}:/usr/bin:/bin'\n",
                bin.display()
            ),
        )
        .unwrap();
        let first = cmd.split_whitespace().nth(1).unwrap();
        let out = env(dir, RUSH)
            .env("PATH", &bin)
            .env("RUSH_AGENT_COMPARE", "1")
            .env("RUSH_AGENT_COMPARE_LOG", &compare)
            .env("RUSH_AGENT_TRACE", &trace)
            .args(["--agent-prefix", &inv])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(9), "{cmd} {out:?}");
        assert_eq!(out.stdout, format!("{first}\n").as_bytes(), "{cmd}");
        assert_eq!(out.stderr, b"fixture returned a failure\n", "{cmd}");
        assert_eq!(
            fs::read_to_string(&count).unwrap().lines().count(),
            i + 1,
            "{cmd}"
        );
    }
    let log = fs::read_to_string(compare).unwrap();
    assert_eq!(log.matches("compare_skip").count(), forms.len(), "{log}");
    for data in [&log, &fs::read_to_string(trace).unwrap()] {
        assert!(!data.contains(marker));
        assert!(!data.contains("synthetic-private-cache"));
    }
    assert_eq!(
        fs::read_to_string(gws.join("credentials.enc")).unwrap(),
        "synthetic-encrypted-placeholder"
    );
    assert_eq!(
        fs::read_to_string(gws.join("token_cache.json")).unwrap(),
        "synthetic-private-cache"
    );
}

#[test]
fn kustomize_literal_blocks_binary_and_overlay_generators_are_byte_exact() {
    let root = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/google"
    ));
    for fixture in [
        "literal-blocks",
        "generator-binary",
        "generator-merge",
        "generator-replace",
        "generator-options",
    ] {
        let path = root.join(fixture);
        let expected = fs::read(path.join("expected.yaml")).unwrap();
        for cmd in ["kustomize build .", "kubectl kustomize ."] {
            assert_native(&path, cmd, &expected);
            parity(&path, cmd);
        }
    }
}

#[test]
fn generator_overlays_only_merge_a_single_supported_target() {
    let fx = Fixture::new("022-absorb");
    let dir = &fx.dir;
    let base="apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: example\n  labels: {stage: dev}\ndata:\n  one: abc\n  two: original\n";
    let generated = "configMapGenerator:\n- name: example\n  literals: [one=abc, two=original]\n";
    let change =
        "configMapGenerator:\n- name: example\n  behavior: merge\n  literals: [two=changed]\n";
    fs::write(dir.join("cm.yaml"), base).unwrap();
    fs::write(dir.join("bad.yaml"), base.replace("data:", "binaryData:")).unwrap();
    fs::write(dir.join("dup.yaml"), format!("{base}---\n{base}")).unwrap();
    fs::write(dir.join("nul"), b"foo\x00bar").unwrap();
    fs::write(dir.join("raw"), [255, 128, 254, 171]).unwrap();
    fs::write(dir.join("escape.dat"), [255, 128]).unwrap();
    symlink("../escape.dat", dir.join("sub/escaped")).unwrap();
    let disabled = "generatorOptions:\n  disableNameSuffixHash: true\n";
    for (base_layer, overlay) in [
        (String::new(), format!("resources: [cm.yaml]\n{change}")),
        (
            generated.to_string(),
            format!("resources: [sub]\n{disabled}{change}"),
        ),
        (
            format!("{disabled}{generated}"),
            format!("resources: [sub]\n{change}"),
        ),
    ] {
        fs::write(dir.join("sub/kustomization.yaml"), base_layer).unwrap();
        fs::write(dir.join("kustomization.yaml"), overlay).unwrap();
        let got = native(dir)
            .args(["-c", "kustomize build ."])
            .output()
            .unwrap();
        assert!(got.status.success(), "{got:?}");
        let rendered = String::from_utf8(got.stdout).unwrap();
        assert!(rendered.contains("one: abc\n  two: changed"));
        assert!(rendered.contains("name: example\n"));
        parity(dir, "kustomize build .");
        parity(dir, "kubectl kustomize .");
    }
    let root = dir.join("kustomization.yaml");
    for rejected in [
        format!("resources: [cm.yaml]\n{change}  namespace: other\n"),
        format!("resources: [dup.yaml]\n{change}"),
        format!("resources: [bad.yaml]\n{change}"),
        format!("resources: [cm.yaml]\n{}",change.replace("merge","create")),
        format!("resources: [cm.yaml]\n{}",change.replace("merge","unknown")),
        format!("resources: [cm.yaml]\n{change}  files: [raw]\n"),
        format!("resources: [cm.yaml]\n{change}  options: {{immutable: abc}}\n"),
        "resources: [cm.yaml]\nconfigMapGenerator:\n- name: test\n  files: [nul]\n".into(),
        "resources: [cm.yaml]\nconfigMapGenerator:\n- name: test\n  files: [raw]\n  literals: [raw=conflict]\n".into(),
        "resources: [cm.yaml]\nconfigMapGenerator:\n- name: test\n  files: [raw]\n  options: {unsupported: true}\n".into(),
    ]{
        fs::write(&root,&rejected).unwrap();
        let out=native(dir).args(["-c","kubectl kustomize ."]).output().unwrap();
        assert_eq!(out.status.code(),Some(125),"{rejected} {out:?}");
        assert!(out.stdout.is_empty(),"{rejected}");
    }
    for kind in ["secret", "configMap"] {
        fs::write(
            dir.join("sub/kustomization.yaml"),
            format!("{kind}Generator:\n- name: test\n  files: [escaped]\n"),
        )
        .unwrap();
        let out = native(dir)
            .args(["-c", "kustomize build sub"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(125));
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn literal_manifests_leave_unsupported_blocks_to_the_original_command() {
    let fx = Fixture::new("022-blocks");
    let dir = &fx.dir;
    fs::write(dir.join("kustomization.yaml"), "resources: [cm.yaml]\n").unwrap();
    let cm = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: config\ndata:\n  value: ";
    for raw in [
        "|2-\n    explicit\n",
        ">\n    fold\n    this\n",
        "|\n    under\n   indented\n",
        "|\n    extra \n",
        "|\n    x\n---\nkind: Unsupported\n",
    ] {
        fs::write(dir.join("cm.yaml"), format!("{cm}{raw}")).unwrap();
        let out = native(dir)
            .args(["-c", "kustomize build ."])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(125), "{raw} {out:?}");
        assert!(out.stdout.is_empty());
    }
    for raw in [
        "|\n    no-newline",
        "|-\n    single\n",
        "| # comment\n    first\n    second\n\n",
        "|+\n    first\n\n\n",
    ] {
        fs::write(dir.join("cm.yaml"), format!("{cm}{raw}")).unwrap();
        parity(dir, "kustomize build .");
    }
}

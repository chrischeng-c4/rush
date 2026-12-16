#!/usr/bin/env python3
"""Offline differential checks and microbenchmarks for Issue 022 (macOS).

Run cargo build --locked --release, then python3 scripts/google-cli-parity.py.
Use --samples N to alternate reference CLI and native Rush N times per form.
Each client gets an isolated HOME, fake identity and a local API. No Google
account or cluster is needed. Timings exclude the persistent daemon and mock.
"""
import argparse
import base64
import contextlib
import concurrent.futures
import difflib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import resource
import shlex
import shutil
import ssl
import statistics
import subprocess
import tempfile
import threading
import time
from urllib.parse import parse_qs, unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]
OVERLAY = ROOT / "tests/fixtures/google/core-gke"
PROJECT = dict(name="Example", projectId="example-project", projectNumber="42",
               lifecycleState="ACTIVE", labels={"foo": "yes"})
SERVICE = dict(apiVersion="serving.knative.dev/v1", kind="Service",
               metadata=dict(name="demo", namespace="42",
                             labels={"cloud.googleapis.com/location": "us-central1"}),
               spec=dict(template=dict(spec=dict(containers=[dict(image="test")]))),
               status=dict(url="https://test.invalid"))
OBJECT = dict(kind="storage#object", name="example.txt", bucket="example-bucket",
              storageClass="STANDARD", etag="YWJj", size="7", generation="42",
              metageneration="1", contentType="text/plain", crc32c="abcd",
              md5Hash="jn1r5p61iJnRHtwFHOHVvA==", metadata={"tag": "ok"},
              updated="2026-01-02T03:04:05.100Z", timeCreated="2026-01-02T03:04:05.100Z")
BUCKET = dict(name="example-bucket", location="US", locationType="multi-region",
              kind="storage#bucket", projectNumber="42", storageClass="STANDARD",
              metageneration="1", etag="abc", timeCreated=OBJECT["timeCreated"],
              updated="2026-01-02T03:04:05.450Z", labels={"a": "test"},
              iamConfiguration={"uniformBucketLevelAccess": {"enabled": True},
                                "publicAccessPrevention": "inherited"},
              versioning={"enabled": False}, softDeletePolicy={
                  "retentionDurationSeconds": "604800", "effectiveTime": OBJECT["updated"]})
METHODS = [
    ("drive.files.list", "v3", "drive/v3/files", {"pageSize": 10}),
    ("drive.files.get", "v3", "drive/v3/files/{fileId}", {"fileId": "abc"}),
    ("sheets.spreadsheets.get", "v4", "v4/spreadsheets/{spreadsheetId}", {"spreadsheetId": "ID"}),
    ("sheets.spreadsheets.values.get", "v4", "v4/spreadsheets/{spreadsheetId}/values/{range}",
     {"spreadsheetId": "ID", "range": "A1:B5"}),
    ("gmail.users.messages.list", "v1", "gmail/v1/users/{userId}/messages", {"userId": "me"}),
    ("gmail.users.messages.get", "v1", "gmail/v1/users/{userId}/messages/{id}", {"userId": "me", "id": "x"}),
    ("calendar.events.list", "v3", "calendar/v3/calendars/{calendarId}/events", {"calendarId": "primary"}),
]
RESOURCES = [("Pod", "pods"), ("Service", "services"), ("Namespace", "namespaces"),
             ("Deployment", "deployments")]


def response(path):
    if path == "/version":
        return dict(major="1", minor="36", gitVersion="v1.36.6")
    if path == "/api":
        return dict(kind="APIVersions", versions=["v1"], apiVersion="v1")
    if path == "/apis":
        version = dict(groupVersion="apps/v1", version="v1")
        group = dict(name="apps", versions=[version], preferredVersion=version)
        return dict(kind="APIGroupList", groups=[group], apiVersion="v1")
    if path in ("/api/v1", "/apis/apps/v1"):
        group = "apps/v1" if path.startswith("/apis/") else "v1"
        resources = [dict(name=p, kind=k, namespaced=k != "Namespace",
                          verbs=["get", "list"], singularName=k.lower())
                     for k, p in RESOURCES if (k == "Deployment") == (group == "apps/v1")]
        return dict(kind="APIResourceList", groupVersion=group, apiVersion="v1", resources=resources)
    if path.startswith(("/api/v1/", "/apis/apps/v1/")):
        kind = next(k for k, p in RESOURCES if path.endswith("/" + p))
        version = "apps/v1" if kind == "Deployment" else "v1"
        obj = dict(kind=kind, apiVersion=version,
                   metadata=dict(name="demo", namespace="default", managedFields=[dict(manager="test")]))
        return dict(kind=kind + "List", apiVersion=version,
                    metadata=dict(resourceVersion="222"), items=[obj])
    if path.endswith("/projects"):
        return dict(projects=[PROJECT])
    if path.endswith("/projects/example-project"):
        return PROJECT
    if path.endswith("/services"):
        return dict(items=[SERVICE], kind="ServiceList", apiVersion="serving.knative.dev/v1", metadata={})
    if path.endswith("/services/demo"):
        return SERVICE
    if path.endswith("/clusters/demo"):
        return dict(name="demo", zone="us-central1-a", nodeConfig={"machineType": "e2"}, status="RUNNING")
    if path.endswith("/clusters"):
        return dict(clusters=[dict(name="demo", zone="us-central1-a", status="RUNNING")])
    if path.endswith("/storage/v1/b"):
        return dict(items=[BUCKET])
    if path.endswith("/o"):
        return dict(items=[OBJECT], prefixes=["demo/", "xyz/"])
    if path.endswith("/o/example.txt"):
        return OBJECT
    for method, _, template, params in METHODS:
        if path == "/" + template.format(**params):
            return {"query": method, "items": [{"name": "報表", "id": "one"}]}
    raise ValueError(path)


class API(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        path = unquote(urlsplit(self.path).path)
        if path.startswith(("/api/", "/apis/apps/")) and self.headers.get("Authorization") != "Bearer kube-fixture":
            self.send_error(403)
            return
        query = parse_qs(urlsplit(self.path).query)
        status = 200
        try:
            if path.endswith("/o") and "prefix" in query:
                prefix = query["prefix"][0]
                if prefix in ("demo", "xyz"):
                    data = {"prefixes": [prefix + "/"]}
                elif prefix in ("demo/", "xyz/"):
                    data = {"items": [dict(OBJECT, name=prefix + "nested.txt", size="60183")]}
                else:
                    data = {}
            elif "/o/" in path and not path.endswith("/o/example.txt"):
                status = 404
                data = {"error": {"code": status, "message": "not found"}}
            else:
                data = response(path)
            if path == "/drive/v3/files" and "pageSize=2" in self.path:
                data = {"files": [{"id": "two"}]} if "pageToken=" in self.path else {
                    "files": [{"id": "one"}], "nextPageToken": "abc+/="}
        except (ValueError, StopIteration):
            self.send_error(404)
            return
        body = json.dumps(data).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


@contextlib.contextmanager
def serve(home, secure=False):
    with ThreadingHTTPServer(("127.0.0.1", 0), API) as server:
        if secure:
            # gsutil requires a TLS endpoint even in its emulator configuration.
            cert, key = home / "cert.pem", home / "key.pem"
            subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                            "-keyout", key, "-out", cert, "-days", "1", "-subj", "/CN=localhost",
                            "-addext", "subjectAltName=IP:127.0.0.1,DNS:localhost"],
                           check=True, capture_output=True)
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            ctx.load_cert_chain(cert, key)
            server.socket = ctx.wrap_socket(server.socket, server_side=True)
        t = threading.Thread(target=server.serve_forever, daemon=True)
        t.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            t.join()


def discovery(directory, base):
    docs = {}
    for method, version, path, params in METHODS:
        service, *levels, name = method.split(".")
        origin = service if service in ("gmail", "sheets") else "www"
        url = (base or f"https://{origin}.googleapis.com") + "/"
        doc = docs.setdefault(service, dict(name=service, version=version, rootUrl=url, baseUrl=url))
        node = doc
        for resource_name in levels:
            node = node.setdefault("resources", {}).setdefault(resource_name, {})
        fields = {}
        for key, value in params.items():
            required = "{" + key + "}" in path
            fields[key] = dict(location="path" if required else "query", required=required,
                               type="integer" if isinstance(value, int) else "string")
        node.setdefault("methods", {})[name] = dict(httpMethod="GET", path=path, id=method,
                                                    parameters=fields, scopes=["https://www.googleapis.com/auth/" + service])
    cache = directory / "cache"
    cache.mkdir(parents=True)
    for service, doc in docs.items():
        (cache / f"{service}_{doc['version']}.json").write_text(json.dumps(doc))


ERROR_CASES = [
    "gsutil stat gs://example-bucket/missing",
    "gsutil ls gs://example-bucket/empty/",
    "gcloud storage ls gs://example-bucket/empty/",
    "gcloud storage objects describe gs://example-bucket/missing --format=json",
    "kubectl config get-contexts missing",
]


def cases():
    for cmd in [
        "gcloud config get-value project",
        "gcloud projects list --format=json",
        "gcloud projects describe example-project --format=json",
        "gcloud run services list --format=json",
        "gcloud run services list --region=us-central1 --format=json",
        "gcloud run services describe demo --region=us-central1 --format=json",
        "gcloud container clusters list --format=json",
        "gcloud container clusters describe demo --zone=us-central1-a --format=json",
        "gcloud storage buckets list --format=json",
        "gcloud storage buckets list --raw --format=json",
        "gcloud storage ls gs://example-bucket/",
        "gcloud storage ls gs://example-bucket/demo/",
        "gcloud storage objects describe gs://example-bucket/example.txt --raw --format=json",
        "gcloud storage objects describe gs://example-bucket/example.txt#42 --format=json",
        "gcloud storage objects describe gs://example-bucket/example.txt --format=json",
        "gsutil ls gs://example-bucket/",
        "gsutil ls gs://example-bucket/demo/",
        "gsutil ls -l gs://example-bucket/",
        "gsutil ls -lh gs://example-bucket/example.txt",
        "gsutil ls -r gs://example-bucket/",
        "gsutil ls -lr gs://example-bucket/",
        "gsutil du gs://example-bucket/",
        "gsutil stat gs://example-bucket/example.txt",
        "gsutil stat gs://example-bucket/example.txt#42",
        "kubectl config current-context",
        "kubectl config get-contexts",
        "kubectl get pods -n default -o json",
        "kubectl get pods -o yaml",
        "kubectl get pods -l app=demo -o name",
        "kubectl get deployments -o name",
        "kubectl get namespaces -o yaml",
        "kubectl get services -o json",
        "kubectl get deployments -o json",
        "kubectl get namespaces -o json",
    ]:
        yield cmd.split()
    for method, _, _, params in METHODS:
        yield ["gws", *method.split("."), "--params", json.dumps(params)]
    yield ["gws", "drive", "files", "list", "--params", '{"pageSize":2}', "--page-all", "--page-delay", "0"]
    yield ["kubectl", "--kubeconfig=kube-plugin", "get", "pods", "-o", "json"]
    yield ["kustomize", "build", str(OVERLAY)]
    yield ["kubectl", "kustomize", str(OVERLAY)]


@contextlib.contextmanager
def fixture(home, rush, need_tls):
    with contextlib.ExitStack() as stack:
        port = stack.enter_context(serve(home))
        base = f"http://127.0.0.1:{port}"
        runtime = home / "run"
        runtime.mkdir(mode=0o700)
        env = dict(HOME=str(home), PATH=os.environ["PATH"], LC_ALL="C",
                   CLOUDSDK_CONFIG=str(home / "gcloud"), KUBECONFIG=str(home / "kube"),
                   CLOUDSDK_CORE_PROJECT="example-project", CLOUDSDK_CORE_ACCOUNT="test@example.invalid",
                   CLOUDSDK_CORE_DISABLE_PROMPTS="true", CLOUDSDK_COMPONENT_MANAGER_DISABLE_UPDATE_CHECK="true",
                   CLOUDSDK_CORE_DISABLE_USAGE_REPORTING="true", CLOUDSDK_AUTH_ACCESS_TOKEN="ya29.FAKE",
                   GCE_METADATA_HOST="127.0.0.1:1", GOOGLE_WORKSPACE_CLI_TOKEN="workspace-fixture",
                   GOOGLE_WORKSPACE_PROJECT_ID="example-project", RUSH_DAEMON_DIR=str(runtime),
                   http_proxy=base, https_proxy=base, no_proxy="127.0.0.1,localhost")
        # A fake, origin-restricted Discovery cache for each implementation.
        discovery(home / "reference", base)
        discovery(home / "native", None)
        cfg = {"apiVersion": "v1", "kind": "Config", "current-context": "demo",
               "contexts": [{"name": "demo", "context": {"cluster": "dev", "user": "demo"}}],
               "clusters": [{"name": "dev", "cluster": {"server": base}}],
               "users": [{"name": "demo", "user": {}}]}
        (home / "kube").write_text(json.dumps(cfg))
        native = dict(env, PATH="", RUSH_TOOL_STRICT="1", GOOGLE_WORKSPACE_CLI_CONFIG_DIR=str(home / "native"))
        daemon_env = dict(native, RUSH_GCLOUD_API_BASE=base, RUSH_GWS_API_BASE=base)
        with subprocess.Popen([rush, "--daemon", "--dir", runtime], env=daemon_env, cwd=home) as daemon:
            try:
                for _ in range(500):
                    if (runtime / "rpc.sock").exists():
                        break
                    if daemon.poll() is not None:
                        raise RuntimeError("test daemon exited")
                    time.sleep(0.01)
                else:
                    raise RuntimeError("test daemon unavailable")
                reference = dict(env, GOOGLE_WORKSPACE_CLI_CONFIG_DIR=str(home / "reference"))
                for service in ["RUN", "CLOUDRESOURCEMANAGER", "STORAGE", "CONTAINER", "SERVICEUSAGE", "COMPUTE"]:
                    reference["CLOUDSDK_API_ENDPOINT_OVERRIDES_" + service] = base + "/"
                # The official Cloud Run client prepends the region to the
                # host. Send this request through our loopback proxy as well.
                reference["no_proxy"] = "localhost"
                gs = dict(reference)
                if need_tls:
                    tls_port = stack.enter_context(serve(home, True))
                    # The same isolated TLS service validates kubectl's custom CA.
                    cfg["clusters"][0]["cluster"] = {
                        "server": f"https://127.0.0.1:{tls_port}",
                        "certificate-authority-data": base64.b64encode((home / "cert.pem").read_bytes()).decode(),
                    }
                    cfg["users"][0]["user"] = {"token": "kube-fixture"}
                    (home / "kube-tls").write_text(json.dumps(cfg))
                    plugin = home / "google-cloud-sdk/bin/gke-gcloud-auth-plugin"
                    plugin.parent.mkdir(parents=True)
                    exec_api = "client.authentication.k8s.io/v1beta1"
                    reply = json.dumps({"kind": "ExecCredential", "apiVersion": exec_api,
                                        "status": {"token": "kube-fixture", "expirationTimestamp": "2099-01-01T00:00:00Z"}})
                    plugin.write_text("#!/bin/sh\ntest -n \"$KUBERNETES_EXEC_INFO\" || exit 2\necho '" + reply + "'\n")
                    plugin.chmod(0o700)
                    cfg["users"][0]["user"] = {"exec": {"command": str(plugin), "apiVersion": exec_api,
                                                         "provideClusterInfo": True}}
                    (home / "kube-plugin").write_text(json.dumps(cfg))
                    (home / "boto").write_text(
                        f"[Credentials]\ngs_json_host = 127.0.0.1\ngs_json_port = {tls_port}\n"
                        f"[GSUtil]\ndefault_project_id = example-project\n[Boto]\n"
                        f"ca_certificates_file = {home}/cert.pem\nnum_retries = 0\n")
                    gs.update(BOTO_CONFIG=str(home / "boto"), CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE=str(home / "cert.pem"),
                              CLOUDSDK_CORE_PASS_CREDENTIALS_TO_GSUTIL="false", no_proxy="127.0.0.1,localhost")
                yield native, reference, gs, daemon.pid
            finally:
                daemon.terminate()


def sample(cmd, env):
    start = time.perf_counter()
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    result = subprocess.run(cmd, env=env, cwd=env["HOME"], capture_output=True, timeout=40)
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    wall = (time.perf_counter() - start) * 1000
    cpu = (after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime) * 1000
    return (result.returncode, result.stdout, result.stderr), (wall, cpu)


def peak_rss(cmd, env):
    # Use a separate run so time(1) overhead does not pollute CPU samples.
    report = Path(env["HOME"]) / "rss.txt"
    subprocess.run(["/usr/bin/time", "-l", "-o", report, *cmd], env=env, cwd=env["HOME"],
                   check=True, capture_output=True, timeout=45)
    line = next(line for line in report.read_text().splitlines() if "maximum resident set size" in line)
    return int(line.split()[0]) / 1024**2


def daemon_cost(pid):
    row = subprocess.check_output(["/bin/ps", "-o", "time=,rss=", "-p", str(pid)], text=True)
    cpu, rss = row.split()
    seconds = 0
    for component in cpu.split(":"):
        seconds = seconds * 60 + float(component)
    return seconds * 1000, int(rss) / 1024


def throughput(cmd, env, expected, workers):
    def one(_):
        result = subprocess.run(cmd, env=env, cwd=env["HOME"], capture_output=True, timeout=60)
        if (result.returncode, result.stdout, result.stderr) != expected:
            raise RuntimeError(f"concurrent result changed for {cmd}")
    count = workers * 3
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        start = time.perf_counter()
        list(pool.map(one, range(count)))
        return count / (time.perf_counter() - start)


def timing(samples):
    def metrics(values):
        return f"{statistics.median(values):.2f}/{sorted(values)[math.ceil(.95 * len(values))-1]:.2f}"
    return " ".join(metrics(values) for values in zip(*samples))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rush", type=Path, default=ROOT / "target/release/rush")
    parser.add_argument("--samples", type=int, default=0, help="pairs per case after correctness checks")
    parser.add_argument("--filter", default="", help="prefix of CLI command")
    parser.add_argument("--parallel", type=int, default=0, help="compare throughput with N concurrent clients")
    options = parser.parse_args()
    if options.samples < 0 or not 0 <= options.parallel <= 64:
        parser.error("samples must be nonnegative and parallelism 0 to 64")
    rush = options.rush.resolve(strict=True)
    selected = [args for args in cases() if shlex.join(args).startswith(options.filter)]
    selected += [cmd.split() for cmd in ERROR_CASES if cmd.startswith(options.filter)]
    if not selected:
        parser.error("no matching case")
    failed = checked = skipped = 0
    need_tls = any(a[0] in ("gsutil", "kubectl") and shutil.which(a[0]) for a in selected)
    with tempfile.TemporaryDirectory(prefix="r022-", dir="/tmp") as tmp:
        with fixture(Path(tmp), rush, need_tls) as (native, ref, gs, daemon_pid):
            for args in selected:
                label = shlex.join(args)
                if not shutil.which(args[0]):
                    print("SKIPPED", label, "(not installed)")
                    skipped += 1
                    continue
                source = gs if args[0] == "gsutil" else ref
                samples = [[], []]
                if args[0] == "kubectl" and need_tls:
                    source = dict(source, KUBECONFIG=str(Path(tmp) / "kube-tls"), no_proxy="127.0.0.1,localhost")
                    candidate = dict(native, KUBECONFIG=str(Path(tmp) / "kube-tls"))
                else:
                    candidate = native
                expected_code = 1 if label in ERROR_CASES else 0
                repeats = 0 if expected_code else options.samples
                for iteration in range(2 + repeats):
                    if iteration == 2:
                        daemon_start, _ = daemon_cost(daemon_pid)
                    locale = "en_US.UTF-8" if iteration == 1 else "C"
                    pair = [(args, dict(source, LC_ALL=locale)), ([rush, "-c", label], dict(candidate, LC_ALL=locale))]
                    outputs = [None, None]
                    for i in (range(2) if iteration % 2 == 0 else (1, 0)):
                        outputs[i], cost = sample(*pair[i])
                        if iteration >= 2:
                            samples[i].append(cost)
                    if outputs[0] != outputs[1] or outputs[0][0] != expected_code:
                        failed += 1
                        print("FAIL", label, locale, [x[0] for x in outputs])
                        for index in (1, 2):
                            texts = [x[index].decode(errors="replace").splitlines() for x in outputs]
                            print("\n".join(difflib.unified_diff(*texts, fromfile="CLI", tofile="rush"))[:1000])
                        break
                    checked += 1
                else:
                    detail = []
                    if expected_code:
                        detail.append("(expected error)")
                    if repeats:
                        daemon_end, daemon_rss = daemon_cost(daemon_pid)
                        detail.extend([f"wall-cpu(ms)={timing(values)}" for values in samples])
                        detail.append(f"daemon-cpu(ms)={(daemon_end-daemon_start)/options.samples:.2f}")
                        detail.append(f"daemon-rss(MiB)={daemon_rss:.2f}")
                        detail.extend([f"rss(MiB)={peak_rss(*v):.2f}" for v in pair])
                    if options.parallel and not expected_code:
                        detail.extend([f"calls/s={throughput(*v, outputs[0], options.parallel):.1f}" for v in pair])
                    print("PASS", label, *detail, flush=True)
    print(f"{checked} comparisons, {skipped} skipped forms, {failed} mismatches")
    return int(failed > 0 or checked == 0)


if __name__ == "__main__":
    raise SystemExit(main())

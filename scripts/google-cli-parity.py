#!/usr/bin/env python3
"""Offline differential checks and microbenchmarks for Issue 022 (macOS).

Run cargo build --locked --release, then python3 scripts/google-cli-parity.py.
Use --samples N to alternate reference CLI and native Rush N times per form.
Both clients use an isolated HOME, a fake identity and a local API. No Google
account or cluster is needed. Client CPU excludes the daemon and mock. The
daemon CPU and resident size are sampled independently.
"""
import argparse
import base64
import contextlib
import concurrent.futures
import csv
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
PROJECT = dict(name="測試部門", projectId="example-project", projectNumber="42",
               lifecycleState="ACTIVE", labels={"foo": "yes", "live": "false", "count": "123"})
SERVICE = dict(apiVersion="serving.knative.dev/v1", kind="Service",
               metadata=dict(name="demo", namespace="42",
                             annotations={"serving.knative.dev/lastModifier": "robot@example.invalid"},
                             labels={"cloud.googleapis.com/location": "us-central1"}),
               spec=dict(template=dict(spec=dict(containers=[dict(image="test")]))),
               status=dict(url="https://test.invalid", conditions=[dict(type="Ready", status="True",
                                                                     lastTransitionTime="2026-06-01T01:23:45.123456Z")]))
MEDIA = b"ab\x00\xffcd\n"
OBJECT = dict(kind="storage#object", name="example.txt", bucket="example-bucket",
              storageClass="STANDARD", etag="YWJj", size="7", generation="42",
              metageneration="1", contentType="text/plain", crc32c="hVUQ2Q==",
              md5Hash="6wqlFfvH3D3lChPdOrhg9A==", metadata={"tag": "ok"},
              updated="2026-01-02T03:04:05.100Z", timeCreated="2026-01-02T03:04:05.100Z")
BUCKET = dict(name="example-bucket", location="US", locationType="multi-region",
              kind="storage#bucket", projectNumber="42", storageClass="STANDARD",
              metageneration="1", etag="abc", timeCreated=OBJECT["timeCreated"],
              updated="2026-01-02T03:04:05.450Z", labels={"a": "test"},
              iamConfiguration={"uniformBucketLevelAccess": {"enabled": True},
                                "publicAccessPrevention": "inherited"},
              versioning={"enabled": False}, softDeletePolicy={
                  "retentionDurationSeconds": "604800", "effectiveTime": OBJECT["updated"]})
ZONE = "https://www.googleapis.com/compute/v1/projects/example-project/zones/us-central1-a"
INSTANCE = dict(selfLink=ZONE + "/instances/demo", name="demo", zone=ZONE, id="1234567890123456789",
                kind="compute#instance", machineType=ZONE + "/machineTypes/e2-medium", status="RUNNING",
                creationTimestamp="2026-12-12T03:04:05.123-07:00", labels={"env": "dev"},
                scheduling={"preemptible": True},
                networkInterfaces=[{"name": "nic0", "networkIP": "10.0.0.2",
                                    "accessConfigs": [{"type": "ONE_TO_ONE_NAT", "name": "External NAT",
                                                       "natIP": "192.0.2.1"}]}])
BUILD = dict(id="11111111-2222-3333-4444-555555555555", projectId="example-project", status="SUCCESS",
             createTime="2026-12-16T08:15:30.123Z", steps=[{"name": "step1"}], tags=["example"])
REPO = dict(name="projects/example-project/locations/us-central1/repositories/demo",
            format="DOCKER", description="sample", createTime="2026-01-02T03:04:05.123Z", sizeBytes="3456")
ACCOUNT = dict(name="projects/example-project/serviceAccounts/demo@example-project.iam.gserviceaccount.com",
               projectId="example-project", uniqueId="12345", displayName="Demo", disabled=False,
               email="demo@example-project.iam.gserviceaccount.com", oauth2ClientId="456")
ENTRY = dict(logName="projects/example-project/logs/example", timestamp="2026-12-16T03:04:05.234Z",
             severity="INFO", textPayload="hello", insertId="demo",
             resource={"type": "global", "labels": {"project_id": "example-project"}})
METHODS = json.loads((ROOT / "tests/fixtures/google/workspace/methods.json").read_text())
RESOURCES = [
    ("Pod", "pods", "po", "v1", True),
    ("Service", "services", "svc", "v1", True),
    ("Namespace", "namespaces", "ns", "v1", False),
    ("Deployment", "deployments", "deploy", "apps/v1", True),
    ("Node", "nodes", "no", "v1", False),
    ("ConfigMap", "configmaps", "cm", "v1", True),
    ("PersistentVolume", "persistentvolumes", "pv", "v1", False),
    ("PersistentVolumeClaim", "persistentvolumeclaims", "pvc", "v1", True),
    ("ServiceAccount", "serviceaccounts", "sa", "v1", True),
    ("StatefulSet", "statefulsets", "sts", "apps/v1", True),
    ("DaemonSet", "daemonsets", "ds", "apps/v1", True),
    ("ReplicaSet", "replicasets", "rs", "apps/v1", True),
    ("Job", "jobs", "", "batch/v1", True),
    ("CronJob", "cronjobs", "cj", "batch/v1", True),
    ("Ingress", "ingresses", "ing", "networking.k8s.io/v1", True),
    ("NetworkPolicy", "networkpolicies", "netpol", "networking.k8s.io/v1", True),
    ("PodDisruptionBudget", "poddisruptionbudgets", "pdb", "policy/v1", True),
    ("HorizontalPodAutoscaler", "horizontalpodautoscalers", "hpa", "autoscaling/v2", True),
    ("StorageClass", "storageclasses", "sc", "storage.k8s.io/v1", False),
    ("ResourceQuota", "resourcequotas", "quota", "v1", True),
    ("LimitRange", "limitranges", "limits", "v1", True),
    ("ReplicationController", "replicationcontrollers", "rc", "v1", True),
]
VERSIONS = sorted({r[3] for r in RESOURCES if r[3] != "v1"})
KUBE_APIS = {"/api/v1": "v1", **{"/apis/" + v: v for v in VERSIONS}}



RESOURCE = "projects/example-project"
REGION = RESOURCE + "/locations/us-central1"
METADATA = {
    "subscriptions": dict(name=RESOURCE + "/subscriptions/demo", topic=RESOURCE + "/topics/demo",
                          ackDeadlineSeconds=10),
    "topics": dict(name=RESOURCE + "/topics/demo", labels={"team": "test"}),
    "secrets": dict(name=RESOURCE + "/secrets/demo", createTime="2026-01-02T03:04:05.001Z",
                    replication={"automatic": {}}),
    "versions": dict(name=RESOURCE + "/secrets/demo/versions/1", state="ENABLED"),
    "managedZones": dict(name="demo", dnsName="example.invalid.", id="42", description="Sample",
                         visibility="public"),
    "jobs": dict(name=REGION + "/jobs/demo", state="ENABLED", schedule="0 7 * * *", timeZone="Etc/UTC"),
    "models": dict(name=REGION + "/models/42", displayName="Demo"),
}
SQL = dict(name="demo", project="example-project", region="us-central1", databaseVersion="POSTGRES_16",
           state="RUNNABLE", settings={"tier": "db-f1-micro"})
FUNCTION = dict(name=REGION + "/functions/demo", runtime="nodejs22", status="ACTIVE")
FUNCTION_V2 = dict(name=REGION + "/functions/api", environment="GEN_2", state="ACTIVE",
                   buildConfig={"runtime": "python311"}, serviceConfig={"uri": "https://example.invalid"})
SERVICE_USAGE = dict(name="projects/42/services/compute.googleapis.com", state="ENABLED", parent="projects/42",
                     config={"name": "compute.googleapis.com", "title": "Compute Engine API"})


def response(path):
    if path == "/version":
        return dict(major="1", minor="36", gitVersion="v1.36.6")
    if path == "/api":
        return dict(kind="APIVersions", versions=["v1"], apiVersion="v1")
    if path == "/apis":
        groups = []
        for api in VERSIONS:
            name, ver = api.split("/")
            version = dict(groupVersion=api, version=ver)
            groups.append(dict(name=name, versions=[version], preferredVersion=version))
        return dict(kind="APIGroupList", groups=groups, apiVersion="v1")
    if path in KUBE_APIS:
        group = KUBE_APIS[path]
        resources = [dict(name=p, kind=k, namespaced=ns, shortNames=[short] if short else [],
                          verbs=["get", "list"], singularName=k.lower())
                     for k, p, short, v, ns in RESOURCES if v == group]
        return dict(kind="APIResourceList", groupVersion=group, apiVersion="v1", resources=resources)
    if any(path.startswith(base + "/") for base in KUBE_APIS):
        short_path = path.removesuffix("/demo")
        kind, plural, _, version, namespaced = next(r for r in RESOURCES if short_path.endswith("/" + r[1]))
        base = "/api/v1" if version == "v1" else "/apis/" + version
        scope = "/namespaces/default" if namespaced and "/namespaces/default/" in path else ""
        if short_path != base + scope + "/" + plural:
            raise ValueError("invalid resource path")
        meta = dict(name="demo", managedFields=[dict(manager="test")])
        if namespaced:
            meta["namespace"] = "default"
        obj = dict(kind=kind, apiVersion=version, metadata=meta)
        if kind == "Pod":
            obj["spec"] = {"containers": [{"name": "web", "image": "nginx:demo"}]}
        if short_path != path:
            return obj
        return dict(kind=kind + "List", apiVersion=version,
                    metadata=dict(resourceVersion="222"), items=[obj])
    if path.startswith("/sql/v1beta4/projects/example-project/instances"):
        return SQL if path.endswith("/demo") else {"items": [SQL]}
    if path == "/v1/projects/example-project/services":
        return {"services": [SERVICE_USAGE]}
    if path == "/v1/projects/example-project/locations":
        return {"locations": [{"locationId": "us-central1", "name": REGION}]}
    if path.endswith("/functions"):
        return {"functions": [FUNCTION_V2 if path.startswith("/v2/") else FUNCTION]}
    if path.endswith("/functions/demo"):
        return FUNCTION
    for key, item in METADATA.items():
        if path.endswith("/" + key) and "/projects/example-project/" in path:
            return {key: [item]}
        if path.endswith("/" + key + "/demo"):
            return item
    if path.endswith("/aggregated/instances"):
        return {"kind": "compute#instanceAggregatedList", "items": {
            "zones/us-central1-a": {"instances": [INSTANCE, dict(INSTANCE, name="abc", selfLink=ZONE + "/instances/abc")]},
            "zones/us-west1-a": {"warning": {"code": "NO_RESULTS_ON_PAGE", "message": "none"}}
        }}
    if path.endswith("/instances"):
        return {"kind": "compute#instanceList", "items": [INSTANCE]}
    if path.endswith("/instances/demo"):
        return INSTANCE
    if path.endswith("/builds"):
        return {"builds": [BUILD]}
    if path.endswith("/builds/" + BUILD["id"]):
        return BUILD
    if path == "/v1beta2/projects/example-project/locations":
        return {"locations": [{"name": "projects/example-project/locations/us-central1",
                               "locationId": "us-central1", "displayName": "Iowa"}]}
    if path.endswith("/repositories"):
        return {"repositories": [REPO]}
    if path.endswith("/serviceAccounts"):
        return {"accounts": [ACCOUNT]}
    if path.endswith("/projects"):
        return dict(projects=[PROJECT, dict(PROJECT, projectId="abc", name="Z"), dict(PROJECT, projectId="last", name="A")])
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
    for method in METHODS:
        template = urlsplit(method["base"]).path + method["path"]
        if path == template.replace("{+", "{").format(**method["params"]):
            return {"query": method["method"], "items": [{"name": "報表", "id": "one"}]}
    raise ValueError(path)


def pod_table(empty=False):
    columns = [dict(name=name, type="string", format="name" if not i else "", priority=int(i >= 5))
               for i, name in enumerate(["Name", "Ready", "Status", "Restarts", "Age", "IP", "Node"])]
    rows = [dict(cells=[name, "1/1", "Running", "0", "1m", ip, "node-a"],
                 object=dict(kind="Pod", apiVersion="v1", metadata=dict(name=name, namespace="default")))
            for name, ip in [("first", "192.0.2.3"), ("secondpod", "192.0.2.4")]]
    return dict(kind="Table", apiVersion="meta.k8s.io/v1", metadata={"resourceVersion": "2"},
                columnDefinitions=columns, rows=[] if empty else rows)


class API(BaseHTTPRequestHandler):
    kube = None
    jsonpath = None
    cloud = None
    scenario = None
    observed = None

    def date_time_string(self, timestamp=None):
        # Resource Manager includes the response date in a 429 diagnostic.
        # Fix only the fixture clock, never normalize either CLI's output.
        if self.scenario and self.scenario.mode == "quota":
            return "Wed, 16 Dec 2026 10:11:12 GMT"
        return super().date_time_string(timestamp)

    def log_message(self, *_):
        pass

    def do_POST(self):
        if self.scenario and urlsplit(self.path).path == "/synthetic/token":
            self.rfile.read(int(self.headers["Content-Length"]))
            self.respond(200, dict(access_token="ya29.FAKE", token_type="Bearer", expires_in=3600))
            return
        if urlsplit(self.path).path != "/v2/entries:list":
            self.send_error(405)
            return
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if data.get("resourceNames") != ["projects/example-project"] or data.get("pageSize") not in (10, 1000):
            self.send_error(400)
            return
        if self.scenario:
            self.scenario.respond(self, lambda _: {"entries": [ENTRY]}, data)
            return
        self.respond(200, {"entries": [ENTRY]})

    def do_GET(self):
        path = unquote(urlsplit(self.path).path)
        if (any(path == b or path.startswith(b + "/") for b in KUBE_APIS) or path.startswith("/apis/metrics.k8s.io/")) and self.headers.get("Authorization") != "Bearer kube-fixture":
            self.send_error(403)
            return
        if self.scenario and path not in ("/version", "/api", "/apis", *KUBE_APIS):
            table = path.endswith("/pods") and "as=Table" in self.headers.get("Accept", "")
            self.scenario.respond(self, (lambda _: pod_table()) if table else response)
            return
        query = parse_qs(urlsplit(self.path).query)
        if path.startswith("/api/v1/namespaces/default/pods/") and path.endswith("/log"):
            body = "first line\n\n測試記錄\nlast".encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if path.endswith("/o/example.txt") and query.get("alt") == ["media"]:
            header = self.headers.get("Range", "")
            if not header.startswith("bytes="):
                self.send_error(416)
                return
            start, end = map(int, header[6:].split("-"))
            end = min(end, len(MEDIA) - 1)
            data = MEDIA[start:end + 1]
            self.send_response(206)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Content-Range", f"bytes {start}-{end}/{len(MEDIA)}")
            self.send_header("X-Goog-Generation", "42")
            self.end_headers()
            self.wfile.write(data)
            return
        status = 200
        try:
            if self.cloud:
                if self.observed is not None:
                    # Temporary test-only data. Only compare the request path
                    # and paging/filter parameters. Do not record credentials.
                    allowed = {"filter", "alt", "pageSize", "pageToken", "maxResults", "includeAllScopes"}
                    self.observed.append((path, {k: v for k, v in query.items() if k in allowed}))
                fixtures = dict(PROJECT=PROJECT, INSTANCE=INSTANCE, ZONE=ZONE, ACCOUNT=ACCOUNT, SERVICE=SERVICE)
                data = self.cloud.response(path, query, fixtures)
            elif path in ("/api/v1/namespaces/default/pods/multi", "/api/v1/namespaces/default/pods/selected"):
                data = response("/api/v1/namespaces/default/pods/demo")
                data["metadata"]["name"] = path.rsplit("/", 1)[-1]
                data["spec"]["containers"].append({"name": "watch", "image": "observer:dev"})
                data["spec"]["initContainers"] = [{"name": "init", "image": "setup"}]
                if path.endswith("/selected"):
                    data["metadata"]["annotations"] = {"kubectl.kubernetes.io/default-container": "watch"}
            elif path.endswith("/pods") and "as=Table" in self.headers.get("Accept", ""):
                data = pod_table(empty="labelSelector" in query)
            elif self.jsonpath and path in ("/api/v1/namespaces/default/pods", "/api/v1/namespaces/default/pods/api-0"):
                data = self.jsonpath.path_response(path)
            elif self.kube and (path == "/apis" or path.startswith(("/api/", "/apis/"))):
                data = self.kube.extra(path, response)
            elif path == "/storage/v1/b" and "fields" in query:
                data = {"items": [dict(BUCKET, id=BUCKET["name"])]}
            elif path == "/storage/v1/b/paged-bucket/o":
                flat = "delimiter" not in query
                prefix = query.get("prefix", [""])[0]
                def entry(n):
                    return dict(OBJECT, name=n, bucket="paged-bucket")
                if prefix == "folder/":
                    data = {"items": [entry("folder/record.txt")]}
                elif query.get("pageToken") == ["next+/="]:
                    data = {"items": [entry("z.txt")]}
                elif "pageToken" in query:
                    self.send_error(400)
                    return
                else:
                    data = {"items": [entry("a.txt")], "nextPageToken": "next+/="}
                    if flat:
                        data["items"].append(entry("folder/record.txt"))
                    else:
                        data["prefixes"] = ["folder/"]
            elif path == "/storage/v1/b/globs-bucket/o":
                prefix = query.get("prefix", [""])[0]
                names = ["a.txt", "afile", "alpha/1.txt", "alpha/nested/z.txt", "b.csv", "b.txt",
                         "logs/2026/december.txt", "logs/abc", "logs/demo.txt", "logs/nest.txt/out", "報.txt"]
                dirs, items = set(), []
                for name in names:
                    if not name.startswith(prefix):
                        continue
                    suffix = name[len(prefix):]
                    if "delimiter" in query and "/" in suffix:
                        dirs.add(prefix + suffix.split("/")[0] + "/")
                    else:
                        items.append(dict(OBJECT, name=name, bucket="globs-bucket"))
                data = {"items": items, "prefixes": sorted(dirs)}
            elif path.endswith("/o") and "prefix" in query:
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
            if path == "/drive/v3/files" and "pageSize=3" in self.path:
                data = {"kind": "drive#fileList", "files": [
                    {"id": "one", "name": '報表, "一"', "labels": {"type": "Demo"}, "level": 1},
                    {"id": "two", "name": "多行\n資料", "ok": True, "notes": None},
                    {"id": "three", "name": "名稱" * 40, "tags": ["a", "b"]},
                ]}
            if path == "/drive/v3/files" and "pageSize=2" in self.path:
                data = {"files": [{"id": "two"}]} if "pageToken=" in self.path else {
                    "files": [{"id": "one"}], "nextPageToken": "abc+/="}
        except (ValueError, StopIteration, KeyError):
            self.send_error(404)
            return
        self.respond(status, data)

    def respond(self, status, data):
        self.respond_bytes(status, json.dumps(data).encode())

    def respond_bytes(self, status, body):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class LocalServer(ThreadingHTTPServer):
    # client-go discovers all API groups concurrently. The default five
    # pending requests are insufficient while the TLS handshake is in flight.
    request_queue_size = 128


@contextlib.contextmanager
def serve(home, secure=False):
    with LocalServer(("127.0.0.1", 0), API) as server:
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
    for row in METHODS:
        service, version, path = row["service"], row["version"], row["path"]
        _, *levels, name = row["method"].split(".")
        url = base + urlsplit(row["base"]).path if base else row["base"]
        root = (base or "https://" + urlsplit(row["base"]).netloc) + "/"
        doc = docs.setdefault(service, dict(name=service, version=version, rootUrl=root, baseUrl=url))
        if service == "drive":
            doc["schemas"] = {
                "FileList": dict(type="object", properties={"files": {"type": "array", "items": {"$ref": "File"}}}),
                "File": dict(type="object", properties={"id": {"type": "string", "readOnly": True},
                                                        "owner": {"$ref": "User", "description": "Owner"}}),
                "User": dict(type="object", description="Account", properties={"displayName": {"type": "string"}}),
            }
        node = doc
        for resource_name in levels:
            node = node.setdefault("resources", {}).setdefault(resource_name, {})
        fields = {}
        for key, value in row["params"].items():
            required = "{" + key + "}" in path.replace("{+", "{")
            fields[key] = dict(location="path" if required else "query", required=required,
                               type="integer" if isinstance(value, int) else "string")
        info = dict(httpMethod="GET", path=path, id=row["method"], parameters=fields,
                    scopes=[row["scope"]])
        if row["method"] == "drive.files.list":
            info["response"] = {"$ref": "FileList"}
        if "flatPath" in row:
            info["flatPath"] = row["flatPath"]
        node.setdefault("methods", {})[name] = info
    cache = directory / "cache"
    cache.mkdir(parents=True)
    for service, doc in docs.items():
        (cache / f"{service}_{doc['version']}.json").write_text(json.dumps(doc))


ERROR_CASES = [
    "gsutil stat gs://example-bucket/missing",
    "gsutil cat gs://example-bucket/missing",
    "gsutil ls gs://example-bucket/empty/",
    "gsutil ls gs://globs-bucket/no-*",
    "gsutil du gs://globs-bucket/no-*",
    "gcloud storage ls gs://globs-bucket/no-*",
    "gcloud storage ls gs://example-bucket/empty/",
    "gcloud storage objects describe gs://example-bucket/missing --format=json",
    "kubectl config get-contexts missing",
    "kubectl logs multi -c invalid",
]


def cases():
    for cmd in [
        "gcloud config get-value project",
        "gcloud projects list",
        "gcloud projects list --limit=1",
        "gcloud projects describe example-project",
        "gcloud run services list",
        "gcloud run services list --region=us-central1",
        "gcloud container clusters describe demo --zone=us-central1-a",
        "gcloud compute instances list",
        "gcloud compute instances describe demo --zone=us-central1-a",
        "gcloud iam service-accounts list",
        "gcloud services list",
        "gcloud services list --available",
        "gcloud projects list --format=yaml",
        "gcloud compute instances list --format=table(name,zone.basename(),status)",
        "gcloud run services list --format=table(metadata.name,status.url)",
        "gcloud projects list --sort-by=~projectId",
        "gcloud projects list --limit=2 --sort-by=~name",
        "gcloud projects list --format=table(name,projectId,projectNumber)",
        "gcloud projects list --format=table(projectNumber,name)",
        "gcloud projects list --format=table(unknown,name,foo)",
        "gcloud projects list --format=table(name)",
        "gcloud projects list --format=table[no-heading](name)",
        "gcloud projects list --format=value(projectId,name)",
        "gcloud projects list --format=table(labels.foo,name,projectId)",
        "gcloud projects list --format=table(projectId) --limit=2",
        "gcloud projects list --format=table(projectId,name) --sort-by=~projectId",
        "gcloud projects describe example-project --format=table(projectId,name)",
        "gcloud compute instances list --format=table(name,status) --filter=status=STOPPED",
        "gcloud compute instances list --filter=status=STOPPED",
        "gcloud compute instances list --format=table[no-heading](name,unknown,zone.basename(),status)",
        "gcloud run services list --format=table(metadata.name,metadata.namespace,status.url)",
        "gcloud services list --enabled",
        "gcloud iam service-accounts list --format=table(displayName,email,disabled)",
        "gcloud iam service-accounts list --filter=disabled=true",
        "gcloud projects list --format=table(projectId:label=PROJECT,name:label=DISPLAY)",
        "gcloud projects list --format=yaml(projectId,name)",
        "gcloud run services list --format=yaml",
        "gcloud run services describe demo --region=us-central1 --format=yaml",
        "gcloud container clusters list --format=table(name,location,status)",
        "gcloud services list --format=table(config.name,config.title)",
        "gcloud run services list --filter=metadata.name=missing",
        "gcloud compute instances list --format=yaml --filter=status=STOPPED",
        "gcloud compute instances list --format=table(name,zone.basename(),networkInterfaces[0].networkIP)",
        "gcloud run services list --project=example-project --format=table(metadata.name,status.url)",
        "gcloud projects list --format=value(projectId)",
        "gcloud projects list --format=value(projectId,name,labels.foo,none)",
        "gcloud projects list --format=json(projectId,name)",
        "gcloud projects list --sort-by=projectId --limit=2 --format=json",
        "gcloud projects list --sort-by=~projectId --limit=2 --format=value(projectId)",
        "gcloud compute instances list --format=value(name,zone.basename(),status)",
        "gcloud compute instances list --format=json --filter=status=RUNNING",
        "gcloud compute instances list --sort-by=name --limit=1 --format=value(name)",
        "gcloud compute instances list --flatten=networkInterfaces[] --format=value(name,networkInterfaces.networkIP)",
        "gcloud projects describe example-project --format=value(name)",
        "gcloud run services list --format=value(metadata.name,status.url)",
        "gcloud run services describe demo --region=us-central1 --format=value(status.url)",
        "gcloud logging read severity=INFO --format=value(textPayload)",
        "gcloud iam service-accounts list --format=value(email)",
        "gcloud iam service-accounts list --filter=disabled=false --format=json",
        "gcloud run services list --format=json(metadata.name,status.url)",
        "gcloud compute instances list --filter=status=STOPPED --format=json",
        "gcloud compute instances list --filter=name=abc --format=value(name) --limit=1",
        "gcloud iam service-accounts list --filter=disabled=true --format=json",
        "gcloud projects list --format=json(abc,labels.foo,projectId)",
        "gcloud compute instances list --format=value(networkInterfaces[0].networkIP)",
        "gcloud iam service-accounts list --format=value(disabled,unknown)",
        "gcloud run services list --filter=metadata.name=other --format=value(metadata.name)",
        "gcloud projects list --format=value(none)",
        "gcloud projects list --format=csv(projectId,name)",
        "gcloud projects list --format=csv[no-heading](projectId,name)",
        "gcloud projects list --format=value(projectId) --sort-by=~projectId",
        "gcloud projects list --format=json",
        "gcloud projects describe example-project --format=json",
        "gcloud run services list --format=json",
        "gcloud run services list --region=us-central1 --format=json",
        "gcloud run services describe demo --region=us-central1 --format=json",
        "gcloud container clusters list --format=json",
        "gcloud container clusters describe demo --zone=us-central1-a --format=json",
        "gcloud compute instances list --format=json",
        "gcloud compute instances list --zones=us-central1-a --format=json",
        "gcloud compute instances describe demo --zone=us-central1-a --format=json",
        "gcloud builds list --format=json",
        "gcloud builds list --region=us-central1 --format=json",
        "gcloud builds describe 11111111-2222-3333-4444-555555555555 --format=json",
        "gcloud artifacts repositories list --location=us-central1 --format=json",
        "gcloud artifacts repositories list --format=json",
        "gcloud iam service-accounts list --format=json",
        "gcloud logging read severity=INFO --limit=10 --format=json",
        "gcloud logging read timestamp>=2026-12-16T00:00:00Z --format=json",
        "gcloud compute instances list --limit=1 --format=json",
        "gcloud logging read severity=INFO --order=asc --format=json",
        "gcloud sql instances list --format=json",
        "gcloud sql instances describe demo --format=json",
        "gcloud pubsub topics list --format=json",
        "gcloud pubsub subscriptions list --format=json",
        "gcloud pubsub topics describe demo --format=json",
        "gcloud pubsub subscriptions describe demo --format=json",
        "gcloud functions list --format=json",
        "gcloud functions describe demo --region=us-central1 --format=json",
        "gcloud secrets list --format=json",
        "gcloud secrets describe demo --format=json",
        "gcloud secrets versions list demo --format=json",
        "gcloud dns managed-zones list --format=json",
        "gcloud dns managed-zones describe demo --format=json",
        "gcloud scheduler jobs list --location=us-central1 --format=json",
        "gcloud scheduler jobs describe demo --location=us-central1 --format=json",
        "gcloud ai models list --region=us-central1 --format=json",
        "gcloud services list --enabled --format=json",
        "gcloud services list --format=json",
        "gcloud functions list --regions=us-central1 --format=json",
        "gcloud functions list --v2 --format=json",
        "gcloud services list --available --format=json",
        "gcloud storage buckets list --format=json",
        "gcloud storage buckets list --raw --format=json",
        "gcloud storage ls",
        "gcloud storage ls -l",
        "gcloud storage ls -l gs://example-bucket/",
        "gcloud storage ls -r gs://example-bucket/",
        "gcloud storage ls -l --recursive gs://example-bucket/",
        "gcloud storage ls --long --readable-sizes gs://example-bucket/demo/",
        "gcloud storage ls --long -r --readable-sizes gs://example-bucket/",
        "gcloud storage ls gs://example-bucket/",
        "gcloud storage ls gs://example-bucket/demo/",
        "gcloud storage objects describe gs://example-bucket/example.txt --raw --format=json",
        "gcloud storage objects describe gs://example-bucket/example.txt#42 --format=json",
        "gcloud storage objects describe gs://example-bucket/example.txt --format=json",
        "gsutil hash -m hash-test.bin",
        "gsutil hash -m -h hash-empty.bin",
        "gsutil -q hash -m hash-quiet.bin",
        "gsutil ls",
        "gsutil ls -l",
        "gsutil du -h gs://example-bucket/",
        "gsutil ls gs://example-bucket/",
        "gsutil ls gs://example-bucket/demo/",
        "gsutil ls -l gs://example-bucket/",
        "gsutil ls -lh gs://example-bucket/example.txt",
        "gsutil ls -r gs://example-bucket/",
        "gsutil ls -lr gs://example-bucket/",
        "gsutil du gs://example-bucket/",
        "gsutil stat gs://example-bucket/example.txt",
        "gsutil cat gs://example-bucket/example.txt",
        "gsutil cat -h gs://example-bucket/example.txt",
        "gsutil cat -r 2-4 gs://example-bucket/example.txt",
        "gsutil cat -r 4- gs://example-bucket/example.txt",
        "gsutil cat -r -3 gs://example-bucket/example.txt",
        "gsutil cat -r 99- gs://example-bucket/example.txt",
        "gsutil cat gs://example-bucket/example.txt#42",
        "gsutil stat gs://example-bucket/example.txt#42",
        "kubectl config current-context",
        "kubectl config get-contexts",
        "kubectl get pods -n default -o json",
        "kubectl get pods",
        "kubectl get pods -o wide",
        "kubectl get pods -A -o wide",
        "kubectl get pods -l app=absent",
        "kubectl get pods -l app=absent -A",
        "kubectl get pods -o wide --no-headers",
        "kubectl get pods -o jsonpath={.items[*].metadata.name}",
        "kubectl get pods -o jsonpath={.items[*].spec.containers[*].image}",
        "kubectl get pods -o jsonpath-as-json={.items[*].metadata.name}",
        "kubectl get pods -o yaml",
        "kubectl get pods -l app=demo -o name",
        "kubectl get deployments -o name",
        "kubectl get namespaces -o yaml",
        "kubectl get services -o json",
        "kubectl get deployments -o json",
        "kubectl get namespaces -o json",
    ]:
        yield cmd.split()
    yield ["kubectl", "get", "pods", "-o", r'jsonpath={range .items[*]}{.metadata.name}{"\n"}{end}']
    for tool in (["gcloud", "storage"], ["gsutil"]):
        for pattern in ("*", "**", "a*", "*.txt", "?.txt", "[a-b].txt", "logs/n*", "logs/*.txt",
                        "logs/**", "**/*.txt", "logs/**/*.txt", "**/demo.txt"):
            yield [*tool, "ls", "gs://globs-bucket/" + pattern]
        for pattern in ("", "*", "**", "*.txt"):
            yield [*tool, "ls", "gs://paged-bucket/" + pattern]
        for flag, pattern in (("-l", "*"), ("-l", "**"), ("-r", "*")):
            yield [*tool, "ls", flag, "gs://globs-bucket/" + pattern]
    yield ["gsutil", "du", "gs://globs-bucket/**"]
    yield ["gsutil", "du", "gs://globs-bucket/logs/*.txt"]
    for kind, plural, short, version, scope in RESOURCES[4:]:
        yield ["kubectl", "get", short or plural, "-o", "name"]
    for cmd in [
        "kubectl get pod/demo -o json",
        "kubectl get node demo -o json",
        "kubectl get deployment.apps/demo -o name",
        "kubectl get configmaps -A -o json",
        "kubectl get pods --show-managed-fields -o json",
        "kubectl get pods --field-selector=metadata.name=demo --chunk-size=10 -o json",
        "kubectl get pods --field-selector=status.phase=Running -l app=demo -o wide",
        "kubectl get pods --chunk-size=0 -o json",
        "kubectl logs demo",
        "kubectl logs pod/demo -c web --timestamps --since=2h3m1s --previous",
        "kubectl logs pods/demo web --tail=20 --limit-bytes=40",
        "kubectl logs multi",
        "kubectl logs multi -c init --prefix",
        "kubectl logs multi --container watch -p --since=0s --tail=0",
        "kubectl logs selected --prefix",
    ]:
        yield cmd.split()
    for method in METHODS:
        yield ["gws", *method["command"].split("."), "--params", json.dumps(method["params"])]
    yield ["gws", "drive", "files", "list", "--params", '{"pageSize":2}', "--page-all", "--page-delay", "0"]
    for fmt in ("csv", "yaml", "table"):
        yield ["gws", "drive", "files", "list", "--params", '{"pageSize":3}', "--format", fmt]
        yield ["gws", "drive", "files", "list", "--params", '{"pageSize":2}', "--page-all",
               "--page-delay", "0", "--format", fmt]
    for schema in ("drive.files.list", "sheets.spreadsheets.values.get", "slides.presentations.get"):
        yield ["gws", "schema", schema]
    for schema in ("drive.File", "drive.FileList", "drive.User"):
        yield ["gws", "schema", schema]
    for schema in ("drive.FileList", "drive.files.list"):
        yield ["gws", "schema", schema, "--resolve-refs"]
    for suffix in ([], ["--format", "csv"], ["--format", "table"]):
        yield ["gws", "sheets", "+read", "--spreadsheet", "ID", "--range", "A1:B5", *suffix]
    yield ["kubectl", "--kubeconfig=kube-plugin", "get", "pods", "-o", "json"]
    yield ["kustomize", "build", str(OVERLAY)]
    yield ["kubectl", "kustomize", str(OVERLAY)]
    for example in ("patches", "generators", "components"):
        yield ["kustomize", "build", str(OVERLAY.parent / example)]
        yield ["kubectl", "kustomize", str(OVERLAY.parent / example)]


def render_cases():
    for example in ("literal-blocks", "generator-binary", "generator-merge", "generator-replace", "generator-options"):
        yield ["kustomize", "build", str(OVERLAY.parent / example)]
        yield ["kubectl", "kustomize", str(OVERLAY.parent / example)]


@contextlib.contextmanager
def fixture(home, rush, need_tls):
    with contextlib.ExitStack() as stack:
        port = stack.enter_context(serve(home))
        base = f"http://127.0.0.1:{port}"
        runtime = home / "run"
        runtime.mkdir(mode=0o700)
        (home / "hash-test.bin").write_bytes(bytes(range(256)) * 31 + b"tail")
        (home / "hash-empty.bin").write_bytes(b"")
        (home / "hash-quiet.bin").write_bytes(bytes(range(256)) * 8192)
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
        # The original SDK's region-prefixed host needs a loopback proxy.
        # Rush talks directly to the two loopback endpoints.
        for key in ("http_proxy", "https_proxy", "no_proxy"):
            native.pop(key)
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
                for service in ["RUN", "CLOUDRESOURCEMANAGER", "STORAGE", "CONTAINER", "SERVICEUSAGE", "COMPUTE",
                                "LOGGING", "CLOUDBUILD", "ARTIFACTREGISTRY", "IAM", "SQL", "PUBSUB",
                                "CLOUDFUNCTIONS", "SECRETMANAGER", "DNS", "CLOUDSCHEDULER", "AIPLATFORM"]:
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


def sample(cmd, env, timeout=40):
    start = time.perf_counter()
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    result = subprocess.run(cmd, env=env, cwd=env["HOME"], capture_output=True, timeout=timeout)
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


def throughput(cmd, env, expected, workers, calls_per_worker):
    def one(_):
        result = subprocess.run(cmd, env=env, cwd=env["HOME"], capture_output=True, timeout=60)
        if (result.returncode, result.stdout, result.stderr) != expected:
            raise RuntimeError(f"concurrent result changed for {cmd}")
    count = workers * calls_per_worker
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        start = time.perf_counter()
        list(pool.map(one, range(count)))
        return count / (time.perf_counter() - start)


def distribution(samples):
    for values in zip(*samples):
        yield f"{statistics.median(values):.2f}", f"{sorted(values)[math.ceil(.95 * len(values))-1]:.2f}"


def timing(samples):
    return " ".join("/".join(pair) for pair in distribution(samples))


CSV_HEADER = [
    "command", "pairs", "workers",
    *[f"{side}_{metric}_{percentile}_ms" for side in ("original", "rush")
      for metric in ("wall", "cpu") for percentile in ("p50", "p95")],
    "daemon_cpu_mean_ms", "daemon_sample_rss_mib", "original_peak_rss_mib", "rush_peak_rss_mib",
    "original_calls_per_second", "rush_calls_per_second",
]


def public_command(args):
    return shlex.join([s.removeprefix(str(ROOT) + "/") for s in args])


def append_metrics(path, args, samples, workers, daemon_cpu, daemon_rss, rss, rates):
    # Only synthetic command arguments belong in the report. The per-run
    # temporary HOME, socket names and the user's checkout path stay private.
    values = [public_command(args), len(samples[0]), workers]
    for sample_group in samples:
        for pair in distribution(sample_group):
            values.extend(pair)
    values += [f"{v:.2f}" for v in (daemon_cpu, daemon_rss, *rss)]
    values += [f"{v:.1f}" for v in rates] if rates else ["", ""]
    with path.open("a", newline="", encoding="utf-8") as stream:
        csv.writer(stream, lineterminator="\n").writerow(values)


def startup_and_auth(rush, before, times):
    """Compare shell-only startup and count invocations of isolated stand-ins."""
    with tempfile.TemporaryDirectory(prefix="r022-cost-", dir="/tmp") as directory:
        home = Path(directory)
        env = dict(PATH="", HOME=directory, PWD=directory, LC_ALL="C",
                   RUSH_DAEMON_DIR=str(home / "run"), CLOUDSDK_CONFIG=str(home / "sdk"),
                   CLOUDSDK_CORE_PROJECT="example-project", CLOUDSDK_CORE_ACCOUNT="demo@example.invalid")
        (home / "sdk").mkdir()
        versions = [str(before), str(rush)]
        for case, expected in [("true", b""), ("gcloud config get-value project", b"example-project\n")]:
            pairs = [[], []]
            for n in range(times + 2):
                for i in (range(2) if n % 2 == 0 else (1, 0)):
                    command = [versions[i], "-c", case]
                    output, cost = sample(command, env)
                    if output != (0, expected, b""):
                        raise RuntimeError(f"unexpected result for {case} from {versions[i]}")
                    if n >= 2:
                        pairs[i].append(cost)
            for i, binary in enumerate(versions):
                peak = peak_rss([binary, "-c", case], env)
                print("STARTUP", case, ["before", "after"][i], "wall-cpu(ms)=" + timing(pairs[i]),
                      f"rss(MiB)={peak:.2f}", f"bytes={Path(binary).stat().st_size}", flush=True)
        # The helper called by the daemon and the command executed entirely
        # externally write distinct, countable events. Both use synthetic data.
        helper_dir = home / "bin"
        helper_dir.mkdir()
        stub = helper_dir / "gcloud"
        stub.write_text(
            "#!/bin/sh\n"
            "case \"$1 $2\" in\n"
            "  'auth print-access-token') echo helper >> \"$CLOUDSDK_CONFIG/calls\"; echo synthetic;;\n"
            "  'projects list') echo external >> \"$CLOUDSDK_CONFIG/calls\"; echo '[]';;\n"
            "  *) exit 2;;\n"
            "esac\n")
        stub.chmod(0o700)
        runtime = Path(env["RUSH_DAEMON_DIR"])
        runtime.mkdir(mode=0o700)
        counter = home / "sdk/calls"
        daemon_env = dict(env, PATH=str(helper_dir))
        hot = [rush, "-c", "gcloud auth print-access-token"]
        cold, warm, via_external = [], [], []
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
                for n in range(times):
                    profile = dict(env, RUSH_TOOL_STRICT="1", CLOUDSDK_CORE_ACCOUNT=f"caller{n}@example.invalid")
                    for samples in (cold, warm):
                        result, cost = sample(hot, profile)
                        if result != (0, b"synthetic\n", b""):
                            raise RuntimeError("unexpected result for simulated authentication")
                        samples.append(cost)
                    if counter.read_text().splitlines().count("helper") != n + 1:
                        raise RuntimeError("cold/hot helper count changed")
                    command = [rush, "-c", "gcloud projects list --format=json"]
                    result, cost = sample(command, dict(daemon_env, RUSH_EXTERNAL="1"))
                    if result != (0, b"[]\n", b""):
                        raise RuntimeError("unexpected external command result")
                    via_external.append(cost)
                inline = dict(env, CLOUDSDK_AUTH_ACCESS_TOKEN="inline", RUSH_TOOL_STRICT="1")
                result, _ = sample(hot, inline)
                events = counter.read_text().splitlines()
                if result != (0, b"inline\n", b"") or events != ["helper", "external"] * times:
                    raise RuntimeError("unexpected subprocess or inline-token output")
                for label, group, launches in [("cold", cold, times), ("cached", warm, 0),
                                               ("external", via_external, times)]:
                    print("ROUTE", label, "wall-cpu(ms)=" + timing(group), f"launches={launches}", flush=True)
            finally:
                daemon.terminate()
    return 0


def cached_schemas(rush, source):
    """Compare only public, revision-pinned Discovery files, with no authentication."""
    original = shutil.which("gws")
    if not original:
        raise RuntimeError("gws is required for --schema-cache")
    with tempfile.TemporaryDirectory(prefix="r022-schema-", dir="/tmp") as directory:
        dest = Path(directory) / "cache"
        dest.mkdir()
        targets, docs = set(), {}
        for row in METHODS:
            svc, version = row["service"], row["version"]
            filename = f"{svc}_{version}.json"
            if filename not in docs:
                # Accept both the gws cache names and the Google API Python client names.
                src = source / filename
                if not src.is_file():
                    src = source / f"{svc}.{version}.json"
                doc = json.loads(src.read_text())
                for key, value in [("name", svc), ("version", version), ("revision", row["revision"])]:
                    if doc.get(key) != value:
                        raise ValueError(f"unexpected {key} for {filename}")
                (dest / filename).write_text(json.dumps(doc))
                docs[filename] = doc
            current = docs[filename]
            parts = row["method"].split(".")
            for part in parts[1:-1]:
                current = current["resources"][part]
            definition = current["methods"][parts[-1]]
            if definition["httpMethod"] != "GET" or definition["id"] != row["method"]:
                raise ValueError("unexpected method in " + filename)
            targets.add(row["command"])
            ref = definition.get("response", {}).get("$ref")
            if ref:
                targets.add(row["command"].split(".")[0] + "." + ref)
        targets.update(key + " --resolve-refs" for key in (
            "drive.FileList", "drive.files.list", "drive.File", "sheets.ValueRange", "sheets.spreadsheets.values.get"))
        checked = failed = 0
        for locale in ("C", "en_US.UTF-8"):
            base = dict(HOME=directory, LC_ALL=locale, GOOGLE_WORKSPACE_CLI_CONFIG_DIR=directory,
                        http_proxy="http://127.0.0.1:1", https_proxy="http://127.0.0.1:1")
            for key in sorted(targets):
                args = ["gws", "schema", *key.split()]
                expected, _ = sample([original, *args[1:]], dict(base, PATH=os.environ["PATH"]))
                actual, _ = sample([rush, "-c", shlex.join(args)], dict(base, PATH="", RUSH_TOOL_STRICT="1"))
                if expected[0] or actual != expected:
                    print("FAIL", key, locale, expected[0], actual[0])
                    failed += 1
                checked += 1
        print(f"{len(docs)} documents, {checked} schema comparisons, {failed} mismatches")
        return int(failed > 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rush", type=Path, default=ROOT / "target/release/rush")
    parser.add_argument("--schema-cache", type=Path, help="only compare offline schema output from public Discovery JSON files")
    parser.add_argument("--samples", type=int, default=0, help="pairs per case after correctness checks")
    parser.add_argument("--startup-before", type=Path, help="only compare shell startup and simulated auth with a baseline binary")
    parser.add_argument("--suite", choices=("all", "baseline", "kubernetes", "render", "cloud", "jsonpath", "errors", "quota"), default="all",
                        help="run a command matrix, API errors, or slow SDK quota tests")
    parser.add_argument("--filter", default="", help="prefix of CLI command")
    parser.add_argument("--parallel", type=int, default=0, help="compare throughput with N concurrent clients")
    parser.add_argument("--calls-per-worker", type=int, default=3, help="calls per concurrent worker (default 3)")
    parser.add_argument("--csv", type=Path, help="save successful timing samples as CSV, one row per form")
    parser.add_argument("--report", type=Path, help="only validate and summarize an existing timing CSV")
    parser.add_argument("--routes", action="store_true", help="also check ten shell routes against both locales")
    parser.add_argument("--require-all", action="store_true", help="fail if an original program is unavailable")
    options = parser.parse_args()
    if options.calls_per_worker < 1 or (not options.parallel and options.calls_per_worker != 3):
        parser.error("--calls-per-worker requires parallel workers and a positive count")
    if options.samples < 0 or not 0 <= options.parallel <= 64:
        parser.error("samples must be nonnegative and parallelism 0 to 64")
    if options.report and (options.routes or options.samples or options.parallel or options.csv or
                           options.schema_cache or options.startup_before or options.suite in ("errors", "quota")):
        parser.error("--report only accepts a command suite and optional filter")
    rush = None if options.report else options.rush.resolve(strict=True)
    if options.routes and (options.samples or options.parallel or options.schema_cache or options.startup_before):
        parser.error("--routes runs separately from timing or schema-only checks")
    if options.csv and (not options.samples or options.schema_cache or options.startup_before):
        parser.error("--csv requires a per-command --samples run")
    diagnostics = options.suite in ("errors", "quota")
    if diagnostics and (options.samples or options.parallel or options.schema_cache or options.startup_before):
        parser.error("diagnostics run separately from timing and schema checks")
    if options.schema_cache:
        return cached_schemas(rush, options.schema_cache)
    if options.startup_before:
        if not 1 <= options.samples <= 250:
            parser.error("startup tests require 1 to 250 samples (bounded credential cache)")
        return startup_and_auth(rush, options.startup_before.resolve(strict=True), options.samples)
    baseline = options.suite in ("all", "baseline")
    regular = list(cases()) if baseline else []
    errors = list(ERROR_CASES) if baseline else []
    if options.suite in ("all", "kubernetes"):
        import google_cli_kube
        API.kube = google_cli_kube
        regular.extend(["kubectl", *cmd.split()] for cmd in google_cli_kube.COMMANDS)
        errors.extend("kubectl " + cmd for cmd in google_cli_kube.ERRORS)
    if options.suite in ("all", "render"):
        regular.extend(render_cases())
    cloud_cases = set()
    if options.suite in ("all", "cloud"):
        import google_cli_cloud
        for cmd in google_cli_cloud.cases():
            regular.append(cmd)
            cloud_cases.add(tuple(cmd))
    jsonpath_cases = set()
    if options.suite in ("all", "jsonpath"):
        import google_cli_kube
        for cmd in google_cli_kube.path_cases():
            regular.append(cmd)
            jsonpath_cases.add(tuple(cmd))
    if len(regular) + len(errors) != len({tuple(c) for c in regular} | {tuple(s.split()) for s in errors}):
        parser.error("duplicate command in the comparison matrix")
    selected = [(args, None) for args in regular if shlex.join(args).startswith(options.filter)]
    if options.report:
        from google_cli_report import report
        try:
            return report(options.report, CSV_HEADER, [public_command(a) for a, _ in selected])
        except (OSError, ValueError, csv.Error) as error:
            parser.error(str(error))
    selected += [(cmd.split(), None) for cmd in errors if cmd.startswith(options.filter)]
    if diagnostics:
        import google_cli_errors
        scenarios = google_cli_errors.quota_cases if options.suite == "quota" else google_cli_errors.cases
        selected = [(args, case) for args, case in scenarios()
                    if shlex.join(args).startswith(options.filter)]
        if len(selected) != len({(tuple(args), case.name) for args, case in selected}):
            parser.error("duplicate API error scenario")
    if not selected:
        parser.error("no matching case")
    if options.csv:
        with options.csv.open("x", newline="", encoding="utf-8") as stream:
            csv.writer(stream, lineterminator="\n").writerow(CSV_HEADER)
    failed = checked = skipped = 0
    need_tls = any(a[0] in ("gsutil", "kubectl") and shutil.which(a[0]) for a, _ in selected)
    queries = [0, 0]
    with tempfile.TemporaryDirectory(prefix="r022-", dir="/tmp") as tmp:
        with fixture(Path(tmp), rush, need_tls) as (native, ref, gs, daemon_pid):
            routes = None
            if options.routes:
                from google_cli_routes import Routes
                routes = Routes(Path(tmp), rush)
            if need_tls and options.suite == "errors":
                google_cli_errors.synthetic_boto(Path(tmp), ref["http_proxy"])
            for args, scenario in selected:
                API.scenario = scenario
                API.cloud = google_cli_cloud if tuple(args) in cloud_cases else None
                API.jsonpath = google_cli_kube if tuple(args) in jsonpath_cases else None
                label = shlex.join(args)
                description = f"{label} [{scenario.name}]" if scenario else label
                if not shutil.which(args[0]):
                    print("SKIPPED", description, "(not installed)")
                    skipped += 1
                    continue
                source = gs if args[0] == "gsutil" else ref
                samples = [[], []]
                if args[0] == "kubectl" and need_tls:
                    source = dict(source, KUBECONFIG=str(Path(tmp) / "kube-tls"), no_proxy="127.0.0.1,localhost")
                    candidate = dict(native, KUBECONFIG=str(Path(tmp) / "kube-tls"))
                else:
                    candidate = native
                expected_code = int(" ".join(args) in errors)
                if scenario:
                    expected_code = scenario.exit_code(args)
                repeats = 0 if expected_code else options.samples
                for iteration in range(2 + repeats):
                    if iteration == 2:
                        daemon_start, _ = daemon_cost(daemon_pid)
                    locale = "en_US.UTF-8" if iteration == 1 else "C"
                    pair = [(args, dict(source, LC_ALL=locale)), ([rush, "-c", label], dict(candidate, LC_ALL=locale))]
                    outputs = [None, None]
                    requests = [[], []] if (API.cloud or scenario) and iteration < 2 else None
                    for i in (range(2) if iteration % 2 == 0 else (1, 0)):
                        API.observed = requests[i] if requests is not None else None
                        if scenario:
                            scenario.observed = requests[i]
                        outputs[i], cost = sample(*pair[i], timeout=160 if options.suite == "quota" else 40)
                        API.observed = None
                        if iteration >= 2:
                            samples[i].append(cost)
                    if requests is not None:
                        valid = (scenario.sequence(args, *requests) if scenario
                                 else requests[0] and requests[0] == requests[1])
                        if not valid:
                            failed += 1
                            print("FAIL", description, locale, "HTTP sequence", len(requests[0]), len(requests[1]), flush=True)
                            break
                        for client, entries in enumerate(requests):
                            queries[client] += len(entries)
                    if outputs[0] != outputs[1] or outputs[0][0] != expected_code:
                        failed += 1
                        print("FAIL", description, locale, [x[0] for x in outputs])
                        for index in (1, 2):
                            texts = [x[index].decode(errors="replace").splitlines() for x in outputs]
                            print("\n".join(difflib.unified_diff(*texts, fromfile="CLI", tofile="rush"))[:1000])
                        break
                    checked += 1
                    if routes:
                        routes.check(args, pair[1][1], outputs[0])
                else:
                    detail = []
                    if expected_code:
                        detail.append("(expected error)")
                    if repeats:
                        daemon_end, daemon_rss = daemon_cost(daemon_pid)
                        detail.extend([f"wall-cpu(ms)={timing(values)}" for values in samples])
                        daemon_cpu = (daemon_end - daemon_start) / repeats
                        detail.append(f"daemon-cpu(ms)={daemon_cpu:.2f}")
                        detail.append(f"daemon-rss(MiB)={daemon_rss:.2f}")
                        rss = [peak_rss(*v) for v in pair]
                        detail.extend(f"rss(MiB)={v:.2f}" for v in rss)
                    rates = []
                    if options.parallel and not expected_code:
                        rates = [throughput(*v, outputs[0], options.parallel, options.calls_per_worker)
                                 for v in pair]
                        detail.extend(f"calls/s={v:.1f}" for v in rates)
                    if repeats and options.csv:
                        append_metrics(options.csv, args, samples, options.parallel, daemon_cpu,
                                       daemon_rss, rss, rates)
                    print("PASS", description, *detail, flush=True)
    if diagnostics:
        print(f"{queries[0]} original and {queries[1]} native data requests, excluding OAuth, discovery and routes")
    print(f"{checked} comparisons, {skipped} skipped forms, {failed} mismatches")
    route_failures = routes.report() if routes else 0
    return int(failed > 0 or route_failures > 0 or checked == 0 or (options.require_all and skipped > 0))


if __name__ == "__main__":
    raise SystemExit(main())

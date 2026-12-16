"""Synthetic Google API failure, paging and empty-result fixtures for issue 022.

Run via google-cli-parity.py --suite errors. Cases with the same command but a
different server response are counted as scenarios, never new CLI coverage.
"""
from dataclasses import dataclass, field
import json
import shlex
from urllib.parse import parse_qs, unquote, urlsplit


def quota_cases():
    # The reference client performs five attempts with exponential backoff.
    # Keep these slow probes independent from the routine error matrix.
    for command in (
        "gcloud projects list --format=json",
        "gcloud projects list --format=value(name)",
        "gcloud projects describe orig --format=json",
        "gcloud container clusters list --format=json",
    ):
        yield shlex.split(command), Scenario("quota", 429, "gcloud")


def cases():
    def group(mode, statuses, commands):
        for command in commands:
            args = shlex.split(command)
            for status in statuses:
                yield args, Scenario(mode, status, args[0])

    yield from group("normal", [401, 403, 404], [
        "gcloud artifacts repositories list --format=json",
        "gcloud artifacts repositories list --location=us-central1 --format=json",
        "gcloud container clusters list --format=json",
        "gcloud functions describe orig --region=us-central1 --v2 --format=json",
        "gcloud functions list --format=json",
        "gcloud functions list --v2 --format=json",
        "gcloud iam service-accounts list --format=json",
        "gcloud logging read severity=INFO --limit=10 --format=json",
        "gcloud projects describe orig --format=json",
        "gcloud projects list --format=json",
        "gcloud run services list --format=json",
        "gcloud scheduler jobs list --location=us-central1 --format=json",
        "gcloud sql instances describe orig --format=json",
        "gcloud storage ls gs://example-bucket/",
        "gcloud storage objects describe gs://example-bucket/other --format=json",
        "gsutil cat gs://example-bucket/other",
        "kubectl cluster-info",
        "kubectl describe configmap orig",
        "kubectl logs orig",
        "kubectl wait --for=condition=Ready pod/orig --timeout=0s",
    ])
    yield from group("normal", [401, 403, 404, 429], [
        "gcloud compute instances list --format=json",
        "gsutil ls gs://example-bucket/",
        "gsutil stat gs://example-bucket/other",
        "gws drive files list",
        "kubectl get pod orig -o json",
        "kubectl get pods -o json",
    ])
    yield from group("normal", [403, 404], [
        "gcloud ai models list --region=us-central1 --format=json",
        "gcloud builds describe orig --format=json",
        "gcloud builds list --format=json",
        "gcloud compute instances describe orig --zone=us-central1-a --format=json",
        "gcloud compute instances list",
        "gcloud compute instances list --format=csv(name)",
        "gcloud compute instances list --zones=us-central1-a --format=json",
        "gcloud container clusters describe orig --zone=us-central1-a --format=json",
        "gcloud container node-pools list --cluster=orig --zone=us-central1-a --format=json",
        "gcloud dns managed-zones describe orig --format=json",
        "gcloud dns managed-zones list --format=json",
        "gcloud functions describe orig --region=us-central1 --format=json",
        "gcloud iam service-accounts list",
        "gcloud projects describe orig",
        "gcloud projects list",
        "gcloud projects list --format=csv(name)",
        "gcloud projects list --format=table(name)",
        "gcloud projects list --format=value(name)",
        "gcloud projects list --format=yaml",
        "gcloud pubsub subscriptions describe orig --format=json",
        "gcloud pubsub subscriptions list --format=json",
        "gcloud pubsub topics describe orig --format=json",
        "gcloud pubsub topics list --format=json",
        "gcloud run services describe orig --region=us-central1 --format=json",
        "gcloud run services list --region=us-central1 --format=json",
        "gcloud scheduler jobs describe orig --location=us-central1 --format=json",
        "gcloud secrets describe orig --format=json",
        "gcloud secrets list --format=json",
        "gcloud secrets versions list orig --format=json",
        "gcloud services list --available --format=json",
        "gcloud services list --format=json",
        "gcloud sql instances list --format=json",
        "gcloud storage buckets list --format=json",
        "gcloud storage ls gs://example-bucket/dir",
        "gsutil du gs://example-bucket/",
        "gws drive files list --format=table",
        "gws drive files list --page-all",
        "gws sheets +read --spreadsheet ID --range A1:B5",
        "kubectl get deployments -o json",
        "kubectl get namespaces -o json",
        "kubectl get pod orig",
        "kubectl get pods",
        "kubectl get pods -o jsonpath-as-json={.items[*].metadata.name}",
        "kubectl get pods -o jsonpath={.items[*].metadata.name}",
        "kubectl get pods -o name",
        "kubectl get pods -o yaml",
    ])
    yield from group("normal", [403], [
        "gcloud compute instances list --filter=labels.env=dev --format=value(name)",
        "gcloud compute instances list --filter=name=vm1 --format=json",
        "gcloud compute instances list --filter=status=running",
        "gcloud container clusters list --format=value(name)",
        "gcloud iam service-accounts list --format=json --filter=disabled=true",
        "gcloud projects list --format=json(name)",
        "gcloud projects list --quiet --format=json",
        "gcloud projects list --sort-by=name --format=json",
        "gcloud run services list --format=json --filter=metadata.name=abc",
        "gcloud storage ls",
        "gcloud storage ls gs://example-bucket/object",
    ])
    yield from group("normal", [404], [
        "gsutil ls gs://example-bucket/dir",
        "kubectl describe ns orig",
        "kubectl get deployments -o name --field-selector=metadata.name=demo",
        "kubectl get pod orig --namespace=demo -o yaml",
        "kubectl get pods -o json -l app=demo",
        "kubectl get pods -o json -l app=demo --field-selector=metadata.name=demo",
        "kubectl logs orig --namespace=demo",
    ])
    yield from group("empty", [200], [
        "gcloud compute instances list --filter=name=vm1 --format=json",
        "gcloud compute instances list --format=csv(name)",
        "gcloud compute instances list --format=csv(name) --filter=name=abc",
        "gcloud compute instances list --format=json --filter='name=abc AND status=RUNNING'",
        "gcloud compute instances list --format=json --filter='name=abc OR name=def'",
        "gcloud compute instances list --format=json --filter='name=abc' --limit=1",
        "gcloud compute instances list --format=json --filter='status=RUNNING AND name=abc'",
        "gcloud compute instances list --format=json --zones=us-central1-a",
        "gcloud iam service-accounts list --format=json --filter=disabled=false",
        "gcloud projects list --format=csv(name)",
        "gcloud projects list --format=json",
        "gcloud run services list --format=json --filter=metadata.name=abc",
    ])
    yield from group("single-page", [200], [
        "gcloud run services list --format=json",
        "gcloud run services list --region=us-central1 --format=json",
    ])
    yield from group("partial", [403], [
        "gcloud storage ls",
        "gcloud storage ls gs://example-bucket/",
        "gcloud storage ls -l gs://example-bucket/",
        "gcloud storage buckets list --format=json",
        "gcloud storage buckets list --raw --format=json",
        "gcloud artifacts repositories list --location=us-central1 --format=json",
        "gcloud sql instances list --format=json",
        "gcloud pubsub subscriptions list --format=json",
        "gcloud secrets versions list demo --format=json",
        "gcloud dns managed-zones list --format=json",
        "gcloud builds list --format=json",
        "gcloud functions list --v2 --format=json",
        "gcloud services list --format=json",
        "gcloud logging read severity=INFO --format=json",
        "gsutil ls",
        "gsutil ls gs://example-bucket/",
        "gsutil ls -l gs://example-bucket/",
        "gsutil du gs://example-bucket/",
        "kubectl get pods",
        "kubectl get pods -o wide",
        "kubectl get pods -o yaml",
        "kubectl get pods -o jsonpath={.items[*].metadata.name}",
        "kubectl get pods -o jsonpath-as-json={.items[*].metadata.name}",
        "gcloud compute instances list --format=value(name)",
        "gcloud iam service-accounts list --format=json",
        "gcloud iam service-accounts list --format=value(email)",
        "gcloud projects list",
        "gcloud projects list --format=csv(name)",
        "gcloud projects list --format=json",
        "gcloud projects list --sort-by=name --format=json",
        "gws drive files list --page-all",
        "kubectl get pods -o json",
        "kubectl get pods -o name",
    ])
    yield from group("exists", [403, 404], [
        "gsutil cat gs://example-bucket/other",
    ])
    yield from group("exists", [404], [
        "gcloud container clusters describe orig --zone=us-central1-a --format=json",
        "kubectl describe configmap orig",
    ])
    yield from group("metrics", [200], [
        "kubectl top pods",
    ])
    for mode in ("plain", "nostatus", "noerrors", "details", "period", "multiline"):
        yield from group(mode, [403], [
            "gcloud compute instances list --format=json",
            "gcloud container clusters list --format=json",
            "gcloud projects describe orig --format=json",
            "gcloud projects list --format=json",
            "gws drive files list",
        ])
    registry = [
        "gcloud artifacts repositories list --format=json",
        "gcloud artifacts repositories list --location=us-central1 --format=json",
    ]
    yield from group("compact", [403], registry)
    yield from group("pretty", [403, 404], registry)
    yield from group("details", [403], registry)
    yield from group("repos", [403, 404], [
        "gcloud artifacts repositories list --format=json",
    ])
    for mode in ("multiclusters", "noclusters"):
        yield from group(mode, [404], [
            "gcloud container clusters describe orig --zone=us-central1-a --format=json",
        ])
    for mode in ("namespace", "namespace-ok", "namespace-denied"):
        yield from group(mode, [404], [
            "kubectl get pod orig -n demo",
            "kubectl get pod orig -n demo -o json",
            "kubectl logs orig -n demo",
            "kubectl wait --for=condition=Ready pod/orig -n demo --timeout=0s",
        ])
    yield from group("namespace", [404], [
        "kubectl describe configmap orig -n demo",
        "kubectl get pod orig --namespace=demo -o yaml",
        "kubectl get pod orig -n default -o json",
        "kubectl get pod orig -n kube-public -o json",
        "kubectl get pod orig -n kube-system -o json",
        "kubectl get pods -n demo -o json",
        "kubectl logs orig --namespace=demo",
    ])


def synthetic_boto(home, base):
    # Anonymous and authenticated gsutil 403s have different diagnostics.
    # Keep the SDK's OAuth refresh entirely inside this loopback fixture.
    boto = home / "boto"
    credentials = "[Credentials]\ngs_oauth2_refresh_token = synthetic-only"
    boto.write_text(boto.read_text().replace("[Credentials]", credentials) +
                    "\n[OAuth2]\nclient_id = mock.invalid\nclient_secret = not-a-secret\n"
                    f"provider_token_uri = {base}/synthetic/token\n")


MESSAGES = {
    401: ("Test credentials expired", "Unauthorized", "authError", "UNAUTHENTICATED"),
    403: ("Access denied to example", "Forbidden", "forbidden", "PERMISSION_DENIED"),
    404: ("Resource not found", "NotFound", "notFound", "NOT_FOUND"),
    429: ("Quota reached", "TooManyRequests", "rateLimitExceeded", "RESOURCE_EXHAUSTED"),
}


@dataclass
class Scenario:
    mode: str
    status: int
    cli: str
    observed: list = field(default_factory=list, repr=False)

    @property
    def name(self):
        return f"{self.mode}-{self.status}"

    def exit_code(self, args):
        # Compute's list printer emits successful rows and a warning on
        # the tested per-zone errors, even if the first page failed.
        if self.mode in ("empty", "single-page") or args[:4] == ["gcloud", "compute", "instances", "list"]:
            return 0
        return 1

    def sequence(self, args, original, native):
        if self.mode == "metrics":
            # Both readers learn that metrics are unavailable at /apis.
            return not original and not native
        if not native or not all(auth for _, _, _, auth in native + original):
            return False
        # Compare methods, paths and pagination. Ignore discovery cache
        # differences. Explicit expired tokens must not be replayed by Rush.
        repeats = 5 if self.mode == "quota" else 1
        if self.status == 401:
            repeats = {"gcloud": 2, "gsutil": 3}.get(self.cli, 1)
        if self.status == 404 and args[:3] == ["gcloud", "functions", "describe"] and "--v2" not in args:
            repeats = 2
        if repeats > 1:
            return len(native) == 1 and original == native * repeats
        if self.mode == "partial" and (len(native) != 2 or native[1][2] != "second"):
            return False
        if self.mode == "single-page" and len(native) != 1:
            return False
        return original == native

    def respond(self, request, defaults, query_body=None):
        parsed = urlsplit(request.path)
        path = unquote(parsed.path)
        query = parse_qs(parsed.query)
        cursor = (query.get("pageToken") or query.get("continue") or [""])[0]
        if query_body is not None:
            cursor = query_body.get("pageToken", "")
        token = {"kubectl": "kube-fixture", "gws": "workspace-fixture"}.get(self.cli, "ya29.FAKE")
        authorized = request.headers.get("Authorization") == "Bearer " + token
        self.observed.append((request.command, path, cursor, authorized))
        reply = self.lookup(path, cursor, defaults)
        if reply is not None:
            request.respond(200, reply)
            return
        if self.status == 200:
            request.send_error(400)
            return
        message, reason, google_reason, status = MESSAGES[self.status]
        if self.mode == "period":
            message += "."
        if self.mode == "multiline":
            message += ".\nUse a different project"
        if self.cli == "kubectl":
            code = self.status
            if path.startswith("/api/v1/namespaces/") and path.count("/") == 4:
                if self.mode == "namespace":
                    message = f'namespaces "{path.split("/")[-1]}" not found'
                if self.mode == "namespace-denied":
                    code, message, reason = 403, "Rejected", "Forbidden"
            request.respond(code, dict(kind="Status", apiVersion="v1", metadata={}, status="Failure",
                                      message=message, reason=reason, code=code))
            return
        error = dict(code=self.status, message=message)
        if self.mode not in ("plain", "noerrors"):
            error["errors"] = [dict(message=message, domain="global", reason=google_reason)]
        if self.mode not in ("plain", "nostatus"):
            error["status"] = status
        if self.mode == "details":
            error["details"] = [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "TEST_ONLY",
                                 "domain": "test", "metadata": {"resource": "synthetic"}}]
        data = {"error": error}
        if self.mode in ("pretty", "compact"):
            body = (json.dumps(data, indent=2) + "\n" if self.mode == "pretty"
                    else json.dumps(data, separators=(",", ":")))
            request.respond_bytes(self.status, body.encode())
        else:
            request.respond(self.status, data)

    def lookup(self, path, cursor, defaults):
        if self.mode == "single-page" and not cursor:
            return dict(defaults(path), nextPageToken="second", metadata={"continue": "second"})
        if self.mode == "partial" and not cursor:
            if path.endswith("/projects"):
                return {"projects": [defaults(path)["projects"][0]], "nextPageToken": "second"}
            if path.endswith("/serviceAccounts"):
                return {"accounts": [defaults(path)["accounts"][0]], "nextPageToken": "second"}
            if path.endswith("/pods"):
                return dict(defaults(path), metadata={"continue": "second"})
            if path.endswith("/files"):
                return dict(files=[dict(name="one")], nextPageToken="second")
            if path.endswith("/b"):
                bucket = defaults(path)["items"][0]
                if self.cli == "gsutil":
                    bucket = dict(bucket, id=bucket["name"])
                return dict(items=[bucket], nextPageToken="second")
            if path.endswith("/o"):
                return dict(items=defaults(path)["items"], nextPageToken="second")
            return dict(defaults(path), nextPageToken="second")
        if self.mode == "exists":
            if path.endswith("/configmaps"):
                return dict(kind="ConfigMapList", apiVersion="v1", items=[])
            if path.endswith("/o"):
                return dict(items=[])
        if path.endswith("/clusters") and self.mode in ("exists", "noclusters", "multiclusters"):
            locations = {"exists": ["us-central1-b"], "noclusters": [], "multiclusters": ["west-b", "west-a"]}
            return dict(clusters=[dict(name="orig", location=loc, zone=loc) for loc in locations[self.mode]])
        if self.mode == "repos" and path.endswith("/locations"):
            return dict(locations=[dict(locationId="us-central1")])
        if self.mode == "namespace-ok" and path.endswith("/namespaces/demo"):
            return dict(kind="Namespace", apiVersion="v1", metadata={"name": "demo"})
        if self.mode == "empty":
            if path.endswith("/aggregated/instances"):
                return dict(kind="compute#instanceAggregatedList", items={})
            if path.endswith("/instances"):
                return dict(kind="compute#instanceList", items=[])
            if path.endswith("/serviceAccounts"):
                return dict(accounts=[])
            if path.endswith("/services"):
                return dict(kind="ServiceList", apiVersion="serving.knative.dev/v1", items=[], metadata={})
            if path.endswith("/projects"):
                return dict(projects=[])
        return None

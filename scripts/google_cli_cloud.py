"""Multi-row Cloud SDK fixtures for limit, ordering and filter semantics.

Each additional list uses the same synthetic identity and loopback server as
the baseline. Do not allow a client to pass by ignoring a project filter.
"""
from copy import deepcopy
import shlex

PROJECTS = [
    ("Bravo", "b-demo", "201", "dev"),
    ("Alpha", "c-demo", "3", "test"),
    ("Alpha", "a-demo", "18", "dev"),
]

# Expected wire expressions as observed with Cloud SDK 594.0.1. Project
# filters are applied by Resource Manager. Other three clients filter locally.
FILTERS = {
    "lifecycleState:ACTIVE": [0, 1, 2],
    "lifecycleState=ACTIVE": [0, 1, 2],
    "lifecycleState:ACTIVE AND (id=a-demo)": [2],
    "lifecycleState:ACTIVE AND (id:b-demo)": [0],
    'lifecycleState:ACTIVE AND (id:"c-*")': [1],
    "lifecycleState:ACTIVE AND (NOT (id=b-demo))": [1, 2],
    "lifecycleState:ACTIVE AND (name=Alpha)": [1, 2],
    "lifecycleState:ACTIVE AND (labels.env=dev)": [0, 2],
    "lifecycleState:ACTIVE AND (name=Alpha AND labels.env=dev)": [2],
    "lifecycleState:ACTIVE AND (id=c-demo OR id=b-demo)": [0, 1],
    "lifecycleState:ACTIVE AND (parent.type=folder AND parent.id=42)": [0, 1, 2],
    "id=c-demo AND lifecycleState=ACTIVE": [1],
}


def cases():
    groups = [
        ("projects list", "projectId,name,projectNumber", [
            "--sort-by=name,projectId", "--sort-by=name,~projectId --limit=2",
            "--sort-by=~name,projectId", "--sort-by=projectNumber",
            "--limit=3 --sort-by=name,projectId",
            "--filter=projectId=a-demo", "--filter=projectId:b-demo", "--filter='projectId:c-*'",
            "--filter='projectId!=b-demo' --sort-by=projectId", "--filter=name=Alpha",
            "--filter=labels.env=dev --sort-by=name --limit=2", "--filter=lifecycleState=ACTIVE",
            "--filter='name=Alpha AND labels.env=dev'", "--filter='projectId=c-demo OR projectId=b-demo'",
            "--filter='projectId=c-demo AND lifecycleState=ACTIVE'",
            "--filter='parent.type=folder AND parent.id=42' --limit=2",
        ]),
        ("compute instances list", "name,status", [
            "--sort-by=status,~name", "--sort-by=name --limit=1", "--filter=status=running",
            "--limit=1", "--limit=2", "--limit=1 --zones=us-central1-a",
            "--filter=status=running --limit=1", "--filter=name=VM2 --limit=1", "--filter=name!=VM1",
            "--filter='status=running AND labels.env=test'", "--filter='name=vm2 OR name=vm1' --sort-by=name --limit=1",
            "--filter=labels.env=DEV --limit=1", "--filter=status=RUNNING --sort-by=~name --limit=1",
            "--flatten=networkInterfaces[] --filter=networkInterfaces.name=nic0 --limit=2",
        ]),
        ("iam service-accounts list", "email,displayName", [
            "--sort-by=email --limit=1", "--filter=disabled=true --limit=1",
            "--filter=disabled=true --limit=2", "--filter=disabled=FALSE",
            "--filter=displayName=two", "--filter=displayName=Two --limit=1",
            "--limit=2 --sort-by=email --filter=displayName=Two",
            "--filter=email=a@test.invalid", "--sort-by=~displayName,email",
            "--filter=disabled=false --sort-by=~email --limit=1",
        ]),
        ("run services list", "metadata.name,metadata.labels.env", [
            "--filter=metadata.name=AA", "--filter=metadata.name=zz --limit=1",
            "--sort-by=metadata.labels.env,~metadata.name", "--filter=metadata.labels.env=test --sort-by=~metadata.name --limit=1",
            "--filter='metadata.name=aa OR metadata.name=bb' --sort-by=~metadata.name",
        ]),
    ]
    for group, columns, forms in groups:
        for flags in forms:
            yield ["gcloud", *group.split(), f"--format=value({columns})", *shlex.split(flags)]


def page(key, rows, query, size_key="pageSize", max_rows=2):
    start = int(query.get("pageToken", ["0"])[0])
    end = start + min(max_rows, int(query.get(size_key, ["500"])[0]))
    data = {key: rows[start:end]}
    if end < len(rows):
        data["nextPageToken"] = str(end)
    return data


def response(path, query, fixtures):
    if path == "/v1/projects":
        selected = FILTERS[query["filter"][0]]
        rows = []
        for index in selected:
            name, project_id, number, label = PROJECTS[index]
            rows.append(dict(fixtures["PROJECT"], name=name, projectId=project_id,
                             projectNumber=number, labels={"env": label}, parent={"id": "42", "type": "folder"}))
        return page("projects", rows, query)
    if path.endswith(("/aggregated/instances", "/zones/us-central1-a/instances")):
        rows = [dict(fixtures["INSTANCE"], name=n, status=status, labels={"env": env},
                     selfLink=fixtures["ZONE"] + "/instances/" + n) for n, status, env in
                [("vm2", "STOPPED", "test"), ("vm10", "RUNNING", "test"), ("vm1", "RUNNING", "dev")]]
        if "/zones/" in path:
            return dict(page("items", rows, query, "maxResults", 1), kind="compute#instanceList")
        data = page("instances", rows, query, "maxResults", 1)
        data["kind"] = "compute#instanceAggregatedList"
        data["items"] = {"zones/us-central1-a": {"instances": data.pop("instances")}}
        return data
    if path.endswith("/serviceAccounts"):
        rows = [dict(fixtures["ACCOUNT"], email=key + "@test.invalid", displayName=name, disabled=disabled)
                for name, key, disabled in [("One", "b", False), ("Two", "a", True), ("Two", "c", False)]]
        return page("accounts", rows, query, max_rows=1)
    if path.endswith("/services"):
        rows = []
        for name, label in [("zz", "dev"), ("aa", "test"), ("bb", "test")]:
            service = deepcopy(fixtures["SERVICE"])
            service["metadata"]["name"] = name
            service["metadata"]["labels"]["env"] = label
            rows.append(service)
        return dict(items=rows, apiVersion="serving.knative.dev/v1", kind="ServiceList", metadata={})
    raise ValueError("unknown multi-row request")

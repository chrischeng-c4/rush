"""Synthetic resources and metrics for the additional 022f read cases."""
VERSION = "metrics.k8s.io/v1beta1"
METRICS = "/apis/" + VERSION

COMMANDS = [
    "api-resources",
    "api-resources --api-group=apps",
    "api-resources -o wide --api-group=apps",
    "api-resources --api-group=apps --no-headers -o wide",
    "api-resources --namespaced=false -o name",
    "api-resources --namespaced --api-group=apps --sort-by=name",
    "api-resources --verbs=get,list -o name",
    "api-resources --verbs=get,watch -o wide",
    "api-resources --categories=all",
    "api-resources --sort-by=kind -o name",
    "api-resources --sort-by=name -o name",
    "api-resources --api-group=unknown",
    "api-resources --api-group=unknown --no-headers",
    "cluster-info",
    "cluster-info -n default",
    "top pods",
    "top pods --containers",
    "top pods --sort-by=memory --containers",
    "top pods --sort-by=cpu --no-headers",
    "top pods --sum",
    "top pods -A",
    "top pods -A --sum",
    "top pods -A --containers --no-headers",
    "top pods -l app=web -n default",
    "top pod web",
    "top pod web --containers",
    "top pod web --no-headers",
    "top pods --sum --containers",
    "top nodes",
    "top nodes --show-capacity",
    "top nodes --no-headers --sort-by=cpu",
    "top nodes --sort-by=memory -l app=web",
    "top node web",
    "describe namespace demo",
    "describe ns/demo --show-events=false",
    "describe configmap demo",
    "describe cm/demo --show-events=false",
    "wait --for=condition=ready pod/demo --timeout=0s",
    "wait --for=condition=READY=True pod/demo --timeout=0 -o name",
    "wait --for=jsonpath={.status.phase}=Running pod/demo --timeout=0s",
    "wait --for=condition=Ready pod/demo -o json --timeout=0s",
    "wait --for=condition=Progressing deploy/demo --timeout=0s",
]

ERRORS = [
    "wait --for=condition=Ready=False pod/demo --timeout=0s",
    "wait --for=condition=Available deployment/demo --timeout=0s",
    "wait --for=jsonpath={.status.phase}=Pending pod/demo --timeout=0s",
]


def metrics(path):
    if path == METRICS:
        resources = [
            dict(name=name, kind=kind, namespaced=scope, verbs=["get", "list"], singularName="")
            for name, kind, scope in [("pods", "PodMetrics", True), ("nodes", "NodeMetrics", False)]
        ]
        return dict(kind="APIResourceList", groupVersion=VERSION, resources=resources)
    kind = "NodeMetrics" if "/nodes" in path else "PodMetrics"
    items = []
    for name, cpu, memory in [("web", "16000001n", "2045Ki"), ("api", "200m", "450Mi")]:
        record = dict(apiVersion=VERSION, kind=kind, metadata=dict(name=name),
                      timestamp="2026-12-16T00:00:00Z", window="30s")
        usage = dict(cpu=cpu, memory=memory)
        if kind == "PodMetrics":
            record["metadata"]["namespace"] = "default"
            record["containers"] = [dict(name="main", usage=usage), dict(name="helper", usage=dict(cpu="1m", memory="1Mi"))]
        else:
            record["usage"] = usage
        items.append(record)
    if path.endswith("/web"):
        return items[0]
    return dict(kind=kind + "List", apiVersion=VERSION, metadata={}, items=items)


def extra(path, base):
    if path == "/apis":
        data = base(path)
        version = dict(groupVersion=VERSION, version="v1beta1")
        data["groups"].append(dict(name="metrics.k8s.io", versions=[version], preferredVersion=version))
        return data
    if path == "/apis/apps/v1":
        data = base(path)
        data["resources"].extend([
            dict(name="deployments/scale", namespaced=True, kind="Scale", verbs=["get"]),
            dict(name="unavailable", namespaced=True, kind="Unavailable", verbs=[]),
        ])
        data["resources"][0].update(verbs=["watch", "create", "get", "list"], shortNames=["deploy", "dep"],
                                    categories=["all", "sample"])
        return data
    if path == METRICS or path.startswith(METRICS + "/"):
        return metrics(path)
    if path in ("/api/v1/nodes", "/api/v1/nodes/web"):
        nodes = [dict(kind="Node", apiVersion="v1", metadata=dict(name=n),
                      status=dict(allocatable={"cpu": "1600m", "memory": "4096Mi"},
                                  capacity={"cpu": "2", "memory": "5Gi"})) for n in ("api", "web")]
        return nodes[1] if path.endswith("/web") else dict(kind="NodeList", apiVersion="v1", items=nodes)
    if path == "/api/v1/namespaces/kube-system/services":
        items = [dict(metadata=dict(name="kube-dns", namespace="kube-system", labels={"kubernetes.io/name": "CoreDNS"}),
                      spec=dict(ports=[dict(port=53, name="dns")])),
                 dict(metadata=dict(name="web", namespace="kube-system"), spec=dict(ports=[dict(port=443, name="secure")]))]
        return dict(kind="ServiceList", apiVersion="v1", items=items)
    if path == "/api/v1/namespaces/default/pods/demo":
        pod = base(path)
        pod["metadata"].pop("managedFields", None)
        pod["status"] = dict(phase="Running", conditions=[dict(type="Ready", status="True")])
        return pod
    if path == "/apis/apps/v1/namespaces/default/deployments/demo":
        return dict(kind="Deployment", apiVersion="apps/v1", metadata=dict(name="demo", namespace="default", generation=2),
                    spec=dict(replicas=3), status=dict(replicas=3, updatedReplicas=3, readyReplicas=3, availableReplicas=3,
                        observedGeneration=2, conditions=[dict(type="Progressing", status="True")]))
    if path == "/api/v1/namespaces/demo":
        return dict(kind="Namespace", apiVersion="v1", metadata=dict(name="demo", labels={"foo": "bar"},
                    annotations={"a": "b"}), status=dict(phase="Active"))
    if path == "/api/v1/namespaces/default/configmaps/demo":
        return dict(kind="ConfigMap", apiVersion="v1", metadata=dict(name="demo", namespace="default",
                    labels={"b": "bar", "a": "foo"}), data={"some-other.conf": "hello\nthere\n", "n": "demo"},
                    binaryData={"a.bin": "AQID", "b": "YQ=="})
    if path in ("/api/v1/namespaces/default/events", "/api/v1/namespaces/demo/resourcequotas",
                "/api/v1/namespaces/demo/limitranges"):
        return dict(apiVersion="v1", kind="List", items=[])
    return base(path)


# Additional JSONPath cases use a stable three-item list with varied fields.
def path_response(path):
    rows = []
    for name, phase, node, tier, restarts in [
            ("api-0", "Running", "node-a", "api", 0),
            ("worker-1", "Pending", "", "batch", 1),
            ("api-2", "Running", "node-b", "api", 3)]:
        labels = {"app.kubernetes.io/name": tier, "tier": tier}
        meta = dict(name=name, namespace="default", labels=labels,
                    annotations={"example.org/key": "release-" + name, "message": "a&b <test>"})
        spec = dict(containers=[dict(name="main", image="example.invalid/" + tier + ":v1"),
                                dict(name="sidecar", image="example.invalid/logs:v2")])
        if node:
            spec["nodeName"] = node
        status = dict(phase=phase, conditions=[dict(type="Scheduled", status="True"),
                                              dict(type="Ready", status="True" if node else "False")],
                      containerStatuses=[dict(name="main", ready=bool(node), restartCount=restarts)])
        rows.append(dict(kind="Pod", apiVersion="v1", metadata=meta, spec=spec, status=status))
    if path.endswith("/api-0"):
        return rows[0]
    return dict(kind="PodList", apiVersion="v1", metadata={"resourceVersion": "17"}, items=rows)


def path_cases():
    def args(resource, expr, fmt="jsonpath"):
        return ["kubectl", "get", resource, "-o", fmt + "=" + expr]
    for expr in [
        "{.items[-1].metadata.name}",
        "{.items[-2].metadata.name}",
        "{.items[-2:].metadata.name}",
        "{.items[1:3].metadata.name}",
        "{.items[:2].metadata.name}",
        "{.items[1:].metadata.name}",
        "{.items[:-1].metadata.name}",
        "{.items[:].metadata.name}",
        r"{.items[*].metadata.labels.app\.kubernetes\.io/name}",
        r"{.items[*].metadata.annotations.example\.org/key}",
        '{.items[?(@.status.phase=="Running")].metadata.name}',
        '{.items[?(@.status.phase!="Running")].metadata.name}',
        '{.items[?(@.status.phase=="running")].metadata.name}',
        '{.items[?(@.metadata.labels.tier=="batch")].metadata.name}',
        '{.items[?(@.spec.nodeName=="node-b")].metadata.name}',
        '{.items[?(@.spec.nodeName!="node-b")].metadata.name}',
        '{.items[?(@.spec.nodeName)].metadata.name}',
        '{.items[*].status.conditions[?(@.type=="Ready")].status}',
        '{.items[*].spec.containers[?(@.name=="main")].image}',
        '{.items[*].status.containerStatuses[?(@.ready==true)].name}',
        '{.items[*].status.containerStatuses[?(@.restartCount==0)].name}',
        r'{range .items[?(@.status.phase=="Running")]}{.metadata.name}{"\t"}{.spec.nodeName}{"\n"}{end}',
        r'{range .items[1:]}{.metadata.name}{"\n"}{end}',
        r'{range .items[*]}{.metadata.name}{"="}{.status.conditions[?(@.type=="Ready")].status}{"\n"}{end}',
    ]:
        yield args("pods", expr)
    for expr in [
        r"{.metadata.labels.app\.kubernetes\.io/name}",
        r'{range .spec.containers[*]}{.name}{"\t"}{.image}{"\n"}{end}',
        "{.status.containerStatuses[-1].restartCount}",
        '{.status.conditions[?(@.type=="Ready")].status}',
        '{.spec.containers[?(@.name=="sidecar")].image}',
    ]:
        yield args("pod/api-0", expr)
    for expr in [
        '{.items[?(@.status.phase=="Running")].metadata.name}',
        '{.items[?(@.status.phase=="Unknown")].metadata.name}',
        "{.items[-1:].metadata.name}",
        r"{.items[*].metadata.labels.app\.kubernetes\.io/name}",
    ]:
        yield args("pods", expr, "jsonpath-as-json")
    yield from additional_cases()

def additional_cases():
    for expr in [
        "{.items[?(@.status.phase=='Running')].metadata.name}",
        "{.items[?(@.metadata.name!='worker-1')].metadata.name}",
        r"{range .items[*]}{.metadata.name}{'\n'}{end}",
        "{.items[*].status.containerStatuses[?(@.restartCount>0)].restartCount}",
        "{.items[*].status.containerStatuses[?(@.restartCount>=1)].name}",
        "{.items[*].status.containerStatuses[?(@.restartCount<2)].restartCount}",
        "{.items[*].status.containerStatuses[?(@.restartCount<=1)].restartCount}",
        "{.items[*].status.containerStatuses[?(@.ready)].ready}",
        "{.items[*].status.containerStatuses[?(@.ready==false)].name}",
        "{.items[0:3:2].metadata.name}",
        "{.items[::2].metadata.name}",
        "{.items[-2::2].metadata.name}",
        "{.items[:0].metadata.name}",
        "{.items[1:1].metadata.name}",
        "{.items[?(@.metadata.labels.app\\.kubernetes\\.io/name==\"api\")].metadata.name}",
        "{.items[*].metadata.labels}",
        "{.items[0].metadata.annotations}",
        "{.items[0].metadata}",
        "{.items[0].spec.containers}",
        "{.items[*].spec.containers[0]}",
        "{.items[*].status.conditions[0].type}",
        "{.items[0].spec.containers[-1:].name}",
        "{.items[?(@.metadata.name==\"none\")].status.phase}",
    ]:
        yield ["kubectl","get","pods","-o","jsonpath="+expr]

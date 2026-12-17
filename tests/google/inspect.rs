//! Extra read-only Kubernetes requests. Each fixture is served through the
//! same loopback socket, daemon IPC and strict CLI path as ordinary get.
use super::*;

const CORE: &str = r#"{"groupVersion":"v1","resources":[
    {"name":"pods","kind":"Pod","namespaced":true,"shortNames":["po"],"categories":["all"],"verbs":["get","list"]},
    {"name":"services","kind":"Service","namespaced":true,"verbs":["list"]},
    {"name":"namespaces","kind":"Namespace","namespaced":false,"verbs":["get","list"]},
    {"name":"configmaps","kind":"ConfigMap","namespaced":true,"verbs":["get","list"]},
    {"name":"nodes","kind":"Node","namespaced":false,"verbs":["get","list"]},
    {"name":"pods/log","verbs":["get"]},{"name":"unknown","verbs":[]}
]}"#;
const GROUPS: &str = r#"{"groups":[
    {"name":"apps","versions":[{"groupVersion":"apps/v1beta1","version":"v1beta1"},{"groupVersion":"apps/v1","version":"v1"}],"preferredVersion":{"groupVersion":"apps/v1","version":"v1"}},
    {"name":"metrics.k8s.io","versions":[{"groupVersion":"metrics.k8s.io/v1beta1","version":"v1beta1"}],"preferredVersion":{"groupVersion":"metrics.k8s.io/v1beta1","version":"v1beta1"}}
]}"#;
const METRICS: &str = r#"{"groupVersion":"metrics.k8s.io/v1beta1","resources":[
    {"name":"pods","kind":"PodMetrics","namespaced":true,"verbs":["get","list"]},
    {"name":"nodes","kind":"NodeMetrics","namespaced":false,"verbs":["get","list"]}
]}"#;
const POD: &str = r#"{"kind":"PodMetrics","apiVersion":"metrics.k8s.io/v1beta1","metadata":{"name":"web","namespace":"team"},"containers":[
    {"name":"main","usage":{"cpu":"111111n","memory":"650Ki"}},
    {"name":"helper","usage":{"cpu":"1m","memory":"1Mi"}}
]}"#;
const NODE: &str = r#"{"apiVersion":"v1","kind":"Node","metadata":{"name":"worker"},"status":{"capacity":{"cpu":"2","memory":"4Gi"},"allocatable":{"cpu":"1500m","memory":"2Gi"}}}"#;
const NODE_METRICS: &str = r#"{"kind":"NodeMetrics","apiVersion":"metrics.k8s.io/v1beta1","metadata":{"name":"worker"},"usage":{"cpu":"756m","memory":"1024Mi"}}"#;
const CM: &str = r#"{"metadata":{"name":"data","namespace":"team","uid":"abc-123","labels":{"z":"test","a":"example"}},"data":{"hello":"多行\n文字\n","other":"yes"},"binaryData":{"a.bin":"AQID"}}"#;
const NAMESPACE: &str =
    r#"{"metadata":{"name":"demo","annotations":{"test":"one"}},"status":{"phase":"Active"}}"#;
const POD_STATUS: &str = r#"{"metadata":{"name":"ready","namespace":"team","managedFields":[{"manager":"example"}],"generation":3},"status":{"phase":"Running","observedGeneration":3,"conditions":[{"type":"Ready","status":"True"}]}}"#;

pub(super) fn answer(path: &str, target: &str) -> Option<String> {
    Some(match path {
        "/api" => r#"{"versions":["v1"]}"#.into(),
        "/apis" => GROUPS.into(),
        "/api/v1" => CORE.into(),
        "/apis/apps/v1beta1" => r#"{"groupVersion":"apps/v1beta1","resources":[{"name":"deployments","kind":"Deployment","namespaced":true,"verbs":["list"]},{"name":"onlybeta","kind":"OnlyBeta","namespaced":false,"verbs":["get"]}]}"#.into(),
        "/apis/metrics.k8s.io/v1beta1" => METRICS.into(),
        "/api/v1/namespaces/kube-system/services" => r#"{"items":[{"metadata":{"namespace":"kube-system","name":"dns","labels":{"kubernetes.io/name":"CoreDNS"}},"spec":{"ports":[{"name":"dns","port":53}]}},{"metadata":{"namespace":"kube-system","name":"dash"},"spec":{"ports":[{"name":"secure","port":443}]}}]}"#.into(),
        "/api/v1/namespaces/demo/services" => r#"{"items":[]}"#.into(),
        "/api/v1/namespaces/more/services" => r#"{"items":[],"metadata":{"continue":"again"}}"#.into(),
        "/api/v1/namespaces/other/services" => r#"{"items":[{"metadata":{"namespace":"bad","name":"web"}}]}"#.into(),
        "/apis/metrics.k8s.io/v1beta1/namespaces/team/pods/web" => POD.into(),
        "/apis/metrics.k8s.io/v1beta1/namespaces/team/pods/other" => POD.replace("team", "dev").replace("web", "other"),
        "/apis/metrics.k8s.io/v1beta1/namespaces/team/pods" | "/apis/metrics.k8s.io/v1beta1/pods" =>{
            let second = POD.replace("web","api").replace("111111n","222222n").replace("650Ki","600Ki");
            let body = format!(r#"{{"apiVersion":"metrics.k8s.io/v1beta1","kind":"PodMetricsList","items":[{POD},{second}]}}"#);
            if target.ends_with("=incomplete") { body.replace(r#""items""#,r#""metadata":{"continue":"again"},"items""#) } else {body}
        }
        "/apis/metrics.k8s.io/v1beta1/nodes" => format!(r#"{{"kind":"NodeMetricsList","apiVersion":"metrics.k8s.io/v1beta1","items":[{NODE_METRICS}]}}"#),
        "/apis/metrics.k8s.io/v1beta1/nodes/worker" => NODE_METRICS.into(),
        "/api/v1/nodes" => {
            let data = format!(r#"{{"apiVersion":"v1","kind":"NodeList","items":[{NODE}]}}"#);
            if target.ends_with("=different") { data.replace("worker","other") } else { data }
        }
        "/api/v1/nodes/worker" => NODE.into(),
        "/api/v1/namespaces/team/pods/ready" => POD_STATUS.into(),
        "/api/v1/namespaces/team/pods/stale" => POD_STATUS.replace("ready","stale").replace(r#""observedGeneration":3"#,r#""observedGeneration":2"#),
        "/api/v1/namespaces/team/configmaps/data" => CM.into(),
        "/api/v1/namespaces/team/configmaps/changed" => CM.replace(r#""name":"data""#,r#""name":"changed""#),
        "/api/v1/namespaces/team/events" if target.contains("changed") => r#"{"items":[{"metadata":{"name":"ev"}}]}"#.into(),
        "/api/v1/namespaces/demo" => NAMESPACE.into(),
        "/api/v1/namespaces/quota" => NAMESPACE.replace("demo","quota"),
        "/api/v1/namespaces/quota/resourcequotas" => r#"{"items":[],"metadata":{"continue":"q"}}"#.into(),
        "/api/v1/namespaces/team/events" | "/api/v1/namespaces/demo/resourcequotas" | "/api/v1/namespaces/demo/limitranges" => r#"{"items":[]}"#.into(),
        _ => return None,
    })
}

#[test]
fn discovery_chooses_preferred_resources_and_filters_the_result() {
    let Some(m) = Mock::start("022-discovery") else {
        return;
    };
    assert_eq!(
        m.success("kubectl api-resources --api-group=apps -o name"),
        "deployments.apps\nonlybeta.apps\n"
    );
    assert_eq!(
        m.success("kubectl api-resources --categories=all --verbs=get,list -o name"),
        "pods\n"
    );
    assert_eq!(
        m.success("kubectl api-resources --namespaced=false -o name --sort-by=kind"),
        "namespaces\nnodes\nnodes.metrics.k8s.io\nonlybeta.apps\n"
    );
    let table =
        m.success("kubectl api-resources --api-group=apps --namespaced --sort-by=name -o wide");
    assert!(table.contains("CATEGORIES\n"));
    assert_eq!(
        table
            .lines()
            .nth(1)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["deployments", "apps/v1", "true", "Deployment", "list,get"]
    );
    assert_eq!(
        m.success("kubectl api-resources --api-group=absent --no-headers"),
        ""
    );
    assert!(m.success("kubectl api-resources").starts_with("NAME"));
    let mut origin = fs::read_to_string(m.dir.join("kube")).unwrap();
    origin = origin.split_once("server: ").unwrap().1.trim().to_string();
    let header = format!("Kubernetes control plane is running at {origin}\n");
    let footer =
        "\nTo further debug and diagnose cluster problems, use 'kubectl cluster-info dump'.\n";
    let prefix = format!("{origin}/api/v1/namespaces/kube-system/services");
    assert_eq!(m.success("kubectl cluster-info"),format!("{header}CoreDNS is running at {prefix}/dns:dns/proxy\ndash is running at {prefix}/https:dash:secure/proxy\n{footer}"));
    assert_eq!(
        m.success("kubectl cluster-info -n demo"),
        format!("{header}{footer}")
    );
    for ns in ["more", "other"] {
        let (code, out, _) = m.run(&format!("kubectl cluster-info -n {ns}"));
        assert_eq!((code, out), (125, String::new()));
    }
    let logs = m.log.lock().unwrap();
    assert!(logs.iter().any(|r|r.starts_with("GET /api/v1/namespaces/kube-system/services?labelSelector=kubernetes.io%2Fcluster-service%3Dtrue ")));
    assert!(logs
        .iter()
        .all(|r| r.starts_with("GET ") && !r.contains("Authorization:")));
}

#[test]
fn top_rounds_after_aggregation_and_checks_every_node() {
    let Some(m) = Mock::start("022-metrics") else {
        return;
    };
    let top = m.success("kubectl top pods -A --sum");
    assert_eq!(top, "NAMESPACE   NAME   CPU(cores)   MEMORY(bytes)   \nteam        api    2m           1Mi             \nteam        web    2m           1Mi             \n                   ________     ________        \n                   3m           3Mi             \n");
    assert!(m
        .success("kubectl top po --sort-by=cpu --no-headers")
        .starts_with("web "));
    assert!(m
        .success("kubectl top pods -l app=test --sort-by=memory --containers --no-headers")
        .starts_with("web   helper"));
    assert!(m
        .success("kubectl top pod web --containers")
        .contains("main"));
    let cells = |cmd| {
        m.success(cmd)
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        cells("kubectl top node worker --no-headers"),
        ["worker", "756m", "50%", "1024Mi", "50%"]
    );
    assert_eq!(
        cells("kubectl top nodes -l tier=app --show-capacity --no-headers"),
        ["worker", "756m", "37%", "1024Mi", "25%"]
    );
    assert!(m.success("kubectl top no").contains("CPU(%)"));
    for bad in ["pods -l incomplete", "nodes -l different", "pod other"] {
        let (code, out, _) = m.run(&format!("kubectl top {bad}"));
        assert_eq!((code, out), (125, String::new()), "{bad}");
    }
    let requests = m.log.lock().unwrap();
    for url in [
        "/apis/metrics.k8s.io/v1beta1/pods",
        "/apis/metrics.k8s.io/v1beta1/namespaces/team/pods?labelSelector=app%3Dtest",
        "/apis/metrics.k8s.io/v1beta1/namespaces/team/pods/web",
        "/apis/metrics.k8s.io/v1beta1/nodes?labelSelector=tier%3Dapp",
        "/api/v1/nodes?labelSelector=tier%3Dapp",
        "/api/v1/nodes/worker",
    ] {
        assert!(
            requests
                .iter()
                .any(|r| r.starts_with(&format!("GET {url} "))),
            "{url}"
        );
    }
}

#[test]
fn descriptions_and_one_shot_wait_check_related_resources_and_generation() {
    let Some(m) = Mock::start("022-describe") else {
        return;
    };
    let ns = m.success("kubectl describe ns/demo");
    assert_eq!(ns,"Name:         demo\nLabels:       <none>\nAnnotations:  test: one\nStatus:       Active\n\nNo resource quota.\n\nNo LimitRange resource.\n");
    let data = m.success("kubectl describe configmap data --show-events=false");
    assert_eq!(data,"Name:         data\nNamespace:    team\nLabels:       a=example\n              z=test\nAnnotations:  <none>\n\nData\n====\nhello:\n----\n多行\n文字\n\n\nother:\n----\nyes\n\n\nBinaryData\n====\na.bin: 3 bytes\n\n");
    assert_eq!(
        m.success("kubectl describe cm/data"),
        format!("{data}Events:  <none>\n")
    );
    let log = m.log.lock().unwrap().clone();
    assert_eq!(log.iter().filter(|r| r.contains("/events?")).count(), 1);
    assert!(log.iter().any(|r| r.starts_with("GET /api/v1/namespaces/team/events?fieldSelector=involvedObject.name%3Ddata%2CinvolvedObject.namespace%3Dteam%2CinvolvedObject.kind%3DConfigMap%2CinvolvedObject.uid%3Dabc-123&limit=500 ")));
    for bad in [
        "describe namespace quota",
        "describe cm changed",
        "wait --for=condition=Ready --timeout=0s pod/other",
    ] {
        assert_eq!(m.run(&format!("kubectl {bad}")).0, 125, "{bad}");
    }
    assert_eq!(
        m.success("kubectl wait --for=condition=READY pod/ready --timeout=0s"),
        "pod/ready condition met\n"
    );
    assert_eq!(
        m.success("kubectl wait ns/demo --timeout 0 --for=jsonpath={.status.phase}=Active -o name"),
        "namespace/demo\n"
    );
    let json = m.success("kubectl wait --for=condition=Ready=True pod ready --timeout=0s -o json");
    assert!(json.contains("Running") && !json.contains("managedFields"));
    for (target, expr) in [
        ("stale", "condition=ready"),
        ("ready", "condition=Ready=False"),
        ("ready", "jsonpath={.status.phase}=running"),
        ("web", "condition=ready"),
    ] {
        assert_eq!(
            m.run(&format!(
                "kubectl wait --for={expr} pod/{target} --timeout=0s"
            )),
            (
                1,
                String::new(),
                format!("error: condition not met for pods/{target}\n")
            )
        );
    }
    assert!(m
        .log
        .lock()
        .unwrap()
        .iter()
        .all(|r| r.starts_with("GET ") && !r.contains("watch=")));
}

#[test]
fn unknown_forms_and_malformed_inspection_rpc_make_no_requests() {
    let Some(m) = Mock::start("022-inspect-region") else {
        return;
    };
    for cmd in [
        "wait --for=delete pod/demo --timeout=0",
        "wait pod/demo --for=condition=Ready",
        "top nodes --sum",
        "describe secret data",
        "api-resources --namespaced=invalid",
        "cluster-info dump",
        "rollout status deployment/demo --watch=false",
    ] {
        assert_eq!(m.run(&format!("kubectl {cmd}")).0, 125, "{cmd}");
    }
    let cfg = fs::read_to_string(m.dir.join("kube")).unwrap();
    let server = cfg.split_once("server: ").unwrap().1.trim();
    for invalid in [
        r#""format":"api-resources","resource":"secrets""#,
        r#""format":"api-resources","name":"a""#,
        r#""format":"api-resources","namespace":"default""#,
        r#""format":"cluster-info","resource":"services""#,
        r#""format":"cluster-info","resource":"pods","namespace":"team""#,
        r#""format":"top","resource":"deployments""#,
        r#""format":"top","resource":"nodes","namespace":"team""#,
        r#""format":"top","resource":"pods","namespace":"team","name":"a","selector":"b""#,
        r#""format":"describe","resource":"deployments","name":"demo","namespace":"team""#,
        r#""format":"describe","resource":"configmaps","name":"data""#,
        r#""format":"describe","resource":"configmaps","namespace":"team","name":"../data""#,
        r#""format":"describe","resource":"pods","namespace":false"#,
        r#""format":"wait","resource":"pods","name":"web","namespace":"team","condition":"delete""#,
        r#""format":"wait","resource":"pods","name":"web","namespace":"team","condition":"condition=Ready","output":"yaml""#,
        r#""format":"wait","resource":"pods","name":"web","condition":"condition=Ready""#,
        r#""format":"wait","resource":"pods","name":"web","namespace":"team""#,
        r#""format":"json","resource":"pods","ca":false"#,
        r#""format":"logs","resource":"pods","namespace":"team""#,
    ] {
        let result = m.daemon.as_ref().unwrap().rpc(&format!(
            r#"{{"op":"kubectl_read","server":"{server}",{invalid}}}"#
        ));
        assert!(result.contains(r#""fallback":true"#), "{invalid} {result}");
    }
    assert!(m.log.lock().unwrap().is_empty());
}

#[test]
fn selectors_and_slices_see_complete_kubernetes_lists() {
    let Some(m) = Mock::start("022-templates") else {
        return;
    };
    for (query, expected) in [
        ("{.items[-1].metadata.name}", "p2"),
        ("{.items[-2:].metadata.name}", "p1 p2"),
        ("{.items[:1].metadata.name}", "p1"),
        (r#"{.items[?(@.metadata.name=="p2")].metadata.name}"#, "p2"),
        (r#"{.items[?(@.metadata.name!="p2")].metadata.name}"#, "p1"),
        (r#"{range .items[1:]}{.metadata.name}{"\n"}{end}"#, "p2\n"),
    ] {
        assert_eq!(
            m.success(&format!("kubectl get po -n default -o 'jsonpath={query}'")),
            expected,
            "{query}"
        );
    }
    assert_eq!(
        m.success("kubectl get pod multi -o 'jsonpath={.spec.containers[-1].name}'"),
        "second"
    );
    assert_eq!(m.success(r#"kubectl get pod/multi -o 'jsonpath-as-json={.spec.containers[?(@.name=="main")].name}'"#),"[\n    \"main\"\n]\n");
    let log = m.log.lock().unwrap().clone();
    assert_eq!(
        log.iter()
            .filter(|r| r.contains("continue=more%2B"))
            .count(),
        6
    );
    for expr in [
        "{..name}",
        "{.items[?(@.metadata.name=~foo)]}",
        "{.items[::0]}",
        "{.items[?(@.a==null)]}",
    ] {
        let (code, out, _) = m.run(&format!("kubectl get pods -n default -o 'jsonpath={expr}'"));
        assert_eq!((code, out), (125, String::new()), "{expr}");
    }
    assert_eq!(m.log.lock().unwrap().len(), log.len());
    let (code,out,_)=m.run("kubectl get pods -n default -o 'jsonpath={.items[0].metadata.name}{.items[-3].metadata.name}'");
    assert_eq!((code, out), (125, String::new()));
}

use super::tests::{agent_sift, daemon_pod_labels, find, network_policy, selects};
use crate::operations::interfaces::crd::sift_spec::Sift;
use serde_json::json;
use service_k8s::ManagedService;

/// A single-node `events` in `observability` with the given logs and metrics settings.
fn single_node_sift(logs: serde_json::Value, metrics: serde_json::Value) -> Sift {
    serde_json::from_value(json!({
        "apiVersion": "sift.axiom.dev/v1alpha1",
        "kind": "Sift",
        "metadata": {
            "name": "events",
            "namespace": "observability",
            "uid": "sift-owner-uid",
            "generation": 7
        },
        "spec": {
            "image": "example.invalid/sift:test",
            "peerTlsSecret": "sift-peer-tls",
            "topology": "singleNode",
            "logs": logs,
            "metrics": metrics
        }
    }))
    .expect("decode Sift resource")
}

/// The value that follows `flag` in a container argument list.
fn arg_after(args: &serde_json::Value, flag: &str) -> String {
    let list = args.as_array().expect("container args");
    let at = list
        .iter()
        .position(|arg| arg == flag)
        .expect("flag in args");
    list[at + 1].as_str().expect("flag value").to_string()
}

#[test]
fn single_node_renders_the_metric_agent() {
    let children = agent_sift(json!({}), "singleNode").render();

    let metrics = find(&children, "DaemonSet", "events-agent-metrics");
    assert_eq!(metrics["metadata"]["namespace"], "observability");
    assert_eq!(
        metrics["spec"]["template"]["spec"]["containers"][0]["args"][0],
        "scrape"
    );
    let log_agent = find(&children, "DaemonSet", "events-agent");
    assert_eq!(
        log_agent["spec"]["template"]["metadata"]["labels"]["sift.axiom.dev/scrape"],
        "true"
    );
}

#[test]
fn single_node_agent_network_policy_selects_the_metric_agent_pod() {
    let children = agent_sift(json!({}), "singleNode").render();
    let metric = daemon_pod_labels(&children, "events-agent-metrics");

    assert!(
        selects(network_policy(&children, "events-agent-network"), metric),
        "the agent policy must select the metric agent Pod"
    );
    assert!(
        !selects(network_policy(&children, "events-all-network"), metric),
        "the all policy must not select the metric agent Pod"
    );
}

#[test]
fn single_node_metric_agent_is_absent_when_the_agent_is_disabled() {
    let children = agent_sift(json!({"agent": "disabled"}), "singleNode").render();

    assert!(!children
        .iter()
        .any(|v| v["metadata"]["name"] == "events-agent-metrics"));
    assert!(!children
        .iter()
        .any(|v| v["metadata"]["name"] == "events-agent-project"));
}

#[test]
fn single_node_metric_agent_scrapes_the_listed_namespaces() {
    let listed = single_node_sift(json!({}), json!({"namespaces": ["team-a", "team-b"]})).render();
    let args = &find(&listed, "DaemonSet", "events-agent-metrics")["spec"]["template"]["spec"]
        ["containers"][0]["args"];
    assert_eq!(arg_after(args, "--namespace"), "team-a,team-b");

    let defaulted = single_node_sift(json!({}), json!({})).render();
    let args = &find(&defaulted, "DaemonSet", "events-agent-metrics")["spec"]["template"]["spec"]
        ["containers"][0]["args"];
    assert_eq!(arg_after(args, "--namespace"), "observability");
}

#[test]
fn single_node_renders_the_agent_project_role() {
    let children = agent_sift(json!({}), "singleNode").render();

    let role = find(&children, "Role", "events-agent-project");
    let pods_rule = role["rules"]
        .as_array()
        .expect("role rules")
        .iter()
        .find(|rule| rule["resources"] == json!(["pods"]))
        .expect("pods rule");
    assert_eq!(pods_rule["verbs"], json!(["get", "list"]));

    let binding = find(&children, "RoleBinding", "events-agent-project");
    assert_eq!(binding["subjects"][0]["name"], "events");
    assert_eq!(binding["subjects"][0]["namespace"], "observability");
}

#[test]
fn single_node_agent_network_policy_allows_the_scrape() {
    let children = agent_sift(json!({}), "singleNode").render();
    let policy = network_policy(&children, "events-agent-network");

    let reaches_scrape_targets = policy["spec"]["egress"]
        .as_array()
        .expect("egress rules")
        .iter()
        .any(|rule| {
            rule["to"].as_array().is_some_and(|peers| {
                peers.iter().any(|peer| {
                    peer["podSelector"]["matchLabels"]["sift.axiom.dev/scrape"] == "true"
                })
            })
        });
    assert!(reaches_scrape_targets, "agent egress to the scrape label");

    let accepts_agent_metrics = policy["spec"]["ingress"]
        .as_array()
        .expect("ingress rules")
        .iter()
        .any(|rule| rule["ports"][0]["port"] == 9318);
    assert!(accepts_agent_metrics, "agent self-ingress on 9318");
}

#[test]
fn agent_namespace_moves_the_single_node_metric_agent() {
    let children = agent_sift(json!({"agentNamespace": "sift-agents"}), "singleNode").render();

    let metrics = find(&children, "DaemonSet", "events-agent-metrics");
    assert_eq!(metrics["metadata"]["namespace"], "sift-agents");
    assert_eq!(
        metrics["spec"]["template"]["spec"]["serviceAccountName"],
        "events-agent"
    );
}

#[test]
fn agent_namespace_children_are_all_declared_on_single_node() {
    let sift = agent_sift(json!({"agentNamespace": "sift-agents"}), "singleNode");
    let declared = sift.other_namespace_children();

    for child in sift.render().iter() {
        let Some(namespace) = child["metadata"]["namespace"].as_str() else {
            continue;
        };
        if namespace == "observability" {
            continue;
        }
        let api_version = child["apiVersion"].as_str().unwrap_or_default();
        let kind = child["kind"].as_str().unwrap_or_default();
        let name = child["metadata"]["name"].as_str().unwrap_or_default();
        assert!(
            declared.iter().any(|d| d.api_version() == api_version
                && d.kind() == kind
                && d.namespace() == namespace
                && d.name() == name),
            "undeclared child {kind}/{name} in {namespace}"
        );
    }
}

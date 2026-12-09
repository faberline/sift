use super::tests::{agent_pod_labels, agent_sift, daemon_pod_labels, network_policy, selects};
use serde_json::json;
use service_k8s::ManagedService;

#[test]
fn agent_network_policy_selects_the_metric_agent_pod_on_ha() {
    let children = agent_sift(json!({}), "ha").render();
    let policy = network_policy(&children, "events-agent-network");

    assert!(
        selects(policy, daemon_pod_labels(&children, "events-agent-metrics")),
        "the agent policy must select the metric agent Pod"
    );
    assert!(
        selects(policy, daemon_pod_labels(&children, "events-agent")),
        "the agent policy must still select the log agent Pod"
    );
    assert_eq!(
        policy["spec"]["podSelector"]["matchLabels"],
        agent_pod_labels()
    );
}

#[test]
fn agent_network_policy_gives_the_metric_agent_pod_api_server_egress() {
    use crate::operations::domain::instance_renderer::InstanceRenderer;
    use crate::operations::infrastructure::k8s::managed_service::KubernetesRenderer;

    let sift = agent_sift(json!({}), "singleNode");
    let instance: crate::shared_kernel::instance_spec::InstanceSpec = (&sift).into();
    let children = KubernetesRenderer.render(&instance, &["10.140.0.2/32".to_string()], &[443]);
    let metric = daemon_pod_labels(&children, "events-agent-metrics");
    let policy = children
        .iter()
        .find(|c| {
            c["kind"] == "NetworkPolicy"
                && c["metadata"]["name"] != "events-network"
                && selects(c, metric)
        })
        .expect("a policy other than deny-all selects the metric agent Pod");

    let reaches_api = policy["spec"]["egress"]
        .as_array()
        .expect("egress rules")
        .iter()
        .any(|rule| {
            rule["to"].as_array().is_some_and(|peers| {
                peers
                    .iter()
                    .any(|peer| peer["ipBlock"]["cidr"] == "10.140.0.2/32")
            }) && rule["ports"]
                .as_array()
                .is_some_and(|ports| ports.iter().any(|p| p["port"] == 443))
        });
    assert!(
        reaches_api,
        "the metric agent Pod must reach the API server endpoint on 443"
    );

    let opens_all = children
        .iter()
        .any(|c| c["kind"] == "NetworkPolicy" && c.to_string().contains("0.0.0.0/0"));
    assert!(!opens_all, "no policy may allow all addresses");
}

#[test]
fn every_operator_pod_is_selected_by_a_policy_other_than_deny_all() {
    for topology in ["ha", "singleNode"] {
        let children = agent_sift(json!({}), topology).render();
        for child in &children {
            if !matches!(
                child["kind"].as_str(),
                Some("StatefulSet" | "Deployment" | "DaemonSet")
            ) {
                continue;
            }
            let kind = child["kind"].as_str().unwrap_or_default();
            let name = child["metadata"]["name"].as_str().unwrap_or_default();
            let labels = &child["spec"]["template"]["metadata"]["labels"];
            let covered = children.iter().any(|c| {
                c["kind"] == "NetworkPolicy"
                    && c["metadata"]["name"] != "events-network"
                    && selects(c, labels)
            });
            assert!(
                covered,
                "{topology}: {kind}/{name} has no policy other than deny-all"
            );
        }
    }
}

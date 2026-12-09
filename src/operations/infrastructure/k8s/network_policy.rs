//! The network policies: DNS, metadata-server and API-server egress, each
//! role's allowed peers, and the FQDN policies for Google APIs.

use std::collections::BTreeMap;

use serde_json::{json, Value};
use service_k8s::render::{self, RenderCtx};

use crate::operations::domain::instance_names::{
    AGENT_COMPONENT, ALL_COMPONENT, APP, BACKUP_COMPONENT, CONTROL_COMPONENT, GATEWAY_COMPONENT,
    HTTP_PORT, OTLP_GRPC_PORT, PEER_MTLS_PORT, QUERY_COMPONENT, STORE_COMPONENT,
};
use crate::operations::infrastructure::k8s::role_workloads::{
    full_role_selector, role_selector_labels,
};
use crate::shared_kernel::instance_spec::{
    InstanceAuth as AuthMode, InstanceSettings as SiftSpec, InstanceTopology,
};

fn dns_egress() -> render::NetworkRulePlan {
    render::NetworkRulePlan::new(
        vec![render::NetworkPeerPlan::pods_in_namespace(
            "kube-system",
            BTreeMap::new(),
        )],
        vec![
            render::NetworkPortPlan::udp(53),
            render::NetworkPortPlan::tcp(53),
        ],
    )
}

fn metadata_server_egress() -> render::NetworkRulePlan {
    render::NetworkRulePlan::new(
        vec![render::NetworkPeerPlan::ip_block("169.254.169.254/32")],
        vec![
            render::NetworkPortPlan::tcp(80),
            render::NetworkPortPlan::tcp(8080),
        ],
    )
}

fn kubernetes_api_egress(cidrs: &[String], ports: &[u16]) -> render::NetworkRulePlan {
    render::NetworkRulePlan::new(
        cidrs
            .iter()
            .map(render::NetworkPeerPlan::ip_block)
            .collect(),
        ports
            .iter()
            .copied()
            .map(|port| render::NetworkPortPlan::tcp(i32::from(port)))
            .collect(),
    )
}

fn role_peer(cx: &RenderCtx<'_>, role: &str) -> render::NetworkPeerPlan {
    render::NetworkPeerPlan::same_namespace_pods(full_role_selector(cx, role))
}

/// A role in the instance namespace, named on purpose. An agent in another
/// namespace reaches the role there, so the peer states that namespace.
fn instance_role_peer(cx: &RenderCtx<'_>, role: &str) -> render::NetworkPeerPlan {
    render::NetworkPeerPlan::pods_in_namespace(cx.ns(), full_role_selector(cx, role))
}

/// The agent pods of `agent_ns`. They run there, so the peer names that namespace.
fn agent_pod_peer(agent_ns: &str, name: &str) -> render::NetworkPeerPlan {
    render::NetworkPeerPlan::pods_in_namespace(agent_ns, agent_pod_labels(name))
}

/// The labels of the agent pods of instance `name`.
fn agent_pod_labels(name: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("app.kubernetes.io/name".to_string(), APP.to_string()),
        ("app.kubernetes.io/instance".to_string(), name.to_string()),
        (
            "sift.axiom.dev/role".to_string(),
            AGENT_COMPONENT.to_string(),
        ),
    ])
}

/// The peer of the agent pods for the self-ingress rule on port 9318. With no
/// agent namespace, the agent pods are in the instance namespace.
fn agent_self_peer(cx: &RenderCtx<'_>, agent_ns: Option<&str>) -> render::NetworkPeerPlan {
    match agent_ns {
        Some(ans) => agent_pod_peer(ans, cx.name()),
        None => render::NetworkPeerPlan::same_namespace_pods(agent_pod_labels(cx.name())),
    }
}

/// The peer of the Pods that the metric agent scrapes: the Pods with the label
/// `sift.axiom.dev/scrape: "true"`, in the instance namespace.
fn scrape_peer(cx: &RenderCtx<'_>, agent_ns: Option<&str>) -> render::NetworkPeerPlan {
    if agent_ns.is_some() {
        render::NetworkPeerPlan::pods_in_namespace(
            cx.ns(),
            BTreeMap::from([("sift.axiom.dev/scrape".into(), "true".into())]),
        )
    } else {
        render::NetworkPeerPlan::same_namespace_pods(BTreeMap::from([(
            "sift.axiom.dev/scrape".into(),
            "true".into(),
        )]))
    }
}

fn instance_peer(cx: &RenderCtx<'_>) -> render::NetworkPeerPlan {
    render::NetworkPeerPlan::same_namespace_pods(BTreeMap::from([
        ("app.kubernetes.io/name".to_string(), APP.to_string()),
        (
            "app.kubernetes.io/instance".to_string(),
            cx.name().to_string(),
        ),
    ]))
}

fn role_network_policy(cx: &RenderCtx<'_>, role: &str) -> render::NetworkPolicyPlan {
    render::NetworkPolicyPlan::new(
        format!("{}-{role}-network", cx.name()),
        role,
        role_selector_labels(role),
    )
    .with_egress(dns_egress())
}

/// The agent policy selects the log agent Pod and the metric agent Pod. Both
/// share the label `sift.axiom.dev/role: agent` and differ in
/// `app.kubernetes.io/component`, so the selector leaves that label out.
fn agent_network_policy(cx: &RenderCtx<'_>) -> render::NetworkPolicyPlan {
    role_network_policy(cx, AGENT_COMPONENT).instance_wide()
}

fn default_deny_policy(cx: &RenderCtx<'_>) -> render::NetworkPolicyPlan {
    render::NetworkPolicyPlan::new(format!("{}-network", cx.name()), "network", BTreeMap::new())
        .instance_wide()
}

fn store_uses_gcs(spec: &SiftSpec) -> bool {
    spec.archive
        .as_ref()
        .is_some_and(|archive| archive.destination.starts_with("gs://"))
        || spec
            .bootstrap
            .archive_manifest_uri
            .as_deref()
            .is_some_and(|uri| uri.starts_with("gs://"))
}

/// The single-node Pod: the default deny, and one policy for the Pod that
/// accepts the Service ports from anywhere and reaches the metadata server
/// and the API server when they are needed.
pub(super) fn single_node_network_policy_plans(
    cx: &RenderCtx<'_>,
    spec: &SiftSpec,
    kubernetes_api_cidrs: &[String],
    kubernetes_api_ports: &[u16],
    agent_ns: Option<&str>,
) -> Vec<render::NetworkPolicyPlan> {
    let mut all =
        role_network_policy(cx, ALL_COMPONENT).with_ingress(render::NetworkRulePlan::new(
            vec![render::NetworkPeerPlan::any()],
            vec![
                render::NetworkPortPlan::tcp(HTTP_PORT),
                render::NetworkPortPlan::tcp(OTLP_GRPC_PORT),
            ],
        ));
    if let Some(ans) = agent_ns {
        all = all.with_ingress(render::NetworkRulePlan::new(
            vec![agent_pod_peer(ans, cx.name())],
            vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
        ));
    }
    if store_uses_gcs(spec) {
        all = all.with_egress(metadata_server_egress());
    }
    if matches!(spec.auth, AuthMode::Kubernetes) && !kubernetes_api_cidrs.is_empty() {
        all = all.with_egress(kubernetes_api_egress(
            kubernetes_api_cidrs,
            kubernetes_api_ports,
        ));
    }
    let all_peer = if agent_ns.is_some() {
        instance_role_peer(cx, ALL_COMPONENT)
    } else {
        role_peer(cx, ALL_COMPONENT)
    };
    let mut agent = agent_network_policy(cx).with_egress(render::NetworkRulePlan::new(
        vec![all_peer],
        vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
    ));
    agent = agent.with_egress(render::NetworkRulePlan::new(
        vec![scrape_peer(cx, agent_ns)],
        vec![],
    ));
    agent = agent.with_ingress(render::NetworkRulePlan::new(
        vec![agent_self_peer(cx, agent_ns)],
        vec![render::NetworkPortPlan::tcp(9318)],
    ));
    if !kubernetes_api_cidrs.is_empty() {
        agent = agent.with_egress(kubernetes_api_egress(
            kubernetes_api_cidrs,
            kubernetes_api_ports,
        ));
    }
    let mut plans = vec![default_deny_policy(cx), all];
    if spec.logs.agent_enabled {
        plans.push(agent);
    }
    plans
}

pub(super) fn network_policy_plans(
    cx: &RenderCtx<'_>,
    spec: &SiftSpec,
    kubernetes_api_cidrs: &[String],
    kubernetes_api_ports: &[u16],
    agent_ns: Option<&str>,
) -> Vec<render::NetworkPolicyPlan> {
    let default_deny = default_deny_policy(cx);

    let mut gateway = role_network_policy(cx, GATEWAY_COMPONENT)
        .with_ingress(render::NetworkRulePlan::new(
            vec![render::NetworkPeerPlan::any()],
            vec![
                render::NetworkPortPlan::tcp(HTTP_PORT),
                render::NetworkPortPlan::tcp(OTLP_GRPC_PORT),
            ],
        ))
        .with_egress(render::NetworkRulePlan::new(
            vec![role_peer(cx, QUERY_COMPONENT)],
            vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
        ))
        .with_egress(render::NetworkRulePlan::new(
            vec![role_peer(cx, STORE_COMPONENT)],
            vec![
                render::NetworkPortPlan::tcp(HTTP_PORT),
                render::NetworkPortPlan::tcp(OTLP_GRPC_PORT),
            ],
        ));
    let mut query = role_network_policy(cx, QUERY_COMPONENT)
        .with_ingress(render::NetworkRulePlan::new(
            vec![role_peer(cx, GATEWAY_COMPONENT)],
            vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
        ))
        .with_egress(render::NetworkRulePlan::new(
            vec![role_peer(cx, STORE_COMPONENT)],
            vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
        ));
    let mut store = role_network_policy(cx, STORE_COMPONENT)
        .with_ingress(render::NetworkRulePlan::new(
            vec![role_peer(cx, GATEWAY_COMPONENT)],
            vec![
                render::NetworkPortPlan::tcp(HTTP_PORT),
                render::NetworkPortPlan::tcp(OTLP_GRPC_PORT),
            ],
        ))
        .with_ingress(render::NetworkRulePlan::new(
            vec![role_peer(cx, QUERY_COMPONENT)],
            vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
        ))
        .with_ingress(render::NetworkRulePlan::new(
            vec![role_peer(cx, STORE_COMPONENT)],
            vec![render::NetworkPortPlan::tcp(PEER_MTLS_PORT)],
        ))
        .with_egress(render::NetworkRulePlan::new(
            vec![role_peer(cx, STORE_COMPONENT)],
            vec![render::NetworkPortPlan::tcp(PEER_MTLS_PORT)],
        ));
    let mut control = role_network_policy(cx, CONTROL_COMPONENT)
        .with_ingress(render::NetworkRulePlan::new(
            vec![instance_peer(cx)],
            vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
        ))
        .with_ingress(render::NetworkRulePlan::new(
            vec![role_peer(cx, CONTROL_COMPONENT)],
            vec![render::NetworkPortPlan::tcp(PEER_MTLS_PORT)],
        ))
        .with_egress(render::NetworkRulePlan::new(
            vec![role_peer(cx, CONTROL_COMPONENT)],
            vec![render::NetworkPortPlan::tcp(PEER_MTLS_PORT)],
        ));
    gateway = gateway.with_egress(render::NetworkRulePlan::new(
        vec![role_peer(cx, CONTROL_COMPONENT)],
        vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
    ));
    query = query.with_ingress(render::NetworkRulePlan::new(
        vec![role_peer(cx, CONTROL_COMPONENT)],
        vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
    ));
    control = control.with_egress(render::NetworkRulePlan::new(
        vec![role_peer(cx, QUERY_COMPONENT)],
        vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
    ));
    control = control.with_egress(render::NetworkRulePlan::new(
        vec![role_peer(cx, STORE_COMPONENT)],
        vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
    ));
    store = store.with_ingress(render::NetworkRulePlan::new(
        vec![role_peer(cx, CONTROL_COMPONENT)],
        vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
    ));
    if let Some(ans) = agent_ns {
        gateway = gateway.with_ingress(render::NetworkRulePlan::new(
            vec![agent_pod_peer(ans, cx.name())],
            vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
        ));
    }
    let gateway_peer = if agent_ns.is_some() {
        instance_role_peer(cx, GATEWAY_COMPONENT)
    } else {
        role_peer(cx, GATEWAY_COMPONENT)
    };
    let mut agent = agent_network_policy(cx).with_egress(render::NetworkRulePlan::new(
        vec![gateway_peer],
        vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
    ));
    agent = agent.with_egress(render::NetworkRulePlan::new(
        vec![scrape_peer(cx, agent_ns)],
        vec![],
    ));
    agent = agent.with_ingress(render::NetworkRulePlan::new(
        vec![agent_self_peer(cx, agent_ns)],
        vec![render::NetworkPortPlan::tcp(9318)],
    ));
    if !kubernetes_api_cidrs.is_empty() {
        agent = agent.with_egress(kubernetes_api_egress(
            kubernetes_api_cidrs,
            kubernetes_api_ports,
        ));
    }
    let mut backup =
        role_network_policy(cx, BACKUP_COMPONENT).with_egress(render::NetworkRulePlan::new(
            vec![role_peer(cx, GATEWAY_COMPONENT)],
            vec![render::NetworkPortPlan::tcp(HTTP_PORT)],
        ));
    if matches!(spec.auth, AuthMode::Kubernetes) && !kubernetes_api_cidrs.is_empty() {
        gateway = gateway.with_egress(kubernetes_api_egress(
            kubernetes_api_cidrs,
            kubernetes_api_ports,
        ));
        query = query.with_egress(kubernetes_api_egress(
            kubernetes_api_cidrs,
            kubernetes_api_ports,
        ));
        store = store.with_egress(kubernetes_api_egress(
            kubernetes_api_cidrs,
            kubernetes_api_ports,
        ));
        control = control.with_egress(kubernetes_api_egress(
            kubernetes_api_cidrs,
            kubernetes_api_ports,
        ));
    }

    if store_uses_gcs(spec) {
        store = store.with_egress(metadata_server_egress());
        control = control.with_egress(metadata_server_egress());
    }
    if spec
        .backup
        .as_ref()
        .is_some_and(|backup| backup.destination.starts_with("gs://"))
    {
        backup = backup.with_egress(metadata_server_egress());
    }

    let mut plans = vec![default_deny, gateway, query, store, control];
    if spec.logs.agent_enabled {
        plans.push(agent);
    }
    plans.push(backup);
    plans
}

/// Moves the agent NetworkPolicy to the agent namespace. It selects the agent
/// pods, and those pods run in that namespace. The other policies stay.
pub(super) fn move_agent_network_policy_to_namespace(
    children: &mut [Value],
    name: &str,
    agent_ns: &str,
) {
    let policy = format!("{name}-agent-network");
    for child in children.iter_mut() {
        if child["kind"] != "NetworkPolicy" || child["metadata"]["name"] != policy.as_str() {
            continue;
        }
        child["metadata"]["namespace"] = json!(agent_ns);
    }
}

pub(super) fn fqdn_network_policy_plans(
    cx: &RenderCtx<'_>,
    spec: &SiftSpec,
) -> Vec<render::FqdnNetworkPolicyPlan> {
    let mut policies = Vec::new();
    if spec.topology == InstanceTopology::SingleNode {
        // A single-node instance has no control Pod, so a webhook or a backup
        // policy has nothing to apply to. Only the GCS archive needs a policy.
        if store_uses_gcs(spec) {
            policies.push(google_apis_policy(cx, ALL_COMPONENT));
        }
        return policies;
    }
    if !spec.alerting.allowed_hosts.is_empty() {
        let mut policy = render::FqdnNetworkPolicyPlan::new(
            format!("{}-control-webhooks", cx.name()),
            CONTROL_COMPONENT,
            full_role_selector(cx, CONTROL_COMPONENT),
        )
        .with_port(render::NetworkPortPlan::tcp(443));
        for host in &spec.alerting.allowed_hosts {
            policy = policy.with_match(render::FqdnMatchPlan::name(host));
        }
        policies.push(policy);
    }
    if store_uses_gcs(spec) {
        policies.push(google_apis_policy(cx, STORE_COMPONENT));
        policies.push(google_apis_policy(cx, CONTROL_COMPONENT));
    }
    if spec
        .backup
        .as_ref()
        .is_some_and(|backup| backup.destination.starts_with("gs://"))
    {
        policies.push(google_apis_policy(cx, BACKUP_COMPONENT));
    }
    policies
}

fn google_apis_policy(cx: &RenderCtx<'_>, role: &str) -> render::FqdnNetworkPolicyPlan {
    render::FqdnNetworkPolicyPlan::new(
        format!("{}-{role}-google-apis", cx.name()),
        role,
        full_role_selector(cx, role),
    )
    .with_match(render::FqdnMatchPlan::name("storage.googleapis.com"))
    .with_port(render::NetworkPortPlan::tcp(443))
}

//! The CRD adapter for the instance rendering and status use cases.

use crate::operations::application::instance_service::InstanceService;
use crate::operations::interfaces::crd::sift_spec::Sift;
use serde_json::Value;
use service_k8s::{ManagedService, ReadinessTarget, ReadyFacts};

impl ManagedService for Sift {
    const MANAGER: &'static str = "sift-operator";

    fn render(&self) -> Vec<Value> {
        InstanceService::default().render(&self.into())
    }

    fn reconcile_plan(
        &self,
        client: kube::Client,
    ) -> impl std::future::Future<Output = anyhow::Result<service_k8s::service::ReconcilePlan>> + Send
    {
        let instance = self.into();
        async move {
            InstanceService::default()
                .reconcile_plan(&instance, client)
                .await
        }
    }

    fn conditions(&self, _ready: &ReadyFacts, context: &Value) -> Vec<service_k8s::ConditionFact> {
        InstanceService::default().conditions(&self.into(), context)
    }

    fn observed_conditions(&self) -> Vec<service_k8s::Condition> {
        self.status
            .as_ref()
            .map(|status| status.conditions.clone())
            .unwrap_or_default()
    }

    fn readiness_targets(&self) -> Vec<ReadinessTarget> {
        InstanceService::default().readiness_targets(&self.into())
    }
    fn status_patch(&self, ready: &ReadyFacts) -> Value {
        InstanceService::default().status_patch(&self.into(), ready)
    }
    fn prunes(&self) -> Vec<service_k8s::service::PruneTarget> {
        InstanceService::default().prunes(&self.into())
    }
    fn cluster_scoped_children(&self) -> Vec<service_k8s::service::ClusterScopedChild> {
        InstanceService::default().cluster_scoped_children(&self.into())
    }
    fn other_namespace_children(&self) -> Vec<service_k8s::service::OtherNamespaceChild> {
        InstanceService::default().other_namespace_children(&self.into())
    }
}

#[cfg(test)]
mod tests {
    use crate::operations::application::instance_service::{
        precreated_auth_delegator_from, InstanceService,
    };
    use crate::operations::domain::instance_names::HTTP_PORT;
    use crate::operations::interfaces::crd::sift_spec::Sift;
    use crate::shared_kernel::instance_spec::InstanceSpec;
    use serde_json::json;
    use service_k8s::{ConditionStatus, ManagedService, ReadyFacts};

    fn instance() -> InstanceSpec {
        let sift: Sift = serde_json::from_value(json!({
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
                "replicasPerShard": 3,
                "voterCount": 3,
                "dataSize": "1Gi",
                "auth": "kubernetes"
            }
        }))
        .expect("decode Sift resource");
        InstanceSpec::from(&sift)
    }

    #[test]
    fn precreated_mode_skips_the_auth_delegator_binding() {
        let spec = instance();
        let service = InstanceService::default().with_precreated_auth_delegator(true);

        assert!(service.cluster_scoped_children(&spec).is_empty());
        let objects = service.render(&spec);
        assert!(!objects
            .iter()
            .any(|object| object["kind"] == "ClusterRoleBinding"));
    }

    #[test]
    fn auth_delegator_binding_is_rendered_by_default() {
        let spec = instance();
        let service = InstanceService::default().with_precreated_auth_delegator(false);

        let children = service.cluster_scoped_children(&spec);
        assert_eq!(children.len(), 1);
        assert_eq!(
            children[0].name(),
            "sift.observability.events.auth-delegator"
        );
        assert!(children[0].desired());
        let objects = service.render(&spec);
        assert!(objects.iter().any(|object| {
            object["kind"] == "ClusterRoleBinding"
                && object["metadata"]["name"] == "sift.observability.events.auth-delegator"
        }));
    }

    #[test]
    fn precreated_flag_is_true_only_for_the_word_true() {
        assert!(precreated_auth_delegator_from(Some("true")));
        assert!(!precreated_auth_delegator_from(None));
        for value in ["", "false", "1", "TRUE"] {
            assert!(
                !precreated_auth_delegator_from(Some(value)),
                "{value:?} must not turn the mode on"
            );
        }
    }

    #[test]
    fn missing_precreated_binding_sets_condition() {
        let facts = InstanceService::default()
            .conditions(&instance(), &json!({"authDelegatorBindingFound": false}));

        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].type_, "AuthDelegatorBinding");
        assert_eq!(facts[0].status, ConditionStatus::False);
        assert_eq!(facts[0].reason, "PrecreatedBindingMissing");
        assert!(
            facts[0]
                .message
                .contains("sift.observability.events.auth-delegator"),
            "the message names the binding: {:?}",
            facts[0].message
        );
    }

    #[test]
    fn found_precreated_binding_sets_true_condition() {
        let facts = InstanceService::default()
            .conditions(&instance(), &json!({"authDelegatorBindingFound": true}));

        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].type_, "AuthDelegatorBinding");
        assert_eq!(facts[0].status, ConditionStatus::True);
        assert_eq!(facts[0].reason, "PrecreatedBindingFound");
    }

    #[test]
    fn no_condition_without_the_precreated_lookup() {
        let facts = InstanceService::default().conditions(&instance(), &serde_json::Value::Null);

        assert!(facts.is_empty(), "default mode writes no condition");
    }

    /// A Sift `events` in `observability` with the given logs and topology.
    fn agent_sift(logs: serde_json::Value, topology: &str) -> Sift {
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
                "topology": topology,
                "logs": logs
            }
        }))
        .expect("decode Sift resource")
    }

    #[test]
    fn other_namespace_children_are_empty_by_default() {
        let sift = agent_sift(json!({}), "ha");

        assert!(sift.other_namespace_children().is_empty());
    }

    #[test]
    fn other_namespace_children_name_the_agent_objects() {
        let sift = agent_sift(json!({"agentNamespace": "sift-agents"}), "ha");

        let children = sift.other_namespace_children();
        let pairs: Vec<(&str, &str)> = children
            .iter()
            .map(|child| (child.kind(), child.name()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("DaemonSet", "events-agent"),
                ("DaemonSet", "events-agent-metrics"),
                ("ServiceAccount", "events-agent"),
                ("Role", "events-agent-pods"),
                ("RoleBinding", "events-agent-pods"),
                ("NetworkPolicy", "events-agent-network"),
            ]
        );
        let labels = std::collections::BTreeMap::from([
            (
                "app.kubernetes.io/name".to_string(),
                crate::operations::domain::instance_names::APP.to_string(),
            ),
            (
                "app.kubernetes.io/instance".to_string(),
                "events".to_string(),
            ),
        ]);
        for child in &children {
            assert_eq!(child.namespace(), "sift-agents");
            assert!(child.desired());
            assert_eq!(child.expected_labels(), &labels);
        }
    }

    #[test]
    fn other_namespace_children_name_the_metrics_daemon_set_on_single_node() {
        let sift = agent_sift(json!({"agentNamespace": "sift-agents"}), "singleNode");

        let children = sift.other_namespace_children();
        assert_eq!(children.len(), 6);
        assert!(children
            .iter()
            .any(|child| child.name() == "events-agent-metrics"));
    }

    #[test]
    fn other_namespace_children_are_empty_when_agent_disabled() {
        let sift = agent_sift(
            json!({"agentNamespace": "sift-agents", "agent": "disabled"}),
            "ha",
        );

        assert!(sift.other_namespace_children().is_empty());
    }

    #[test]
    fn other_namespace_children_are_empty_when_namespace_equals_instance_namespace() {
        let sift = agent_sift(json!({"agentNamespace": "observability"}), "ha");

        assert!(sift.other_namespace_children().is_empty());
    }

    /// A Sift `events` whose status records the agent namespace `applied`.
    fn agent_sift_with_status(logs: serde_json::Value, topology: &str, applied: &str) -> Sift {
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
                "topology": topology,
                "logs": logs
            },
            "status": {"agentNamespace": applied}
        }))
        .expect("decode Sift resource")
    }

    fn kind_and_name(children: &[service_k8s::service::OtherNamespaceChild]) -> Vec<(&str, &str)> {
        children
            .iter()
            .map(|child| (child.kind(), child.name()))
            .collect()
    }

    #[test]
    fn other_namespace_children_retire_the_old_namespace() {
        let sift =
            agent_sift_with_status(json!({"agentNamespace": "new-agents"}), "ha", "old-agents");

        let children = sift.other_namespace_children();
        assert_eq!(children.len(), 12);
        let (current, retired) = children.split_at(6);
        for child in current {
            assert_eq!(child.namespace(), "new-agents");
            assert!(child.desired());
        }
        for child in retired {
            assert_eq!(child.namespace(), "old-agents");
            assert!(!child.desired());
        }
        assert_eq!(kind_and_name(current), kind_and_name(retired));
    }

    #[test]
    fn other_namespace_children_retire_when_the_field_is_cleared() {
        let sift = agent_sift_with_status(json!({}), "ha", "old-agents");

        let children = sift.other_namespace_children();
        assert_eq!(children.len(), 6);
        for child in &children {
            assert_eq!(child.namespace(), "old-agents");
            assert!(!child.desired());
        }
    }

    #[test]
    fn other_namespace_children_retire_when_the_agent_is_disabled() {
        let sift = agent_sift_with_status(
            json!({"agentNamespace": "new-agents", "agent": "disabled"}),
            "ha",
            "old-agents",
        );

        let children = sift.other_namespace_children();
        assert_eq!(children.len(), 6);
        for child in &children {
            assert_eq!(child.namespace(), "old-agents");
            assert!(!child.desired());
        }
    }

    #[test]
    fn other_namespace_children_do_not_retire_the_same_namespace() {
        let sift = agent_sift_with_status(
            json!({"agentNamespace": "same-agents"}),
            "ha",
            "same-agents",
        );

        let children = sift.other_namespace_children();
        assert_eq!(children.len(), 6);
        for child in &children {
            assert_eq!(child.namespace(), "same-agents");
            assert!(child.desired());
        }
    }

    #[test]
    fn other_namespace_children_do_not_retire_without_status() {
        let sift = agent_sift(json!({}), "ha");

        assert!(sift.other_namespace_children().is_empty());
    }

    #[test]
    fn other_namespace_children_cover_every_declared_kind_for_deletion() {
        let sift =
            agent_sift_with_status(json!({"agentNamespace": "new-agents"}), "ha", "old-agents");
        let labels = std::collections::BTreeMap::from([
            (
                "app.kubernetes.io/name".to_string(),
                crate::operations::domain::instance_names::APP.to_string(),
            ),
            (
                "app.kubernetes.io/instance".to_string(),
                "events".to_string(),
            ),
        ]);
        let children = sift.other_namespace_children();
        let (current, retired) = children.split_at(6);
        for child in retired {
            assert_eq!(child.expected_labels(), &labels);
        }
        let mut current_kinds: Vec<&str> = current.iter().map(|child| child.kind()).collect();
        let mut retired_kinds: Vec<&str> = retired.iter().map(|child| child.kind()).collect();
        current_kinds.sort_unstable();
        current_kinds.dedup();
        retired_kinds.sort_unstable();
        retired_kinds.dedup();
        assert_eq!(current_kinds, retired_kinds);
    }

    #[test]
    fn status_patch_records_the_agent_namespace() {
        let sift = agent_sift(json!({"agentNamespace": "sift-agents"}), "ha");

        let patch = sift.status_patch(&ReadyFacts::new(std::collections::HashMap::new()));

        assert_eq!(patch["status"]["agentNamespace"], "sift-agents");
    }

    #[test]
    fn status_patch_clears_it_when_the_field_is_empty() {
        let sift = agent_sift_with_status(json!({}), "ha", "old-agents");

        let patch = sift.status_patch(&ReadyFacts::new(std::collections::HashMap::new()));

        assert_eq!(patch["status"]["agentNamespace"], "");
    }

    fn find<'a>(
        children: &'a [serde_json::Value],
        kind: &str,
        name: &str,
    ) -> &'a serde_json::Value {
        children
            .iter()
            .find(|v| v["kind"] == kind && v["metadata"]["name"] == name)
            .unwrap_or_else(|| panic!("missing {kind}/{name}"))
    }

    fn env_value(child: &serde_json::Value, name: &str) -> String {
        child["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array()
            .expect("container env")
            .iter()
            .find(|e| e["name"] == name)
            .unwrap_or_else(|| panic!("no env {name}"))["value"]
            .as_str()
            .expect("env value")
            .to_string()
    }

    #[test]
    fn agent_namespace_moves_the_agent_objects() {
        let children = agent_sift(json!({"agentNamespace": "sift-agents"}), "ha").render();

        for (kind, name) in [
            ("DaemonSet", "events-agent"),
            ("DaemonSet", "events-agent-metrics"),
            ("ServiceAccount", "events-agent"),
            ("Role", "events-agent-pods"),
            ("RoleBinding", "events-agent-pods"),
        ] {
            assert_eq!(
                find(&children, kind, name)["metadata"]["namespace"],
                "sift-agents",
                "{kind}/{name} must be in the agent namespace"
            );
        }
    }

    #[test]
    fn agent_namespace_leaves_no_hostpath_or_root_in_the_instance_namespace() {
        let children = agent_sift(json!({"agentNamespace": "sift-agents"}), "ha").render();

        let mut agent_hostpaths = 0;
        for child in &children {
            let pod = &child["spec"]["template"]["spec"];
            let name = child["metadata"]["name"].as_str().unwrap_or_default();
            match child["metadata"]["namespace"].as_str() {
                Some("observability") => {
                    if let Some(volumes) = pod["volumes"].as_array() {
                        assert!(
                            volumes.iter().all(|v| v.get("hostPath").is_none()),
                            "hostPath volume in the instance namespace: {name}"
                        );
                    }
                    for container in pod["containers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .chain(pod["initContainers"].as_array().into_iter().flatten())
                    {
                        assert_ne!(
                            container["securityContext"]["runAsUser"],
                            json!(0),
                            "root container in the instance namespace: {name}"
                        );
                    }
                }
                Some("sift-agents") => {
                    if let Some(volumes) = pod["volumes"].as_array() {
                        agent_hostpaths += volumes
                            .iter()
                            .filter(|v| v.get("hostPath").is_some())
                            .count();
                    }
                }
                _ => {}
            }
        }
        assert!(
            agent_hostpaths >= 2,
            "the agent namespace must hold the hostPath volumes, found {agent_hostpaths}"
        );
    }

    #[test]
    fn agent_namespace_binds_projects_role_to_the_agent_service_account() {
        let children = agent_sift(json!({"agentNamespace": "sift-agents"}), "ha").render();

        let role = find(&children, "Role", "events-agent-project");
        assert_eq!(role["metadata"]["namespace"], "observability");
        let rules = role["rules"].as_array().expect("rules");
        assert_eq!(rules.len(), 1, "the pods rule moved to the agent namespace");
        assert_eq!(rules[0]["resources"], json!(["projects"]));

        let binding = find(&children, "RoleBinding", "events-agent-project");
        assert_eq!(binding["metadata"]["namespace"], "observability");
        let subject = &binding["subjects"][0];
        assert_eq!(subject["kind"], "ServiceAccount");
        assert_eq!(subject["name"], "events-agent");
        assert_eq!(subject["namespace"], "sift-agents");

        let pods_binding = find(&children, "RoleBinding", "events-agent-pods");
        assert_eq!(pods_binding["subjects"][0]["name"], "events-agent");
        assert_eq!(pods_binding["subjects"][0]["namespace"], "sift-agents");

        for daemon in ["events-agent", "events-agent-metrics"] {
            assert_eq!(
                find(&children, "DaemonSet", daemon)["spec"]["template"]["spec"]
                    ["serviceAccountName"],
                "events-agent",
                "{daemon} runs as the agent service account"
            );
        }
    }

    #[test]
    fn agent_namespace_sets_the_cross_namespace_store_url() {
        let children = agent_sift(json!({"agentNamespace": "sift-agents"}), "ha").render();

        assert_eq!(
            env_value(find(&children, "DaemonSet", "events-agent"), "SIFT_URL"),
            format!("http://events.observability:{HTTP_PORT}")
        );
    }

    #[test]
    fn no_agent_namespace_renders_the_agent_as_before() {
        let children = agent_sift(json!({}), "ha").render();

        assert_eq!(
            env_value(find(&children, "DaemonSet", "events-agent"), "SIFT_URL"),
            format!("http://events:{HTTP_PORT}")
        );
        assert!(!children
            .iter()
            .any(|v| v["kind"] == "ServiceAccount" && v["metadata"]["name"] == "events-agent"));
        assert!(!children
            .iter()
            .any(|v| v["metadata"]["name"] == "events-agent-pods"));
        assert_eq!(
            find(&children, "DaemonSet", "events-agent")["spec"]["template"]["spec"]
                ["serviceAccountName"],
            "events"
        );

        let role = find(&children, "Role", "events-agent-project");
        assert_eq!(role["rules"].as_array().expect("rules").len(), 2);
        let subject = &find(&children, "RoleBinding", "events-agent-project")["subjects"][0];
        assert_eq!(subject["name"], "events");
        assert_eq!(subject["namespace"], "observability");
    }

    #[test]
    fn agent_namespace_equal_to_instance_namespace_renders_as_before() {
        let plain = agent_sift(json!({}), "ha").render();
        let same = agent_sift(json!({"agentNamespace": "observability"}), "ha").render();

        assert_eq!(plain, same);
    }

    #[test]
    fn agent_namespace_moves_the_single_node_daemon_set() {
        let children = agent_sift(json!({"agentNamespace": "sift-agents"}), "singleNode").render();

        for (kind, name) in [
            ("DaemonSet", "events-agent"),
            ("DaemonSet", "events-agent-metrics"),
            ("ServiceAccount", "events-agent"),
            ("Role", "events-agent-pods"),
            ("RoleBinding", "events-agent-pods"),
        ] {
            assert_eq!(
                find(&children, kind, name)["metadata"]["namespace"],
                "sift-agents",
                "{kind}/{name}"
            );
        }
        for child in &children {
            if child["metadata"]["namespace"] == "observability" {
                if let Some(volumes) = child["spec"]["template"]["spec"]["volumes"].as_array() {
                    assert!(volumes.iter().all(|v| v.get("hostPath").is_none()));
                }
            }
        }
    }

    #[test]
    fn agent_namespace_children_are_all_declared() {
        let sift = agent_sift(json!({"agentNamespace": "sift-agents"}), "ha");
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
        let listed =
            single_node_sift(json!({}), json!({"namespaces": ["team-a", "team-b"]})).render();
        let args = &find(&listed, "DaemonSet", "events-agent-metrics")["spec"]["template"]["spec"]
            ["containers"][0]["args"];
        assert_eq!(arg_after(args, "--namespace"), "team-a,team-b");

        let defaulted = single_node_sift(json!({}), json!({})).render();
        let args = &find(&defaulted, "DaemonSet", "events-agent-metrics")["spec"]["template"]
            ["spec"]["containers"][0]["args"];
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

    #[test]
    fn agent_disabled_renders_no_agent_objects() {
        let children = agent_sift(
            json!({"agentNamespace": "sift-agents", "agent": "disabled"}),
            "ha",
        )
        .render();

        assert!(!children
            .iter()
            .any(|v| v["metadata"]["namespace"] == "sift-agents"));
    }

    #[test]
    fn sift_status_keeps_conditions_for_the_projection() {
        let sift: Sift = serde_json::from_value(json!({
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
                "replicasPerShard": 3,
                "voterCount": 3,
                "dataSize": "1Gi",
                "auth": "kubernetes"
            },
            "status": {
                "conditions": [{
                    "type": "AuthDelegatorBinding",
                    "status": "False",
                    "reason": "PrecreatedBindingMissing",
                    "message": "m",
                    "lastTransitionTime": "2026-01-01T00:00:00Z"
                }]
            }
        }))
        .expect("decode Sift resource");

        let observed = ManagedService::observed_conditions(&sift);

        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].type_, "AuthDelegatorBinding");
        assert_eq!(observed[0].status, "False");
        assert_eq!(observed[0].reason, "PrecreatedBindingMissing");
        assert_eq!(observed[0].message, "m");
        assert_eq!(observed[0].last_transition_time, "2026-01-01T00:00:00Z");
    }

    /// The NetworkPolicy named `name` in the rendered children.
    fn network_policy<'a>(children: &'a [serde_json::Value], name: &str) -> &'a serde_json::Value {
        find(children, "NetworkPolicy", name)
    }

    /// The `namespaceSelector` name of a peer (`from[]` or `to[]`).
    fn peer_namespace(peer: &serde_json::Value) -> &str {
        peer["namespaceSelector"]["matchLabels"]["kubernetes.io/metadata.name"]
            .as_str()
            .expect("peer namespace")
    }

    /// The agent pod labels that the gateway and all policies must accept.
    fn agent_pod_labels() -> serde_json::Value {
        json!({
            "app.kubernetes.io/name": "sift",
            "app.kubernetes.io/instance": "events",
            "sift.axiom.dev/role": "agent"
        })
    }

    #[test]
    fn agent_namespace_network_policy_lives_in_the_agent_namespace() {
        let children = agent_sift(json!({"agentNamespace": "sift-agents"}), "ha").render();

        assert_eq!(
            network_policy(&children, "events-agent-network")["metadata"]["namespace"],
            "sift-agents"
        );
        assert_eq!(
            network_policy(&children, "events-network")["metadata"]["namespace"],
            "observability"
        );
        assert_eq!(
            network_policy(&children, "events-gateway-network")["metadata"]["namespace"],
            "observability"
        );
    }

    /// Guards the cross-namespace target. The old render already names the
    /// instance namespace for this peer, so this passes before the change too.
    #[test]
    fn agent_namespace_network_agent_egress_reaches_the_gateway_in_the_instance_namespace() {
        let children = agent_sift(json!({"agentNamespace": "sift-agents"}), "ha").render();

        let egress = network_policy(&children, "events-agent-network")["spec"]["egress"]
            .as_array()
            .expect("egress rules");
        let reaches_gateway = egress.iter().any(|rule| {
            rule["ports"]
                .as_array()
                .is_some_and(|ports| ports.iter().any(|p| p["port"] == HTTP_PORT))
                && rule["to"].as_array().is_some_and(|peers| {
                    peers.iter().any(|peer| {
                        peer_namespace(peer) == "observability"
                            && peer["podSelector"]["matchLabels"]["sift.axiom.dev/role"]
                                == "gateway"
                    })
                })
        });
        assert!(
            reaches_gateway,
            "agent egress must reach the gateway in observability"
        );
    }

    #[test]
    fn agent_namespace_network_gateway_ingress_allows_the_agent_namespace() {
        let children = agent_sift(json!({"agentNamespace": "sift-agents"}), "ha").render();

        let ingress = network_policy(&children, "events-gateway-network")["spec"]["ingress"]
            .as_array()
            .expect("ingress rules");
        let allows_agents = ingress.iter().any(|rule| {
            rule["from"].as_array().is_some_and(|peers| {
                peers.iter().any(|peer| {
                    peer_namespace(peer) == "sift-agents"
                        && peer["podSelector"]["matchLabels"] == agent_pod_labels()
                })
            }) && rule["ports"]
                .as_array()
                .is_some_and(|ports| ports.iter().any(|p| p["port"] == HTTP_PORT))
        });
        assert!(
            allows_agents,
            "gateway must accept the agent pods of sift-agents"
        );

        let keeps_any_rule = ingress.iter().any(|rule| {
            rule.get("from").is_none()
                && rule["ports"]
                    .as_array()
                    .is_some_and(|ports| ports.iter().any(|p| p["port"] == HTTP_PORT))
        });
        assert!(keeps_any_rule, "the existing any() ingress rule must stay");
    }

    #[test]
    fn agent_namespace_network_agent_self_ingress_stays_in_the_agent_namespace() {
        let children = agent_sift(json!({"agentNamespace": "sift-agents"}), "ha").render();

        let ingress = network_policy(&children, "events-agent-network")["spec"]["ingress"]
            .as_array()
            .expect("agent ingress rules");
        let self_rule = ingress
            .iter()
            .find(|rule| rule["ports"][0]["port"] == 9318)
            .expect("agent self-ingress on 9318");
        assert_eq!(peer_namespace(&self_rule["from"][0]), "sift-agents");
        assert_eq!(
            self_rule["from"][0]["podSelector"]["matchLabels"],
            agent_pod_labels()
        );
    }

    #[test]
    fn agent_namespace_network_single_node_moves_and_allows_the_agent() {
        let children = agent_sift(json!({"agentNamespace": "sift-agents"}), "singleNode").render();

        assert_eq!(
            network_policy(&children, "events-agent-network")["metadata"]["namespace"],
            "sift-agents"
        );
        assert_eq!(
            network_policy(&children, "events-network")["metadata"]["namespace"],
            "observability"
        );

        let agent_egress = network_policy(&children, "events-agent-network")["spec"]["egress"]
            .as_array()
            .expect("agent egress");
        let reaches_all = agent_egress.iter().any(|rule| {
            rule["to"].as_array().is_some_and(|peers| {
                peers.iter().any(|peer| {
                    peer_namespace(peer) == "observability"
                        && peer["podSelector"]["matchLabels"]["sift.axiom.dev/role"] == "all"
                })
            })
        });
        assert!(
            reaches_all,
            "agent egress must reach the all pod in observability"
        );

        let all_ingress = network_policy(&children, "events-all-network")["spec"]["ingress"]
            .as_array()
            .expect("all ingress rules");
        let allows_agents = all_ingress.iter().any(|rule| {
            rule["from"].as_array().is_some_and(|peers| {
                peers.iter().any(|peer| {
                    peer_namespace(peer) == "sift-agents"
                        && peer["podSelector"]["matchLabels"] == agent_pod_labels()
                })
            })
        });
        assert!(
            allows_agents,
            "the all pod must accept the agent pods of sift-agents"
        );
    }

    #[test]
    fn agent_namespace_network_empty_keeps_the_network_policies() {
        for topology in ["ha", "singleNode"] {
            let plain = agent_sift(json!({}), topology).render();

            for policy in plain.iter().filter(|c| c["kind"] == "NetworkPolicy") {
                assert_eq!(
                    policy["metadata"]["namespace"], "observability",
                    "{topology}"
                );
            }
            let gateway_ingress = plain
                .iter()
                .find(|c| c["metadata"]["name"] == "events-gateway-network")
                .map(|c| c["spec"]["ingress"].to_string())
                .unwrap_or_default();
            assert!(!gateway_ingress.contains("sift-agents"), "{topology}");
        }

        let plain = agent_sift(json!({}), "ha").render();
        let same_namespace = agent_sift(json!({"agentNamespace": "observability"}), "ha").render();
        let policies = |children: &[serde_json::Value]| -> Vec<serde_json::Value> {
            children
                .iter()
                .filter(|c| c["kind"] == "NetworkPolicy")
                .cloned()
                .collect()
        };
        assert_eq!(policies(&plain), policies(&same_namespace));
    }

    #[test]
    fn agent_namespace_network_declared_child_matches() {
        let sift = agent_sift(json!({"agentNamespace": "sift-agents"}), "ha");
        let children = sift.render();

        let declared = sift
            .other_namespace_children()
            .into_iter()
            .find(|child| child.kind() == "NetworkPolicy" && child.name() == "events-agent-network")
            .expect("the agent NetworkPolicy is declared");
        let rendered = network_policy(&children, "events-agent-network");
        assert_eq!(declared.namespace(), "sift-agents");
        assert_eq!(rendered["metadata"]["namespace"], declared.namespace());
        assert_eq!(rendered["metadata"]["name"], declared.name());
    }
}

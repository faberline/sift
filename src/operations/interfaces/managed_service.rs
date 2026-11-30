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
    use crate::operations::domain::instance_names::APP;
    use crate::operations::interfaces::crd::sift_spec::Sift;
    use crate::shared_kernel::instance_spec::InstanceSpec;
    use serde_json::json;
    use service_k8s::{ConditionStatus, ManagedService};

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

    fn instance_with(logs: serde_json::Value, topology: Option<&str>) -> InstanceSpec {
        let mut spec = json!({
            "image": "example.invalid/sift:test",
            "peerTlsSecret": "sift-peer-tls",
            "auth": "kubernetes",
            "logs": logs
        });
        if let Some(topology) = topology {
            spec["topology"] = json!(topology);
        }
        let sift: Sift = serde_json::from_value(json!({
            "apiVersion": "sift.axiom.dev/v1alpha1",
            "kind": "Sift",
            "metadata": {
                "name": "events",
                "namespace": "observability",
                "uid": "sift-owner-uid",
                "generation": 7
            },
            "spec": spec
        }))
        .expect("decode Sift resource");
        InstanceSpec::from(&sift)
    }

    #[test]
    fn other_namespace_children_are_empty_by_default() {
        let spec = instance();

        assert!(InstanceService::default()
            .other_namespace_children(&spec)
            .is_empty());
    }

    #[test]
    fn other_namespace_children_name_the_agent_objects() {
        let spec = instance_with(json!({"agentNamespace": "sift-agents"}), Some("ha"));

        let children = InstanceService::default().other_namespace_children(&spec);

        let names: Vec<(&str, &str)> = children.iter().map(|c| (c.kind(), c.name())).collect();
        assert_eq!(
            names,
            [
                ("DaemonSet", "events-agent"),
                ("DaemonSet", "events-agent-metrics"),
                ("ServiceAccount", "events-agent"),
                ("Role", "events-agent-pods"),
                ("RoleBinding", "events-agent-pods"),
                ("NetworkPolicy", "events-agent-network"),
            ]
        );
        for child in &children {
            assert_eq!(child.namespace(), "sift-agents");
            assert!(child.desired());
            assert_eq!(
                child
                    .expected_labels()
                    .get("app.kubernetes.io/name")
                    .map(String::as_str),
                Some(APP)
            );
            assert_eq!(
                child
                    .expected_labels()
                    .get("app.kubernetes.io/instance")
                    .map(String::as_str),
                Some("events")
            );
        }
    }

    #[test]
    fn other_namespace_children_skip_metrics_daemon_set_on_single_node() {
        let spec = instance_with(json!({"agentNamespace": "sift-agents"}), Some("singleNode"));

        let children = InstanceService::default().other_namespace_children(&spec);

        assert_eq!(children.len(), 5);
        assert!(!children
            .iter()
            .any(|child| child.name() == "events-agent-metrics"));
    }

    #[test]
    fn other_namespace_children_are_empty_when_agent_disabled() {
        let spec = instance_with(
            json!({"agentNamespace": "sift-agents", "agent": "disabled"}),
            Some("ha"),
        );

        assert!(InstanceService::default()
            .other_namespace_children(&spec)
            .is_empty());
    }

    #[test]
    fn other_namespace_children_are_empty_when_namespace_equals_instance_namespace() {
        let spec = instance_with(json!({"agentNamespace": "observability"}), Some("ha"));

        assert!(InstanceService::default()
            .other_namespace_children(&spec)
            .is_empty());
    }
}

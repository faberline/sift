//! The store, control, query and gateway roles: their names and labels, pod and
//! container plans, environment, volumes, Services, StatefulSets, Deployments
//! and disruption budgets.

use std::collections::BTreeMap;

use serde_json::{json, Value};
use service_k8s::render::{self, RenderCtx};

use crate::operations::domain::instance_names::{
    ALL_COMPONENT, APP, CONTROL_COMPONENT, GATEWAY_COMPONENT, HTTP_PORT, OTLP_GRPC_PORT,
    PEER_MTLS_PORT, QUERY_COMPONENT, STORE_COMPONENT,
};
use crate::shared_kernel::instance_spec::{InstanceAuth as AuthMode, InstanceSettings as SiftSpec};

pub(super) fn role_name(cx: &RenderCtx<'_>, role: &str) -> String {
    format!("{}-{role}", cx.name())
}

pub(super) fn auth_delegator_binding_name(cx: &RenderCtx<'_>) -> String {
    // Namespace names cannot contain dots, so this mapping cannot collide
    // between (namespace, instance) pairs that contain dashes.
    format!("sift.{}.{}.auth-delegator", cx.ns(), cx.name())
}

fn storage_size<'a>(spec: &'a SiftSpec, role: &str) -> &'a str {
    if let Some(legacy) = spec.data_size.as_deref() {
        return legacy;
    }
    match role {
        STORE_COMPONENT | ALL_COMPONENT => &spec.storage.store_size,
        CONTROL_COMPONENT => &spec.storage.control_size,
        GATEWAY_COMPONENT => &spec.storage.gateway_size,
        QUERY_COMPONENT => &spec.storage.query_size,
        _ => unreachable!("role {role} does not own a Sift PVC"),
    }
}

pub(super) fn role_selector_labels(role: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("sift.axiom.dev/role".to_string(), role.to_string())])
}

pub(super) fn role_extra_labels(role: &str) -> BTreeMap<String, String> {
    let mut labels = role_selector_labels(role);
    if matches!(role, GATEWAY_COMPONENT | QUERY_COMPONENT) {
        labels.insert("sift.axiom.dev/frontend".to_string(), "true".to_string());
    }
    labels
}

pub(super) fn full_role_selector(cx: &RenderCtx<'_>, role: &str) -> BTreeMap<String, String> {
    let mut selector = BTreeMap::from([
        ("app.kubernetes.io/name".to_string(), APP.to_string()),
        (
            "app.kubernetes.io/instance".to_string(),
            cx.name().to_string(),
        ),
        ("app.kubernetes.io/component".to_string(), role.to_string()),
    ]);
    if role == "agent" {
        selector.remove("app.kubernetes.io/component");
    }
    selector.extend(role_selector_labels(role));
    selector
}

pub(super) fn container_security_context() -> Value {
    json!({
        "runAsNonRoot": true,
        "runAsUser": 65532,
        "runAsGroup": 65532,
        "allowPrivilegeEscalation": false,
        "readOnlyRootFilesystem": true,
        "capabilities": {"drop": ["ALL"]},
    })
}

/// The pinned default init image, the same digest as `k8s/collector/daemonset.yaml`.
pub(super) const DEFAULT_INIT_IMAGE: &str =
    "busybox:1.36.1@sha256:73aaf090f3d85aa34ee199857f03fa3a95c8ede2ffd4cc2cdb5b94e566b11662";

/// The init image of the data-root init containers: `spec.initImage`, or the default.
pub(super) fn init_image(spec: &SiftSpec) -> &str {
    spec.init_image.as_deref().unwrap_or(DEFAULT_INIT_IMAGE)
}

fn role_env(cx: &RenderCtx<'_>, spec: &SiftSpec, role: &str) -> Vec<Value> {
    let auth = match spec.auth {
        AuthMode::Off => "off",
        AuthMode::Required => "required",
        AuthMode::Kubernetes => "kubernetes",
    };
    let mut env = vec![
        json!({"name":"SIFT_DATA_DIR", "value":"/var/lib/sift"}),
        json!({"name":"SIFT_AUTH", "value":auth}),
    ];
    // The single-node process serves every role itself: it has no peer
    // endpoints, and a role endpoint would name a Service that does not exist.
    if role != ALL_COMPONENT {
        env.extend([
            json!({"name":"SIFT_STORE_ENDPOINT", "value":format!("http://{}-store.{}.svc.cluster.local:{HTTP_PORT}", cx.name(), cx.ns())}),
            json!({"name":"SIFT_STORE_GRPC_ENDPOINT", "value":format!("http://{}-store.{}.svc.cluster.local:{OTLP_GRPC_PORT}", cx.name(), cx.ns())}),
            json!({"name":"SIFT_QUERY_ENDPOINT", "value":format!("http://{}-query.{}.svc.cluster.local:{HTTP_PORT}", cx.name(), cx.ns())}),
            json!({"name":"SIFT_CONTROL_ENDPOINT", "value":format!("http://{}-control.{}.svc.cluster.local:{HTTP_PORT}", cx.name(), cx.ns())}),
        ]);
    }
    env.extend([
        json!({"name":"SIFT_MCP_ALLOWED_HOSTS", "value":format!("localhost,127.0.0.1,{},{}.{}.svc,{}.{}.svc.cluster.local", cx.name(), cx.name(), cx.ns(), cx.name(), cx.ns())}),
        json!({"name":"SIFT_MCP_ALLOWED_ORIGINS", "value":format!("http://{}.{}.svc.cluster.local:{HTTP_PORT}", cx.name(), cx.ns())}),
        json!({"name":"SIFT_MAX_INGEST_ITEMS_PER_PROJECT_WINDOW", "value":spec.ingest.max_items_per_minute.to_string()}),
        json!({"name":"SIFT_MAX_CONCURRENT_INGEST_PER_PROJECT", "value":spec.ingest.max_concurrent_requests.to_string()}),
        json!({"name":"SIFT_MAX_EVENTS_PER_BATCH", "value":"1000"}),
        json!({"name":"SIFT_INGEST_QUOTA_WINDOW_SECS", "value":"60"}),
    ]);
    if matches!(role, STORE_COMPONENT | ALL_COMPONENT) {
        env.push(json!({
            "name":"SIFT_ARCHIVE_INTERVAL_SECS",
            "value":"60"
        }));
        if let Some(archive) = &spec.archive {
            env.push(json!({
                "name":"SIFT_ARCHIVE_DESTINATION",
                "value":archive.destination
            }));
        }
        if let Some(manifest_uri) = &spec.bootstrap.archive_manifest_uri {
            env.push(json!({
                "name":"SIFT_BOOTSTRAP_ARCHIVE_MANIFEST_URI",
                "value":manifest_uri
            }));
        }
    }
    if matches!(role, STORE_COMPONENT | CONTROL_COMPONENT | ALL_COMPONENT) {
        if let Some(archive) = &spec.archive {
            if archive.destination.starts_with("gs://") {
                env.push(json!({"name":"SIFT_RECOVERY_DESTINATION","value":archive.destination}));
                env.push(json!({"name":"SIFT_RECOVERY_PROJECT","value":cx.name()}));
            }
        }
    }
    if matches!(role, STORE_COMPONENT | CONTROL_COMPONENT) {
        env.extend([
            json!({"name":"POD_NAME", "valueFrom":{"fieldRef":{"fieldPath":"metadata.name"}}}),
            json!({"name":"SHARD_COUNT", "value":"1"}),
            json!({"name":"REPLICAS_PER_SHARD", "value":"3"}),
            json!({"name":"VOTER_COUNT", "value":"3"}),
            json!({
                "name":"SIFT_RAFT_HEADLESS",
                "value":format!("{}-{role}-headless.{}.svc.cluster.local", cx.name(), cx.ns())
            }),
            json!({"name":"SIFT_PEER_PORT", "value":PEER_MTLS_PORT.to_string()}),
            json!({"name":"SIFT_PEER_MTLS", "value":"on"}),
            json!({"name":"SIFT_PEER_TLS_CERT", "value":"/var/run/secrets/sift/peer-tls/tls.crt"}),
            json!({"name":"SIFT_PEER_TLS_KEY", "value":"/var/run/secrets/sift/peer-tls/tls.key"}),
            json!({"name":"SIFT_PEER_TLS_CA", "value":"/var/run/secrets/sift/peer-tls/ca.crt"}),
        ]);
    }
    if matches!(role, CONTROL_COMPONENT | ALL_COMPONENT) {
        env.push(json!({"name":"SIFT_CONTROL_PROJECTS","value":cx.name()}));
        env.push(json!({"name":"SIFT_WEBHOOK_SECRET_DIRECTORY","value":"/var/run/secrets/sift/webhooks"}));
        env.push(json!({"name":"SIFT_WEBHOOK_ALLOWED_HOSTS","value":spec.alerting.allowed_hosts.join(",")}));
        if matches!(spec.auth, AuthMode::Kubernetes) {
            env.push(
                json!({"name":"SIFT_TOKEN_FILE","value":"/var/run/secrets/sift/client/token"}),
            );
        }
        if matches!(spec.auth, AuthMode::Required) {
            if spec.tokens_secret_provider_class.is_some() {
                env.push(json!({"name":"SIFT_STATIC_TOKEN_FILE","value":"/var/run/secrets/sift/admin-token"}));
            } else if let Some(secret) = &spec.tokens_secret {
                env.push(json!({"name":"SIFT_TOKEN","valueFrom":{"secretKeyRef":{"name":secret,"key":"admin-token"}}}));
            }
        }
    }
    if matches!(spec.auth, AuthMode::Kubernetes) {
        env.extend([
            json!({"name":"SIFT_K8S_AUDIENCE", "value":"sift.axiom.dev"}),
            json!({"name":"POD_NAMESPACE", "valueFrom":{"fieldRef":{"fieldPath":"metadata.namespace"}}}),
        ]);
    }
    if matches!(spec.auth, AuthMode::Required) {
        env.push(json!({
            "name":"SIFT_TOKEN_REGISTRY_FILE",
            "value":"/var/run/secrets/sift/token-registry.json"
        }));
    }
    env
}

/// A pod volume read from a Secrets Store CSI `SecretProviderClass`.
pub(super) fn csi_secret_volume(name: &str, driver: &str, class: &str) -> Value {
    json!({"name": name, "csi": {"driver": driver, "readOnly": true, "volumeAttributes": {"secretProviderClass": class}}})
}

fn role_support_volumes(spec: &SiftSpec, role: &str) -> (Vec<Value>, Vec<Value>) {
    let mut volumes = Vec::new();
    let mut mounts = Vec::new();
    if matches!(role, CONTROL_COMPONENT | ALL_COMPONENT) {
        if let Some(class) = &spec.alerting.webhook_secret_provider_class {
            volumes.push(csi_secret_volume(
                "webhooks",
                &spec.secrets_csi_driver,
                class,
            ));
            mounts.push(json!({"name":"webhooks","mountPath":"/var/run/secrets/sift/webhooks","readOnly":true}));
        } else if let Some(secret) = &spec.alerting.webhook_secret {
            volumes
                .push(json!({"name":"webhooks","secret":{"secretName":secret,"defaultMode":288}}));
            mounts.push(json!({"name":"webhooks","mountPath":"/var/run/secrets/sift/webhooks","readOnly":true}));
        }
        if matches!(spec.auth, AuthMode::Kubernetes) {
            volumes.push(super::agent_workloads::projected_client_token_volume());
            mounts.push(super::agent_workloads::projected_client_token_mount());
        }
    }
    if matches!(role, STORE_COMPONENT | CONTROL_COMPONENT) {
        volumes.push(match &spec.peer_tls_secret_provider_class {
            Some(class) => csi_secret_volume("peer-tls", &spec.secrets_csi_driver, class),
            None => json!({
                "name":"peer-tls", "secret":{"secretName":spec.peer_tls_secret}
            }),
        });
        mounts.push(json!({
            "name":"peer-tls", "mountPath":"/var/run/secrets/sift/peer-tls", "readOnly":true
        }));
    }
    if matches!(spec.auth, AuthMode::Required) {
        if let Some(class) = &spec.tokens_secret_provider_class {
            volumes.push(csi_secret_volume("tokens", &spec.secrets_csi_driver, class));
            mounts.push(json!({
                "name":"tokens", "mountPath":"/var/run/secrets/sift", "readOnly":true
            }));
        } else if let Some(secret) = &spec.tokens_secret {
            volumes.push(json!({"name":"tokens", "secret":{"secretName":secret}}));
            mounts.push(json!({
                "name":"tokens", "mountPath":"/var/run/secrets/sift", "readOnly":true
            }));
        }
    }
    (volumes, mounts)
}

fn role_resources_json(spec: &SiftSpec, role: &str) -> Value {
    let overrides = spec.resources.roles.get(role);
    let requests = match overrides.and_then(|role| role.requests.as_ref()) {
        Some(set) => serde_json::to_value(set).expect("resource map is JSON"),
        None if !spec.resources.requests.is_empty() => {
            serde_json::to_value(&spec.resources.requests).expect("resource map is JSON")
        }
        None => json!({"cpu":"100m","memory":"256Mi"}),
    };
    let limits = overrides
        .and_then(|role| role.limits.as_ref())
        .unwrap_or(&spec.resources.limits);
    let mut resources = json!({ "requests": requests });
    if !limits.is_empty() {
        resources["limits"] = serde_json::to_value(limits).expect("resource map is JSON");
    }
    resources
}

fn role_container_plan(
    cx: &RenderCtx<'_>,
    spec: &SiftSpec,
    role: &str,
    mounts: Vec<Value>,
) -> render::ContainerPlan {
    let mut ports = vec![json!({"name":"http", "containerPort":HTTP_PORT})];
    if matches!(role, GATEWAY_COMPONENT | STORE_COMPONENT | ALL_COMPONENT) {
        ports.push(json!({"name":"otlp-grpc", "containerPort":OTLP_GRPC_PORT}));
    }
    if matches!(role, STORE_COMPONENT | CONTROL_COMPONENT) {
        ports.push(json!({"name":"raft-mtls", "containerPort":PEER_MTLS_PORT}));
    }
    let mut args = vec![
        "serve".into(),
        "--role".into(),
        role.into(),
        "--data-dir".into(),
        "/var/lib/sift".into(),
    ];
    if matches!(role, STORE_COMPONENT | CONTROL_COMPONENT | ALL_COMPONENT) {
        args.push("--retention-days".into());
        args.push(spec.retention_days.to_string());
    }
    let mut container = render::ContainerPlan::new("sift", &spec.image, args);
    container.ports = ports;
    container.env = role_env(cx, spec, role);
    container.volume_mounts = mounts;
    container.security_context = Some(container_security_context());
    container.resources = Some(role_resources_json(spec, role));
    container.readiness_probe = Some(
        json!({"httpGet":{"path":"/readyz","port":"http"},"periodSeconds":5,"timeoutSeconds":3,"failureThreshold":60}),
    );
    container.liveness_probe = Some(
        json!({"httpGet":{"path":"/healthz","port":"http"},"periodSeconds":15,"timeoutSeconds":5,"failureThreshold":3}),
    );
    container.startup_probe = Some(
        json!({"httpGet":{"path":"/healthz","port":"http"},"periodSeconds":5,"timeoutSeconds":3,"failureThreshold":120}),
    );
    container
}

/// The Kubernetes tolerations of the role Pods. Only the fields that are set
/// are written, so the API server applies its own defaults to the rest.
pub(super) fn tolerations_json(spec: &SiftSpec) -> Vec<Value> {
    spec.placement
        .tolerations
        .iter()
        .map(|toleration| {
            let mut object = serde_json::Map::new();
            let fields = [
                ("key", &toleration.key),
                ("operator", &toleration.operator),
                ("value", &toleration.value),
                ("effect", &toleration.effect),
            ];
            for (name, value) in fields {
                if let Some(value) = value {
                    object.insert(name.to_string(), json!(value));
                }
            }
            if let Some(seconds) = toleration.toleration_seconds {
                object.insert("tolerationSeconds".to_string(), json!(seconds));
            }
            Value::Object(object)
        })
        .collect()
}

fn role_pod_plan(cx: &RenderCtx<'_>, spec: &SiftSpec, role: &str) -> render::PodPlan {
    let (volumes, mounts) = role_support_volumes(spec, role);
    let service_account = if matches!(role, STORE_COMPONENT | CONTROL_COMPONENT) {
        format!("{}-{role}", cx.name())
    } else {
        cx.name().to_string()
    };
    let mut runtime = render::PodRuntimePolicy::restricted(
        service_account,
        serde_json::to_value(&spec.placement.node_selector).expect("node selector is JSON"),
    )
    .with_automount_service_account_token(matches!(spec.auth, AuthMode::Kubernetes))
    .with_volumes(volumes)
    .with_tolerations(tolerations_json(spec));
    if matches!(role, STORE_COMPONENT | CONTROL_COMPONENT) {
        runtime = runtime.with_affinity(render::dedicated_node_affinity(
            serde_json::to_value(full_role_selector(cx, role)).expect("role selector is JSON"),
        ));
    }
    render::PodPlan::new(role, role_container_plan(cx, spec, role, mounts), runtime)
        .with_selector_labels(role_selector_labels(role))
        .with_labels(role_extra_labels(role))
}

pub(super) fn client_service_plan(cx: &RenderCtx<'_>) -> render::ServicePlan {
    render::ServicePlan::cluster_ip(
        cx.name(),
        "frontend",
        role_selector_labels(GATEWAY_COMPONENT),
        vec![
            render::ServicePortPlan::tcp("http", HTTP_PORT, "http"),
            render::ServicePortPlan::tcp("otlp-grpc", OTLP_GRPC_PORT, "otlp-grpc"),
        ],
    )
    .with_selector_component(GATEWAY_COMPONENT)
}

pub(super) fn single_node_service_plan(cx: &RenderCtx<'_>) -> render::ServicePlan {
    render::ServicePlan::cluster_ip(
        cx.name(),
        "frontend",
        role_selector_labels(ALL_COMPONENT),
        vec![
            render::ServicePortPlan::tcp("http", HTTP_PORT, "http"),
            render::ServicePortPlan::tcp("otlp-grpc", OTLP_GRPC_PORT, "otlp-grpc"),
        ],
    )
    .with_selector_component(ALL_COMPONENT)
}

pub(super) fn role_service_plan(cx: &RenderCtx<'_>, role: &str) -> render::ServicePlan {
    let name = role_name(cx, role);
    let mut ports = vec![render::ServicePortPlan::tcp("http", HTTP_PORT, "http")];
    if matches!(role, GATEWAY_COMPONENT | STORE_COMPONENT) {
        ports.push(render::ServicePortPlan::tcp(
            "otlp-grpc",
            OTLP_GRPC_PORT,
            "otlp-grpc",
        ));
    }
    render::ServicePlan::cluster_ip(name, role, role_selector_labels(role), ports)
}

pub(super) fn headless_service_plan(cx: &RenderCtx<'_>, role: &str) -> render::ServicePlan {
    let name = format!("{}-headless", role_name(cx, role));
    render::ServicePlan::headless(
        name,
        role,
        role_selector_labels(role),
        vec![render::ServicePortPlan::tcp(
            "raft-mtls",
            PEER_MTLS_PORT,
            "raft-mtls",
        )],
    )
}

pub(super) fn stateful_role_plan(
    cx: &RenderCtx<'_>,
    spec: &SiftSpec,
    role: &str,
) -> render::StatefulSetPlan {
    let name = role_name(cx, role);
    let headless = format!("{name}-headless");
    // The single-node Pod is the only replica and has no headless Service.
    let (service_name, replicas) = if role == ALL_COMPONENT {
        (cx.name().to_string(), 1)
    } else {
        (headless, 3)
    };
    render::StatefulSetPlan::new(
        name,
        service_name,
        replicas,
        role_pod_plan(cx, spec, role),
        render::PersistentVolumeClaimPlan::new(
            "data",
            role,
            storage_size(spec, role),
            "/var/lib/sift",
        ),
    )
}

pub(super) fn deployment_role_plan(
    cx: &RenderCtx<'_>,
    spec: &SiftSpec,
    role: &str,
) -> render::DeploymentPlan {
    let name = role_name(cx, role);
    let claim = format!("{name}-data");
    let mut deployment = render::DeploymentPlan::new(name, 1, role_pod_plan(cx, spec, role))
        .with_persistent_claim(render::PersistentVolumeClaimPlan::new(
            claim,
            role,
            storage_size(spec, role),
            "/var/lib/sift",
        ));
    deployment.strategy = Some(json!({"type":"Recreate"}));
    deployment
}

pub(super) fn disruption_budget_plan(
    cx: &RenderCtx<'_>,
    role: &str,
    min_available: u32,
) -> render::PodDisruptionBudgetPlan {
    let name = role_name(cx, role);
    render::PodDisruptionBudgetPlan::min_available(
        name,
        role,
        role_selector_labels(role),
        min_available,
    )
}

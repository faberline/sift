// HANDWRITE-BEGIN gap="sift-deployment-cli-tests" tracker="1606" reason="Verify all Dockerfile and layered Kubernetes artifact commands render expected contracts."
use std::{
    collections::HashMap,
    process::{Command, Output},
};

use serde::Deserialize;
use serde_json::{json, Value};
use service_k8s::{ManagedService, ReadyFacts};
use sift::operations::{AuthMode, Sift};

fn sift_output(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sift"))
        .args(args)
        .output()
        .expect("run sift command")
}

fn sift(args: &[&str]) -> String {
    let output = sift_output(args);
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).expect("utf-8 deployment output")
}

// <HANDWRITE gap="missing-generator:unit-test" tracker="1675" reason="Verify collector rendering preserves the least-privilege node-log contract.">
#[test]
fn layered_deployment_cli_renders_all_artifact_planes() {
    let dockerfile = sift(&["dockerfile", "render", "--variant", "source"]);
    assert!(dockerfile.contains("FROM rust:"));
    assert!(dockerfile.contains("COPY --chown=65532:65532"));
    assert!(dockerfile.contains("next:"));

    let release_dockerfile = sift(&[
        "dockerfile",
        "render",
        "--variant",
        "release",
        "--version",
        "sift@0.1.1",
    ]);
    assert!(release_dockerfile.contains("SIFT_VERSION=0.1.1"));
    assert!(release_dockerfile.contains("ARG TARGETARCH=amd64"));
    assert!(release_dockerfile.contains("x86_64-unknown-linux-musl"));
    assert!(release_dockerfile.contains("aarch64-unknown-linux-musl"));
    assert!(release_dockerfile.contains("gcr.io/distroless/static-debian12:nonroot"));
    assert!(release_dockerfile.contains("sha256sum -c -"));

    let crd = sift(&["k8s", "crd", "render"]);
    assert!(crd.contains("kind: CustomResourceDefinition"));
    assert!(crd.contains("sifts.sift.axiom.dev"));

    let operator = sift(&[
        "k8s",
        "operator",
        "render",
        "--namespace",
        "sift-system",
        "--image",
        "example.invalid/sift-operator:gke-test",
    ]);
    assert!(operator.contains("kind: Namespace"));
    assert!(operator.contains("kind: Deployment"));
    assert!(operator.contains("sift k8s operator run"));
    assert!(operator.contains("runAsNonRoot: true"));
    assert!(operator.contains("example.invalid/sift-operator:gke-test"));
    assert!(operator.contains("resources: [\"leases\"]"));
    assert!(operator.contains("resources: [\"cronjobs\"]"));
    assert!(operator.contains("serviceaccounts"));
    assert!(operator.contains("daemonsets"));
    assert!(operator.contains("poddisruptionbudgets"));
    assert!(operator.contains("networkpolicies"));

    let instance = sift(&["k8s", "instance", "render", "--profile", "dev"]);
    assert!(instance.contains("kind: Sift"));
    assert!(instance.contains("replicasPerShard: 3"));
    assert!(instance.contains("voterCount: 3"));
    assert!(instance.contains("gcpProjectId:"));
    assert!(instance.contains("gkeClusterName:"));
    assert!(instance.contains("gkeLocation:"));
    assert!(instance.contains("peerTlsSecret:"));
    assert!(instance.contains("auth: \"off\""));
    assert!(instance.contains("image: REPLACE_ME__SIFT_IMAGE_DIGEST"));
    assert!(instance.contains("storeSize: 50Gi"));
    assert!(instance.contains("controlSize: 5Gi"));
    assert!(instance.contains("gatewaySize: 2Gi"));
    assert!(instance.contains("querySize: 2Gi"));

    let collector = sift(&[
        "k8s",
        "collector",
        "render",
        "--namespace",
        "observability",
        "--image",
        "example.invalid/sift:1.2.3",
    ]);
    assert!(collector.contains("kind: DaemonSet"));
    assert!(collector.contains("namespace: observability"));
    assert!(collector.contains("image: example.invalid/sift:1.2.3"));
    assert!(collector.contains("automountServiceAccountToken: false"));
    assert!(collector.contains("path: /var/log/pods"));
    assert!(collector.contains("mountPath: /var/log/pods\n              readOnly: true"));
    assert!(collector.contains("path: /var/lib/sift"));
    assert!(collector.contains("secretKeyRef:"));
    assert!(collector.contains("configMapKeyRef:"));
    assert!(collector.contains("fieldPath: spec.nodeName"));
    assert!(collector.contains("chown -R 65532:65532 /var/lib/sift/agent"));
    assert!(collector.contains("runAsNonRoot: true"));
    assert!(collector.contains("- name: collector\n          image: example.invalid/sift:1.2.3"));
    assert!(collector.contains("runAsNonRoot: false\n            runAsUser: 0"));
    assert!(collector.contains("readOnlyRootFilesystem: true"));
    assert!(collector.contains("seccompProfile:"));
    assert!(collector.contains("drop: [\"ALL\"]"));
    assert!(!collector.contains("privileged: true"));
    assert!(collector.contains("requests: { cpu: 25m, memory: 64Mi }"));
    assert!(collector.contains("limits: { cpu: 500m, memory: 256Mi }"));
    assert!(!collector.contains("kind: ClusterRole"));
    assert!(!collector.contains("kind: Role"));
    assert!(!collector.contains("REPLACE_"));

    let ingest_help = sift(&["llm", "--topic", "ingest"]);
    assert!(ingest_help.contains("--cri-root /var/log/pods"));
    assert!(ingest_help.contains("OTLP/gRPC on port 4317"));
    assert!(ingest_help.contains("/var/lib/sift/agent"));

    let operations_help = sift(&["llm", "--topic", "operations"]);
    assert!(operations_help.contains("backup --url <service> --dest <uri>"));
    assert!(operations_help.contains("sift mcp serve --stdio"));

    let backup_help = sift(&["backup", "--help"]);
    assert!(backup_help.contains("--url"));
    assert!(backup_help.contains("--data-dir"));
    assert!(backup_help.contains("--token"));
    let ambiguous = sift_output(&[
        "backup",
        "--url",
        "http://sift:7380",
        "--data-dir",
        "/tmp/offline-sift",
        "--dest",
        "file:///tmp/sift-backups",
    ]);
    assert!(!ambiguous.status.success());
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("cannot be used with"));

    let missing_source = sift_output(&["backup", "--dest", "file:///tmp/sift-backups"]);
    assert!(!missing_source.status.success());
    assert!(String::from_utf8_lossy(&missing_source.stderr).contains("required"));

    let offline_data = tempfile::tempdir().expect("offline journal directory");
    let offline_backup = tempfile::tempdir().expect("offline backup directory");
    let offline_destination = format!("file://{}", offline_backup.path().display());
    let offline = sift_output(&[
        "backup",
        "--data-dir",
        offline_data.path().to_str().expect("utf-8 temp path"),
        "--dest",
        &offline_destination,
    ]);
    assert!(offline.status.success(), "offline backup: {offline:?}");
}
// </HANDWRITE>

fn parse_yaml_documents(body: &str) -> Vec<Value> {
    serde_yaml::Deserializer::from_str(body)
        .map(|document| Value::deserialize(document).expect("parse Kubernetes YAML document"))
        .collect()
}

fn object<'a>(objects: &'a [Value], kind: &str, name: &str) -> &'a Value {
    objects
        .iter()
        .find(|object| object["kind"] == kind && object["metadata"]["name"] == name)
        .unwrap_or_else(|| panic!("missing {kind}/{name}"))
}

fn sift_resource(replicas_per_shard: u32, voter_count: u32) -> Sift {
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
            "image": "example.invalid/sift:gke-test",
            "peerTlsSecret": "sift-peer-tls",
            "replicasPerShard": replicas_per_shard,
            "voterCount": voter_count,
            "dataSize": "1Gi",
            "auth": "kubernetes",
            "backup": {
                "schedule": "*/5 * * * *",
                "destination": "gs://sift-acceptance/backups",
                "retentionSecs": 3600,
                "adminTokenSecret": "sift-backup-admin"
            }
        }
    }))
    .expect("decode Sift resource")
}

#[test]
fn kubernetes_auth_renders_the_runtime_auth_delegator_binding() {
    let sift = sift_resource(3, 3);
    let objects = sift.render();
    let binding = object(
        &objects,
        "ClusterRoleBinding",
        "sift.observability.events.auth-delegator",
    );

    assert!(binding["metadata"].get("namespace").is_none());
    assert!(binding["metadata"].get("ownerReferences").is_none());
    assert_eq!(
        binding["metadata"]["labels"]["sift.axiom.dev/owner-namespace"],
        "observability"
    );
    assert_eq!(
        binding["metadata"]["labels"]["service-k8s.axiom.dev/owner-uid"],
        "sift-owner-uid"
    );
    assert_eq!(binding["roleRef"]["kind"], "ClusterRole");
    assert_eq!(binding["roleRef"]["name"], "system:auth-delegator");
    assert_eq!(
        binding["subjects"],
        json!([
            {
                "kind": "ServiceAccount",
                "name": "events",
                "namespace": "observability"
            },
            {
                "kind": "ServiceAccount",
                "name": "events-store",
                "namespace": "observability"
            },
            {"kind":"ServiceAccount","name":"events-control","namespace":"observability"}
        ])
    );

    let targets = sift.cluster_scoped_children();
    assert_eq!(targets.len(), 1);
    assert!(targets[0].desired());
    assert_eq!(targets[0].kind(), "ClusterRoleBinding");
    assert_eq!(
        targets[0].expected_labels()["service-k8s.axiom.dev/owner-uid"],
        "sift-owner-uid"
    );

    let mut disabled = sift.clone();
    disabled.spec.auth = AuthMode::Off;
    assert!(disabled
        .render()
        .iter()
        .all(|object| object["kind"] != "ClusterRoleBinding"));
    let targets = disabled.cluster_scoped_children();
    assert_eq!(targets.len(), 1);
    assert!(!targets[0].desired());
}

#[test]
fn role_egress_has_no_world_wide_dns_or_https_rule() {
    let sift = sift_resource(3, 3);
    let objects = sift.render();

    for policy in objects
        .iter()
        .filter(|object| object["kind"] == "NetworkPolicy")
    {
        for rule in policy["spec"]["egress"].as_array().expect("egress rules") {
            let restricted_port = rule["ports"]
                .as_array()
                .expect("egress ports")
                .iter()
                .any(|port| matches!(port["port"].as_i64(), Some(53 | 443)));
            if restricted_port {
                assert!(
                    rule["to"]
                        .as_array()
                        .expect("egress peers")
                        .iter()
                        .all(|peer| peer.as_object().is_some_and(|peer| !peer.is_empty())),
                    "{} contains a world-wide DNS/HTTPS peer: {rule}",
                    policy["metadata"]["name"]
                );
            }
        }
    }

    let backup_external = object(&objects, "FQDNNetworkPolicy", "events-backup-google-apis");
    assert_eq!(
        backup_external["spec"]["egress"][0]["matches"],
        json!([{"name":"storage.googleapis.com"}])
    );
    assert_eq!(
        backup_external["spec"]["egress"][0]["ports"],
        json!([{"protocol":"TCP", "port":443}])
    );
    assert_eq!(
        backup_external["spec"]["podSelector"]["matchLabels"],
        json!({
            "app.kubernetes.io/name": "sift",
            "app.kubernetes.io/instance": "events",
            "app.kubernetes.io/component": "backup",
            "sift.axiom.dev/role": "backup"
        })
    );

    let mut no_gcs = sift.clone();
    no_gcs.spec.backup = None;
    let prunes = no_gcs.prunes();
    assert!(prunes.iter().any(|target| {
        target.api_version() == "networking.gke.io/v1alpha1"
            && target.kind() == "FQDNNetworkPolicy"
            && target.name() == "events-backup-google-apis"
    }));
}

#[tokio::test]
async fn reconcile_limits_egress_to_the_discovered_api_endpoint() {
    // Serves the endpoints this test checks, and the FQDN discovery of the GCS backup.
    let client = fqdn_client(true);
    let api_rule = json!({
        "to": [{"ipBlock": {"cidr": "10.20.30.40/32"}}],
        "ports": [{"protocol": "TCP", "port": 6443}]
    });
    for auth in [AuthMode::Off, AuthMode::Required, AuthMode::Kubernetes] {
        let mut sift = sift_resource(3, 3);
        sift.spec.auth = auth.clone();
        let offline = sift.render();
        let plan = sift
            .reconcile_plan(client.clone())
            .await
            .expect("discover the Kubernetes API endpoint");

        for role in ["agent", "gateway", "query", "store", "control", "backup"] {
            let name = format!("events-{role}-network");
            let mut expected = object(&offline, "NetworkPolicy", &name).clone();
            assert!(!expected.to_string().contains("10.20.30.40/32"));
            assert!(!expected.to_string().contains("0.0.0.0/0"));
            if role == "agent" || (matches!(auth, AuthMode::Kubernetes) && role != "backup") {
                expected["spec"]["egress"]
                    .as_array_mut()
                    .expect("egress rules")
                    .push(api_rule.clone());
            }
            assert_eq!(
                object(plan.children(), "NetworkPolicy", &name),
                &expected,
                "{auth:?} auth, {role} egress"
            );
        }
    }
}

#[tokio::test]
async fn reconcile_fails_closed_when_the_kubernetes_api_has_no_ready_endpoint() {
    let service = tower::service_fn(
        |_request: axum::http::Request<kube::client::Body>| async move {
            let body = json!({
                "apiVersion": "v1",
                "kind": "Endpoints",
                "metadata": {"name":"kubernetes", "namespace":"default"},
                "subsets": []
            });
            Ok::<_, std::convert::Infallible>(
                axum::http::Response::builder()
                    .status(200)
                    .header("content-type", "application/json")
                    .body(kube::client::Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
        },
    );
    let client = kube::Client::new(service, "default");
    for auth in [AuthMode::Off, AuthMode::Required, AuthMode::Kubernetes] {
        let mut sift = sift_resource(3, 3);
        sift.spec.auth = auth.clone();
        let error = match sift.reconcile_plan(client.clone()).await {
            Ok(_) => panic!("{auth:?} auth must not start without a bounded API endpoint"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("has no ready addresses"),
            "unexpected error with {auth:?} auth: {error:#}"
        );
    }
}

#[test]
fn operator_yaml_is_parseable_and_contains_gke_control_plane_dependencies() {
    let crd = parse_yaml_documents(&sift::operations::crd_yaml());
    let crd = object(&crd, "CustomResourceDefinition", "sifts.sift.axiom.dev");
    let spec_schema = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]
        ["spec"]["properties"];
    assert_eq!(spec_schema["replicasPerShard"]["minimum"], 3);
    assert_eq!(spec_schema["replicasPerShard"]["maximum"], 3);
    assert_eq!(
        spec_schema["auth"]["enum"],
        json!(["off", "required", "kubernetes"])
    );
    assert_eq!(spec_schema["peerTlsSecret"]["type"], "string");
    assert_eq!(
        spec_schema["backup"]["properties"]["adminTokenSecret"]["type"],
        "string"
    );

    let yaml = sift::operations::operator_yaml_with_image(
        "observability-system",
        "asia-east1-docker.pkg.dev/example/axiom/sift:gke-test",
    )
    .expect("render operator YAML");
    let documents = parse_yaml_documents(&yaml);

    assert_eq!(
        object(&documents, "Namespace", "observability-system")["apiVersion"],
        "v1"
    );
    let deployment = object(&documents, "Deployment", "sift-operator");
    assert_eq!(deployment["metadata"]["namespace"], "observability-system");
    assert_eq!(
        deployment["spec"]["template"]["spec"]["containers"][0]["image"],
        "asia-east1-docker.pkg.dev/example/axiom/sift:gke-test"
    );

    let role = object(&documents, "ClusterRole", "sift-operator");
    let rules = role["rules"].as_array().expect("ClusterRole rules");
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!(["sift.axiom.dev"])
            && rule["resources"] == json!(["sifts"])
            && rule["verbs"].as_array().is_some_and(|verbs| {
                verbs.contains(&json!("delete")) && verbs.contains(&json!("patch"))
            })
    }));
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!(["sift.axiom.dev"])
            && rule["resources"] == json!(["projects"])
            && rule["verbs"] == json!(["get", "create", "update"])
    }));
    assert!(rules.contains(&json!({
        "apiGroups": [""],
        "resources": ["pods"],
        "verbs": ["get", "list"]
    })));
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!(["sift.axiom.dev"])
            && rule["resources"]
                .as_array()
                .is_some_and(|resources| resources.contains(&json!("sifts/finalizers")))
            && rule["verbs"]
                .as_array()
                .is_some_and(|verbs| verbs.contains(&json!("update")))
    }));
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!(["coordination.k8s.io"])
            && rule["resources"] == json!(["leases"])
    }));
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!(["batch"]) && rule["resources"] == json!(["cronjobs"])
    }));
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!(["policy"])
            && rule["resources"] == json!(["poddisruptionbudgets"])
    }));
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!(["networking.k8s.io"])
            && rule["resources"] == json!(["networkpolicies"])
    }));
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!(["networking.gke.io"])
            && rule["resources"] == json!(["fqdnnetworkpolicies"])
    }));
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!(["rbac.authorization.k8s.io"])
            && rule["resources"] == json!(["roles", "rolebindings"])
    }));
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!(["rbac.authorization.k8s.io"])
            && rule["resources"] == json!(["clusterrolebindings"])
            && rule["verbs"]
                .as_array()
                .is_some_and(|verbs| verbs.contains(&json!("patch")))
    }));
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!(["rbac.authorization.k8s.io"])
            && rule["resources"] == json!(["clusterroles"])
            && rule["resourceNames"] == json!(["system:auth-delegator"])
            && rule["verbs"] == json!(["bind"])
    }));
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!([""])
            && rule["resources"]
                .as_array()
                .is_some_and(|resources| resources.contains(&json!("serviceaccounts")))
    }));
    assert!(rules.iter().any(|rule| {
        rule["apiGroups"] == json!([""])
            && rule["resources"]
                .as_array()
                .is_some_and(|resources| resources.contains(&json!("endpoints")))
    }));
    assert!(
        sift::operations::operator_yaml_with_image("INVALID", "example.invalid/sift:1").is_err()
    );
    assert!(sift::operations::operator_yaml_with_image("sift-system", "{invalid-yaml}").is_err());
}

#[test]
fn role_topology_owns_children_and_wires_protected_live_backup() {
    let sift = sift_resource(3, 3);
    let objects = sift.render();

    for child in &objects {
        if child["kind"] == "ClusterRoleBinding" {
            continue;
        }
        assert_eq!(child["metadata"]["namespace"], "observability");
        assert_eq!(
            child["metadata"]["ownerReferences"][0]["uid"],
            "sift-owner-uid"
        );
    }

    for name in ["events-store-headless", "events-control-headless"] {
        let headless = object(&objects, "Service", name);
        assert_eq!(headless["spec"]["clusterIP"], "None");
        assert_eq!(headless["spec"]["publishNotReadyAddresses"], true);
        assert!(headless["spec"]["ports"]
            .as_array()
            .expect("headless ports")
            .iter()
            .any(|port| port["name"] == "raft-mtls" && port["port"] == 7381));
    }

    let client = object(&objects, "Service", "events");
    assert_eq!(client["spec"]["type"], "ClusterIP");
    assert_eq!(client["spec"]["selector"]["sift.axiom.dev/role"], "gateway");
    for name in ["events-store", "events-control"] {
        object(&objects, "Service", name);
    }

    for (kind, name, role) in [
        ("StatefulSet", "events-store", "store"),
        ("StatefulSet", "events-control", "control"),
        ("Deployment", "events-gateway", "gateway"),
        ("Deployment", "events-query", "query"),
        ("DaemonSet", "events-agent", "agent"),
    ] {
        let workload = object(&objects, kind, name);
        assert_eq!(
            workload["spec"]["template"]["spec"]["serviceAccountName"],
            if role == "store" {
                "events-store"
            } else if role == "control" {
                "events-control"
            } else {
                "events"
            }
        );
        assert_eq!(
            workload["spec"]["template"]["spec"]["enableServiceLinks"],
            false
        );
        assert_eq!(
            workload["spec"]["template"]["spec"]["automountServiceAccountToken"],
            role != "agent"
        );
        assert_eq!(
            workload["spec"]["template"]["metadata"]["labels"]["sift.axiom.dev/role"],
            role
        );
    }
    let project_role = object(&objects, "Role", "events-agent-project");
    assert_eq!(
        project_role["rules"][0],
        json!({
            "apiGroups":["sift.axiom.dev"],
            "resources":["projects"],
            "resourceNames":["events"],
            "verbs":["get", "create"]
        })
    );
    let project_binding = object(&objects, "RoleBinding", "events-agent-project");
    assert_eq!(project_binding["subjects"][0]["name"], "events");
    assert_eq!(project_binding["subjects"][0]["namespace"], "observability");
    assert_eq!(project_binding["subjects"].as_array().unwrap().len(), 1);
    let backup_binding = object(&objects, "RoleBinding", "events-backup-project");
    assert_eq!(backup_binding["subjects"][0]["name"], "events-backup");
    assert_eq!(backup_binding["subjects"][0]["namespace"], "observability");
    assert_eq!(
        object(&objects, "Role", "events-backup-project")["rules"][0],
        json!({
            "apiGroups":["sift.axiom.dev"],"resources":["projects"],"verbs":["update"]
        })
    );
    let agent_pod = &object(&objects, "DaemonSet", "events-agent")["spec"]["template"]["spec"];
    assert!(agent_pod["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|volume| {
            volume["name"] == "data"
                && volume["hostPath"]["path"] == "/var/lib/sift/agents/observability/events"
        }));
    assert!(agent_pod["volumes"]
        .as_array()
        .expect("agent volumes")
        .iter()
        .any(|volume| {
            volume["name"] == "sift-client-token"
                && volume["projected"]["sources"][0]["serviceAccountToken"]["audience"]
                    == "sift.axiom.dev"
        }));
    let agent_env = agent_pod["containers"][0]["env"]
        .as_array()
        .expect("agent env");
    assert!(agent_env.iter().any(|entry| {
        entry["name"] == "SIFT_TOKEN_FILE" && entry["value"] == "/var/run/secrets/sift/client/token"
    }));
    assert_eq!(
        object(&objects, "StatefulSet", "events-store")["spec"]["replicas"],
        3
    );
    assert_eq!(
        object(&objects, "StatefulSet", "events-control")["spec"]["replicas"],
        3
    );
    let gateway_env = object(&objects, "Deployment", "events-gateway")["spec"]["template"]["spec"]
        ["containers"][0]["env"]
        .as_array()
        .expect("gateway env");
    for (name, value) in [
        (
            "SIFT_STORE_ENDPOINT",
            "http://events-store.observability.svc.cluster.local:7380",
        ),
        (
            "SIFT_STORE_GRPC_ENDPOINT",
            "http://events-store.observability.svc.cluster.local:4317",
        ),
        (
            "SIFT_QUERY_ENDPOINT",
            "http://events-query.observability.svc.cluster.local:7380",
        ),
    ] {
        assert!(gateway_env
            .iter()
            .any(|entry| entry["name"] == name && entry["value"] == value));
    }
    for role in ["store", "control"] {
        let pod =
            &object(&objects, "StatefulSet", &format!("events-{role}"))["spec"]["template"]["spec"];
        assert!(pod["volumes"]
            .as_array()
            .expect("pod volumes")
            .iter()
            .any(|volume| {
                volume["name"] == "peer-tls" && volume["secret"]["secretName"] == "sift-peer-tls"
            }));
        let container = &pod["containers"][0];
        assert!(container["ports"]
            .as_array()
            .expect("container ports")
            .iter()
            .any(|port| port["name"] == "raft-mtls" && port["containerPort"] == 7381));
        let env = container["env"].as_array().expect("container env");
        let expected_headless = format!("events-{role}-headless.observability.svc.cluster.local");
        assert!(env.iter().any(|entry| {
            entry["name"] == "SIFT_RAFT_HEADLESS" && entry["value"] == expected_headless
        }));
        for (name, value) in [
            ("SIFT_PEER_MTLS", "on"),
            ("SIFT_PEER_PORT", "7381"),
            (
                "SIFT_PEER_TLS_CERT",
                "/var/run/secrets/sift/peer-tls/tls.crt",
            ),
            (
                "SIFT_PEER_TLS_KEY",
                "/var/run/secrets/sift/peer-tls/tls.key",
            ),
            ("SIFT_PEER_TLS_CA", "/var/run/secrets/sift/peer-tls/ca.crt"),
        ] {
            assert!(env
                .iter()
                .any(|entry| entry["name"] == name && entry["value"] == value));
        }
    }
    let default_deny = object(&objects, "NetworkPolicy", "events-network");
    assert_eq!(default_deny["spec"]["ingress"], json!([]));
    assert_eq!(default_deny["spec"]["egress"], json!([]));
    let store_network = object(&objects, "NetworkPolicy", "events-store-network");
    assert!(store_network["spec"]["ingress"]
        .as_array()
        .expect("store ingress rules")
        .iter()
        .any(|rule| {
            rule["ports"]
                .as_array()
                .expect("store ingress ports")
                .iter()
                .any(|port| port["port"] == 7381)
                && rule["from"][0]["podSelector"]["matchLabels"]["sift.axiom.dev/role"] == "store"
        }));
    for role in ["gateway", "query", "agent", "backup"] {
        let policy = object(&objects, "NetworkPolicy", &format!("events-{role}-network"));
        assert!(
            !policy["spec"]["ingress"].to_string().contains("7381"),
            "Raft must not be reachable through the {role} role policy"
        );
    }

    let cron_job = object(&objects, "CronJob", "events-backup");
    assert!(cron_job["spec"].get("suspend").is_none());
    assert!(cron_job["metadata"].get("annotations").is_none());
    assert_eq!(
        cron_job["spec"]["jobTemplate"]["spec"]["template"]["spec"]["serviceAccountName"],
        "events-backup"
    );
    let backup_pod = &cron_job["spec"]["jobTemplate"]["spec"]["template"]["spec"];
    assert!(backup_pod["volumes"]
        .as_array()
        .expect("backup volumes")
        .iter()
        .any(|volume| volume["name"] == "sift-client-token"));
    assert!(backup_pod["containers"][0]["volumeMounts"]
        .as_array()
        .expect("backup mounts")
        .iter()
        .any(|mount| mount["name"] == "sift-client-token"));
    let backup_args = backup_pod["containers"][0]["args"]
        .as_array()
        .expect("backup args");
    assert!(backup_args.windows(2).any(|pair| {
        pair[0] == "--url" && pair[1] == "http://events.observability.svc.cluster.local:7380"
    }));
    assert!(!backup_args.contains(&json!("--data-dir")));
    assert!(backup_args.windows(2).any(|pair| {
        pair[0] == "--token-file" && pair[1] == "/var/run/secrets/sift/client/token"
    }));
    assert!(backup_args
        .windows(2)
        .any(|pair| pair[0] == "--project" && pair[1] == "events"));
    assert!(backup_pod["containers"][0]["env"]
        .as_array()
        .expect("backup env")
        .is_empty());

    let status = sift.status_patch(&ReadyFacts::new(HashMap::from([
        ("events-store".to_string(), 3),
        ("events-control".to_string(), 3),
        ("events-gateway".to_string(), 1),
        ("events-query".to_string(), 1),
        ("events-agent".to_string(), 1),
    ])));
    assert_eq!(status["status"]["phase"], "Ready");
    assert_eq!(status["status"]["observedGeneration"], 7);
    assert_eq!(status["status"]["desiredShardCount"], 1);
    assert_eq!(status["status"]["currentShardCount"], 1);
    assert_eq!(status["status"]["desiredReplicasPerShard"], 3);
    assert_eq!(status["status"]["currentReadyReplicasPerShard"], 3);
    assert_eq!(status["status"]["backupPhase"], "Configured");
    assert!(status["status"]["backupMessage"]
        .as_str()
        .expect("backup message")
        .contains("execution evidence"));
    assert!(!status["status"]["backupMessage"]
        .as_str()
        .unwrap()
        .contains("Passed"));

    let mut no_backup = sift_resource(1, 1);
    no_backup.spec.backup = None;
    let status = no_backup.status_patch(&ReadyFacts::new(HashMap::from([
        ("events-store".to_string(), 3),
        ("events-control".to_string(), 3),
        ("events-gateway".to_string(), 1),
        ("events-query".to_string(), 1),
        ("events-agent".to_string(), 1),
    ])));
    assert_eq!(status["status"]["backupPhase"], "NotConfigured");
}

#[test]
fn unsupported_membership_is_refused_in_status_without_weakening_the_rendered_quorum() {
    let sift = sift_resource(1, 1);
    let objects = sift.render();
    let stateful_set = object(&objects, "StatefulSet", "events-store");
    assert_eq!(stateful_set["spec"]["replicas"], 3);

    let env = stateful_set["spec"]["template"]["spec"]["containers"][0]["env"]
        .as_array()
        .expect("Sift env");
    let env_value = |name: &str| {
        env.iter()
            .find(|entry| entry["name"] == name)
            .and_then(|entry| entry["value"].as_str())
            .unwrap_or_else(|| panic!("missing {name}"))
    };
    assert_eq!(env_value("REPLICAS_PER_SHARD"), "3");
    assert_eq!(env_value("VOTER_COUNT"), "3");
    assert!(object(&objects, "CronJob", "events-backup")["spec"]
        .get("suspend")
        .is_none());

    let status = sift.status_patch(&ReadyFacts::new(HashMap::from([(
        "events-store".to_string(),
        3,
    )])));
    assert_eq!(status["status"]["phase"], "UnsupportedTopology");
    assert_eq!(status["status"]["desiredReplicasPerShard"], 1);

    let legacy_zero_defaults = sift_resource(0, 0);
    let status = legacy_zero_defaults.status_patch(&ReadyFacts::new(HashMap::new()));
    assert_eq!(status["status"]["phase"], "UnsupportedTopology");
    assert_eq!(status["status"]["desiredReplicasPerShard"], 0);
}

#[test]
fn mvp_crd_and_operator_render_archive_restore_limits_and_role_storage() {
    let crd = parse_yaml_documents(&sift::operations::crd_yaml());
    let crd = object(&crd, "CustomResourceDefinition", "sifts.sift.axiom.dev");
    let spec_schema = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]
        ["spec"]["properties"];
    assert_eq!(
        spec_schema["archive"]["properties"]["destination"]["type"],
        "string"
    );
    assert_eq!(
        spec_schema["bootstrap"]["properties"]["archiveManifestUri"]["type"],
        "string"
    );
    for field in ["storeSize", "controlSize", "gatewaySize", "querySize"] {
        assert_eq!(
            spec_schema["storage"]["properties"][field]["type"],
            "string"
        );
    }
    assert_eq!(
        spec_schema["ingest"]["properties"]["maxItemsPerMinute"]["minimum"],
        1
    );
    assert_eq!(
        spec_schema["ingest"]["properties"]["maxConcurrentRequests"]["minimum"],
        1
    );
    assert_eq!(
        spec_schema["placement"]["properties"]["nodeSelector"]["type"],
        "object"
    );
    assert_eq!(
        spec_schema["alerting"]["properties"]["allowedHosts"],
        json!({
            "type": "array",
            "maxItems": 32,
            "x-kubernetes-list-type": "set",
            "items": {"type": "string", "maxLength": 253, "pattern": "^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$"}
        })
    );

    let sift: Sift = serde_json::from_value(json!({
        "apiVersion": "sift.axiom.dev/v1alpha1",
        "kind": "Sift",
        "metadata": {
            "name": "mvp",
            "namespace": "observability",
            "uid": "mvp-owner-uid",
            "generation": 11
        },
        "spec": {
            "image": "example.invalid/sift@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "peerTlsSecret": "sift-peer-tls",
            "replicasPerShard": 3,
            "voterCount": 3,
            "auth": "kubernetes",
            "archive": {"destination": "gs://sift-mvp/archive"},
            "bootstrap": {"archiveManifestUri": "gs://sift-mvp/archive/manifest.json"},
            "storage": {
                "storeSize": "51Gi",
                "controlSize": "6Gi",
                "gatewaySize": "3Gi",
                "querySize": "4Gi"
            },
            "ingest": {
                "maxItemsPerMinute": 720000,
                "maxConcurrentRequests": 32
            },
            "placement": {"nodeSelector": {"axiom-run-id": "mvp-run"}},
            "gcpProjectId": "example",
            "gkeClusterName": "shared",
            "gkeLocation": "asia-east1"
        }
    }))
    .expect("decode MVP Sift resource");
    let objects = sift.render();

    assert_eq!(
        object(&objects, "StatefulSet", "mvp-store")["spec"]["volumeClaimTemplates"][0]["spec"]
            ["resources"]["requests"]["storage"],
        "51Gi"
    );
    assert_eq!(
        object(&objects, "StatefulSet", "mvp-control")["spec"]["volumeClaimTemplates"][0]["spec"]
            ["resources"]["requests"]["storage"],
        "6Gi"
    );
    assert_eq!(
        object(&objects, "PersistentVolumeClaim", "mvp-gateway-data")["spec"]["resources"]
            ["requests"]["storage"],
        "3Gi"
    );
    assert_eq!(
        object(&objects, "PersistentVolumeClaim", "mvp-query-data")["spec"]["resources"]
            ["requests"]["storage"],
        "4Gi"
    );

    object(&objects, "ServiceAccount", "mvp-store");
    object(&objects, "ServiceAccount", "mvp-backup");
    assert_eq!(
        object(&objects, "StatefulSet", "mvp-store")["spec"]["template"]["spec"]
            ["serviceAccountName"],
        "mvp-store"
    );
    for (kind, name) in [
        ("StatefulSet", "mvp-store"),
        ("StatefulSet", "mvp-control"),
        ("Deployment", "mvp-gateway"),
        ("Deployment", "mvp-query"),
        ("DaemonSet", "mvp-agent"),
    ] {
        assert_eq!(
            object(&objects, kind, name)["spec"]["template"]["spec"]["nodeSelector"]
                ["axiom-run-id"],
            "mvp-run"
        );
    }

    let store_env = object(&objects, "StatefulSet", "mvp-store")["spec"]["template"]["spec"]
        ["containers"][0]["env"]
        .as_array()
        .expect("store env");
    for (name, value) in [
        ("SIFT_ARCHIVE_DESTINATION", "gs://sift-mvp/archive"),
        ("SIFT_ARCHIVE_INTERVAL_SECS", "60"),
        (
            "SIFT_BOOTSTRAP_ARCHIVE_MANIFEST_URI",
            "gs://sift-mvp/archive/manifest.json",
        ),
        ("SIFT_MAX_INGEST_ITEMS_PER_PROJECT_WINDOW", "720000"),
        ("SIFT_MAX_CONCURRENT_INGEST_PER_PROJECT", "32"),
        ("SIFT_MAX_EVENTS_PER_BATCH", "1000"),
    ] {
        assert!(store_env
            .iter()
            .any(|entry| entry["name"] == name && entry["value"] == value));
    }

    let status = sift.status_patch(&ReadyFacts::new(HashMap::from([
        ("mvp-store".to_string(), 3),
        ("mvp-control".to_string(), 3),
        ("mvp-gateway".to_string(), 1),
        ("mvp-query".to_string(), 1),
        ("mvp-agent".to_string(), 3),
    ])));
    assert_eq!(status["status"]["archivePhase"], "Configured");
    assert_eq!(status["status"]["archiveWatermark"], 0);
    assert_eq!(status["status"]["lastArchiveManifest"], "");
    assert_eq!(status["status"]["restorePhase"], "Restored");
    assert_eq!(
        status["status"]["restoreSourceManifest"],
        "gs://sift-mvp/archive/manifest.json"
    );
    assert_eq!(status["status"]["backpressure"], "Healthy");
    assert_eq!(status["status"]["lastDataError"], "");

    let restoring = sift.status_patch(&ReadyFacts::new(HashMap::from([
        ("mvp-store".to_string(), 1),
        ("mvp-control".to_string(), 3),
        ("mvp-gateway".to_string(), 1),
        ("mvp-query".to_string(), 1),
        ("mvp-agent".to_string(), 3),
    ])));
    assert_eq!(restoring["status"]["restorePhase"], "Restoring");
}

/// A fake Kubernetes API: the default/kubernetes endpoints, and API discovery
/// for networking.gke.io/v1alpha1, which lists FQDNNetworkPolicy only when
/// `served` is true.
fn fqdn_client(served: bool) -> kube::Client {
    let service = tower::service_fn(
        move |request: axum::http::Request<kube::client::Body>| async move {
            let (status, body) = match request.uri().path() {
                "/api/v1/namespaces/default/endpoints/kubernetes" => (
                    200,
                    json!({
                        "apiVersion": "v1",
                        "kind": "Endpoints",
                        "metadata": {"name":"kubernetes", "namespace":"default"},
                        "subsets": [{
                            "addresses": [{"ip":"10.20.30.40"}],
                            "ports": [{"name":"https", "port":6443, "protocol":"TCP"}]
                        }]
                    }),
                ),
                "/apis/networking.gke.io/v1alpha1" if served => (
                    200,
                    json!({
                        "kind": "APIResourceList",
                        "apiVersion": "v1",
                        "groupVersion": "networking.gke.io/v1alpha1",
                        "resources": [{
                            "name": "fqdnnetworkpolicies",
                            "singularName": "fqdnnetworkpolicy",
                            "namespaced": true,
                            "kind": "FQDNNetworkPolicy",
                            "verbs": ["get", "list"]
                        }]
                    }),
                ),
                "/apis/networking.gke.io/v1alpha1" => (
                    404,
                    json!({
                        "kind": "Status",
                        "apiVersion": "v1",
                        "status": "Failure",
                        "reason": "NotFound",
                        "code": 404,
                        "message": "not found"
                    }),
                ),
                other => panic!("unexpected Kubernetes request: {other}"),
            };
            Ok::<_, std::convert::Infallible>(
                axum::http::Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(kube::client::Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
        },
    );
    kube::Client::new(service, "default")
}

// Prune still reads google-apis policies (core v0.5.1 prune has no client); reconcile needs no FQDN support.
#[tokio::test]
async fn no_gcs_renders_no_fqdn_policy_and_needs_no_fqdn_support() {
    let mut sift = sift_resource(3, 3);
    sift.spec.backup = None;
    assert!(!sift
        .render()
        .iter()
        .any(|object| object["kind"] == "FQDNNetworkPolicy"));

    let plan = sift
        .reconcile_plan(fqdn_client(false))
        .await
        .expect("reconcile without GCS on a cluster without FQDN Network Policy");
    assert!(!plan
        .children()
        .iter()
        .any(|object| object["kind"] == "FQDNNetworkPolicy"));

    let prunes = sift.prunes();
    assert_eq!(prunes.len(), 3);
    assert!(prunes.iter().all(|target| {
        target.api_version() == "networking.gke.io/v1alpha1" && target.kind() == "FQDNNetworkPolicy"
    }));
}

#[tokio::test]
async fn gcs_without_fqdn_support_fails_with_a_clear_error() {
    let sift = sift_resource(3, 3);
    let result = sift.reconcile_plan(fqdn_client(false)).await;
    let Err(error) = result else {
        panic!("GCS without FQDN Network Policy support must fail");
    };
    assert!(
        error
            .to_string()
            .contains("FQDN Network Policy is required but not served"),
        "unexpected error: {error}"
    );
}

#[tokio::test]
async fn gcs_with_fqdn_support_reconciles() {
    let sift = sift_resource(3, 3);
    let plan = sift
        .reconcile_plan(fqdn_client(true))
        .await
        .expect("reconcile GCS with FQDN Network Policy support");
    object(
        plan.children(),
        "FQDNNetworkPolicy",
        "events-backup-google-apis",
    );
}

#[test]
fn removing_gcs_prunes_every_google_apis_policy() {
    let mut sift = sift_resource(3, 3);
    sift.spec.backup = None;
    let prunes = sift.prunes();
    for role in ["store", "control", "backup"] {
        let name = format!("events-{role}-google-apis");
        assert!(
            prunes.iter().any(|target| {
                target.api_version() == "networking.gke.io/v1alpha1"
                    && target.kind() == "FQDNNetworkPolicy"
                    && target.name() == name
            }),
            "missing prune target {name}"
        );
    }
}

fn sift_resource_with_logs(namespaces: &[&str]) -> Sift {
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
            "image": "example.invalid/sift:gke-test",
            "peerTlsSecret": "sift-peer-tls",
            "replicasPerShard": 3,
            "voterCount": 3,
            "dataSize": "1Gi",
            "auth": "kubernetes",
            "logs": {"namespaces": namespaces},
            "backup": {
                "schedule": "*/5 * * * *",
                "destination": "gs://sift-acceptance/backups",
                "retentionSecs": 3600,
                "adminTokenSecret": "sift-backup-admin"
            }
        }
    }))
    .expect("decode Sift resource with logs")
}

fn log_agent_namespace_args(objects: &[Value]) -> Vec<String> {
    let args = object(objects, "DaemonSet", "events-agent")["spec"]["template"]["spec"]
        ["containers"][0]["args"]
        .as_array()
        .expect("log agent args");
    let position = args
        .iter()
        .position(|arg| arg == "--namespace")
        .expect("--namespace argument");
    vec![args[position + 1]
        .as_str()
        .expect("namespace value")
        .to_string()]
}

#[test]
fn log_agent_default_namespace_is_the_instance_namespace() {
    let objects = sift_resource(3, 3).render();
    assert_eq!(log_agent_namespace_args(&objects), ["observability"]);
}

#[test]
fn log_agent_gets_the_namespace_list() {
    let objects = sift_resource_with_logs(&["team-a", "team-b"]).render();
    assert_eq!(log_agent_namespace_args(&objects), ["team-a,team-b"]);
}

fn sift_resource_with_pod_label(label: &str) -> Sift {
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
            "image": "example.invalid/sift:gke-test",
            "peerTlsSecret": "sift-peer-tls",
            "replicasPerShard": 3,
            "voterCount": 3,
            "dataSize": "1Gi",
            "auth": "kubernetes",
            "logs": {"namespaces": ["team-a"], "podLabel": label},
            "backup": {
                "schedule": "*/5 * * * *",
                "destination": "gs://sift-acceptance/backups",
                "retentionSecs": 3600,
                "adminTokenSecret": "sift-backup-admin"
            }
        }
    }))
    .expect("decode Sift resource with a pod label")
}

fn container_args(objects: &[Value], kind: &str, name: &str) -> Vec<String> {
    object(objects, kind, name)["spec"]["template"]["spec"]["containers"][0]["args"]
        .as_array()
        .expect("container args")
        .iter()
        .map(|arg| arg.as_str().expect("argument text").to_string())
        .collect()
}

#[test]
fn log_agent_gets_the_pod_label() {
    let objects = sift_resource_with_pod_label("sift.axiom.dev/logs=true").render();
    let args = container_args(&objects, "DaemonSet", "events-agent");
    let position = args
        .iter()
        .position(|arg| arg == "--pod-label")
        .expect("--pod-label argument");
    assert_eq!(args[position + 1], "sift.axiom.dev/logs=true");
    let namespace = args
        .iter()
        .position(|arg| arg == "--namespace")
        .expect("--namespace argument");
    assert_eq!(args[namespace + 1], "team-a");
    assert!(args.iter().any(|arg| arg == "--follow"));
}

#[test]
fn log_agent_mounts_the_token_only_with_a_pod_label() {
    let labelled = sift_resource_with_pod_label("sift.axiom.dev/logs=true").render();
    assert_eq!(
        object(&labelled, "DaemonSet", "events-agent")["spec"]["template"]["spec"]
            ["automountServiceAccountToken"],
        true
    );
}

#[test]
fn log_agent_without_a_pod_label_is_unchanged() {
    let plain = sift_resource(3, 3).render();
    let args = container_args(&plain, "DaemonSet", "events-agent");
    assert!(!args.iter().any(|arg| arg == "--pod-label"));
    assert_eq!(
        object(&plain, "DaemonSet", "events-agent")["spec"]["template"]["spec"]
            ["automountServiceAccountToken"],
        false
    );
    let without_label = sift_resource_with_logs(&[]).render();
    assert_eq!(
        args,
        container_args(&without_label, "DaemonSet", "events-agent")
    );
}

#[test]
fn pod_label_leaves_the_metrics_agent_unchanged() {
    let plain = sift_resource_with_logs(&["team-a"]).render();
    let labelled = sift_resource_with_pod_label("sift.axiom.dev/logs=true").render();
    assert_eq!(
        container_args(&plain, "DaemonSet", "events-agent-metrics"),
        container_args(&labelled, "DaemonSet", "events-agent-metrics")
    );
}

fn sift_resource_with_metrics(namespaces: &[&str]) -> Sift {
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
            "image": "example.invalid/sift:gke-test",
            "peerTlsSecret": "sift-peer-tls",
            "replicasPerShard": 3,
            "voterCount": 3,
            "dataSize": "1Gi",
            "auth": "kubernetes",
            "metrics": {"namespaces": namespaces},
            "backup": {
                "schedule": "*/5 * * * *",
                "destination": "gs://sift-acceptance/backups",
                "retentionSecs": 3600,
                "adminTokenSecret": "sift-backup-admin"
            }
        }
    }))
    .expect("decode Sift resource with metrics")
}

fn metrics_agent_args(objects: &[Value]) -> Vec<String> {
    object(objects, "DaemonSet", "events-agent-metrics")["spec"]["template"]["spec"]["containers"]
        [0]["args"]
        .as_array()
        .expect("metrics agent args")
        .iter()
        .map(|arg| arg.as_str().expect("argument text").to_string())
        .collect()
}

fn metrics_agent_value_after(objects: &[Value], flag: &str) -> String {
    let args = metrics_agent_args(objects);
    let position = args
        .iter()
        .position(|arg| arg == flag)
        .unwrap_or_else(|| panic!("missing {flag}"));
    args[position + 1].clone()
}

#[test]
fn metrics_agent_default_namespace_is_the_instance_namespace() {
    let objects = sift_resource(3, 3).render();
    assert_eq!(
        metrics_agent_value_after(&objects, "--namespace"),
        "observability"
    );
}

#[test]
fn metrics_agent_gets_the_namespace_list() {
    let objects = sift_resource_with_metrics(&["team-a", "team-b"]).render();
    assert_eq!(
        metrics_agent_value_after(&objects, "--namespace"),
        "team-a,team-b"
    );
    assert_eq!(
        metrics_agent_value_after(&objects, "--environment"),
        "observability"
    );
}

#[test]
fn metrics_namespace_list_leaves_the_log_agent_unchanged() {
    let default_objects = sift_resource(3, 3).render();
    let listed_objects = sift_resource_with_metrics(&["team-a", "team-b"]).render();
    assert_eq!(
        object(&default_objects, "DaemonSet", "events-agent")["spec"]["template"]["spec"]
            ["containers"][0]["args"],
        object(&listed_objects, "DaemonSet", "events-agent")["spec"]["template"]["spec"]
            ["containers"][0]["args"]
    );
}

#[test]
fn metrics_namespace_list_adds_no_role_or_binding() {
    let access_objects = |objects: &[Value]| {
        let mut found: Vec<(String, String)> = objects
            .iter()
            .filter(|object| {
                matches!(
                    object["kind"].as_str(),
                    Some("Role" | "RoleBinding" | "ClusterRole" | "ClusterRoleBinding")
                )
            })
            .map(|object| {
                (
                    object["kind"].as_str().unwrap().to_string(),
                    object["metadata"]["name"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        found.sort();
        found
    };
    let default_access = access_objects(&sift_resource(3, 3).render());
    let listed_access = access_objects(&sift_resource_with_metrics(&["team-a", "team-b"]).render());
    assert_eq!(listed_access, default_access);
}

fn sift_resource_with_spec(extra: Value) -> Sift {
    let mut value = json!({
        "apiVersion": "sift.axiom.dev/v1alpha1",
        "kind": "Sift",
        "metadata": {
            "name": "events",
            "namespace": "observability",
            "uid": "sift-owner-uid",
            "generation": 7
        },
        "spec": {
            "image": "example.invalid/sift:gke-test",
            "peerTlsSecret": "sift-peer-tls",
            "replicasPerShard": 3,
            "voterCount": 3,
            "dataSize": "1Gi",
            "auth": "kubernetes"
        }
    });
    value["spec"]
        .as_object_mut()
        .expect("spec is an object")
        .extend(extra.as_object().expect("extra is an object").clone());
    serde_json::from_value(value).expect("decode Sift resource with extra spec")
}

fn container_resources<'a>(objects: &'a [Value], kind: &str, name: &str) -> &'a Value {
    &object(objects, kind, name)["spec"]["template"]["spec"]["containers"][0]["resources"]
}

fn single_node_resource(auth: &str, extra: Value) -> Sift {
    let mut spec = json!({
        "image": "example.invalid/sift:gke-test",
        "peerTlsSecret": "sift-peer-tls",
        "topology": "singleNode",
        "auth": auth,
        "dataSize": "1Gi"
    });
    if let (Some(spec), Some(extra)) = (spec.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            spec.insert(key.clone(), value.clone());
        }
    }
    serde_json::from_value(json!({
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
    .expect("decode single-node Sift resource")
}

#[test]
fn single_node_renders_one_all_role_statefulset() {
    let objects = single_node_resource("off", json!({})).render();

    let stateful_sets: Vec<&Value> = objects
        .iter()
        .filter(|object| object["kind"] == "StatefulSet")
        .collect();
    assert_eq!(stateful_sets.len(), 1);
    let stateful_set = object(&objects, "StatefulSet", "events-all");
    assert_eq!(stateful_set["spec"]["replicas"], 1);
    assert_eq!(
        stateful_set["spec"]["volumeClaimTemplates"]
            .as_array()
            .expect("volume claim templates")
            .len(),
        1
    );
    assert_eq!(
        stateful_set["spec"]["template"]["spec"]["containers"][0]["args"],
        json!([
            "serve",
            "--role",
            "all",
            "--data-dir",
            "/var/lib/sift",
            "--retention-days",
            "180"
        ])
    );

    for kind in [
        "Deployment",
        "PodDisruptionBudget",
        "CronJob",
        "FQDNNetworkPolicy",
        "ClusterRoleBinding",
    ] {
        assert!(
            !objects.iter().any(|object| object["kind"] == kind),
            "single-node must not render a {kind}"
        );
    }
    assert_eq!(
        object(&objects, "Role", "events-agent-project")["kind"],
        "Role"
    );
    assert_eq!(
        object(&objects, "RoleBinding", "events-agent-project")["kind"],
        "RoleBinding"
    );

    let daemon_sets: Vec<&Value> = objects
        .iter()
        .filter(|object| object["kind"] == "DaemonSet")
        .collect();
    assert_eq!(daemon_sets.len(), 2);
    object(&objects, "DaemonSet", "events-agent");
    object(&objects, "DaemonSet", "events-agent-metrics");

    let services: Vec<&Value> = objects
        .iter()
        .filter(|object| object["kind"] == "Service")
        .collect();
    assert_eq!(services.len(), 1);
    let service = object(&objects, "Service", "events");
    let port_names: Vec<&str> = service["spec"]["ports"]
        .as_array()
        .expect("service ports")
        .iter()
        .map(|port| port["name"].as_str().expect("port name"))
        .collect();
    assert_eq!(port_names, ["http", "otlp-grpc"]);
    assert_eq!(service["spec"]["selector"]["sift.axiom.dev/role"], "all");

    let service_accounts: Vec<&Value> = objects
        .iter()
        .filter(|object| object["kind"] == "ServiceAccount")
        .collect();
    assert_eq!(service_accounts.len(), 1);
    object(&objects, "ServiceAccount", "events");

    let policy_names: Vec<&str> = objects
        .iter()
        .filter(|object| object["kind"] == "NetworkPolicy")
        .map(|policy| policy["metadata"]["name"].as_str().expect("policy name"))
        .collect();
    assert_eq!(
        policy_names,
        [
            "events-network",
            "events-all-network",
            "events-agent-network"
        ]
    );
}

#[test]
fn every_rendered_pod_template_uses_a_rendered_service_account() {
    let cases = Vec::from([
        single_node_resource("off", json!({})).render(),
        single_node_resource("kubernetes", json!({})).render(),
        sift_resource(3, 3).render(),
        sift_resource_with_metrics(&["observability"]).render(),
    ]);
    for objects in cases {
        let accounts: Vec<&str> = objects
            .iter()
            .filter(|object| object["kind"] == "ServiceAccount")
            .filter_map(|object| object["metadata"]["name"].as_str())
            .collect();
        let mut pods = 0;
        for workload in &objects {
            let kind = workload["kind"].as_str().unwrap_or_default();
            if !["Deployment", "StatefulSet", "DaemonSet"].contains(&kind) {
                continue;
            }
            pods += 1;
            let name = &workload["metadata"]["name"];
            let account = workload["spec"]["template"]["spec"]["serviceAccountName"]
                .as_str()
                .unwrap_or_else(|| panic!("{name} has no serviceAccountName"));
            assert!(
                accounts.contains(&account),
                "{name} uses {account}, which the operator does not render"
            );
        }
        assert!(pods >= 1, "a case rendered no pod template");
    }
}

#[test]
fn single_node_container_env_has_no_peer_or_role_endpoints() {
    let objects = single_node_resource("off", json!({})).render();
    let stateful_set = object(&objects, "StatefulSet", "events-all");
    let env_names: Vec<&str> = stateful_set["spec"]["template"]["spec"]["containers"][0]["env"]
        .as_array()
        .expect("Sift env")
        .iter()
        .map(|entry| entry["name"].as_str().expect("env name"))
        .collect();

    for forbidden in [
        "SIFT_STORE_ENDPOINT",
        "SIFT_STORE_GRPC_ENDPOINT",
        "SIFT_QUERY_ENDPOINT",
        "SIFT_CONTROL_ENDPOINT",
        "SIFT_PEER_MTLS",
        "SIFT_RAFT_HEADLESS",
    ] {
        assert!(
            !env_names.contains(&forbidden),
            "single-node env must not set {forbidden}"
        );
    }
    let volume_names: Vec<&str> = stateful_set["spec"]["template"]["spec"]["volumes"]
        .as_array()
        .map(|volumes| {
            volumes
                .iter()
                .map(|volume| volume["name"].as_str().expect("volume name"))
                .collect()
        })
        .unwrap_or_default();
    assert!(!volume_names.contains(&"peer-tls"));
}

#[test]
fn single_node_without_peer_secret_or_gcp_fields_renders_without_peer_volume() {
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
            "image": "example.invalid/sift:gke-test",
            "topology": "singleNode",
            "auth": "off",
            "dataSize": "1Gi",
            "logs": {"agent": "disabled"}
        }
    }))
    .expect("decode single-node Sift without peer TLS or GCP fields");
    let objects = sift.render();
    let stateful_set = object(&objects, "StatefulSet", "events-all");
    let volume_names: Vec<&str> = stateful_set["spec"]["template"]["spec"]["volumes"]
        .as_array()
        .map(|volumes| {
            volumes
                .iter()
                .map(|volume| volume["name"].as_str().expect("volume name"))
                .collect()
        })
        .unwrap_or_default();
    assert!(!volume_names.contains(&"peer-tls"));
    assert!(
        objects.iter().all(|object| object["kind"] != "Secret"),
        "single-node without peer TLS must render no Secret"
    );
}

#[test]
fn single_node_with_gcs_archive_renders_the_one_fqdn_policy() {
    let objects = single_node_resource(
        "off",
        json!({"archive": {"destination": "gs://bucket/path"}}),
    )
    .render();

    let policies: Vec<&Value> = objects
        .iter()
        .filter(|object| object["kind"] == "FQDNNetworkPolicy")
        .collect();
    assert_eq!(policies.len(), 1);
    assert_eq!(policies[0]["metadata"]["name"], "events-all-google-apis");

    let env = object(&objects, "StatefulSet", "events-all")["spec"]["template"]["spec"]
        ["containers"][0]["env"]
        .as_array()
        .expect("Sift env");
    let archive = env
        .iter()
        .find(|entry| entry["name"] == "SIFT_ARCHIVE_DESTINATION")
        .expect("archive destination env");
    assert_eq!(archive["value"], "gs://bucket/path");
}

#[test]
fn single_node_kubernetes_auth_binds_only_the_instance_account() {
    let objects = single_node_resource("kubernetes", json!({})).render();

    let binding = object(
        &objects,
        "ClusterRoleBinding",
        "sift.observability.events.auth-delegator",
    );
    assert_eq!(
        binding["subjects"],
        json!([{"kind": "ServiceAccount", "name": "events", "namespace": "observability"}])
    );
}

#[test]
fn single_node_readiness_and_status() {
    let sift = single_node_resource("off", json!({}));

    let targets = sift.readiness_targets();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].kind(), "StatefulSet");
    assert_eq!(targets[0].name(), "events-all");

    let ready = sift.status_patch(&ReadyFacts::new(HashMap::from([(
        "events-all".to_string(),
        1,
    )])));
    assert_eq!(ready["status"]["phase"], "Ready");
    assert_eq!(ready["status"]["readyReplicas"], 1);

    let pending = sift.status_patch(&ReadyFacts::new(HashMap::from([(
        "events-all".to_string(),
        0,
    )])));
    assert_eq!(pending["status"]["phase"], "Pending");
}

#[test]
fn ha_render_is_unchanged_by_an_explicit_ha_topology() {
    let implicit = sift_resource(3, 3).render();

    let explicit: Sift = serde_json::from_value(json!({
        "apiVersion": "sift.axiom.dev/v1alpha1",
        "kind": "Sift",
        "metadata": {
            "name": "events",
            "namespace": "observability",
            "uid": "sift-owner-uid",
            "generation": 7
        },
        "spec": {
            "image": "example.invalid/sift:gke-test",
            "peerTlsSecret": "sift-peer-tls",
            "replicasPerShard": 3,
            "voterCount": 3,
            "dataSize": "1Gi",
            "topology": "ha",
            "auth": "kubernetes",
            "backup": {
                "schedule": "*/5 * * * *",
                "destination": "gs://sift-acceptance/backups",
                "retentionSecs": 3600,
                "adminTokenSecret": "sift-backup-admin"
            }
        }
    }))
    .expect("decode explicit Ha Sift resource");

    assert_eq!(explicit.render(), implicit);
    let stateful_set = object(&implicit, "StatefulSet", "events-store");
    assert_eq!(stateful_set["spec"]["replicas"], 3);
}

fn sift_resource_with_retention(days: u32) -> Sift {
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
            "image": "example.invalid/sift:gke-test",
            "peerTlsSecret": "sift-peer-tls",
            "replicasPerShard": 3,
            "voterCount": 3,
            "dataSize": "1Gi",
            "auth": "kubernetes",
            "retentionDays": days,
            "backup": {
                "schedule": "*/5 * * * *",
                "destination": "gs://sift-acceptance/backups",
                "retentionSecs": 3600,
                "adminTokenSecret": "sift-backup-admin"
            }
        }
    }))
    .expect("decode Sift resource with retention")
}

fn retention_args(objects: &[Value], kind: &str, name: &str) -> Vec<String> {
    let args = object(objects, kind, name)["spec"]["template"]["spec"]["containers"][0]["args"]
        .as_array()
        .expect("container args");
    let position = args
        .iter()
        .position(|arg| arg == "--retention-days")
        .expect("--retention-days argument");
    vec![args[position + 1]
        .as_str()
        .expect("retention value")
        .to_string()]
}

#[test]
fn store_gets_the_retention_days() {
    let objects = sift_resource_with_retention(30).render();
    assert_eq!(
        retention_args(&objects, "StatefulSet", "events-store"),
        ["30"]
    );
    assert_eq!(
        retention_args(&objects, "StatefulSet", "events-control"),
        ["30"]
    );
}

#[test]
fn retention_days_default_renders_180() {
    let objects = sift_resource(3, 3).render();
    assert_eq!(
        retention_args(&objects, "StatefulSet", "events-store"),
        ["180"]
    );
}

#[test]
fn single_node_gets_the_retention_days() {
    let objects = single_node_resource("off", json!({"retentionDays": 30})).render();
    assert_eq!(
        retention_args(&objects, "StatefulSet", "events-all"),
        ["30"]
    );
}

#[test]
fn gateway_and_query_get_no_retention_days() {
    let objects = sift_resource(3, 3).render();
    for name in ["events-gateway", "events-query"] {
        let args = object(&objects, "Deployment", name)["spec"]["template"]["spec"]["containers"]
            [0]["args"]
            .as_array()
            .expect("container args");
        assert!(
            !args.iter().any(|arg| arg == "--retention-days"),
            "{name} must not get --retention-days"
        );
    }
}

#[test]
fn single_node_renders_toleration_and_storage_class() {
    let objects = single_node_resource(
        "off",
        json!({
            "placement": {
                "nodeSelector": {"faberline.dev/pool": "sift-server"},
                "tolerations": [{
                    "key": "faberline.dev/pool",
                    "operator": "Equal",
                    "value": "sift-server",
                    "effect": "NoSchedule"
                }]
            },
            "storage": {"storageClass": "dynamic-rwo"}
        }),
    )
    .render();

    let stateful_set = object(&objects, "StatefulSet", "events-all");
    assert_eq!(
        stateful_set["spec"]["template"]["spec"]["nodeSelector"]["faberline.dev/pool"],
        "sift-server"
    );
    assert_eq!(
        stateful_set["spec"]["template"]["spec"]["tolerations"],
        json!([{
            "key": "faberline.dev/pool",
            "operator": "Equal",
            "value": "sift-server",
            "effect": "NoSchedule"
        }])
    );
    assert_eq!(
        stateful_set["spec"]["volumeClaimTemplates"][0]["spec"]["storageClassName"],
        "dynamic-rwo"
    );
}

#[test]
fn single_node_renders_the_log_agent() {
    let objects = single_node_resource("off", json!({})).render();

    object(&objects, "DaemonSet", "events-agent");
    let args = container_args(&objects, "DaemonSet", "events-agent");
    let index = args
        .iter()
        .position(|arg| arg == "--namespace")
        .expect("--namespace argument");
    assert_eq!(args[index + 1], "observability");
    assert!(args.iter().any(|arg| arg == "--follow"));

    let agent = object(&objects, "DaemonSet", "events-agent");
    let env = agent["spec"]["template"]["spec"]["containers"][0]["env"]
        .as_array()
        .expect("agent env");
    assert!(env
        .iter()
        .any(|var| var["name"] == "SIFT_URL" && var["value"] == "http://events:7380"));
}

#[test]
fn single_node_agent_collects_the_listed_namespaces() {
    let objects = single_node_resource("off", json!({"logs": {"namespaces": ["a", "b"]}})).render();

    let args = container_args(&objects, "DaemonSet", "events-agent");
    let index = args
        .iter()
        .position(|arg| arg == "--namespace")
        .expect("--namespace argument");
    assert_eq!(args[index + 1], "a,b");
}

#[test]
fn single_node_agent_has_the_placement_tolerations() {
    let objects = single_node_resource(
        "off",
        json!({
            "placement": {
                "nodeSelector": {"faberline.dev/pool": "sift-server"},
                "tolerations": [{
                    "key": "faberline.dev/pool",
                    "operator": "Equal",
                    "value": "sift-server",
                    "effect": "NoSchedule"
                }]
            }
        }),
    )
    .render();

    let agent = object(&objects, "DaemonSet", "events-agent");
    assert_eq!(
        agent["spec"]["template"]["spec"]["tolerations"],
        json!([{
            "key": "faberline.dev/pool",
            "operator": "Equal",
            "value": "sift-server",
            "effect": "NoSchedule"
        }])
    );
}

#[test]
fn single_node_agent_policy_reaches_the_all_pod_and_the_scrape_targets() {
    let objects = single_node_resource("off", json!({})).render();

    let policy = object(&objects, "NetworkPolicy", "events-agent-network");
    let egress = policy["spec"]["egress"]
        .as_array()
        .expect("agent egress rules");
    assert_eq!(egress.len(), 3);
    assert!(egress.iter().any(|rule| {
        rule["to"][0]["podSelector"]["matchLabels"]["sift.axiom.dev/scrape"] == "true"
    }));
    let all_rule = egress
        .iter()
        .find(|rule| rule["to"][0]["podSelector"]["matchLabels"]["sift.axiom.dev/role"] == "all")
        .expect("egress rule to the all-role Pod");
    let ports = all_rule["ports"].as_array().expect("agent egress ports");
    assert_eq!(ports.len(), 1);
    assert_eq!(ports[0]["port"], 7380);
    assert!(egress.iter().all(|rule| rule["to"]
        .as_array()
        .into_iter()
        .flatten()
        .all(|peer| peer.get("ipBlock").is_none())));

    let all_policy = object(&objects, "NetworkPolicy", "events-all-network");
    let ingress = all_policy["spec"]["ingress"]
        .as_array()
        .expect("all-role ingress rules");
    assert_eq!(ingress.len(), 1);
    let ingress_ports: Vec<&Value> = ingress[0]["ports"]
        .as_array()
        .expect("all-role ingress ports")
        .iter()
        .map(|port| &port["port"])
        .collect();
    assert_eq!(ingress_ports, [&json!(7380), &json!(4317)]);
}

#[test]
fn single_node_without_the_fields_renders_no_toleration_or_class() {
    let objects = single_node_resource("off", json!({})).render();

    let stateful_set = object(&objects, "StatefulSet", "events-all");
    assert!(stateful_set["spec"]["template"]["spec"]
        .get("tolerations")
        .is_none());
    assert!(stateful_set["spec"]["volumeClaimTemplates"][0]["spec"]
        .get("storageClassName")
        .is_none());
}

#[test]
fn ha_renders_toleration_and_storage_class() {
    let mut value = serde_json::to_value(sift_resource(3, 3)).expect("encode Sift resource");
    value["spec"]["placement"] = json!({
        "tolerations": [{"key": "k", "operator": "Exists"}]
    });
    value["spec"]["storage"] = json!({"storageClass": "dynamic-rwo"});
    let sift: Sift = serde_json::from_value(value).expect("decode Sift resource");
    let objects = sift.render();

    for name in ["events-store", "events-control"] {
        let stateful_set = object(&objects, "StatefulSet", name);
        assert_eq!(
            stateful_set["spec"]["template"]["spec"]["tolerations"],
            json!([{"key": "k", "operator": "Exists"}]),
            "{name} tolerations"
        );
        assert_eq!(
            stateful_set["spec"]["volumeClaimTemplates"][0]["spec"]["storageClassName"],
            "dynamic-rwo",
            "{name} storage class"
        );
    }

    let claims: Vec<&Value> = objects
        .iter()
        .filter(|object| object["kind"] == "PersistentVolumeClaim")
        .collect();
    assert!(!claims.is_empty(), "the HA render has standalone claims");
    for claim in claims {
        assert_eq!(
            claim["spec"]["storageClassName"], "dynamic-rwo",
            "{} storage class",
            claim["metadata"]["name"]
        );
    }
}

fn sift_resource_with_agent(agent: &str) -> Sift {
    let mut value = serde_json::to_value(sift_resource(3, 3)).expect("encode Sift resource");
    value["spec"]["logs"] = json!({"agent": agent});
    serde_json::from_value(value).expect("decode Sift resource with logs.agent")
}

#[test]
fn logs_agent_disabled_renders_no_agent_objects_in_ha() {
    let objects = sift_resource_with_agent("disabled").render();

    assert!(
        objects.iter().all(|object| object["kind"] != "DaemonSet"),
        "disabled log and metrics agents render no DaemonSet"
    );
    assert!(
        objects
            .iter()
            .all(|object| object["metadata"]["name"] != "events-agent-project"),
        "disabled agent renders no agent project Role or RoleBinding"
    );
    assert!(
        objects.iter().all(|object| {
            !(object["kind"] == "NetworkPolicy"
                && object["metadata"]["name"] == "events-agent-network")
        }),
        "disabled agent renders no agent NetworkPolicy"
    );
    object(&objects, "Role", "events-backup-project");
    object(&objects, "StatefulSet", "events-store");
}

#[test]
fn logs_agent_disabled_renders_no_agent_objects_in_single_node() {
    let objects = single_node_resource("off", json!({"logs": {"agent": "disabled"}})).render();

    assert!(
        objects.iter().all(|object| object["kind"] != "DaemonSet"),
        "disabled single-node agent renders no DaemonSet"
    );
    let policies: Vec<&str> = objects
        .iter()
        .filter(|object| object["kind"] == "NetworkPolicy")
        .filter_map(|object| object["metadata"]["name"].as_str())
        .collect();
    assert_eq!(policies, ["events-network", "events-all-network"]);
}

#[test]
fn logs_agent_enabled_renders_the_same_as_the_default() {
    assert_eq!(
        sift_resource(3, 3).render(),
        sift_resource_with_agent("enabled").render()
    );
    assert_eq!(
        single_node_resource("off", json!({})).render(),
        single_node_resource("off", json!({"logs": {"agent": "enabled"}})).render()
    );
}

#[test]
fn logs_agent_disabled_leaves_the_agent_out_of_readiness_and_status() {
    let sift = sift_resource_with_agent("disabled");

    let targets = sift.readiness_targets();
    assert_eq!(targets.len(), 4);
    assert!(targets.iter().all(|target| target.name() != "events-agent"));

    let status = sift.status_patch(&ReadyFacts::new(HashMap::from([
        ("events-store".to_string(), 3),
        ("events-control".to_string(), 3),
        ("events-gateway".to_string(), 1),
        ("events-query".to_string(), 1),
    ])));
    assert_eq!(status["status"]["phase"], "Ready");
    assert_eq!(status["status"]["readyReplicas"], 8);
    assert!(status["status"]["message"]
        .as_str()
        .expect("status message")
        .ends_with("agent disabled"));
}

#[test]
fn logs_agent_enabled_still_waits_for_the_agent() {
    let sift = sift_resource(3, 3);

    assert_eq!(sift.readiness_targets().len(), 5);
    let status = sift.status_patch(&ReadyFacts::new(HashMap::from([
        ("events-store".to_string(), 3),
        ("events-control".to_string(), 3),
        ("events-gateway".to_string(), 1),
        ("events-query".to_string(), 1),
    ])));
    assert_eq!(status["status"]["phase"], "Pending");
}

#[test]
fn single_node_pod_has_no_init_container() {
    let objects = single_node_resource("off", json!({})).render();
    let stateful_set = object(&objects, "StatefulSet", "events-all");
    assert!(stateful_set["spec"]["template"]["spec"]
        .get("initContainers")
        .is_none());

    let overridden = single_node_resource(
        "off",
        json!({"initImage": "registry.example.invalid/mirror/busybox@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}),
    )
    .render();
    let stateful_set = object(&overridden, "StatefulSet", "events-all");
    assert!(stateful_set["spec"]["template"]["spec"]
        .get("initContainers")
        .is_none());
}

#[test]
fn role_resources_default_is_unchanged() {
    let default = json!({"requests":{"cpu":"100m","memory":"256Mi"}});

    let objects = single_node_resource("off", json!({})).render();
    assert_eq!(
        container_resources(&objects, "StatefulSet", "events-all"),
        &default
    );

    let objects = sift_resource(3, 3).render();
    assert_eq!(
        container_resources(&objects, "Deployment", "events-gateway"),
        &default
    );
    assert_eq!(
        container_resources(&objects, "StatefulSet", "events-store"),
        &default
    );
}

#[test]
fn single_node_resources_are_rendered() {
    let objects = single_node_resource(
        "off",
        json!({"resources": {"requests": {"cpu": "2", "memory": "10Gi"}, "limits": {"memory": "12Gi"}}}),
    )
    .render();
    assert_eq!(
        container_resources(&objects, "StatefulSet", "events-all"),
        &json!({"requests":{"cpu":"2","memory":"10Gi"},"limits":{"memory":"12Gi"}})
    );
}

#[test]
fn ha_role_resources_override_the_common_value() {
    let objects = sift_resource_with_spec(json!({"resources": {
        "requests": {"memory": "1Gi"},
        "limits": {"memory": "2Gi"},
        "store": {"limits": {"memory": "16Gi"}}
    }}))
    .render();
    assert_eq!(
        container_resources(&objects, "StatefulSet", "events-store"),
        &json!({"requests":{"memory":"1Gi"},"limits":{"memory":"16Gi"}})
    );
    assert_eq!(
        container_resources(&objects, "Deployment", "events-gateway"),
        &json!({"requests":{"memory":"1Gi"},"limits":{"memory":"2Gi"}})
    );

    let objects = sift_resource_with_spec(json!({"resources": {
        "requests": {"memory": "1Gi"},
        "control": {"requests": {}}
    }}))
    .render();
    assert_eq!(
        container_resources(&objects, "StatefulSet", "events-control"),
        &json!({"requests":{}})
    );
}

#[test]
fn resources_do_not_reach_the_agent_or_init_containers() {
    let objects =
        single_node_resource("off", json!({"resources": {"limits": {"memory": "2Gi"}}})).render();
    assert_eq!(
        container_resources(&objects, "DaemonSet", "events-agent"),
        &json!({"requests":{"cpu":"25m","memory":"64Mi"},"limits":{"cpu":"500m","memory":"256Mi"}})
    );
    let agent = object(&objects, "DaemonSet", "events-agent");
    let init = &agent["spec"]["template"]["spec"]["initContainers"][0];
    assert_eq!(init["name"], "prepare-data-root");
    assert!(init.get("resources").is_none());
    let stateful_set = object(&objects, "StatefulSet", "events-all");
    assert!(stateful_set["spec"]["template"]["spec"]
        .get("initContainers")
        .is_none());
}

fn pod_template_specs(objects: &[Value]) -> Vec<(String, &Value)> {
    objects
        .iter()
        .filter_map(|object| {
            let kind = object["kind"].as_str()?;
            let name = object["metadata"]["name"].as_str()?;
            let spec = match kind {
                "StatefulSet" | "Deployment" | "DaemonSet" => &object["spec"]["template"]["spec"],
                "CronJob" => &object["spec"]["jobTemplate"]["spec"]["template"]["spec"],
                _ => return None,
            };
            Some((format!("{kind}/{name}"), spec))
        })
        .collect()
}

#[test]
fn image_pull_secrets_reach_every_single_node_pod_template() {
    let objects =
        single_node_resource("off", json!({"imagePullSecrets": ["ghcr-pull", "other"]})).render();
    let specs = pod_template_specs(&objects);
    let mut names: Vec<&str> = specs.iter().map(|(name, _)| name.as_str()).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "DaemonSet/events-agent",
            "DaemonSet/events-agent-metrics",
            "StatefulSet/events-all"
        ]
    );
    for (name, spec) in &specs {
        assert_eq!(
            spec["imagePullSecrets"],
            json!([{"name": "ghcr-pull"}, {"name": "other"}]),
            "{name}"
        );
    }
}

#[test]
fn image_pull_secrets_reach_every_ha_pod_template() {
    let objects = sift_resource_with_spec(json!({
        "imagePullSecrets": ["ghcr-pull"],
        "backup": {"schedule": "*/5 * * * *", "destination": "gs://sift-acceptance/backups"}
    }))
    .render();
    let specs = pod_template_specs(&objects);
    let names: Vec<&str> = specs.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(specs.len(), 7, "pod templates: {names:?}");
    assert!(names.contains(&"DaemonSet/events-agent-metrics"));
    assert!(names.contains(&"CronJob/events-backup"));
    for (name, spec) in &specs {
        assert_eq!(
            spec["imagePullSecrets"],
            json!([{"name": "ghcr-pull"}]),
            "{name}"
        );
    }
}

#[test]
fn image_pull_secrets_empty_or_absent_renders_the_same_as_today() {
    let absent = single_node_resource("off", json!({})).render();
    let empty = single_node_resource("off", json!({"imagePullSecrets": []})).render();
    assert_eq!(absent, empty);
    for (name, spec) in pod_template_specs(&absent) {
        assert!(spec.get("imagePullSecrets").is_none(), "{name}");
    }

    let absent = sift_resource_with_spec(json!({})).render();
    let empty = sift_resource_with_spec(json!({"imagePullSecrets": []})).render();
    assert_eq!(absent, empty);
    for (name, spec) in pod_template_specs(&absent) {
        assert!(spec.get("imagePullSecrets").is_none(), "{name}");
    }
}

fn pod_volume<'a>(pod: &'a Value, name: &str) -> Option<&'a Value> {
    pod["volumes"]
        .as_array()?
        .iter()
        .find(|volume| volume["name"] == name)
}

fn pod_spec<'a>(objects: &'a [Value], kind: &str, name: &str) -> &'a Value {
    &object(objects, kind, name)["spec"]["template"]["spec"]
}

#[test]
fn peer_tls_provider_class_renders_a_csi_volume_for_store_and_control() {
    let objects = sift_resource_with_spec(json!({
        "peerTlsSecret": "",
        "peerTlsSecretProviderClass": "sift-peer-spc"
    }))
    .render();
    for name in ["events-store", "events-control"] {
        let pod = pod_spec(&objects, "StatefulSet", name);
        let volume = pod_volume(pod, "peer-tls").expect(name);
        assert_eq!(
            *volume,
            json!({
                "name": "peer-tls",
                "csi": {
                    "driver": "secrets-store.csi.k8s.io",
                    "readOnly": true,
                    "volumeAttributes": {"secretProviderClass": "sift-peer-spc"}
                }
            }),
            "{name}"
        );
        assert!(volume.get("secret").is_none(), "{name}");
        let mounts = pod["containers"][0]["volumeMounts"]
            .as_array()
            .expect("volume mounts");
        assert!(
            mounts.contains(&json!({
                "name": "peer-tls",
                "mountPath": "/var/run/secrets/sift/peer-tls",
                "readOnly": true
            })),
            "{name}"
        );
    }
}

#[test]
fn secrets_csi_driver_name_reaches_the_csi_volumes() {
    let objects = sift_resource_with_spec(json!({
        "peerTlsSecret": "",
        "peerTlsSecretProviderClass": "sift-peer-spc",
        "secretsCsiDriver": "secrets-store-gke.csi.k8s.io",
        "alerting": {"webhookSecretProviderClass": "sift-hooks-spc"}
    }))
    .render();
    let store = pod_volume(
        pod_spec(&objects, "StatefulSet", "events-store"),
        "peer-tls",
    )
    .expect("peer-tls volume");
    assert_eq!(store["csi"]["driver"], "secrets-store-gke.csi.k8s.io");
    let control = pod_volume(
        pod_spec(&objects, "StatefulSet", "events-control"),
        "webhooks",
    )
    .expect("webhooks volume");
    assert_eq!(control["csi"]["driver"], "secrets-store-gke.csi.k8s.io");
}

#[test]
fn webhook_provider_class_renders_a_csi_volume_for_control() {
    let objects = sift_resource_with_spec(json!({
        "alerting": {"webhookSecretProviderClass": "sift-hooks-spc"}
    }))
    .render();
    let control = pod_spec(&objects, "StatefulSet", "events-control");
    let volume = pod_volume(control, "webhooks").expect("webhooks volume");
    assert_eq!(
        *volume,
        json!({
            "name": "webhooks",
            "csi": {
                "driver": "secrets-store.csi.k8s.io",
                "readOnly": true,
                "volumeAttributes": {"secretProviderClass": "sift-hooks-spc"}
            }
        })
    );
    let mounts = control["containers"][0]["volumeMounts"]
        .as_array()
        .expect("volume mounts");
    assert!(mounts.contains(&json!({
        "name": "webhooks",
        "mountPath": "/var/run/secrets/sift/webhooks",
        "readOnly": true
    })));
    let env = control["containers"][0]["env"].as_array().expect("env");
    assert!(env.contains(&json!({
        "name": "SIFT_WEBHOOK_SECRET_DIRECTORY",
        "value": "/var/run/secrets/sift/webhooks"
    })));
    let store = pod_spec(&objects, "StatefulSet", "events-store");
    assert!(pod_volume(store, "webhooks").is_none());
}

#[test]
fn webhook_provider_class_renders_a_csi_volume_for_single_node() {
    let objects = single_node_resource(
        "off",
        json!({"alerting": {"webhookSecretProviderClass": "sift-hooks-spc"}}),
    )
    .render();
    let all = pod_spec(&objects, "StatefulSet", "events-all");
    let volume = pod_volume(all, "webhooks").expect("webhooks volume");
    assert_eq!(
        *volume,
        json!({
            "name": "webhooks",
            "csi": {
                "driver": "secrets-store.csi.k8s.io",
                "readOnly": true,
                "volumeAttributes": {"secretProviderClass": "sift-hooks-spc"}
            }
        })
    );
    assert!(pod_volume(all, "peer-tls").is_none());
}

#[test]
fn secret_fields_render_the_same_secret_volumes_as_before() {
    let objects = sift_resource_with_spec(json!({"alerting": {"webhookSecret": "hooks"}})).render();
    for name in ["events-store", "events-control"] {
        let volume = pod_volume(pod_spec(&objects, "StatefulSet", name), "peer-tls").expect(name);
        assert_eq!(
            *volume,
            json!({"name": "peer-tls", "secret": {"secretName": "sift-peer-tls"}}),
            "{name}"
        );
    }
    let webhooks = pod_volume(
        pod_spec(&objects, "StatefulSet", "events-control"),
        "webhooks",
    )
    .expect("webhooks volume");
    assert_eq!(
        *webhooks,
        json!({"name": "webhooks", "secret": {"secretName": "hooks", "defaultMode": 288}})
    );
    for (name, spec) in pod_template_specs(&objects) {
        for volume in spec["volumes"].as_array().into_iter().flatten() {
            assert!(volume.get("csi").is_none(), "{name}: {volume}");
        }
    }
}

fn tokens_csi_volume(driver: &str, class: &str) -> Value {
    json!({
        "name": "tokens",
        "csi": {
            "driver": driver,
            "readOnly": true,
            "volumeAttributes": {"secretProviderClass": class}
        }
    })
}

fn cron_pod_spec<'a>(objects: &'a [Value], name: &str) -> &'a Value {
    &object(objects, "CronJob", name)["spec"]["jobTemplate"]["spec"]["template"]["spec"]
}

#[test]
fn tokens_provider_class_renders_a_csi_volume_for_role_pods() {
    let objects = sift_resource_with_spec(json!({
        "auth": "required",
        "tokensSecretProviderClass": "sift-tokens-spc"
    }))
    .render();
    let env =
        json!({"name": "SIFT_STATIC_TOKEN_FILE", "value": "/var/run/secrets/sift/admin-token"});
    let mount = json!({"name": "tokens", "mountPath": "/var/run/secrets/sift", "readOnly": true});
    let pod = pod_spec(&objects, "StatefulSet", "events-control");
    assert_eq!(
        *pod_volume(pod, "tokens").expect("tokens volume"),
        tokens_csi_volume("secrets-store.csi.k8s.io", "sift-tokens-spc")
    );
    let container = &pod["containers"][0];
    assert!(container["volumeMounts"]
        .as_array()
        .expect("mounts")
        .contains(&mount));
    assert!(container["env"].as_array().expect("env").contains(&env));
    assert!(container["env"]
        .as_array()
        .expect("env")
        .iter()
        .all(|entry| entry["name"] != "SIFT_TOKEN"));

    let objects = single_node_resource(
        "required",
        json!({"tokensSecretProviderClass": "sift-tokens-spc"}),
    )
    .render();
    let pod = pod_spec(&objects, "StatefulSet", "events-all");
    assert_eq!(
        *pod_volume(pod, "tokens").expect("tokens volume"),
        tokens_csi_volume("secrets-store.csi.k8s.io", "sift-tokens-spc")
    );
    let container = &pod["containers"][0];
    assert!(container["volumeMounts"]
        .as_array()
        .expect("mounts")
        .contains(&mount));
    assert!(container["env"].as_array().expect("env").contains(&env));
}

#[test]
fn tokens_provider_class_renders_a_csi_volume_for_the_agent_daemon_set() {
    let objects = sift_resource_with_spec(json!({
        "auth": "required",
        "tokensSecretProviderClass": "sift-tokens-spc"
    }))
    .render();
    let pod = pod_spec(&objects, "DaemonSet", "events-agent");
    assert_eq!(
        *pod_volume(pod, "tokens").expect("tokens volume"),
        tokens_csi_volume("secrets-store.csi.k8s.io", "sift-tokens-spc")
    );
    let container = &pod["containers"][0];
    assert!(container["volumeMounts"]
        .as_array()
        .expect("mounts")
        .contains(
            &json!({"name": "tokens", "mountPath": "/var/run/secrets/sift", "readOnly": true})
        ));
    let env = container["env"].as_array().expect("env");
    assert!(env.contains(&json!({
        "name": "SIFT_STATIC_TOKEN_FILE",
        "value": "/var/run/secrets/sift/agent-token"
    })));
    assert!(env.iter().all(|entry| entry["name"] != "SIFT_TOKEN"));
}

#[test]
fn backup_token_provider_class_renders_a_csi_volume_for_the_backup_cron_job() {
    let objects = sift_resource_with_spec(json!({
        "auth": "required",
        "backup": {
            "schedule": "*/5 * * * *",
            "destination": "gs://sift-acceptance/backups",
            "adminTokenSecretProviderClass": "sift-backup-spc"
        }
    }))
    .render();
    let pod = cron_pod_spec(&objects, "events-backup");
    assert_eq!(
        *pod_volume(pod, "backup-token").expect("backup-token volume"),
        json!({
            "name": "backup-token",
            "csi": {
                "driver": "secrets-store.csi.k8s.io",
                "readOnly": true,
                "volumeAttributes": {"secretProviderClass": "sift-backup-spc"}
            }
        })
    );
    let container = &pod["containers"][0];
    assert!(container["volumeMounts"]
        .as_array()
        .expect("mounts")
        .contains(&json!({
            "name": "backup-token",
            "mountPath": "/var/run/secrets/sift/backup",
            "readOnly": true
        })));
    let env = container["env"].as_array().expect("env");
    assert!(env.contains(&json!({
        "name": "SIFT_STATIC_TOKEN_FILE",
        "value": "/var/run/secrets/sift/backup/token"
    })));
    assert!(env.iter().all(|entry| entry["name"] != "SIFT_BACKUP_TOKEN"));
}

#[test]
fn tokens_csi_driver_name_reaches_the_token_volumes() {
    let objects = sift_resource_with_spec(json!({
        "auth": "required",
        "tokensSecretProviderClass": "sift-tokens-spc",
        "secretsCsiDriver": "secrets-store-gke.csi.k8s.io",
        "backup": {
            "schedule": "*/5 * * * *",
            "destination": "gs://sift-acceptance/backups",
            "adminTokenSecretProviderClass": "sift-backup-spc"
        }
    }))
    .render();
    assert_eq!(
        *pod_volume(
            pod_spec(&objects, "StatefulSet", "events-control"),
            "tokens"
        )
        .expect("tokens volume"),
        tokens_csi_volume("secrets-store-gke.csi.k8s.io", "sift-tokens-spc")
    );
    assert_eq!(
        *pod_volume(pod_spec(&objects, "DaemonSet", "events-agent"), "tokens")
            .expect("agent tokens volume"),
        tokens_csi_volume("secrets-store-gke.csi.k8s.io", "sift-tokens-spc")
    );
    let backup = pod_volume(cron_pod_spec(&objects, "events-backup"), "backup-token")
        .expect("backup-token volume");
    assert_eq!(backup["csi"]["driver"], "secrets-store-gke.csi.k8s.io");
}

#[test]
fn provider_classes_leave_no_secret_key_ref_in_any_pod_template() {
    let objects = sift_resource_with_spec(json!({
        "auth": "required",
        "tokensSecretProviderClass": "sift-tokens-spc",
        "backup": {
            "schedule": "*/5 * * * *",
            "destination": "gs://sift-acceptance/backups",
            "adminTokenSecretProviderClass": "sift-backup-spc"
        }
    }))
    .render();
    let mut seen = Vec::new();
    for (name, spec) in pod_template_specs(&objects) {
        seen.push(name.clone());
        for container in spec["containers"]
            .as_array()
            .into_iter()
            .chain(spec["initContainers"].as_array())
            .flatten()
        {
            for env in container["env"].as_array().into_iter().flatten() {
                assert_ne!(env["name"], "SIFT_TOKEN", "{name}");
                assert_ne!(env["name"], "SIFT_BACKUP_TOKEN", "{name}");
                assert!(env["valueFrom"]["secretKeyRef"].is_null(), "{name}: {env}");
            }
        }
    }
    for expected in [
        "CronJob/events-backup",
        "DaemonSet/events-agent",
        "StatefulSet/events-control",
    ] {
        assert!(
            seen.iter().any(|name| name == expected),
            "{expected} in {seen:?}"
        );
    }
}

#[test]
fn token_secret_fields_render_the_same_secret_env_as_before() {
    let objects = sift_resource_with_spec(json!({
        "auth": "required",
        "tokensSecret": "sift-tokens",
        "backup": {
            "schedule": "*/5 * * * *",
            "destination": "gs://sift-acceptance/backups",
            "adminTokenSecret": "sift-backup-admin"
        }
    }))
    .render();
    let control = pod_spec(&objects, "StatefulSet", "events-control");
    assert!(control["containers"][0]["env"]
        .as_array()
        .expect("env")
        .contains(&json!({
            "name": "SIFT_TOKEN",
            "valueFrom": {"secretKeyRef": {"name": "sift-tokens", "key": "admin-token"}}
        })));
    assert_eq!(
        *pod_volume(control, "tokens").expect("tokens volume"),
        json!({"name": "tokens", "secret": {"secretName": "sift-tokens"}})
    );
    let agent = pod_spec(&objects, "DaemonSet", "events-agent");
    assert!(agent["containers"][0]["env"]
        .as_array()
        .expect("env")
        .contains(&json!({
            "name": "SIFT_TOKEN",
            "valueFrom": {"secretKeyRef": {"name": "sift-tokens", "key": "agent-token"}}
        })));
    let backup = cron_pod_spec(&objects, "events-backup");
    assert!(backup["containers"][0]["env"]
        .as_array()
        .expect("env")
        .contains(&json!({
            "name": "SIFT_BACKUP_TOKEN",
            "valueFrom": {"secretKeyRef": {"name": "sift-backup-admin", "key": "token"}}
        })));
    for (name, spec) in pod_template_specs(&objects) {
        for volume in spec["volumes"].as_array().into_iter().flatten() {
            assert!(volume.get("csi").is_none(), "{name}: {volume}");
        }
        for container in spec["containers"].as_array().into_iter().flatten() {
            for env in container["env"].as_array().into_iter().flatten() {
                assert_ne!(env["name"], "SIFT_STATIC_TOKEN_FILE", "{name}");
            }
        }
    }
}

// HANDWRITE-END

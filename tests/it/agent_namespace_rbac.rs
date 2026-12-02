//! RBAC that lets the operator write the agent objects in another namespace
//! (issue #476, child of #387).
//!
//! These checks read the checked-in manifests. They run no kubectl.

use std::path::Path;

use serde::Deserialize;
use serde_yaml::Value;

/// The kinds that the agent objects in the agent namespace need: (apiGroup, resource).
const KINDS: [(&str, &str); 5] = [
    ("", "serviceaccounts"),
    ("apps", "daemonsets"),
    ("networking.k8s.io", "networkpolicies"),
    ("rbac.authorization.k8s.io", "roles"),
    ("rbac.authorization.k8s.io", "rolebindings"),
];

/// The verbs that the operator needs on each kind above.
const VERBS: [&str; 4] = ["get", "create", "patch", "delete"];

const AGENT_NAMESPACE: &str = "sift-agents";

fn read(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {relative}: {error}"))
}

fn parse_yaml_documents(body: &str) -> Vec<Value> {
    serde_yaml::Deserializer::from_str(body)
        .map(|document| Value::deserialize(document).expect("parse Kubernetes YAML document"))
        .filter(|document| !document.is_null())
        .collect()
}

fn document(relative: &str) -> Value {
    let mut documents = parse_yaml_documents(&read(relative));
    assert_eq!(documents.len(), 1, "{relative} holds one document");
    documents.remove(0)
}

fn rules(relative: &str) -> Vec<Value> {
    document(relative)["rules"]
        .as_sequence()
        .expect("rules list")
        .clone()
}

fn strings_of(value: &Value) -> Vec<String> {
    value
        .as_sequence()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// True when one rule grants `verb` on `resource` in the API group `group`.
fn grants(rules: &[Value], group: &str, resource: &str, verb: &str) -> bool {
    rules.iter().any(|rule| {
        strings_of(&rule["apiGroups"]).iter().any(|g| g == group)
            && strings_of(&rule["resources"]).iter().any(|r| r == resource)
            && strings_of(&rule["verbs"]).iter().any(|v| v == verb)
    })
}

#[test]
fn cluster_operator_role_covers_the_agent_namespace_kinds() {
    let file = "k8s/operator/cluster/clusterrole.yaml";
    let rules = rules(file);
    for (group, resource) in KINDS {
        for verb in VERBS {
            assert!(
                grants(&rules, group, resource, verb),
                "{file} must grant `{verb}` on {resource} in apiGroup `{group}`"
            );
        }
    }
}

#[test]
fn namespaced_example_role_covers_the_agent_namespace_kinds() {
    let file = "k8s/operator/namespaced-rbac/example/agent-namespace-role.yaml";
    let mut documents = parse_yaml_documents(&read(file));
    assert_eq!(documents.len(), 2, "{file} holds a Role and a RoleBinding");

    let role = documents.remove(0);
    assert_eq!(role["kind"].as_str(), Some("Role"));
    assert_eq!(
        role["metadata"]["namespace"].as_str(),
        Some(AGENT_NAMESPACE),
        "the Role lives in the agent namespace"
    );
    let role_rules = role["rules"].as_sequence().expect("rules list").clone();
    for (group, resource) in KINDS {
        for verb in VERBS {
            assert!(
                grants(&role_rules, group, resource, verb),
                "{file} must grant `{verb}` on {resource} in apiGroup `{group}`"
            );
        }
    }
    for verb in ["get", "list"] {
        assert!(
            grants(&role_rules, "", "pods", verb),
            "{file} must grant `{verb}` on pods: the agent Role delegates it"
        );
    }

    let binding = documents.remove(0);
    assert_eq!(binding["kind"].as_str(), Some("RoleBinding"));
    assert_eq!(
        binding["metadata"]["namespace"].as_str(),
        Some(AGENT_NAMESPACE),
        "the RoleBinding lives in the agent namespace"
    );
    assert_eq!(binding["roleRef"]["kind"].as_str(), Some("Role"));
    assert_eq!(
        binding["roleRef"]["name"].as_str(),
        Some("sift-operator-agent")
    );
    let subjects = binding["subjects"].as_sequence().expect("subjects list");
    assert_eq!(subjects.len(), 1, "one subject");
    assert_eq!(subjects[0]["kind"].as_str(), Some("ServiceAccount"));
    assert_eq!(subjects[0]["name"].as_str(), Some("sift-operator"));
    assert_eq!(subjects[0]["namespace"].as_str(), Some("sift-system"));
}

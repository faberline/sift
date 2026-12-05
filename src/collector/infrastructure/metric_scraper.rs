//! Kubernetes discovery is limited to Pods on the agent's own node.
use crate::collector::domain::prometheus_text::{parse_text, ScrapedSample};
use anyhow::{bail, Context, Result};
use k8s_openapi::api::core::v1::Pod;
use kube::{api::ListParams, Api};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

pub struct ScrapeConfig {
    pub endpoint: String,
    pub project: String,
    pub environment: String,
    pub node: String,
    pub namespaces: Vec<String>,
    pub token: Option<String>,
    pub token_file: Option<PathBuf>,
    pub state: PathBuf,
    pub interval: Duration,
    pub once: bool,
}
pub async fn run(config: ScrapeConfig) -> Result<()> {
    if config.node.is_empty() || config.project.is_empty() || config.interval.is_zero() {
        bail!("scraper requires node, project, and a positive interval");
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let projected = config
        .token_file
        .as_ref()
        .map(|p| service_auth::k8s::ProjectedTokenFile::new(p, "sift.axiom.dev"));
    let mut ingest = url::Url::parse(&config.endpoint)?;
    if !matches!(ingest.scheme(), "http" | "https") || ingest.host_str().is_none() {
        bail!("invalid scrape ingest endpoint");
    }
    ingest.set_path("/v1/metrics");
    ingest.set_query(None);
    ingest.set_fragment(None);
    let pending = config.state.join("pending-metrics.json");
    if let Some(mut queue) = super::metric_queue::MetricQueue::load(
        &pending,
        &config.project,
        &config.environment,
        &config.node,
    )? {
        drain(
            &mut queue,
            &pending,
            &client,
            &ingest,
            &config,
            projected.as_ref(),
        )
        .await?;
    }
    let kube = kube::Client::try_default()
        .await
        .context("create Kubernetes discovery client")?;
    let apis: Vec<Api<Pod>> = if config.namespaces.is_empty() {
        vec![Api::all(kube)]
    } else {
        config
            .namespaces
            .iter()
            .map(|ns| Api::namespaced(kube.clone(), ns))
            .collect()
    };
    let mut ticks = tokio::time::interval(config.interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let mut items: Vec<Pod> = Vec::new();
        let mut failed = 0usize;
        for api in &apis {
            match api
                .list(&ListParams::default().fields(&format!("spec.nodeName={}", config.node)))
                .await
            {
                Ok(list) => items.extend(list.items),
                Err(error) => {
                    if config.once {
                        return Err(error.into());
                    }
                    failed += 1;
                    tracing::warn!(%error, "metric target discovery failed");
                }
            }
        }
        let (mut targets, mut delivered_samples) = (0usize, 0usize);
        for pod in &items {
            match scrape_pod(&client, &ingest, &config, projected.as_ref(), pod).await? {
                PodOutcome::Skipped => {}
                PodOutcome::FetchFailed(error) => {
                    targets += 1;
                    failed += 1;
                    tracing::warn!(pod=pod.metadata.name.as_deref(),%error,"metric scrape failed");
                }
                PodOutcome::Delivered { samples, batches } => {
                    targets += 1;
                    delivered_samples += samples;
                    tracing::info!(
                        pod = pod.metadata.name.as_deref(),
                        samples,
                        batches,
                        "metric series pushed"
                    );
                }
            }
        }
        tracing::info!(
            "{}",
            cycle_summary(
                &config.node,
                items.len(),
                targets,
                delivered_samples,
                failed
            )
        );
        if config.once {
            return Ok(());
        }
    }
}
#[derive(Debug, PartialEq)]
pub(crate) enum PodOutcome {
    Skipped,
    FetchFailed(String),
    Delivered { samples: usize, batches: usize },
}

pub(crate) async fn scrape_pod(
    client: &reqwest::Client,
    ingest: &url::Url,
    config: &ScrapeConfig,
    projected: Option<&service_auth::k8s::ProjectedTokenFile>,
    pod: &Pod,
) -> Result<PodOutcome> {
    let Some(url) = scrape_target(pod, &config.node) else {
        return Ok(PodOutcome::Skipped);
    };
    let port = url.port_or_known_default();
    let samples = match fetch(client, url).await {
        Ok(samples) => samples,
        Err(error) => return Ok(PodOutcome::FetchFailed(error.to_string())),
    };
    let container = port.and_then(|p| container_for_port(pod, p));
    let resource = pod_resource(pod, &config.node, &config.environment, container);
    let now = chrono::Utc::now()
        .timestamp_nanos_opt()
        .context("scrape clock outside supported range")?;
    let mut queue = super::metric_queue::MetricQueue {
        project: config.project.clone(),
        environment: config.environment.clone(),
        node: config.node.clone(),
        next: 0,
        batches: samples
            .chunks(1000)
            .map(|batch| encode(batch, &resource, now))
            .collect::<Result<Vec<_>>>()?,
    };
    let outcome = PodOutcome::Delivered {
        samples: samples.len(),
        batches: queue.batches.len(),
    };
    let pending = config.state.join("pending-metrics.json");
    queue.save(&pending)?;
    drain(&mut queue, &pending, client, ingest, config, projected).await?;
    Ok(outcome)
}

pub(crate) fn cycle_summary(
    node: &str,
    pods_listed: usize,
    targets: usize,
    delivered_samples: usize,
    failed: usize,
) -> String {
    format!(
        "metric scrape cycle: node={node} pods_listed={pods_listed} targets={targets} samples_pushed={delivered_samples} failed={failed}"
    )
}

pub(crate) fn pod_resource(
    pod: &Pod,
    node: &str,
    environment: &str,
    container: Option<String>,
) -> BTreeMap<String, String> {
    let mut resource = BTreeMap::from([
        (
            "service.name".into(),
            pod.metadata
                .labels
                .as_ref()
                .and_then(|l| l.get("app.kubernetes.io/name"))
                .cloned()
                .unwrap_or_else(|| pod.metadata.name.clone().unwrap_or_default()),
        ),
        (
            "k8s.pod.uid".into(),
            pod.metadata.uid.clone().unwrap_or_default(),
        ),
        (
            "k8s.pod.name".into(),
            pod.metadata.name.clone().unwrap_or_default(),
        ),
        (
            "k8s.namespace.name".into(),
            pod.metadata.namespace.clone().unwrap_or_default(),
        ),
        ("k8s.node.name".into(), node.to_string()),
        (
            "deployment.environment.name".into(),
            environment.to_string(),
        ),
    ]);
    if let Some(container) = container {
        resource.insert("k8s.container.name".into(), container);
    }
    resource
}
fn container_for_port(pod: &Pod, port: u16) -> Option<String> {
    pod.spec
        .as_ref()?
        .containers
        .iter()
        .find(|c| {
            c.ports
                .as_ref()
                .is_some_and(|ports| ports.iter().any(|p| p.container_port == i32::from(port)))
        })
        .map(|c| c.name.clone())
}
fn scrape_target(pod: &Pod, node: &str) -> Option<url::Url> {
    if pod.metadata.uid.as_deref().is_none_or(str::is_empty) {
        return None;
    }
    if pod.spec.as_ref().and_then(|s| s.node_name.as_deref()) != Some(node) {
        return None;
    }
    let annotations = pod.metadata.annotations.as_ref();
    if annotations
        .and_then(|a| a.get("prometheus.io/scrape"))
        .map(String::as_str)
        != Some("true")
    {
        return None;
    }
    if pod
        .metadata
        .labels
        .as_ref()
        .and_then(|l| l.get("sift.axiom.dev/scrape"))
        .map(String::as_str)
        != Some("true")
    {
        return None;
    }
    let ip = pod.status.as_ref().and_then(|s| s.pod_ip.as_deref())?;
    match target_url(ip, annotations) {
        Ok(url) => Some(url),
        Err(error) => {
            tracing::warn!(pod=pod.metadata.name.as_deref(),%error,"invalid metric target skipped");
            None
        }
    }
}
fn target_url(ip: &str, annotations: Option<&BTreeMap<String, String>>) -> Result<url::Url> {
    let port = annotations
        .and_then(|a| a.get("prometheus.io/port"))
        .map(String::as_str)
        .unwrap_or("9090")
        .parse::<u16>()?;
    let path = annotations
        .and_then(|a| a.get("prometheus.io/path"))
        .map(String::as_str)
        .unwrap_or("/metrics");
    if port == 0 || !path.starts_with('/') || path.starts_with("//") {
        bail!("invalid annotated metric port or path");
    }
    let address = std::net::SocketAddr::new(ip.parse()?, port);
    let mut url = url::Url::parse(&format!("http://{address}"))?;
    url.set_path(path);
    Ok(url)
}
async fn drain(
    queue: &mut super::metric_queue::MetricQueue,
    path: &std::path::Path,
    client: &reqwest::Client,
    ingest: &url::Url,
    config: &ScrapeConfig,
    projected: Option<&service_auth::k8s::ProjectedTokenFile>,
) -> Result<()> {
    while queue.next < queue.batches.len() {
        let bytes = serde_json::to_vec(&queue.batches[queue.next])?;
        match deliver(client, ingest, config, projected, &bytes).await {
            Ok(()) => {
                queue.next += 1;
                queue.save(path)?;
            }
            Err(error) => {
                tracing::warn!(%error, "pending metric delivery retained");
                if config.once {
                    return Err(error);
                }
                tokio::time::sleep(config.interval.min(Duration::from_secs(30))).await;
            }
        }
    }
    Ok(())
}

async fn fetch(client: &reqwest::Client, url: url::Url) -> Result<Vec<ScrapedSample>> {
    let mut response = client
        .get(url)
        .header("Accept", "text/plain;version=0.0.4")
        .send()
        .await?
        .error_for_status()?;
    if response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| !v.starts_with("text/plain"))
    {
        bail!("scrape requires Prometheus text 0.0.4");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > 8 * 1024 * 1024 {
            bail!("scrape response exceeds 8 MiB");
        }
        bytes.extend(chunk);
    }
    parse_text(std::str::from_utf8(&bytes)?).map_err(anyhow::Error::msg)
}
pub(crate) fn encode(
    samples: &[ScrapedSample],
    resource: &BTreeMap<String, String>,
    now: i64,
) -> Result<Value> {
    let metrics=samples.iter().map(|sample| {
        let end=sample.timestamp_millis.map(|t| t.checked_mul(1_000_000).context("scrape timestamp overflow")).transpose()?.unwrap_or(now);
        if end<=0 { bail!("invalid scrape timestamp"); }
        let point=json!({"timeUnixNano":end.to_string(),"asDouble":sample.value,"attributes":sample.labels.iter()
            .map(|(key,value)| json!({"key":key,"value":{"stringValue":value}})).collect::<Vec<_>>()});
        let data=if sample.counter { json!({"sum":{"aggregationTemporality":2,"isMonotonic":true,"dataPoints":[point]}}) }
            else { json!({"gauge":{"dataPoints":[point]}}) };
        let mut metric=data; metric["name"]=sample.name.clone().into(); Ok(metric)
    }).collect::<Result<Vec<_>>>()?;
    Ok(
        json!({"resourceMetrics":[{"resource":{"attributes":resource.iter().map(|(key,value)|json!({"key":key,"value":{"stringValue":value}})).collect::<Vec<_>>()},"scopeMetrics":[{"metrics":metrics}]}]}),
    )
}
async fn deliver(
    client: &reqwest::Client,
    url: &url::Url,
    config: &ScrapeConfig,
    projected: Option<&service_auth::k8s::ProjectedTokenFile>,
    bytes: &[u8],
) -> Result<()> {
    let token = projected.map(|p| p.read()).transpose()?;
    let mut request = client
        .post(url.clone())
        .header("x-sift-project", &config.project)
        .header("Content-Type", "application/json")
        .body(bytes.to_vec());
    if let Some(token) = token.as_ref() {
        request = request.bearer_auth(token.expose());
    } else if let Some(token) = &config.token {
        request = request.bearer_auth(token);
    }
    let response: Value = request.send().await?.error_for_status()?.json().await?;
    if response
        .pointer("/partialSuccess/rejectedDataPoints")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
        .unwrap_or(0)
        != 0
    {
        bail!("Sift rejected metric points; pending batch retained");
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn pod(value: Value) -> Pod {
        serde_json::from_value(value).unwrap()
    }

    fn base_pod() -> Value {
        json!({"metadata":{"name":"p","uid":"u1","namespace":"a","annotations":{"prometheus.io/scrape":"true","prometheus.io/port":"8080","prometheus.io/path":"/m"},"labels":{"sift.axiom.dev/scrape":"true"}},"spec":{"nodeName":"n1","containers":[{"name":"c"}]},"status":{"podIP":"10.0.0.5"}})
    }

    #[test]
    fn scrape_target_builds_url_for_annotated_pod_on_this_node() {
        let url = scrape_target(&pod(base_pod()), "n1").unwrap();
        assert_eq!(url.as_str(), "http://10.0.0.5:8080/m");
    }

    #[test]
    fn scrape_target_requires_the_scrape_label() {
        let mut value = base_pod();
        value["metadata"]["labels"] = json!({});
        assert!(scrape_target(&pod(value), "n1").is_none());
    }

    #[test]
    fn scrape_target_ignores_pod_on_another_node() {
        assert!(scrape_target(&pod(base_pod()), "n2").is_none());
    }

    #[test]
    fn scrape_target_rejects_port_zero_and_double_slash_path() {
        let mut port_zero = base_pod();
        port_zero["metadata"]["annotations"]["prometheus.io/port"] = json!("0");
        assert!(scrape_target(&pod(port_zero), "n1").is_none());
        let mut double_slash = base_pod();
        double_slash["metadata"]["annotations"]["prometheus.io/path"] = json!("//x");
        assert!(scrape_target(&pod(double_slash), "n1").is_none());
    }

    fn two_container_pod() -> Pod {
        pod(
            json!({"metadata":{"name":"p","uid":"u1","namespace":"a"},"spec":{"nodeName":"n1","containers":[{"name":"app","ports":[{"containerPort":8080}]},{"name":"metrics","ports":[{"containerPort":9090}]}]}}),
        )
    }

    #[test]
    fn container_for_port_returns_the_container_that_owns_the_port() {
        let two = two_container_pod();
        assert_eq!(container_for_port(&two, 9090), Some("metrics".to_string()));
        assert_eq!(container_for_port(&two, 8080), Some("app".to_string()));
    }

    #[test]
    fn container_for_port_returns_none_when_no_container_declares_the_port() {
        let two = two_container_pod();
        assert!(container_for_port(&two, 7000).is_none());
        let no_ports = pod(base_pod());
        assert!(container_for_port(&no_ports, 8080).is_none());
    }

    #[test]
    fn pod_resource_uses_the_environment_key_that_ingest_reads() {
        let p = pod(base_pod());
        let resource = pod_resource(&p, "n1", "sift-single-node", None);
        assert_eq!(
            resource
                .get("deployment.environment.name")
                .map(String::as_str),
            Some("sift-single-node")
        );
        assert!(!resource.contains_key("sift.environment"));
        assert_eq!(
            resource.get("k8s.namespace.name").map(String::as_str),
            Some("a")
        );
        assert_eq!(resource.get("k8s.pod.name").map(String::as_str), Some("p"));
        assert_eq!(
            resource.get("k8s.node.name").map(String::as_str),
            Some("n1")
        );
        assert_eq!(resource.get("service.name").map(String::as_str), Some("p"));
    }

    #[test]
    fn pod_resource_adds_the_container_name_when_known() {
        let p = pod(base_pod());
        let with = pod_resource(&p, "n1", "e", Some("c".to_string()));
        assert_eq!(
            with.get("k8s.container.name").map(String::as_str),
            Some("c")
        );
        let without = pod_resource(&p, "n1", "e", None);
        assert!(!without.contains_key("k8s.container.name"));
    }

    #[test]
    fn cycle_summary_names_every_count() {
        assert_eq!(
            cycle_summary("n1", 3, 2, 17, 1),
            "metric scrape cycle: node=n1 pods_listed=3 targets=2 samples_pushed=17 failed=1"
        );
    }
}

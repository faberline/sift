//! Native OTLP buckets and scraped classic buckets give the same quantiles.
use crate::app::ServiceState;
use crate::collector::infrastructure::metric_scraper::{scrape_pod, PodOutcome};
use axum::{body::Body, http::Request};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};
use tower::ServiceExt;
async fn ingest(state: Arc<ServiceState>, project: &str, body: Value) {
    let response = crate::router(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/metrics")
                .header("content-type", "application/json")
                .header("x-sift-project", project)
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(response.status().is_success());
}
#[tokio::test]
async fn scraped_and_otlp_histograms_keep_counts_windows_and_p95_p99() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ServiceState::open(dir.path()).unwrap());
    let now = chrono::Utc::now().timestamp_nanos_opt().unwrap();
    let resource = BTreeMap::from([("service.name".into(), "checkout".into())]);
    for (at, factor) in [(now - 60_000_000_000, 1), (now, 2)] {
        let native = json!({"resourceMetrics":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"checkout"}}]},
        "scopeMetrics":[{"metrics":[{"name":"duration","histogram":{"aggregationTemporality":2,"dataPoints":[{
            "startTimeUnixNano":(now-600_000_000_000).to_string(),"timeUnixNano":at.to_string(),
            "count":(factor*4).to_string(),"sum":factor as f64*2.5,
            "explicitBounds":[0.1,1.0],"bucketCounts":[factor,factor*2,factor]
        }]}}]}]}]});
        ingest(state.clone(), "otlp", native).await;
        let text=format!("# TYPE duration histogram\nduration_bucket{{le=\"0.1\"}} {factor}\nduration_bucket{{le=\"1\"}} {}\nduration_bucket{{le=\"+Inf\"}} {}\nduration_sum {}\nduration_count {}\n",factor*3,factor*4,factor as f64*2.5,factor*4);
        let samples = crate::collector::domain::prometheus_text::parse_text(&text).unwrap();
        let scraped =
            crate::collector::infrastructure::metric_scraper::encode(&samples, &resource, at)
                .unwrap();
        ingest(state.clone(), "scraped", scraped).await;
    }
    for quantile in [0.5, 0.95, 0.99] {
        let mut responses = Vec::new();
        for project in ["otlp", "scraped"] {
            let request=serde_json::from_value(json!({"version":2,"project":project,
                "time_range":{"end":crate::query::nanos_rfc3339(now).unwrap()},
                "signal":{"kind":"metrics","expression":format!("histogram_quantile({quantile}, sum by(le) (rate(duration_bucket[2m])))")}})).unwrap();
            let response = state.execute_query_v2(None, &request).unwrap();
            assert!(!response.response.partial);
            responses.push(response.response.data["result"][0]["value"][1].clone());
        }
        assert_eq!(responses[0], responses[1], "quantile {quantile}");
    }
}

#[tokio::test]
async fn scraped_series_are_found_by_the_namespace_environment() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ServiceState::open(dir.path()).unwrap());
    let now = chrono::Utc::now().timestamp_nanos_opt().unwrap();
    let pod: k8s_openapi::api::core::v1::Pod = serde_json::from_value(json!({"metadata":{"name":"agent","uid":"u1","namespace":"sift-single-node"},"spec":{"nodeName":"n1","containers":[{"name":"c"}]}})).unwrap();
    let resource = crate::collector::infrastructure::metric_scraper::pod_resource(
        &pod,
        "n1",
        "sift-single-node",
        None,
    );
    let text = "# TYPE sift_collector_pending_records gauge\nsift_collector_pending_records 1\n";
    let samples = crate::collector::domain::prometheus_text::parse_text(text).unwrap();
    let body =
        crate::collector::infrastructure::metric_scraper::encode(&samples, &resource, now).unwrap();
    ingest(state.clone(), "sift", body).await;
    for (environment, expected) in [("sift-single-node", 1), ("other", 0)] {
        let request = serde_json::from_value(
            json!({"version":2,"project":"sift","environment":environment,
            "time_range":{"end":crate::query::nanos_rfc3339(now).unwrap()},
            "signal":{"kind":"metrics","expression":"sift_collector_pending_records"}}),
        )
        .unwrap();
        let response = state.execute_query_v2(None, &request).unwrap();
        assert_eq!(
            response.response.data["result"].as_array().unwrap().len(),
            expected,
            "environment {environment}"
        );
    }
}

async fn serve(router: axum::Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    addr
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap()
}

async fn ingest_server() -> (tempfile::TempDir, std::net::SocketAddr) {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ServiceState::open(dir.path()).unwrap());
    (dir, serve(crate::router(state)).await)
}

async fn agent_server() -> (tempfile::TempDir, std::net::SocketAddr) {
    let dir = tempfile::tempdir().unwrap();
    let router = crate::collector::collector_metrics_router(dir.path().join("checkpoint.json"));
    (dir, serve(router).await)
}

fn annotated_pod(agent: std::net::SocketAddr, labelled: bool) -> k8s_openapi::api::core::v1::Pod {
    let labels = if labelled {
        json!({"sift.axiom.dev/scrape": "true"})
    } else {
        json!({})
    };
    serde_json::from_value(json!({
        "metadata": {"name": "sift-agent-x", "uid": "u1", "namespace": "sift-single-node",
            "labels": labels,
            "annotations": {"prometheus.io/scrape": "true",
                "prometheus.io/port": agent.port().to_string(),
                "prometheus.io/path": "/metrics"}},
        "spec": {"nodeName": "n1", "containers": [{"name": "agent"}]},
        "status": {"podIP": agent.ip().to_string()}
    }))
    .unwrap()
}

fn scrape_config(
    ingest_addr: std::net::SocketAddr,
    state: &std::path::Path,
) -> crate::collector::ScrapeConfig {
    crate::collector::ScrapeConfig {
        endpoint: format!("http://{ingest_addr}"),
        project: "sift".into(),
        environment: "sift-single-node".into(),
        node: "n1".into(),
        namespaces: vec![],
        token: None,
        token_file: None,
        state: state.to_path_buf(),
        interval: std::time::Duration::from_secs(30),
        once: true,
    }
}

async fn phase_series_count(ingest_addr: std::net::SocketAddr, environment: &str) -> usize {
    let mut url =
        url::Url::parse(&format!("http://{ingest_addr}/prometheus/api/v1/query")).unwrap();
    url.query_pairs_mut()
        .append_pair("project", "sift")
        .append_pair("environment", environment)
        .append_pair("query", "sift_collector_pending_records");
    let response = client().get(url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let json: Value = response.json().await.unwrap();
    json["data"]["result"].as_array().unwrap().len()
}

#[tokio::test]
async fn scraped_agent_metrics_are_found_by_the_phase_query() {
    let (_ingest_dir, ingest_addr) = ingest_server().await;
    let (_agent_dir, agent_addr) = agent_server().await;
    let state_dir = tempfile::tempdir().unwrap();
    let config = scrape_config(ingest_addr, state_dir.path());
    let push_url = url::Url::parse(&format!("http://{ingest_addr}/v1/metrics")).unwrap();
    let outcome = scrape_pod(
        &client(),
        &push_url,
        &config,
        None,
        &annotated_pod(agent_addr, true),
    )
    .await
    .unwrap();
    assert!(
        matches!(outcome, PodOutcome::Delivered { samples, .. } if samples >= 1),
        "{outcome:?}"
    );
    assert_eq!(phase_series_count(ingest_addr, "sift-single-node").await, 1);
    assert_eq!(phase_series_count(ingest_addr, "other").await, 0);
}

#[tokio::test]
async fn a_pod_without_the_scrape_label_is_skipped() {
    let (_ingest_dir, ingest_addr) = ingest_server().await;
    let (_agent_dir, agent_addr) = agent_server().await;
    let state_dir = tempfile::tempdir().unwrap();
    let config = scrape_config(ingest_addr, state_dir.path());
    let push_url = url::Url::parse(&format!("http://{ingest_addr}/v1/metrics")).unwrap();
    let outcome = scrape_pod(
        &client(),
        &push_url,
        &config,
        None,
        &annotated_pod(agent_addr, false),
    )
    .await
    .unwrap();
    assert_eq!(outcome, PodOutcome::Skipped);
    assert_eq!(phase_series_count(ingest_addr, "sift-single-node").await, 0);
}

#[tokio::test]
async fn a_dead_metrics_endpoint_is_reported_not_hidden() {
    let (_ingest_dir, ingest_addr) = ingest_server().await;
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_addr = closed.local_addr().unwrap();
    drop(closed);
    let state_dir = tempfile::tempdir().unwrap();
    let config = scrape_config(ingest_addr, state_dir.path());
    let push_url = url::Url::parse(&format!("http://{ingest_addr}/v1/metrics")).unwrap();
    let outcome = scrape_pod(
        &client(),
        &push_url,
        &config,
        None,
        &annotated_pod(closed_addr, true),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, PodOutcome::FetchFailed(_)), "{outcome:?}");
}

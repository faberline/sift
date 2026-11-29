//! `sift collect`: collects axiom.service.log.v1 JSONL from a file, stdin, or
//! Kubernetes CRI logs, keeping each source's checkpoint under the data root's
//! agent directory.

use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result};
use clap::Args;
use sha2::{Digest, Sha256};
use sift::collector::{
    CollectorConfig, CriMetadata, CriSourceConfig, SourceSpec, DEFAULT_BATCH_SIZE,
    DEFAULT_MAX_LINE_BYTES, DEFAULT_MAX_RETRIES,
};

use crate::terminal_output::print_json_terminal;

#[derive(Args)]
pub(super) struct CollectArgs {
    /// JSONL source path, or `-` for stdin.
    #[arg(
        long,
        conflicts_with = "cri_root",
        required_unless_present = "cri_root"
    )]
    source: Option<String>,
    /// Kubernetes node CRI pod-log root, normally /var/log/pods.
    #[arg(long, conflicts_with = "source", required_unless_present = "source")]
    cri_root: Option<PathBuf>,
    /// Collect CRI logs only from these Kubernetes namespaces. Repeat the option or separate names with commas.
    #[arg(long = "namespace", value_delimiter = ',', requires = "cri_root")]
    namespaces: Vec<String>,
    /// Stable identity used with byte offsets to derive idempotency keys.
    #[arg(long)]
    source_id: Option<String>,
    /// Sift service base URL.
    #[arg(long, env = "SIFT_URL", default_value = "http://127.0.0.1:7380")]
    endpoint: String,
    /// Optional Sift bearer token.
    #[arg(long, env = "SIFT_TOKEN", conflicts_with = "token_file")]
    token: Option<String>,
    /// Rotating projected ServiceAccount token. The file is read for every request.
    #[arg(long, env = "SIFT_TOKEN_FILE", conflicts_with = "token")]
    token_file: Option<PathBuf>,
    /// Plain file with a static bearer token. The file is read once at start.
    #[arg(long, env = "SIFT_STATIC_TOKEN_FILE", hide = true, conflicts_with_all = ["token", "token_file"])]
    static_token_file: Option<PathBuf>,
    /// Required audience in a projected ServiceAccount token.
    #[arg(long, env = "SIFT_TOKEN_AUDIENCE", default_value = "sift.axiom.dev")]
    token_audience: String,
    /// Persistent Sift root used for agent checkpoints and rejected records.
    #[arg(long, env = "SIFT_DATA_DIR", default_value = sift::node::DEFAULT_DATA_DIR)]
    data_dir: PathBuf,
    #[arg(long, default_value = "default")]
    project: String,
    #[arg(long, default_value = "local")]
    environment: String,
    /// GCP project used for k8s_container monitored-resource identity.
    #[arg(long, env = "GCP_PROJECT_ID")]
    gcp_project: Option<String>,
    #[arg(long, env = "GKE_CLUSTER_NAME")]
    cluster: Option<String>,
    #[arg(long, env = "GKE_LOCATION")]
    location: Option<String>,
    #[arg(long, env = "NODE_NAME")]
    node: Option<String>,
    /// Durable source offset checkpoint; defaults under DATA_DIR/agent.
    #[arg(long)]
    checkpoint: Option<PathBuf>,
    /// Invalid-line JSONL sink; defaults beside the checkpoint.
    #[arg(long)]
    quarantine: Option<PathBuf>,
    #[arg(long, default_value_t = DEFAULT_BATCH_SIZE)]
    batch_size: usize,
    #[arg(long, default_value_t = DEFAULT_MAX_LINE_BYTES)]
    max_line_bytes: usize,
    #[arg(long, default_value_t = DEFAULT_MAX_RETRIES)]
    max_retries: usize,
    #[arg(long, default_value_t = 10)]
    request_timeout_secs: u64,
    /// Continue watching a regular file or refreshing CRI discovery after EOF.
    #[arg(long)]
    follow: bool,
    /// Collect CRI logs only from Pods that carry this label (`key=value`). Needs --cri-root and --follow. A Pod that gets the label is collected from the start of its current log file; a Pod that loses it stops.
    #[arg(long = "pod-label", value_parser = parse_pod_label, requires = "follow")]
    pod_label: Option<sift::collector::PodLabelSelector>,
    #[arg(long, default_value_t = 250)]
    follow_poll_ms: u64,
    /// Input format: auto, structured, json, or text.
    #[arg(long, default_value = "auto", value_parser = ["auto", "structured", "json", "text"])]
    format: String,
    /// Regex that starts a new log record. Other lines join that record.
    #[arg(long)]
    multiline_start: Option<String>,
    /// Expose collection lag, pending count, rejection count, and source loss.
    #[arg(long)]
    metrics_port: Option<u16>,
    #[arg(long, default_value = "127.0.0.1")]
    metrics_host: std::net::IpAddr,
}

pub(super) async fn collect(args: CollectArgs) -> Result<()> {
    if args.pod_label.is_some() && args.cri_root.is_none() {
        anyhow::bail!("--pod-label needs --cri-root");
    }
    let (source, default_source_id) = if let Some(root) = args.cri_root {
        let canonical = std::fs::canonicalize(&root)
            .with_context(|| format!("resolve CRI root {}", root.display()))?;
        let gcp_project = args
            .gcp_project
            .context("--gcp-project or GCP_PROJECT_ID is required with --cri-root")?;
        let source_id = args
            .node
            .as_deref()
            .map(|node| format!("cri-node:{node}"))
            .unwrap_or_else(|| format!("cri-root:{}", canonical.display()));
        let source_id = if args.namespaces.is_empty() {
            source_id
        } else {
            let mut sorted = args.namespaces.clone();
            sorted.sort();
            sorted.dedup();
            format!("{source_id}:namespace:{}", sorted.join(","))
        };
        let pod_labels = match args.pod_label {
            Some(selector) => Some(
                sift::collector::watch_pod_labels(&args.namespaces, selector, args.node.clone())
                    .await?,
            ),
            None => None,
        };
        (
            SourceSpec::Cri(CriSourceConfig {
                root: canonical,
                metadata: CriMetadata {
                    gcp_project,
                    cluster: args.cluster,
                    location: args.location,
                    node: args.node,
                },
                namespaces: args.namespaces,
                pod_labels,
            }),
            source_id,
        )
    } else if args.source.as_deref() == Some("-") {
        (SourceSpec::Stdin, "stdin".to_string())
    } else {
        let source_arg = args.source.context("--source or --cri-root is required")?;
        let path = PathBuf::from(&source_arg);
        let canonical = match std::fs::canonicalize(&path) {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let parent = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(std::path::Path::new("."));
                std::fs::canonicalize(parent)?
                    .join(path.file_name().context("source file name is required")?)
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("resolve collector source {}", path.display()))
            }
        };
        let source_id = format!("file:{}", canonical.display());
        (SourceSpec::File(path), source_id)
    };
    let source_id = args.source_id.unwrap_or(default_source_id);
    let checkpoint_path = args
        .checkpoint
        .unwrap_or_else(|| agent_checkpoint_path(&args.data_dir, &source_id));
    let quarantine_path = args
        .quarantine
        .unwrap_or_else(|| PathBuf::from(format!("{}.rejected.jsonl", checkpoint_path.display())));
    let options = sift::collector::LogOptions {
        format: match args.format.as_str() {
            "structured" => sift::collector::LogFormat::Structured,
            "json" => sift::collector::LogFormat::Json,
            "text" => sift::collector::LogFormat::Text,
            _ => sift::collector::LogFormat::Auto,
        },
        multiline_start: args.multiline_start,
    };
    let static_token = args.static_token_file.is_some();
    let token = resolve_static_token(args.static_token_file.as_deref(), args.token)?;
    let token_file = if static_token { None } else { args.token_file };
    let metrics_task = if let Some(port) = args.metrics_port {
        let listener = tokio::net::TcpListener::bind((args.metrics_host, port)).await?;
        let router = sift::collector::collector_metrics_router(checkpoint_path.clone());
        Some(tokio::spawn(
            async move { axum::serve(listener, router).await },
        ))
    } else {
        None
    };
    let summary = sift::collector::run_collector_with_options(
        CollectorConfig {
            source,
            source_id,
            endpoint: args.endpoint,
            token,
            token_file,
            token_audience: args.token_audience,
            project: args.project,
            environment: args.environment,
            checkpoint_path,
            quarantine_path,
            batch_size: args.batch_size,
            max_line_bytes: args.max_line_bytes,
            max_retries: args.max_retries,
            request_timeout: Duration::from_secs(args.request_timeout_secs),
            initial_backoff: Duration::from_millis(50),
            follow: args.follow,
            follow_poll_interval: Duration::from_millis(args.follow_poll_ms),
        },
        options,
    )
    .await;
    if let Some(task) = metrics_task {
        task.abort();
    }
    let summary = summary?;
    print_json_terminal(summary)
}

fn resolve_static_token(
    static_file: Option<&std::path::Path>,
    token: Option<String>,
) -> anyhow::Result<Option<String>> {
    let Some(path) = static_file else {
        return Ok(token);
    };
    let text = std::fs::read_to_string(path).map_err(|error| {
        anyhow::anyhow!("cannot read static token file {}: {error}", path.display())
    })?;
    let text = text.trim();
    if text.is_empty() {
        anyhow::bail!("static token file {} is empty", path.display());
    }
    Ok(Some(text.to_string()))
}

fn parse_pod_label(text: &str) -> Result<sift::collector::PodLabelSelector, String> {
    sift::collector::PodLabelSelector::parse(text)
}

fn agent_checkpoint_path(data_dir: &std::path::Path, source_id: &str) -> PathBuf {
    let digest = Sha256::digest(source_id.as_bytes());
    data_dir
        .join("agent")
        .join(format!("{}.checkpoint.json", hex::encode(&digest[..16])))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::Parser;

    use super::{resolve_static_token, CollectArgs};

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: CollectArgs,
    }

    #[test]
    fn static_token_file_is_trimmed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        std::fs::write(&path, "tok\n").unwrap();
        assert_eq!(
            resolve_static_token(Some(path.as_path()), None).unwrap(),
            Some("tok".to_string())
        );
        assert_eq!(
            resolve_static_token(Some(path.as_path()), Some("other".to_string())).unwrap(),
            Some("tok".to_string())
        );
    }

    #[test]
    fn static_token_file_empty_is_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        std::fs::write(&path, "  \n").unwrap();
        assert!(resolve_static_token(Some(path.as_path()), None).is_err());
    }

    #[test]
    fn static_token_file_missing_is_error_with_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing-token");
        let error = resolve_static_token(Some(path.as_path()), None).unwrap_err();
        assert!(error.to_string().contains(&path.display().to_string()));
    }

    #[test]
    fn no_static_token_file_keeps_token() {
        assert_eq!(
            resolve_static_token(None, Some("x".to_string())).unwrap(),
            Some("x".to_string())
        );
        assert_eq!(resolve_static_token(None, None).unwrap(), None);
    }

    #[test]
    fn static_token_file_conflicts_with_token() {
        let parsed = Wrapper::try_parse_from([
            "collect",
            "--source",
            "-",
            "--static-token-file",
            "x",
            "--token",
            "y",
        ]);
        assert!(parsed.is_err());
    }

    #[test]
    fn static_token_file_conflicts_with_token_file() {
        let parsed = Wrapper::try_parse_from([
            "collect",
            "--source",
            "-",
            "--static-token-file",
            "x",
            "--token-file",
            "y",
        ]);
        assert!(parsed.is_err());
    }

    #[test]
    fn static_token_file_flag_parses() {
        let parsed =
            Wrapper::try_parse_from(["collect", "--source", "-", "--static-token-file", "x"])
                .unwrap();
        assert_eq!(parsed.args.static_token_file, Some(PathBuf::from("x")));
    }

    #[test]
    fn static_token_file_is_hidden_from_help() {
        let help = <Wrapper as clap::CommandFactory>::command()
            .render_help()
            .to_string();
        assert!(!help.contains("static-token-file"));
    }

    #[test]
    fn static_token_file_reads_env_name() {
        let command = <Wrapper as clap::CommandFactory>::command();
        let arg = command
            .get_arguments()
            .find(|arg| arg.get_id() == "static_token_file")
            .expect("static_token_file argument");
        assert_eq!(
            arg.get_env(),
            Some(std::ffi::OsStr::new("SIFT_STATIC_TOKEN_FILE"))
        );
    }

    #[test]
    fn pod_label_needs_follow() {
        let without_follow =
            Wrapper::try_parse_from(["collect", "--cri-root", "/tmp", "--pod-label", "a=b"]);
        assert!(without_follow.is_err());

        let with_follow = Wrapper::try_parse_from([
            "collect",
            "--cri-root",
            "/tmp",
            "--pod-label",
            "a=b",
            "--follow",
        ])
        .unwrap();
        assert!(with_follow.args.pod_label.is_some());
    }
}

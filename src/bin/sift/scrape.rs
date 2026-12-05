//! Run the native node-local metric collector.
use anyhow::Result;
use clap::Args;
use std::{path::PathBuf, time::Duration};

use crate::serve_args::LogFormat;
#[derive(Args)]
pub(super) struct ScrapeArgs {
    #[arg(long, env = "SIFT_URL", default_value = "http://127.0.0.1:7380")]
    endpoint: String,
    #[arg(long)]
    project: String,
    #[arg(long, default_value = "production")]
    environment: String,
    #[arg(long, env = "NODE_NAME")]
    node: String,
    /// Restrict discovery to these namespaces. Default: all namespaces.
    #[arg(long = "namespace", value_delimiter = ',')]
    namespaces: Vec<String>,
    #[arg(long, env = "SIFT_TOKEN", conflicts_with = "token_file")]
    token: Option<String>,
    #[arg(long, env = "SIFT_TOKEN_FILE", conflicts_with = "token")]
    token_file: Option<PathBuf>,
    #[arg(long, default_value = "/var/lib/sift/agent/metrics")]
    state: PathBuf,
    #[arg(long, default_value_t = 30)]
    interval_seconds: u64,
    #[arg(long)]
    once: bool,
    #[arg(long, env = "SIFT_LOG_LEVEL", default_value = "info", hide = true)]
    log_level: String,
    #[arg(long, env = "SIFT_LOG_FORMAT", value_enum, default_value_t = LogFormat::Json, hide = true)]
    log_format: LogFormat,
}
pub(super) async fn scrape(args: ScrapeArgs) -> Result<()> {
    let format = match args.log_format {
        LogFormat::Pretty => service_http::LogFormat::Pretty,
        LogFormat::Json => service_http::LogFormat::Json,
    };
    let config = service_http::HttpConfig::new(
        "127.0.0.1".to_string(),
        0,
        args.log_level.clone(),
        format,
        20,
        1_048_576,
        None,
    );
    service_http::init_tracing(&config)?;
    sift::collector::run_metric_scraper(sift::collector::ScrapeConfig {
        endpoint: args.endpoint,
        project: args.project,
        environment: args.environment,
        node: args.node,
        namespaces: args.namespaces,
        token: args.token,
        token_file: args.token_file,
        state: args.state,
        interval: Duration::from_secs(args.interval_seconds),
        once: args.once,
    })
    .await
}
#[cfg(test)]
mod tests {
    use super::ScrapeArgs;
    use clap::Parser;

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: ScrapeArgs,
    }

    #[test]
    fn namespace_option_is_repeatable_and_comma_separated() {
        let parsed = Wrapper::try_parse_from([
            "x",
            "--project",
            "p",
            "--node",
            "n",
            "--namespace",
            "a,b",
            "--namespace",
            "c",
        ])
        .unwrap();
        assert_eq!(parsed.args.namespaces, ["a", "b", "c"]);
        let parsed = Wrapper::try_parse_from(["x", "--project", "p", "--node", "n"]).unwrap();
        assert!(parsed.args.namespaces.is_empty());
    }

    #[test]
    fn log_options_are_hidden_but_read_from_flags() {
        let parsed = Wrapper::try_parse_from([
            "x",
            "--project",
            "p",
            "--node",
            "n",
            "--log-level",
            "debug",
            "--log-format",
            "pretty",
        ])
        .unwrap();
        assert_eq!(parsed.args.log_level, "debug");
        assert!(matches!(
            parsed.args.log_format,
            crate::serve_args::LogFormat::Pretty
        ));
    }
}

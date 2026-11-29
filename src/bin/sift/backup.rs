//! `sift backup`: ships a live or explicitly offline journal snapshot through the
//! shared backup contract.

use std::path::PathBuf;

use anyhow::Result;
use clap::Args;
use sift::DurableJournal;

use crate::terminal_output::print_json_terminal;

#[derive(Args)]
pub(super) struct BackupArgs {
    /// Running Sift base URL. Fetches the protected /admin/backup snapshot.
    #[arg(
        long,
        env = "SIFT_BACKUP_URL",
        conflicts_with = "data_dir",
        required_unless_present = "data_dir"
    )]
    url: Option<String>,
    /// Legacy offline mode: open this stopped journal directly.
    #[arg(long, conflicts_with = "url", required_unless_present = "url")]
    data_dir: Option<PathBuf>,
    /// Admin bearer token for live mode. Invalid with offline --data-dir.
    #[arg(
        long,
        env = "SIFT_BACKUP_TOKEN",
        requires = "url",
        conflicts_with = "token_file"
    )]
    token: Option<String>,
    /// Rotating projected ServiceAccount token for live mode.
    #[arg(
        long,
        env = "SIFT_TOKEN_FILE",
        requires = "url",
        conflicts_with = "token"
    )]
    token_file: Option<PathBuf>,
    /// Plain file with a static bearer token for live mode. The file is read once at start.
    #[arg(
        long,
        env = "SIFT_STATIC_TOKEN_FILE",
        hide = true,
        conflicts_with_all = ["token", "token_file"]
    )]
    static_token_file: Option<PathBuf>,
    #[arg(long, env = "SIFT_TOKEN_AUDIENCE", default_value = "sift.axiom.dev")]
    token_audience: String,
    /// Project checked by Kubernetes SubjectAccessReview for live backup.
    #[arg(long, env = "SIFT_PROJECT", default_value = "*")]
    project: String,
    /// Shared backup destination URI: file://, s3://, or gs://.
    #[arg(long)]
    dest: String,
    /// Remove backup objects older than this many seconds after a successful write.
    #[arg(long)]
    retention_secs: Option<u64>,
}

fn resolve_static_token(
    static_file: Option<&std::path::Path>,
    token: Option<String>,
) -> Result<Option<String>> {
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

pub(super) async fn backup(args: BackupArgs) -> Result<()> {
    let result = match (args.url.as_deref(), args.data_dir.as_deref()) {
        (Some(url), None) => {
            let static_token = args.static_token_file.is_some();
            let token =
                resolve_static_token(args.static_token_file.as_deref(), args.token.clone())?;
            let token_file = if static_token {
                None
            } else {
                args.token_file.clone()
            };
            sift::operations::backup_live_journal_authenticated(
                url,
                token.as_deref(),
                token_file.as_deref(),
                &args.token_audience,
                &args.project,
                &args.dest,
                args.retention_secs,
            )
            .await?
        }
        (None, Some(data_dir)) => {
            let data_dir = data_dir.to_owned();
            let destination = args.dest.clone();
            tokio::task::spawn_blocking(move || {
                let journal = DurableJournal::open(data_dir)?;
                sift::operations::backup_journal(&journal, &destination, args.retention_secs)
            })
            .await??
        }
        _ => anyhow::bail!(
            "choose exactly one backup source: live --url or legacy offline --data-dir"
        ),
    };
    print_json_terminal(result)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::Parser;

    use super::{resolve_static_token, BackupArgs};

    #[derive(Parser)]
    struct Wrapper {
        #[command(flatten)]
        args: BackupArgs,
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
            "backup",
            "--url",
            "http://127.0.0.1:1",
            "--dest",
            "file:///tmp/d",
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
            "backup",
            "--url",
            "http://127.0.0.1:1",
            "--dest",
            "file:///tmp/d",
            "--static-token-file",
            "x",
            "--token-file",
            "y",
        ]);
        assert!(parsed.is_err());
    }

    #[test]
    fn static_token_file_flag_parses() {
        let parsed = Wrapper::try_parse_from([
            "backup",
            "--url",
            "http://127.0.0.1:1",
            "--dest",
            "file:///tmp/d",
            "--static-token-file",
            "x",
        ])
        .unwrap();
        assert_eq!(parsed.args.static_token_file, Some(PathBuf::from("x")));
    }

    #[test]
    fn static_token_file_does_not_require_url() {
        let parsed = Wrapper::try_parse_from([
            "backup",
            "--data-dir",
            "/tmp/d",
            "--dest",
            "file:///tmp/d",
            "--static-token-file",
            "x",
        ]);
        assert!(parsed.is_ok());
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
}

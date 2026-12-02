//! Sift policy for the shared private, versioned data-root mechanism.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use storage_durable::{DataRoot, DataRootError, DataRootPolicy};

use crate::node::domain::storage_role::StorageRole;
use crate::shared_kernel::sha256_hex::sha256_hex;

pub const DEFAULT_DATA_DIR: &str = "/var/lib/sift";

const FORMAT_VERSION: u32 = 1;

const LEGACY_MARKERS: &[&str] = &[
    "raw-events.framed",
    "raw-events.snapshot.json",
    "raw",
    "blobs",
    "epochs.json",
];

const DIRECTORIES: &[&str] = &[
    "control",
    "wal/logs",
    "wal/metrics",
    "wal/traces",
    "segments/logs",
    "segments/metrics",
    "segments/traces",
    "indexes",
    "snapshots",
    "archive-cache",
    "gateway-spool",
    "query-jobs",
    "agent",
    "tmp",
];

pub use crate::shared_kernel::layout_manifest::LayoutManifest;

#[derive(Clone, Copy)]
struct SiftDataRootPolicy {
    role: StorageRole,
}

impl DataRootPolicy for SiftDataRootPolicy {
    type Manifest = LayoutManifest;

    fn product_name(&self) -> &'static str {
        "Sift"
    }

    fn directories(&self) -> &'static [&'static str] {
        DIRECTORIES
    }

    fn legacy_markers(&self) -> &'static [&'static str] {
        LEGACY_MARKERS
    }

    fn create_manifest(&self, root: &Path) -> Result<Self::Manifest, DataRootError> {
        self.create_manifest_checked(root)
            .map_err(DataRootError::other)
    }

    fn validate_manifest(&self, manifest: &Self::Manifest) -> Result<(), DataRootError> {
        self.validate_manifest_checked(manifest)
            .map_err(DataRootError::other)
    }

    fn legacy_error(&self, marker: &Path) -> DataRootError {
        DataRootError::other(self.legacy_error_checked(marker))
    }
}

impl SiftDataRootPolicy {
    fn create_manifest_checked(&self, root: &Path) -> Result<LayoutManifest> {
        let canonical = root
            .canonicalize()
            .with_context(|| format!("canonicalize Sift data root {}", root.display()))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock is before Unix epoch")?
            .as_nanos();
        let seed = format!("{}:{}:{}", canonical.display(), std::process::id(), now);
        let digest = sha256_hex(seed.as_bytes());
        Ok(LayoutManifest {
            format_version: FORMAT_VERSION,
            cluster_id: format!("cluster-{}", &digest[..16]),
            node_id: format!("node-{}", &digest[16..32]),
            role: self.role.as_str().to_string(),
            restored_from: None,
        })
    }

    fn validate_manifest_checked(&self, manifest: &LayoutManifest) -> Result<()> {
        if manifest.format_version != FORMAT_VERSION {
            bail!(
                "unsupported Sift data format {}; expected {}",
                manifest.format_version,
                FORMAT_VERSION
            );
        }
        if manifest.cluster_id.is_empty() || manifest.node_id.is_empty() {
            bail!("Sift layout cluster_id and node_id must not be empty");
        }
        if manifest.role != self.role.as_str() && manifest.role != StorageRole::All.as_str() {
            bail!(
                "Sift data root belongs to role {}, not {}",
                manifest.role,
                self.role.as_str()
            );
        }
        Ok(())
    }

    fn legacy_error_checked(&self, marker: &Path) -> anyhow::Error {
        anyhow::anyhow!(
            "legacy Sift 0.1.1 data at {} is not compatible; preserve it and choose an empty data directory",
            marker.display()
        )
    }
}

/// Sift's thin domain adapter around [`storage_durable::DataRoot`].
pub struct DataLayout {
    inner: DataRoot<SiftDataRootPolicy>,
}

impl DataLayout {
    pub fn open(root: impl AsRef<Path>, role: StorageRole) -> Result<Self> {
        Ok(Self {
            inner: DataRoot::open(root, SiftDataRootPolicy { role })?,
        })
    }

    pub fn root(&self) -> &Path {
        self.inner.root()
    }

    pub fn manifest(&self) -> &LayoutManifest {
        self.inner.manifest()
    }

    pub fn mark_restored_from(&mut self, manifest_uri: &str) -> Result<()> {
        if manifest_uri.trim().is_empty() {
            bail!("restore manifest URI must not be empty");
        }
        let mut manifest = self.inner.manifest().clone();
        manifest.restored_from = Some(manifest_uri.to_string());
        Ok(self.inner.replace_manifest(manifest)?)
    }

    pub fn into_root_path(self) -> PathBuf {
        self.inner.root().to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::DataLayout;
    use crate::node::domain::storage_role::StorageRole;

    #[test]
    fn one_process_owns_one_root() {
        let temp = tempfile::tempdir().unwrap();
        let first = DataLayout::open(temp.path(), StorageRole::All).unwrap();
        let error = DataLayout::open(temp.path(), StorageRole::All)
            .err()
            .expect("a second owner must be refused");
        assert!(error.to_string().contains("another Sift process"));
        drop(first);
        DataLayout::open(temp.path(), StorageRole::All).unwrap();
    }

    #[cfg(unix)]
    const SERVICE_UID: u32 = 65532;

    #[cfg(unix)]
    const ALL_ROLES: [StorageRole; 7] = [
        StorageRole::All,
        StorageRole::Agent,
        StorageRole::Gateway,
        StorageRole::Query,
        StorageRole::Store,
        StorageRole::Control,
        StorageRole::Operator,
    ];

    /// Runs inside a child process started by `fsgroup_root_opens_for_every_role`.
    /// Does nothing in a normal test run.
    #[cfg(unix)]
    #[test]
    fn fsgroup_child_opens_root() {
        use std::os::unix::fs::MetadataExt;

        let Ok(root) = std::env::var("FSGROUP_TEST_ROOT") else {
            return;
        };
        let role_name = std::env::var("FSGROUP_TEST_ROLE").unwrap();
        let role = ALL_ROLES
            .into_iter()
            .find(|role| role.as_str() == role_name)
            .expect("a known storage role");
        let root = std::path::PathBuf::from(root);

        DataLayout::open(&root, role).unwrap();

        let control = std::fs::metadata(root.join("control")).unwrap();
        assert_eq!(control.mode() & 0o777, 0o700);
        assert_eq!(control.uid(), SERVICE_UID);
        let root_mode = std::fs::metadata(&root).unwrap().mode() & 0o7777;
        assert_eq!(root_mode, 0o2775);
    }

    /// A new GKE volume: the root is owned by root, group 65532, mode 2775,
    /// and the service user (uid 65532) does not own it. Every role must open it.
    /// Needs root to build that layout; otherwise it prints `skipped` and passes.
    /// Set FSGROUP_REQUIRE_ROOT=1 to make a skip a failure; CI does this.
    #[cfg(unix)]
    #[test]
    fn fsgroup_root_opens_for_every_role() {
        use std::os::unix::fs::{chown, MetadataExt, PermissionsExt};
        use std::os::unix::process::CommandExt;
        use std::process::Command;

        let is_root = std::fs::metadata("/proc/self").map(|m| m.uid()).ok() == Some(0);
        if !is_root {
            if std::env::var_os("FSGROUP_REQUIRE_ROOT").is_some() {
                panic!("FSGROUP_REQUIRE_ROOT is set, but this process is not root: the free test must not skip");
            }
            eprintln!("skipped: needs root to build a root that the service user does not own");
            return;
        }

        let base = tempfile::tempdir().unwrap();
        std::fs::set_permissions(base.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let bin = base.path().join("test-bin");
        std::fs::copy(std::env::current_exe().unwrap(), &bin).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        for role in ALL_ROLES {
            let root = base.path().join(role.as_str());
            std::fs::create_dir(&root).unwrap();
            chown(&root, Some(0), Some(SERVICE_UID)).unwrap();
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o2775)).unwrap();

            let output = Command::new(&bin)
                .args([
                    "--exact",
                    "node::infrastructure::data_layout::tests::fsgroup_child_opens_root",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("FSGROUP_TEST_ROOT", &root)
                .env("FSGROUP_TEST_ROLE", role.as_str())
                .uid(SERVICE_UID)
                .gid(SERVICE_UID)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success(),
                "role {} could not open a root it does not own: {stderr}",
                role.as_str()
            );
            assert!(
                stdout.contains("1 passed"),
                "role {}: the child ran no test: {stdout}",
                role.as_str()
            );
        }
    }

    /// The usual case (this process owns the root, mode 0700) must not change.
    #[cfg(unix)]
    #[test]
    fn fsgroup_closed_root_still_opens() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

        DataLayout::open(temp.path(), StorageRole::All).unwrap();

        let mode = std::fs::metadata(temp.path()).unwrap().mode() & 0o7777;
        assert_eq!(mode, 0o700);
    }
}

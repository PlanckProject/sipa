use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sipa_plugin_sdk::KERNEL_API_VERSION;

use crate::error::KernelError;
use crate::process_adapter::ProcessPluginAdapter;
use crate::registry::PluginRegistry;

/// On-disk metadata stored in `<plugins_dir>/<plugin_id>/<version>/plugin.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledPluginMeta {
    pub id: String,
    pub version: String,
    pub binary: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    pub kernel_api_version: u32,
}

/// Discovers, verifies (SHA-256), and spawns externally installed plugins from disk.
#[derive(Debug, Clone)]
pub struct PluginManager {
    plugins_dir: PathBuf,
}

impl PluginManager {
    pub fn new(plugins_dir: impl Into<PathBuf>) -> Self {
        Self {
            plugins_dir: plugins_dir.into(),
        }
    }

    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    /// Computes the lowercase hex SHA-256 digest of a file on disk.
    pub fn compute_sha256(path: &Path) -> Result<String, KernelError> {
        let bytes = std::fs::read(path)?;
        let digest = Sha256::digest(&bytes);
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            hex.push_str(&format!("{byte:02x}"));
        }
        Ok(hex)
    }

    /// Verifies that a file matches the expected SHA-256 hex digest.
    pub fn verify_sha256(path: &Path, expected_hex: &str) -> Result<(), KernelError> {
        let actual = Self::compute_sha256(path)?;
        if !actual.eq_ignore_ascii_case(expected_hex.trim()) {
            return Err(KernelError::ChecksumMismatch {
                path: path.display().to_string(),
                expected: expected_hex.to_string(),
                actual,
            });
        }
        Ok(())
    }

    /// Scans `plugins_dir` for `<plugin_id>/<version>/plugin.toml` manifests.
    pub fn discover_installed(&self) -> Result<Vec<(PathBuf, InstalledPluginMeta)>, KernelError> {
        if !self.plugins_dir.exists() {
            return Ok(Vec::new());
        }

        let mut found = Vec::new();
        for plugin_entry in std::fs::read_dir(&self.plugins_dir)? {
            let plugin_dir = plugin_entry?.path();
            if !plugin_dir.is_dir() {
                continue;
            }
            for version_entry in std::fs::read_dir(&plugin_dir)? {
                let version_dir = version_entry?.path();
                if !version_dir.is_dir() {
                    continue;
                }
                let manifest_path = version_dir.join("plugin.toml");
                if !manifest_path.is_file() {
                    continue;
                }
                let raw = std::fs::read_to_string(&manifest_path)?;
                let meta: InstalledPluginMeta = toml::from_str(&raw).map_err(|err| {
                    KernelError::ManifestError(format!("{}: {err}", manifest_path.display()))
                })?;
                found.push((version_dir, meta));
            }
        }
        Ok(found)
    }

    /// Verifies and spawns all installed external plugins, registering them in `registry`.
    pub async fn load_all_into(&self, registry: &PluginRegistry) -> Result<usize, KernelError> {
        let discovered = self.discover_installed()?;
        let mut loaded = 0;

        for (dir, meta) in discovered {
            if meta.kernel_api_version != KERNEL_API_VERSION {
                return Err(KernelError::IncompatibleApiVersion {
                    plugin_id: meta.id,
                    found: meta.kernel_api_version,
                    expected: KERNEL_API_VERSION,
                });
            }

            let binary_path = dir.join(&meta.binary);
            if let Some(expected_sha) = &meta.sha256 {
                Self::verify_sha256(&binary_path, expected_sha)?;
            }

            let adapter = ProcessPluginAdapter::spawn(&binary_path, &meta.args).await?;
            registry.register_external(Arc::new(adapter))?;
            loaded += 1;
        }

        Ok(loaded)
    }
}

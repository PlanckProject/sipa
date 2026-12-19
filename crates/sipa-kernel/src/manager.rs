use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sipa_plugin_sdk::{ClientPlugin, KERNEL_API_VERSION};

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
    pub const MANAGED_PACKAGE: &'static str = ".sipa-managed";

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
        let mut file = std::fs::File::open(path)?;
        let mut hasher = Sha256::new();
        let mut buffer = [0; 64 * 1024];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        let digest = hasher.finalize();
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
            let plugin_entry = plugin_entry?;
            if plugin_entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let plugin_dir = plugin_entry.path();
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
                match std::fs::read_to_string(&manifest_path).and_then(|raw| {
                    toml::from_str(&raw)
                        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
                }) {
                    Ok(meta) => found.push((version_dir, meta)),
                    Err(err) => {
                        tracing::warn!(path = %manifest_path.display(), %err, "Could not read plugin manifest")
                    }
                }
            }
        }
        Ok(found)
    }

    pub async fn load_into(
        &self,
        registry: &PluginRegistry,
        dir: &Path,
        meta: &InstalledPluginMeta,
    ) -> Result<(), KernelError> {
        if meta.kernel_api_version != KERNEL_API_VERSION {
            return Err(KernelError::IncompatibleApiVersion {
                plugin_id: meta.id.clone(),
                found: meta.kernel_api_version,
                expected: KERNEL_API_VERSION,
            });
        }
        let binary_path = dir.join(&meta.binary);
        if let Some(expected_sha) = &meta.sha256 {
            Self::verify_sha256(&binary_path, expected_sha)?;
        }

        let adapter = tokio::time::timeout(
            Duration::from_secs(10),
            ProcessPluginAdapter::spawn(&binary_path, &meta.args),
        )
        .await
        .map_err(|_| {
            KernelError::ProcessSpawn(format!("{}: handshake timed out", binary_path.display()))
        })??;
        if dir.join(Self::MANAGED_PACKAGE).is_file() {
            let manifest = adapter.manifest();
            if manifest.id != meta.id || manifest.version != meta.version {
                return Err(KernelError::ManifestError(format!(
                    "{}: running plugin reported a different ID or version",
                    binary_path.display()
                )));
            }
        }
        registry.register_external(Arc::new(adapter))
    }

    /// Starts the newest working version of each plugin and retires replaced packages.
    pub async fn load_all_into(&self, registry: &PluginRegistry) -> Result<usize, KernelError> {
        let mut plugins = BTreeMap::<_, Vec<_>>::new();
        for (dir, meta) in self.discover_installed()? {
            plugins
                .entry(meta.id.clone())
                .or_default()
                .push((dir, meta));
        }

        let mut first_error = None;
        let mut loaded = 0;
        for (_, mut versions) in plugins {
            versions.sort_by_cached_key(|(dir, meta)| {
                std::cmp::Reverse((Version::parse(&meta.version).ok(), dir.clone()))
            });
            let mut plugin_error = None;
            for (index, (dir, meta)) in versions.iter().enumerate() {
                if let Err(err) = self.load_into(registry, dir, meta).await {
                    tracing::warn!(plugin_id = %meta.id, version = %meta.version, %err, "Could not load plugin version");
                    plugin_error.get_or_insert(err);
                    continue;
                }

                loaded += 1;
                plugin_error = None;
                if dir.join(Self::MANAGED_PACKAGE).is_file()
                    && std::fs::symlink_metadata(dir).is_ok_and(|entry| entry.is_dir())
                    && dir
                        .file_name()
                        .is_some_and(|name| name == meta.version.as_str())
                    && let Ok(version) = Version::parse(&meta.version)
                    && let Some(parent) = dir.parent()
                    && parent
                        .file_name()
                        .is_some_and(|name| name == meta.id.as_str())
                    && std::fs::symlink_metadata(parent).is_ok_and(|entry| entry.is_dir())
                {
                    retire_replaced_versions(parent, &version, &versions[index + 1..]);
                }
                break;
            }
            first_error = first_error.or(plugin_error);
        }
        first_error.map_or(Ok(loaded), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn retirement_preserves_custom_and_modified_packages() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("sipa.http");
        let binary = format!("sipa-plugin-http{}", std::env::consts::EXE_SUFFIX);
        let mut older = Vec::new();
        for version in ["0.1.0", "0.2.0", "0.3.0"] {
            let dir = parent.join(version);
            fs::create_dir_all(&dir).unwrap();
            let executable = dir.join(&binary);
            fs::write(&executable, "release binary").unwrap();
            let meta = InstalledPluginMeta {
                id: "sipa.http".into(),
                version: version.into(),
                binary: binary.clone(),
                args: Vec::new(),
                sha256: Some(PluginManager::compute_sha256(&executable).unwrap()),
                kernel_api_version: KERNEL_API_VERSION,
            };
            fs::write(dir.join("plugin.toml"), toml::to_string(&meta).unwrap()).unwrap();
            fs::write(dir.join("LICENSE"), "license").unwrap();
            older.push((dir, meta));
        }
        fs::write(older[1].0.join("settings.json"), "{}").unwrap();
        fs::write(older[2].0.join(&binary), "custom binary").unwrap();

        retire_replaced_versions(&parent, &Version::new(1, 0, 0), &older);

        assert!(!older[0].0.exists());
        assert!(older[1].0.join("settings.json").is_file());
        assert!(older[2].0.join("plugin.toml").is_file());
    }
}

fn retire_replaced_versions(
    parent: &Path,
    latest: &Version,
    older: &[(PathBuf, InstalledPluginMeta)],
) {
    for (dir, meta) in older {
        if dir.parent() != Some(parent)
            || !dir
                .file_name()
                .is_some_and(|name| name == meta.version.as_str())
            || !Version::parse(&meta.version)
                .is_ok_and(|version| version.cmp_precedence(latest).is_lt())
            || !std::fs::symlink_metadata(dir).is_ok_and(|entry| entry.is_dir())
        {
            continue;
        }

        let Some(protocol) = meta.id.strip_prefix("sipa.") else {
            continue;
        };
        let binary = format!("sipa-plugin-{protocol}{}", std::env::consts::EXE_SUFFIX);
        let files = [
            binary.as_str(),
            "plugin.toml",
            "LICENSE",
            PluginManager::MANAGED_PACKAGE,
        ];
        let release_layout = meta.binary == binary
            && meta.args.is_empty()
            && dir.join("LICENSE").is_file()
            && std::fs::read_dir(dir).is_ok_and(|mut entries| {
                entries.all(|entry| {
                    entry.is_ok_and(|entry| {
                        files.iter().any(|name| entry.file_name() == *name)
                            && entry.file_type().is_ok_and(|kind| kind.is_file())
                    })
                })
            });
        if !release_layout
            || !meta.sha256.as_deref().is_some_and(|checksum| {
                PluginManager::verify_sha256(&dir.join(&binary), checksum).is_ok()
            })
        {
            continue;
        }

        let remove =
            files
                .into_iter()
                .try_for_each(|name| match std::fs::remove_file(dir.join(name)) {
                    Err(err)
                        if name == PluginManager::MANAGED_PACKAGE
                            && err.kind() == io::ErrorKind::NotFound =>
                    {
                        Ok(())
                    }
                    result => result,
                });
        if let Err(err) = remove.and_then(|()| std::fs::remove_dir(dir)) {
            tracing::warn!(path = %dir.display(), %err, "Could not remove the replaced plugin");
        }
    }
}

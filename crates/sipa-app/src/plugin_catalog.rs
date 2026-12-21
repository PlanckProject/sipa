use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use flate2::read::GzDecoder;
use semver::Version;
use serde::Deserialize;
use sipa_kernel::{InstalledPluginMeta, PluginManager};
use sipa_plugin_sdk::KERNEL_API_VERSION;

use crate::github::{self, API, ARCHIVE_LIMIT, Asset, Result, TARGET};

pub const BROWSE_URL: &str =
    "https://github.com/search?q=org%3APlanckProject+sipa-plugin-&type=repositories";
const MANIFEST_LIMIT: u64 = 64 * 1024;
const REPO_PREFIX: &str = "sipa-plugin-";

#[derive(Deserialize)]
struct SearchPage {
    items: Vec<Repository>,
}

pub struct Catalog {
    pub plugins: Vec<CatalogPlugin>,
    pub release_check_failed: bool,
}

#[derive(Deserialize)]
struct Repository {
    name: String,
    full_name: String,
    description: Option<String>,
}

#[derive(Clone)]
pub struct CatalogPlugin {
    pub id: String,
    pub name: String,
    pub description: String,
    pub latest: Option<Version>,
    pub status: &'static str,
    repository: String,
    tag: String,
    asset: Option<Asset>,
}

impl CatalogPlugin {
    pub fn can_install(&self) -> bool {
        self.asset.is_some()
    }

    pub fn has_update_for(&self, installed: &str) -> bool {
        self.latest
            .as_ref()
            .zip(Version::parse(installed).ok())
            .is_some_and(|(latest, installed)| latest.cmp_precedence(&installed).is_gt())
    }
}

pub fn discover() -> Result<Catalog> {
    let agent = github::client(Duration::from_secs(12));
    let mut plugins = Vec::new();
    let mut release_check_failed = false;
    for page in 1..=10 {
        let result: SearchPage = github::json(
            &agent,
            &format!(
                "{API}/search/repositories?q=org%3APlanckProject+sipa-plugin-&per_page=100&page={page}"
            ),
        )?;
        let last_page = result.items.len() < 100;
        for repo in result.items {
            let Some(protocol) = repo.name.strip_prefix(REPO_PREFIX) else {
                continue;
            };
            if protocol.is_empty()
                || !protocol
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                || !repo
                    .full_name
                    .eq_ignore_ascii_case(&format!("PlanckProject/{}", repo.name))
            {
                continue;
            }
            let mut plugin = CatalogPlugin {
                id: format!("sipa.{protocol}"),
                name: protocol.to_ascii_uppercase(),
                description: repo.description.unwrap_or_default(),
                latest: None,
                status: "No published release",
                repository: repo.name,
                tag: String::new(),
                asset: None,
            };
            match github::latest_release(&agent, &plugin.repository) {
                Ok(Some(release)) => {
                    let version = release
                        .tag_name
                        .strip_prefix('v')
                        .unwrap_or(&release.tag_name);
                    if let Ok(version) = Version::parse(version) {
                        let name =
                            format!("{}-{}-{TARGET}.tar.gz", plugin.repository, release.tag_name);
                        plugin.asset = release.assets.into_iter().find(|asset| asset.name == name);
                        plugin.status = if plugin.asset.is_some() {
                            ""
                        } else {
                            "No release for this platform"
                        };
                        plugin.latest = Some(version);
                        plugin.tag = release.tag_name;
                    } else {
                        plugin.status = "Unrecognized release version";
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(plugin_id = %plugin.id, %err, "Could not check GitHub release");
                    plugin.status = "Release check failed";
                    release_check_failed = true;
                }
            }
            plugins.push(plugin);
        }
        if last_page {
            break;
        }
    }
    plugins.sort_by(|a, b| a.id.cmp(&b.id));
    plugins.dedup_by(|a, b| a.id == b.id);
    Ok(Catalog {
        plugins,
        release_check_failed,
    })
}

pub fn install(
    manager: &PluginManager,
    plugin: &CatalogPlugin,
) -> Result<(PathBuf, InstalledPluginMeta)> {
    let version = plugin
        .latest
        .as_ref()
        .ok_or("No release version")?
        .to_string();
    let asset = plugin
        .asset
        .as_ref()
        .ok_or("No release for this platform")?;
    if manager.discover_installed()?.into_iter().any(|(_, meta)| {
        meta.id == plugin.id
            && Version::parse(&meta.version).is_ok()
            && !plugin.has_update_for(&meta.version)
    }) {
        return Err("This release or a newer version is already installed".into());
    }
    fs::create_dir_all(manager.plugins_dir())?;
    let stage = tempfile::Builder::new()
        .prefix(".download-")
        .tempdir_in(manager.plugins_dir())?;
    let archive_path = stage.path().join("release.tar.gz");
    github::download(&plugin.repository, &plugin.tag, asset, &archive_path)?;

    let package = stage.path().join("package");
    fs::create_dir(&package)?;
    let binary = format!("{}{}", plugin.repository, std::env::consts::EXE_SUFFIX);
    unpack(
        File::open(archive_path)?,
        &package,
        &plugin.id,
        &version,
        &binary,
    )?;
    if !package.join("LICENSE").is_file() {
        return Err("Plugin release package is missing its license".into());
    }
    let meta: InstalledPluginMeta =
        toml::from_str(&fs::read_to_string(package.join("plugin.toml"))?)?;
    if meta.id != plugin.id
        || meta.version != version
        || meta.binary != binary
        || !meta.args.is_empty()
    {
        return Err("Plugin manifest does not match the release package".into());
    }
    if meta.kernel_api_version != KERNEL_API_VERSION {
        return Err(format!(
            "Plugin requires kernel API {}, this Sipa uses API {}",
            meta.kernel_api_version, KERNEL_API_VERSION
        )
        .into());
    }
    let binary_path = package.join(&binary);
    PluginManager::verify_sha256(
        &binary_path,
        meta.sha256
            .as_deref()
            .ok_or("Plugin manifest is missing its binary checksum")?,
    )?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(binary_path, fs::Permissions::from_mode(0o755))?;
    }
    File::create(package.join(PluginManager::MANAGED_PACKAGE))?;
    let plugin_dir = manager.plugins_dir().join(&plugin.id);
    fs::create_dir_all(&plugin_dir)?;
    if !fs::symlink_metadata(&plugin_dir)?.is_dir() {
        return Err("Plugin path is not a regular directory".into());
    }
    let destination = plugin_dir.join(&version);
    fs::rename(package, &destination)?;
    Ok((destination, meta))
}

pub fn install_bundled_plugins(bundled_dir: &Path, manager: &PluginManager) -> Result<usize> {
    if !bundled_dir.is_dir() {
        return Ok(0);
    }
    if let (Ok(src), Ok(dst)) = (
        bundled_dir.canonicalize(),
        manager.plugins_dir().canonicalize(),
    ) && src == dst
    {
        return Ok(0);
    }

    let mut newest_bundled: BTreeMap<String, (Version, PathBuf, InstalledPluginMeta)> =
        BTreeMap::new();
    for (dir, meta) in PluginManager::new(bundled_dir).discover_installed()? {
        let Ok(version) = Version::parse(&meta.version) else {
            continue;
        };
        if meta.version != version.to_string() {
            continue;
        }
        let replace = newest_bundled
            .get(&meta.id)
            .is_none_or(|(cur, _, _)| version.cmp_precedence(cur).is_gt());
        if replace {
            newest_bundled.insert(meta.id.clone(), (version, dir, meta));
        }
    }
    if newest_bundled.is_empty() {
        return Ok(0);
    }

    let mut installed_versions: BTreeMap<String, Version> = BTreeMap::new();
    for (_, meta) in manager.discover_installed()? {
        let Ok(version) = Version::parse(&meta.version) else {
            continue;
        };
        if meta.version != version.to_string() {
            continue;
        }
        let replace = installed_versions
            .get(&meta.id)
            .is_none_or(|cur| version.cmp_precedence(cur).is_gt());
        if replace {
            installed_versions.insert(meta.id, version);
        }
    }

    let mut installed_count = 0;
    for (id, (version, src_dir, meta)) in newest_bundled {
        if installed_versions
            .get(&id)
            .is_some_and(|cur| !version.cmp_precedence(cur).is_gt())
        {
            continue;
        }
        let Some(protocol) = id.strip_prefix("sipa.") else {
            continue;
        };
        if protocol.is_empty()
            || !protocol
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            continue;
        }
        let binary = format!("{REPO_PREFIX}{protocol}{}", std::env::consts::EXE_SUFFIX);
        if meta.binary != binary
            || !meta.args.is_empty()
            || meta.kernel_api_version != KERNEL_API_VERSION
        {
            tracing::warn!(plugin_id = %id, version = %meta.version, "Skipping incompatible bundled plugin");
            continue;
        }
        let Some(checksum) = meta.sha256.as_deref() else {
            tracing::warn!(plugin_id = %id, "Skipping bundled plugin without checksum");
            continue;
        };
        if !src_dir.join("LICENSE").is_file() || !src_dir.join(&binary).is_file() {
            tracing::warn!(plugin_id = %id, "Skipping incomplete bundled plugin");
            continue;
        }

        let plugin_dir = manager.plugins_dir().join(&id);
        let destination = plugin_dir.join(&meta.version);
        if destination.exists() {
            continue;
        }

        fs::create_dir_all(manager.plugins_dir())?;
        let stage = tempfile::Builder::new()
            .prefix(".bundled-")
            .tempdir_in(manager.plugins_dir())?;
        let package = stage.path().join("package");
        fs::create_dir(&package)?;
        for name in ["plugin.toml", binary.as_str(), "LICENSE"] {
            fs::copy(src_dir.join(name), package.join(name))?;
        }
        let binary_path = package.join(&binary);
        if let Err(err) = PluginManager::verify_sha256(&binary_path, checksum) {
            tracing::warn!(plugin_id = %id, %err, "Skipping bundled plugin with checksum mismatch");
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&binary_path, fs::Permissions::from_mode(0o755))?;
        }
        File::create(package.join(PluginManager::MANAGED_PACKAGE))?;
        fs::create_dir_all(&plugin_dir)?;
        if !fs::symlink_metadata(&plugin_dir)?.is_dir() {
            continue;
        }
        fs::rename(package, &destination)?;
        tracing::info!(plugin_id = %id, version = %meta.version, "Installed bundled plugin");
        installed_count += 1;
    }
    Ok(installed_count)
}

fn unpack(file: impl Read, output: &Path, id: &str, version: &str, binary: &str) -> Result<()> {
    let mut archive = tar::Archive::new(GzDecoder::new(file).take(ARCHIVE_LIMIT + 1024 * 1024));
    let root = PathBuf::from(id);
    let package = root.join(version);
    let names = ["plugin.toml", binary, "LICENSE"];
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if entry.header().entry_type().is_dir() && (path == root || path == package) {
            continue;
        }
        let name = names.iter().find(|name| path == package.join(name));
        let Some(&name) = name.filter(|_| entry.header().entry_type().is_file()) else {
            return Err("Unexpected entry in the plugin archive".into());
        };
        let limit = if name == binary {
            ARCHIVE_LIMIT
        } else {
            MANIFEST_LIMIT
        };
        if entry.size() > limit {
            return Err("Plugin archive entry exceeds the size limit".into());
        }
        let mut target = File::options()
            .write(true)
            .create_new(true)
            .open(output.join(name))?;
        io::copy(&mut entry, &mut target)?;
        target.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};

    fn package_entry(path: &str, kind: tar::EntryType) -> Vec<u8> {
        let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_mode(0o755);
        header.set_size(0);
        if kind.is_symlink() {
            header.set_link_name("../old-binary").unwrap();
        }
        archive.append_data(&mut header, path, io::empty()).unwrap();
        archive.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn extracts_only_regular_files_in_the_expected_version() {
        let output = tempfile::tempdir().unwrap();
        let binary = format!("sipa-plugin-http{}", std::env::consts::EXE_SUFFIX);
        let expected = format!("sipa.http/1.0.0/{binary}");
        for (path, kind) in [
            (expected.clone(), tar::EntryType::Symlink),
            (format!("sipa.http/0.9.0/{binary}"), tar::EntryType::Regular),
        ] {
            let archive = package_entry(&path, kind);
            assert!(unpack(&archive[..], output.path(), "sipa.http", "1.0.0", &binary).is_err());
        }
        let archive = package_entry(&expected, tar::EntryType::Regular);
        unpack(&archive[..], output.path(), "sipa.http", "1.0.0", &binary).unwrap();
        assert!(output.path().join(binary).is_file());
    }

    #[test]
    fn installs_bundled_plugins_when_missing_or_newer() {
        let bundled_root = tempfile::tempdir().unwrap();
        let target_root = tempfile::tempdir().unwrap();
        let binary = format!("sipa-plugin-http{}", std::env::consts::EXE_SUFFIX);
        let src = bundled_root.path().join("sipa.http").join("0.1.0");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join(&binary), "http plugin binary").unwrap();
        fs::write(src.join("LICENSE"), "Apache-2.0").unwrap();
        let sha = PluginManager::compute_sha256(&src.join(&binary)).unwrap();
        let meta = InstalledPluginMeta {
            id: "sipa.http".into(),
            version: "0.1.0".into(),
            binary: binary.clone(),
            args: Vec::new(),
            sha256: Some(sha),
            kernel_api_version: KERNEL_API_VERSION,
        };
        fs::write(src.join("plugin.toml"), toml::to_string(&meta).unwrap()).unwrap();

        let manager = PluginManager::new(target_root.path());
        assert_eq!(install_bundled_plugins(bundled_root.path(), &manager).unwrap(), 1);
        let installed_dir = target_root.path().join("sipa.http").join("0.1.0");
        assert!(installed_dir.join(&binary).is_file());
        assert!(installed_dir.join(PluginManager::MANAGED_PACKAGE).is_file());
        assert_eq!(install_bundled_plugins(bundled_root.path(), &manager).unwrap(), 0);
    }
}

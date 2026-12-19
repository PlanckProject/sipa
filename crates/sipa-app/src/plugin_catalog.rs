use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use flate2::read::GzDecoder;
use semver::Version;
use serde::Deserialize;
use sipa_kernel::{InstalledPluginMeta, PluginManager};
use sipa_plugin_sdk::KERNEL_API_VERSION;

pub const TARGET: &str = env!("SIPA_TARGET");
pub const BROWSE_URL: &str =
    "https://github.com/search?q=org%3APlanckProject+sipa-plugin-&type=repositories";
const API: &str = "https://api.github.com";
const ARCHIVE_LIMIT: u64 = 128 * 1024 * 1024;
const MANIFEST_LIMIT: u64 = 64 * 1024;
const REPO_PREFIX: &str = "sipa-plugin-";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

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

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Clone, Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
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

fn github(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("Sipa/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .unversioned_rustls_crypto_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .build(),
        )
        .timeout_global(Some(timeout))
        .build()
        .new_agent()
}

fn github_json<T: serde::de::DeserializeOwned>(agent: &ureq::Agent, url: &str) -> Result<T> {
    let response = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()?;
    Ok(serde_json::from_reader(
        response.into_body().into_reader().take(8 * 1024 * 1024),
    )?)
}

pub fn discover() -> Result<Catalog> {
    let agent = github(Duration::from_secs(12));
    let mut plugins = Vec::new();
    let mut release_check_failed = false;
    for page in 1..=10 {
        let result: SearchPage = github_json(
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
            let release = github_json::<Release>(
                &agent,
                &format!(
                    "{API}/repos/PlanckProject/{}/releases/latest",
                    plugin.repository
                ),
            );
            match release {
                Ok(release) => {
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
                Err(err)
                    if matches!(
                        err.downcast_ref::<ureq::Error>(),
                        Some(ureq::Error::StatusCode(404))
                    ) => {}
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
    if asset.size == 0 || asset.size > ARCHIVE_LIMIT {
        return Err("Plugin archive exceeds the download limit or is empty".into());
    }

    fs::create_dir_all(manager.plugins_dir())?;
    let stage = tempfile::Builder::new()
        .prefix(".download-")
        .tempdir_in(manager.plugins_dir())?;
    let archive_path = stage.path().join("release.tar.gz");
    let mut archive_file = File::create(&archive_path)?;
    let url = format!(
        "https://github.com/PlanckProject/{}/releases/download/{}/{}",
        plugin.repository, plugin.tag, asset.name
    );
    let response = github(Duration::from_secs(180)).get(&url).call()?;
    let downloaded = io::copy(
        &mut response.into_body().into_reader().take(asset.size + 1),
        &mut archive_file,
    )?;
    drop(archive_file);
    if downloaded != asset.size {
        return Err("Downloaded archive does not match the published size".into());
    }
    if let Some(digest) = &asset.digest {
        PluginManager::verify_sha256(
            &archive_path,
            digest
                .strip_prefix("sha256:")
                .ok_or("Unrecognized release checksum")?,
        )?;
    }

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
}

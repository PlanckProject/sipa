use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use sipa_kernel::PluginManager;

pub const TARGET: &str = env!("SIPA_TARGET");
pub const API: &str = "https://api.github.com";
pub const ARCHIVE_LIMIT: u64 = 128 * 1024 * 1024;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Deserialize)]
pub struct Asset {
    pub name: String,
    size: u64,
    pub digest: Option<String>,
}

pub fn client(timeout: Duration) -> ureq::Agent {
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

pub fn json<T: serde::de::DeserializeOwned>(agent: &ureq::Agent, url: &str) -> Result<T> {
    let response = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()?;
    Ok(serde_json::from_reader(
        response.into_body().into_reader().take(8 * 1024 * 1024),
    )?)
}

pub fn latest_release(agent: &ureq::Agent, repository: &str) -> Result<Option<Release>> {
    match json(
        agent,
        &format!("{API}/repos/PlanckProject/{repository}/releases/latest"),
    ) {
        Ok(release) => Ok(Some(release)),
        Err(err)
            if matches!(
                err.downcast_ref::<ureq::Error>(),
                Some(ureq::Error::StatusCode(404))
            ) =>
        {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

pub fn download(repository: &str, tag: &str, asset: &Asset, path: &Path) -> Result<()> {
    if asset.size == 0 || asset.size > ARCHIVE_LIMIT {
        return Err("Release archive exceeds the download limit or is empty".into());
    }
    let digest = asset
        .digest
        .as_deref()
        .map(|digest| {
            digest
                .strip_prefix("sha256:")
                .ok_or("Unrecognized release checksum")
        })
        .transpose()?;

    let url = format!(
        "https://github.com/PlanckProject/{repository}/releases/download/{tag}/{}",
        asset.name
    );
    let response = client(Duration::from_secs(180)).get(&url).call()?;
    let mut file = File::create_new(path)?;
    let downloaded = io::copy(
        &mut response.into_body().into_reader().take(asset.size + 1),
        &mut file,
    )?;
    drop(file);
    if downloaded != asset.size {
        return Err("Downloaded archive does not match the published size".into());
    }
    if let Some(digest) = digest {
        PluginManager::verify_sha256(path, digest)?;
    }
    Ok(())
}

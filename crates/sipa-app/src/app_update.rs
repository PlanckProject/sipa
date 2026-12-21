use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use flate2::read::GzDecoder;
use semver::Version;
use sipa_kernel::PluginManager;
use slint::ComponentHandle;
use tokio::runtime::Handle;

use crate::AppWindow;
use crate::github::{self, ARCHIVE_LIMIT, Asset, Release, Result, TARGET};

const REPOSITORY: &str = "sipa";

struct Update {
    tag: String,
    asset: Asset,
    running_executable: PathBuf,
    running_checksum: String,
}

fn newer_asset(release: Release, current: &Version, target: &str) -> Option<(String, Asset)> {
    let tag = release.tag_name;
    let latest = Version::parse(tag.strip_prefix('v')?).ok()?;
    if !latest.pre.is_empty() || !latest.cmp_precedence(current).is_gt() {
        return None;
    }
    let name = format!("sipa-app-{tag}-{target}.tar.gz");
    let asset = release
        .assets
        .into_iter()
        .find(|asset| asset.name == name && asset.digest.is_some())?;
    Some((tag, asset))
}

fn check() -> Result<Option<Update>> {
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let client = github::client(Duration::from_secs(12));
    let Some((tag, asset)) = github::latest_release(&client, REPOSITORY)?
        .and_then(|release| newer_asset(release, &current, TARGET))
    else {
        return Ok(None);
    };
    let executable = std::env::current_exe()?.canonicalize()?;
    let running_checksum = PluginManager::compute_sha256(&executable)?;
    Ok(Some(Update {
        tag,
        asset,
        running_executable: executable,
        running_checksum,
    }))
}

fn unpack_executable(package: impl Read, target: &Path, binary_name: &str) -> Result<()> {
    let mut archive = tar::Archive::new(GzDecoder::new(package).take(ARCHIVE_LIMIT * 2));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let original = entry.path()?;
        let path = original.strip_prefix(".").unwrap_or(&original);
        let kind = entry.header().entry_type();
        let safe_bundled = path.starts_with("plugins")
            && path.components().all(|c| matches!(c, Component::Normal(_)))
            && (kind.is_dir() || (kind.is_file() && entry.size() <= ARCHIVE_LIMIT));
        if (path.as_os_str().is_empty() && kind.is_dir())
            || (path == Path::new("LICENSE") && kind.is_file())
            || safe_bundled
        {
            continue;
        }
        if path != Path::new(binary_name)
            || !kind.is_file()
            || entry.size() == 0
            || entry.size() > ARCHIVE_LIMIT
        {
            return Err("Unexpected entry in the Sipa release archive".into());
        }
        let size = entry.size();
        if io::copy(&mut entry, &mut File::create_new(target)?)? != size {
            return Err("Sipa executable was truncated".into());
        }
    }
    if !target.is_file() {
        return Err("Sipa release archive is missing the executable".into());
    }
    Ok(())
}

fn install(update: &Update) -> Result<()> {
    let directory = update
        .running_executable
        .parent()
        .ok_or("Could not locate Sipa")?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(".sipa-update.lock"))?;
    lock.try_lock().map_err(io::Error::from)?;
    if PluginManager::compute_sha256(&update.running_executable)? != update.running_checksum {
        return Err("Sipa has changed on disk. Restart Sipa to check again.".into());
    }

    let stage = tempfile::tempdir()?;
    let archive = stage.path().join("sipa.tar.gz");
    github::download(REPOSITORY, &update.tag, &update.asset, &archive)?;
    let binary_name = format!("sipa-app{}", std::env::consts::EXE_SUFFIX);
    let binary = stage.path().join(&binary_name);
    unpack_executable(File::open(&archive)?, &binary, &binary_name)?;
    PluginManager::verify_sha256(&update.running_executable, &update.running_checksum)?;
    replace_executable(&update.running_executable, &binary)
}

#[cfg(not(windows))]
fn replace_executable(_running: &Path, binary: &Path) -> Result<()> {
    Ok(self_replace::self_replace(binary)?)
}

#[cfg(windows)]
fn replace_executable(running: &Path, binary: &Path) -> Result<()> {
    let directory = running.parent().ok_or("Could not locate Sipa")?;
    let mut backup = tempfile::Builder::new()
        .prefix(".sipa-recovery-")
        .suffix(".exe")
        .tempfile_in(directory)?;
    io::copy(&mut File::open(running)?, backup.as_file_mut())?;
    backup.as_file().sync_all()?;
    let (_, backup_path) = backup.keep()?;
    let replacement = self_replace::self_replace(binary);
    if let Err(err) = &replacement
        && !running.exists()
    {
        if let Err(restore_err) = std::fs::rename(&backup_path, running) {
            return Err(format!(
                "Could not restore Sipa ({err}, {restore_err}). The previous executable is at {}",
                backup_path.display()
            )
            .into());
        }
    } else if let Err(err) = std::fs::remove_file(&backup_path) {
        tracing::warn!(%err, path = %backup_path.display(), "Could not remove Sipa update backup");
    }
    Ok(replacement?)
}

pub fn bind(ui: &AppWindow, runtime: &Handle) {
    let weak = ui.as_weak();
    let runtime_for_install = runtime.clone();
    runtime.spawn_blocking(move || {
        let update = match check() {
            Ok(Some(update)) => update,
            Ok(None) => return,
            Err(err) => {
                tracing::debug!(%err, "Could not check for Sipa updates");
                return;
            }
        };
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_app_update_label(format!("Update {}", update.tag).into());
            ui.set_app_update_enabled(true);
            let update = std::sync::Arc::new(update);
            let weak = ui.as_weak();
            ui.on_install_app_update(move || {
                let Some(ui) = weak.upgrade() else { return };
                if !ui.get_app_update_enabled() {
                    return;
                }
                ui.set_app_update_enabled(false);
                ui.set_app_update_label("Updating…".into());
                let weak = weak.clone();
                let update = update.clone();
                runtime_for_install.spawn_blocking(move || {
                    let result = install(&update).map_err(|err| err.to_string());
                    let _ = weak.upgrade_in_event_loop(move |ui| match result {
                        Ok(()) => {
                            ui.set_app_update_label("Restart to update".into());
                            ui.set_status_bar_left(
                                format!("Sipa {} installed.", update.tag).into(),
                            );
                        }
                        Err(err) => {
                            tracing::warn!(%err, "Could not install Sipa update");
                            ui.set_status_bar_left(format!("Sipa update failed: {err}").into());
                            ui.set_app_update_label("Retry update".into());
                            ui.set_app_update_enabled(true);
                        }
                    });
                });
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use serde_json::json;

    #[test]
    fn selects_only_a_newer_stable_release_for_the_current_platform() {
        let target = "x86_64-pc-windows-msvc";
        let release = |tag: &str| {
            serde_json::from_value(json!({
                "tag_name": tag,
                "assets": [{
                    "name": format!("sipa-app-{tag}-{target}.tar.gz"),
                    "size": 100,
                    "digest": "sha256:0123456789abcdef",
                }],
            }))
            .unwrap()
        };
        let current = Version::new(1, 2, 3);
        assert!(newer_asset(release("v1.2.4"), &current, target).is_some());
        assert!(newer_asset(release("v1.2.3"), &current, target).is_none());
        assert!(newer_asset(release("v1.1.9"), &current, target).is_none());
        assert!(newer_asset(release("v1.2.4-rc.1"), &current, target).is_none());
        assert!(newer_asset(release("v1.2.4"), &current, "aarch64-apple-darwin").is_none());
    }

    #[test]
    fn extracts_the_release_executable_at_the_archive_root() {
        let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = tar::Header::new_gnu();
        let bytes = b"binary";
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        archive
            .append_data(&mut header, "./sipa-app.exe", &bytes[..])
            .unwrap();
        let mut plugin_header = tar::Header::new_gnu();
        let plugin_toml = b"id = \"sipa.http\"";
        plugin_header.set_size(plugin_toml.len() as u64);
        plugin_header.set_mode(0o644);
        archive
            .append_data(
                &mut plugin_header,
                "./plugins/sipa.http/0.1.0/plugin.toml",
                &plugin_toml[..],
            )
            .unwrap();
        let package = archive.into_inner().unwrap().finish().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let binary = stage.path().join("sipa-app.exe");
        unpack_executable(&package[..], &binary, "sipa-app.exe").unwrap();
        assert_eq!(std::fs::read(binary).unwrap().as_slice(), &bytes[..]);
    }
}

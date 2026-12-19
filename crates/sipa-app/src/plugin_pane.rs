use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use semver::Version;
use sipa_kernel::{PluginManager, PluginRegistry};
use slint::{ComponentHandle, ModelRc, VecModel};
use tokio::runtime::Handle;

use crate::plugin_catalog::{self, CatalogPlugin};
use crate::{AppWindow, UiCatalogRow};

#[derive(Default)]
struct CatalogState {
    releases: Option<Vec<CatalogPlugin>>,
    release_check_failed: bool,
    checked_at: Option<Instant>,
    pending: BTreeSet<String>,
}

struct Pane {
    manager: PluginManager,
    registry: Arc<PluginRegistry>,
    runtime: Handle,
    catalog: Mutex<CatalogState>,
}

impl Pane {
    fn sync(&self, ui: &AppWindow) {
        let discovered = match self.manager.discover_installed() {
            Ok(discovered) => discovered,
            Err(err) => {
                ui.set_plugin_catalog_status(
                    format!("Could not read installed plugins: {err}").into(),
                );
                Vec::new()
            }
        };
        let mut installed = BTreeMap::new();
        for (_, meta) in discovered {
            let version = Version::parse(&meta.version).ok();
            let entry = installed
                .entry(meta.id)
                .or_insert_with(|| (version.clone(), meta.version.clone()));
            if version > entry.0 {
                *entry = (version, meta.version);
            }
        }
        let active: BTreeMap<_, _> = self
            .registry
            .list()
            .into_iter()
            .map(|plugin| (plugin.manifest.id.clone(), plugin.manifest))
            .collect();
        for (id, manifest) in &active {
            installed.entry(id.clone()).or_insert_with(|| {
                (
                    Version::parse(&manifest.version).ok(),
                    manifest.version.clone(),
                )
            });
        }

        let catalog = self.catalog.lock().unwrap();
        let releases = catalog.releases.as_deref().unwrap_or_default();
        let (installed_rows, available_rows) = (
            installed
                .iter()
                .map(|(id, (_, version))| {
                    let release = releases.iter().find(|plugin| plugin.id == *id);
                    let running = active.get(id);
                    let pending = catalog.pending.contains(id);
                    let details = match running {
                        Some(manifest) if pending => {
                            format!("Running v{} · Restart to load v{version}", manifest.version)
                        }
                        Some(manifest) if manifest.version != *version => {
                            format!("Running v{} · v{version} on disk", manifest.version)
                        }
                        Some(_) => format!("Installed v{version}"),
                        None => format!("Installed v{version} · Could not load"),
                    };
                    let mut action = "";
                    let mut detail = details;
                    if let Some(release) = release.filter(|release| release.has_update_for(version))
                    {
                        if let Some(latest) = &release.latest {
                            detail.push_str(&format!(" · v{latest} available"));
                        }
                        if release.can_install() {
                            action = "Update";
                        } else {
                            detail.push_str(" · No package for this platform");
                        }
                    } else if !pending
                        && let Some(release) = release.filter(|release| release.latest.is_none())
                    {
                        detail.push_str(&format!(" · {}", release.status));
                    }
                    UiCatalogRow {
                        id: id.clone().into(),
                        title: running
                            .map(|manifest| manifest.name.as_str())
                            .or_else(|| release.map(|release| release.name.as_str()))
                            .unwrap_or(id)
                            .into(),
                        detail: detail.into(),
                        action: action.into(),
                    }
                })
                .collect::<Vec<_>>(),
            releases
                .iter()
                .filter(|plugin| !installed.contains_key(&plugin.id))
                .map(|plugin| {
                    let mut detail = plugin
                        .latest
                        .as_ref()
                        .map(|version| format!("v{version}"))
                        .unwrap_or_default();
                    for part in [plugin.status, plugin.description.as_str()]
                        .into_iter()
                        .filter(|part| !part.is_empty())
                    {
                        if !detail.is_empty() {
                            detail.push_str(" · ");
                        }
                        detail.push_str(part);
                    }
                    UiCatalogRow {
                        id: plugin.id.clone().into(),
                        title: plugin.name.clone().into(),
                        detail: detail.into(),
                        action: if plugin.can_install() {
                            "Install".into()
                        } else {
                            "".into()
                        },
                    }
                })
                .collect::<Vec<_>>(),
        );
        ui.set_installed_plugin_rows(ModelRc::new(VecModel::from(installed_rows)));
        ui.set_available_plugin_rows(ModelRc::new(VecModel::from(available_rows)));
    }

    fn refresh(self: &Arc<Self>, ui: &AppWindow) {
        if ui.get_plugin_catalog_busy() {
            return;
        }
        ui.set_plugin_catalog_busy(true);
        ui.set_plugin_catalog_status("Checking GitHub for plugins and updates…".into());
        let weak = ui.as_weak();
        let pane = self.clone();
        self.runtime.spawn_blocking(move || {
            let result = plugin_catalog::discover().map_err(|err| err.to_string());
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_plugin_catalog_busy(false);
                match result {
                    Ok(result) => {
                        let mut catalog = pane.catalog.lock().unwrap();
                        catalog.releases = Some(result.plugins);
                        catalog.release_check_failed = result.release_check_failed;
                        catalog.checked_at = Some(Instant::now());
                        ui.set_plugin_manual_install_visible(result.release_check_failed);
                        ui.set_plugin_catalog_status(if result.release_check_failed {
                            "Could not check some GitHub releases.".into()
                        } else {
                            "".into()
                        });
                    }
                    Err(err) => {
                        tracing::warn!(%err, "Could not reach the plugin catalog");
                        let mut catalog = pane.catalog.lock().unwrap();
                        catalog.releases = None;
                        catalog.release_check_failed = true;
                        catalog.checked_at = None;
                        ui.set_plugin_manual_install_visible(true);
                        ui.set_plugin_catalog_status("Could not load the GitHub catalog.".into());
                    }
                }
                pane.sync(&ui);
            });
        });
    }

    fn install(self: &Arc<Self>, ui: &AppWindow, id: &str) {
        if ui.get_plugin_catalog_busy() {
            return;
        }
        let Some(plugin) = self
            .catalog
            .lock()
            .unwrap()
            .releases
            .as_ref()
            .and_then(|releases| {
                releases
                    .iter()
                    .find(|plugin| plugin.id == id && plugin.can_install())
                    .cloned()
            })
        else {
            return;
        };
        ui.set_plugin_catalog_busy(true);
        ui.set_plugin_catalog_status(format!("Downloading {}…", plugin.name).into());
        let weak = ui.as_weak();
        let pane = self.clone();
        self.runtime.spawn(async move {
            let manager = pane.manager.clone();
            let download = tokio::task::spawn_blocking(move || {
                plugin_catalog::install(&manager, &plugin).map_err(|err| err.to_string())
            }).await;
            let result = match download {
                Ok(Ok((dir, meta))) if pane.registry.get(&meta.id).is_none() => {
                    match pane.manager.load_into(&pane.registry, &dir, &meta).await {
                        Ok(()) => Ok((meta, false)),
                        Err(err) => {
                            if let Err(cleanup_err) = std::fs::remove_dir_all(&dir) {
                                tracing::warn!(path = %dir.display(), %cleanup_err, "Could not remove failed plugin install");
                            }
                            Err(err.to_string())
                        }
                    }
                }
                Ok(Ok((_, meta))) => Ok((meta, true)),
                Ok(Err(err)) => Err(err),
                Err(err) => Err(err.to_string()),
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_plugin_catalog_busy(false);
                if result.is_ok() {
                    ui.set_plugin_manual_install_visible(pane.catalog.lock().unwrap().release_check_failed);
                }
                match result {
                    Ok((meta, true)) => {
                        ui.set_plugin_catalog_status(format!("Downloaded {} v{}. Restart Sipa to finish updating.", meta.id, meta.version).into());
                        pane.catalog.lock().unwrap().pending.insert(meta.id);
                    }
                    Ok((meta, false)) => {
                        ui.invoke_plugin_registered();
                        ui.set_plugin_catalog_status(format!("Installed {} v{}.", meta.id, meta.version).into());
                    }
                    Err(err) => {
                        tracing::warn!(%err, "Could not install plugin");
                        ui.set_plugin_manual_install_visible(true);
                        ui.set_plugin_catalog_status(format!("Could not install plugin: {err}").into());
                    }
                }
                pane.sync(&ui);
            });
        });
    }
}

pub fn bind(
    ui: &AppWindow,
    manager: PluginManager,
    registry: Arc<PluginRegistry>,
    runtime: Handle,
) {
    ui.set_plugins_folder(manager.plugins_dir().display().to_string().into());
    ui.set_plugin_platform(plugin_catalog::TARGET.into());
    let pane = Arc::new(Pane {
        manager,
        registry,
        runtime,
        catalog: Mutex::default(),
    });

    let weak = ui.as_weak();
    let on_open = pane.clone();
    ui.on_show_plugin_catalog(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_plugin_catalog_open(true);
            on_open.sync(&ui);
            let stale = on_open
                .catalog
                .lock()
                .unwrap()
                .checked_at
                .is_none_or(|stamp| stamp.elapsed() >= Duration::from_secs(600));
            if stale {
                on_open.refresh(&ui);
            }
        }
    });

    let weak = ui.as_weak();
    let on_refresh = pane.clone();
    ui.on_refresh_plugin_catalog(move || {
        if let Some(ui) = weak.upgrade() {
            on_refresh.refresh(&ui);
        }
    });

    let weak = ui.as_weak();
    ui.on_install_catalog_plugin(move |id| {
        if let Some(ui) = weak.upgrade() {
            pane.install(&ui, id.as_str());
        }
    });

    let weak = ui.as_weak();
    let clipboard = RefCell::new(None);
    ui.on_copy_plugin_location(move |folder| {
        if let Some(ui) = weak.upgrade() {
            let text = if folder {
                ui.get_plugins_folder().to_string()
            } else {
                plugin_catalog::BROWSE_URL.into()
            };
            let mut clipboard = clipboard.borrow_mut();
            let result = match clipboard.as_mut() {
                Some(clipboard) => arboard::Clipboard::set_text(clipboard, text),
                None => arboard::Clipboard::new().and_then(|mut handle| {
                    handle.set_text(text)?;
                    *clipboard = Some(handle);
                    Ok(())
                }),
            };
            ui.set_plugin_catalog_status(match result {
                Ok(()) if folder => "Plugin folder copied".into(),
                Ok(()) => "GitHub address copied".into(),
                Err(err) => format!("Could not copy to the clipboard: {err}").into(),
            });
        }
    });
}

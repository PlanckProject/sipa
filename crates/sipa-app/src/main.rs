#![cfg_attr(all(not(debug_assertions), not(test)), windows_subsystem = "windows")]

mod app_update;
mod console;
mod external_editor;
mod github;
mod interactive_editor;
mod logging;
mod plugin_catalog;
mod plugin_pane;
mod preferences;
#[cfg(feature = "profiling")]
mod profile_report;
#[cfg(feature = "profiling")]
mod profiling;
mod response_view;
mod theme;
mod ui_bridge;
#[cfg(test)]
mod visual_tests;

use std::path::PathBuf;
use std::sync::Arc;

use sipa_kernel::{PluginManager, PluginRegistry, SessionManager, WorkspaceManager};

slint::include_modules!();

fn init_kernel() -> (Arc<PluginRegistry>, Arc<SessionManager>) {
    (Arc::new(PluginRegistry::new()), Arc::new(SessionManager::new()))
}

fn sipa_home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".sipa")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let log_controller = logging::LogController::init_global();
    let prefs = preferences::UserPreferences::load_from(&preferences::UserPreferences::default_path());
    let ws_dir = if prefs.workspaces_dir.trim().is_empty() {
        sipa_home().join("workspaces")
    } else {
        PathBuf::from(&prefs.workspaces_dir)
    };

    let runtime = Arc::new(tokio::runtime::Runtime::new()?);
    let (registry, sessions) = init_kernel();
    let plugins = PluginManager::new(sipa_home().join("plugins"));
    if let Some(bundled_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            let resolved = exe.canonicalize().unwrap_or(exe);
            resolved.parent().map(|dir| dir.join("plugins"))
        })
        && let Err(err) = plugin_catalog::install_bundled_plugins(&bundled_dir, &plugins)
    {
        tracing::warn!(%err, "Could not install bundled plugins");
    }
    let plugin_load_error = runtime.block_on(plugins.load_all_into(&registry)).err();
    let workspaces = Arc::new(
        WorkspaceManager::with_storage_dir(ws_dir)
            .unwrap_or_else(|_| WorkspaceManager::in_memory()),
    );

    let ui = AppWindow::new()?;
    ui.set_window_title(format!("Sipa v{}", env!("CARGO_PKG_VERSION")).into());
    #[cfg(feature = "profiling")]
    let capture = profiling::Capture::attach(
        &ui, &runtime, registry.clone(), sessions.clone(), prefs.profiling_enabled,
    );
    #[cfg(not(feature = "profiling"))]
    ui.set_profile_status("HTML reports require a build with --features profiling".into());
    ui_bridge::bind_ui(
        &ui,
        registry,
        sessions,
        workspaces,
        runtime.clone(),
        log_controller,
        plugins,
    );
    app_update::bind(&ui, runtime.handle());
    if let Some(err) = plugin_load_error {
        tracing::warn!(%err, "Could not load installed plugins");
        ui.set_status_bar_left(format!("Could not load installed plugins: {err}").into());
    }
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "Sipa desktop UI started");
    let result = ui.run();
    #[cfg(feature = "profiling")]
    capture.finish(&runtime);
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn core_starts_with_no_bundled_plugins() {
        let (registry, _) = super::init_kernel();
        assert!(registry.list().is_empty());
    }
}

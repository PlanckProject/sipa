use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use sipa_kernel::{
    PluginDescriptor, PluginManager, PluginRegistry, SavedRequest, SessionManager, Workspace,
    WorkspaceEnvironment, WorkspaceHistoryEntry, WorkspaceManager, detect_variable_status,
    interpolate_json_value, interpolate_request, interpolate_str,
};
use sipa_plugin_sdk::{
    OperationKind, Payload, PluginCategory, PluginRequest, StreamCommand, StreamEvent,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use tokio::runtime::Runtime;
use uuid::Uuid;

use crate::console::{EmbeddedConsole, ShellInfo, detect_available_shells};
use crate::logging::LogController;
use crate::preferences::UserPreferences;
use crate::response_view::ResponseDetails;
use crate::theme::{GlobalTheme, ThemePalette, parse_hex_color};
use crate::{
    AppWindow, UiEnvironmentItem, UiEnvironmentVariable, UiHistoryItem, UiPluginItem, UiRequestTab,
    UiWorkspaceEntry,
};

#[derive(Debug, Clone)]
struct RequestTab {
    id: Uuid,
    title: String,
    plugin_id: String,
    request: PluginRequest,
    editor_draft: Option<serde_json::Value>,
    dirty: bool,
    is_loading: bool,
    response_status: String,
    response_ok: bool,
    response_meta: String,
    response_body: String,
    response_details: ResponseDetails,
    stream_connected: bool,
    active_session: Option<Uuid>,
    stream_variables: Option<Arc<BTreeMap<String, String>>>,
    saved_ref: Option<(Uuid, Uuid, Uuid)>, // (workspace_id, collection_id, request_id)
}

impl RequestTab {
    fn from_plugin(desc: &PluginDescriptor, title: impl Into<String>) -> Self {
        let operation_id = desc.manifest.operations.first().map(|op| op.id.clone()).unwrap_or_default();
        Self {
            id: Uuid::new_v4(),
            title: title.into(),
            plugin_id: desc.manifest.id.clone(),
            request: PluginRequest::new(operation_id),
            editor_draft: None,
            dirty: false,
            is_loading: false,
            response_status: "Idle".into(),
            response_ok: true,
            response_meta: String::new(),
            response_details: ResponseDetails::default(),
            response_body: "Click Send / Connect to run this request.".into(),
            stream_connected: false,
            active_session: None,
            stream_variables: None,
            saved_ref: None,
        }
    }

    fn from_saved(
        desc: &PluginDescriptor,
        ws_id: Uuid,
        col_id: Uuid,
        saved: &SavedRequest,
    ) -> Self {
        let mut tab = Self::from_plugin(desc, saved.name.clone());
        tab.saved_ref = Some((ws_id, col_id, saved.id));
        tab.request = saved.request.clone();
        tab
    }

    fn build_request(&self, desc: &PluginDescriptor) -> Option<(OperationKind, PluginRequest)> {
        let operation = desc.manifest.operations.iter().find(|op| op.id == self.request.operation_id)?;
        Some((operation.kind, self.request.clone()))
    }
}

#[derive(Debug, Clone)]
struct HistoryRecord {
    title: String,
    plugin_id: String,
    badge: String,
    status: String,
    ok: bool,
    meta: String,
    request: PluginRequest,
    session_id: Option<Uuid>,
    response_body: String,
    response_details: ResponseDetails,
}

struct AppState {
    registry: Arc<PluginRegistry>,
    runtime: Arc<Runtime>,
    descriptors: Vec<PluginDescriptor>,
    active_workspace_id: Uuid,
    workspace_snapshot: Workspace,
    workspace_tabs: HashMap<Uuid, (Vec<RequestTab>, usize)>,
    expanded_workspaces: BTreeSet<Uuid>,
    expanded_collections: BTreeSet<Uuid>,
    pending_delete_request: Option<(Uuid, Uuid, Uuid, String)>,
    env_modal_workspace_id: Option<Uuid>,
    env_modal_selected_env_id: Option<Uuid>,
    env_modal_vars: Vec<(String, String)>,
    tabs: Vec<RequestTab>,
    active_tab: usize,
    history: Vec<HistoryRecord>,
    shells: Vec<ShellInfo>,
    selected_shell_idx: usize,
    console_started: bool,
    global_theme: GlobalTheme,
}

impl AppState {
    fn descriptor_for(&self, plugin_id: &str) -> Option<&PluginDescriptor> {
        self.descriptors.iter().find(|d| d.manifest.id == plugin_id)
    }

    fn badge_for(&self, plugin_id: &str) -> String {
        self.descriptor_for(plugin_id)
            .map(|d| category_label(&d.manifest.category))
            .unwrap_or_else(|| "EXT".into())
    }

    fn accent_color_for(&self, plugin_id: &str) -> slint::Color {
        self.descriptor_for(plugin_id)
            .and_then(|d| parse_hex_color(&d.manifest.accent_color))
            .unwrap_or_else(|| self.global_theme.palette().accent)
    }

    fn current_tab(&self) -> Option<&RequestTab> {
        self.tabs.get(self.active_tab)
    }

    fn current_tab_mut(&mut self) -> Option<&mut RequestTab> {
        self.tabs.get_mut(self.active_tab)
    }

    fn tab_index_by_id(&self, id: Uuid) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn is_saved_request_dirty(&self, ws_id: Uuid, col_id: Uuid, req_id: Uuid) -> bool {
        let target = Some((ws_id, col_id, req_id));
        if self.tabs.iter().any(|t| t.saved_ref == target && t.dirty) {
            return true;
        }
        self.workspace_tabs
            .get(&ws_id)
            .is_some_and(|(tabs, _)| tabs.iter().any(|t| t.saved_ref == target && t.dirty))
    }

    fn default_plugin_index_for_workspace(&self) -> Option<(usize, String)> {
        let idx = self
            .workspace_snapshot
            .default_type
            .as_deref()
            .and_then(|pid| self.descriptors.iter().position(|d| d.manifest.id == pid))
            .or_else(|| self.descriptors.iter().position(|d| d.manifest.id == "sipa.http"))
            .or_else(|| (!self.descriptors.is_empty()).then_some(0))?;
        let label = category_label(&self.descriptors[idx].manifest.category);
        Some((idx, label))
    }

    fn default_plugin_for_workspace(&self) -> Option<PluginDescriptor> {
        let (idx, _) = self.default_plugin_index_for_workspace()?;
        self.descriptors.get(idx).cloned()
    }

    fn switch_to_workspace(&mut self, next_ws: Workspace, save_previous: bool) {
        if save_previous && self.active_workspace_id != next_ws.id {
            let prev_tabs = std::mem::take(&mut self.tabs);
            self.workspace_tabs
                .insert(self.active_workspace_id, (prev_tabs, self.active_tab));
        } else if !save_previous {
            self.workspace_tabs.remove(&self.active_workspace_id);
        }

        self.active_workspace_id = next_ws.id;
        self.expanded_workspaces.insert(next_ws.id);
        for col in &next_ws.collections {
            self.expanded_collections.insert(col.id);
        }
        self.workspace_snapshot = next_ws;

        if let Some((saved_tabs, saved_active)) =
            self.workspace_tabs.remove(&self.active_workspace_id)
            && !saved_tabs.is_empty()
        {
            self.tabs = saved_tabs;
            self.active_tab = saved_active.min(self.tabs.len().saturating_sub(1));
        } else {
            self.tabs = initial_tab_for_workspace(&self.workspace_snapshot, &self.descriptors)
                .into_iter()
                .collect();
            self.active_tab = 0;
        }

        self.history = history_records_from_workspace(&self.workspace_snapshot, &self.descriptors);
    }
}

fn initial_tab_for_workspace(
    ws: &Workspace,
    descriptors: &[PluginDescriptor],
) -> Option<RequestTab> {
    ws.collections
        .first()
        .and_then(|col| {
            col.requests.first().and_then(|req| {
                descriptors
                    .iter()
                    .find(|d| d.manifest.id == req.plugin_id)
                    .map(|desc| RequestTab::from_saved(desc, ws.id, col.id, req))
            })
        })
        .or_else(|| {
            let preferred = ws
                .default_type
                .as_deref()
                .and_then(|pid| descriptors.iter().find(|d| d.manifest.id == pid))
                .or_else(|| descriptors.iter().find(|d| d.manifest.id == "sipa.http"))
                .or_else(|| descriptors.first());
            preferred.map(|d| RequestTab::from_plugin(d, format!("New {}", d.manifest.name)))
        })
}

fn history_records_from_workspace(
    ws: &Workspace,
    descriptors: &[PluginDescriptor],
) -> Vec<HistoryRecord> {
    ws.history
        .iter()
        .map(|entry| {
            let badge = descriptors
                .iter()
                .find(|d| d.manifest.id == entry.plugin_id)
                .map(|d| category_label(&d.manifest.category))
                .unwrap_or_else(|| "EXT".into());
            let meta = if entry.elapsed_ms > 0 || entry.size_bytes > 0 {
                format!("{} ms · {} B", entry.elapsed_ms, entry.size_bytes)
            } else {
                String::new()
            };
            let mut details = ResponseDetails::default();
            if !entry.response_body.is_empty() {
                details.format = "Text";
                details.raw_body = entry.response_body.clone();
                details.set_body(&entry.response_body, false);
            }
            HistoryRecord {
                title: entry.request_name.clone(),
                plugin_id: entry.plugin_id.clone(),
                badge,
                status: entry.status.clone(),
                ok: entry.ok,
                meta,
                request: entry.request.clone(),
                session_id: None,
                response_body: entry.response_body.clone(),
                response_details: details,
            }
        })
        .collect()
}

fn persist_last_workspace_id(ws_id: Uuid) {
    let path = UserPreferences::default_path();
    let mut prefs = UserPreferences::load_from(&path);
    prefs.last_workspace_id = Some(ws_id.to_string());
    let _ = prefs.save_to(&path);
}

#[allow(clippy::too_many_arguments)]
fn delete_saved_request_and_sync(
    st: &mut AppState,
    workspaces: &WorkspaceManager,
    sessions: &Arc<SessionManager>,
    runtime: &Arc<Runtime>,
    ui_weak: &slint::Weak<AppWindow>,
    ws_id: Uuid,
    col_id: Uuid,
    req_id: Uuid,
    req_name: &str,
) {
    if let Err(err) = workspaces.remove_request(ws_id, col_id, req_id) {
        if let Some(ui) = ui_weak.upgrade() {
            ui.set_status_bar_left(format!("Delete failed: {err}").into());
        }
        return;
    }

    let target = Some((ws_id, col_id, req_id));
    let mut sessions_to_close = Vec::new();

    // Close matching tabs in the active tab list
    let mut i = 0;
    while i < st.tabs.len() {
        if st.tabs[i].saved_ref == target {
            let removed = st.tabs.remove(i);
            if let Some(sid) = removed.active_session {
                sessions_to_close.push(sid);
            }
        } else {
            i += 1;
        }
    }

    // Also remove matching tabs stored under inactive workspaces
    if let Some((inactive_tabs, inactive_active)) = st.workspace_tabs.get_mut(&ws_id) {
        inactive_tabs.retain(|t| {
            if t.saved_ref == target {
                if let Some(sid) = t.active_session {
                    sessions_to_close.push(sid);
                }
                false
            } else {
                true
            }
        });
        if *inactive_active >= inactive_tabs.len() {
            *inactive_active = inactive_tabs.len().saturating_sub(1);
        }
    }

    for session_id in sessions_to_close {
        let sessions = Arc::clone(sessions);
        runtime.spawn(async move {
            let _ = sessions
                .close_session(session_id, Some("saved request deleted".into()))
                .await;
        });
    }

    if st.active_workspace_id == ws_id
        && let Ok(refreshed) = workspaces.get_workspace(ws_id)
    {
        st.workspace_snapshot = refreshed;
    }

    if st.tabs.is_empty()
        && let Some(default_desc) = st.default_plugin_for_workspace()
    {
        st.tabs.push(RequestTab::from_plugin(
            &default_desc,
            format!("New {}", default_desc.manifest.name),
        ));
    }
    if st.active_tab >= st.tabs.len() {
        st.active_tab = st.tabs.len().saturating_sub(1);
    }

    if let Some(ui) = ui_weak.upgrade() {
        sync_workspace_to_ui(&ui, workspaces, st);
        sync_tabs_to_ui(&ui, st);
        sync_active_tab_to_ui(&ui, st);
        ui.set_status_bar_left(format!("Deleted request '{req_name}'").into());
    }
}

/// Ensures at least one workspace and starter collection exist so the UI opens ready to use.
pub fn ensure_default_workspace(workspaces: &WorkspaceManager) -> Workspace {
    if let Some(first) = workspaces.list_workspaces().first()
        && let Ok(ws) = workspaces.get_workspace(first.id)
    {
        return ws;
    }

    let ws = workspaces
        .create_workspace(
            "Default Workspace",
            Some("Default workspace".into()),
        )
        .expect("failed to create default workspace");

    workspaces
        .create_collection(ws.id, "Starter Collection", None)
        .expect("failed to create starter collection");

    workspaces
        .get_workspace(ws.id)
        .expect("default workspace must exist")
}

fn ordered_plugins(registry: &PluginRegistry) -> Vec<PluginDescriptor> {
    let mut descriptors = registry.list();
    let order = |plugin: &PluginDescriptor| {
        plugin
            .ui_definition
            .interactive_editor
            .as_ref()
            .map_or(u8::MAX, |editor| editor.display_order)
    };
    descriptors.sort_by(|a, b| {
        order(a)
            .cmp(&order(b))
            .then(a.manifest.name.cmp(&b.manifest.name))
            .then(a.manifest.id.cmp(&b.manifest.id))
    });
    descriptors
}

/// Binds the 5-section Slint [`AppWindow`] to the Sipa microkernel and embedded console.
pub fn bind_ui(
    ui: &AppWindow,
    registry: Arc<PluginRegistry>,
    sessions: Arc<SessionManager>,
    workspaces: Arc<WorkspaceManager>,
    runtime: Arc<Runtime>,
    log_controller: LogController,
    plugins: PluginManager,
) {
    let descriptors = ordered_plugins(&registry);
    let loaded_prefs = UserPreferences::load_from(&UserPreferences::default_path());
    let initial_theme = GlobalTheme::parse(&loaded_prefs.theme_mode);

    let workspace_snapshot = loaded_prefs
        .last_workspace_id
        .as_deref()
        .and_then(|raw| Uuid::parse_str(raw).ok())
        .and_then(|id| workspaces.get_workspace(id).ok())
        .unwrap_or_else(|| ensure_default_workspace(&workspaces));
    let active_workspace_id = workspace_snapshot.id;

    let initial_tab = initial_tab_for_workspace(&workspace_snapshot, &descriptors);
    let initial_history = history_records_from_workspace(&workspace_snapshot, &descriptors);

    let mut expanded_workspaces = BTreeSet::new();
    expanded_workspaces.insert(active_workspace_id);
    let mut expanded_collections = BTreeSet::new();
    for col in &workspace_snapshot.collections {
        expanded_collections.insert(col.id);
    }

    let shells = detect_available_shells();
    let state = Arc::new(Mutex::new(AppState {
        registry: registry.clone(),
        runtime: runtime.clone(),
        descriptors,
        active_workspace_id,
        workspace_snapshot,
        workspace_tabs: HashMap::new(),
        expanded_workspaces,
        expanded_collections,
        pending_delete_request: None,
        env_modal_workspace_id: None,
        env_modal_selected_env_id: None,
        env_modal_vars: Vec::new(),
        tabs: initial_tab.into_iter().collect(),
        active_tab: 0,
        history: initial_history,
        shells,
        selected_shell_idx: 0,
        console_started: false,
        global_theme: initial_theme,
    }));
    let console = Arc::new(Mutex::new(EmbeddedConsole::new()));

    // Initial UI sync
    {
        let st = state.lock().unwrap();
        apply_global_theme_to_ui(ui, st.global_theme.palette());
        sync_plugins_to_ui(ui, &st);
        sync_workspace_list_to_ui(ui, &workspaces, &st.workspace_snapshot.name);
        sync_workspace_to_ui(ui, &workspaces, &st);
        sync_history_to_ui(ui, &st);
        sync_tabs_to_ui(ui, &st);
        sync_active_tab_to_ui(ui, &st);
        sync_shells_to_ui(ui, &st);
        ui.set_status_bar_right(format!("Sipa v{}", env!("CARGO_PKG_VERSION")).into());
        ui.set_app_version(env!("CARGO_PKG_VERSION").into());
        if let Some(dir) = workspaces.storage_dir() {
            ui.set_workspaces_path(dir.display().to_string().into());
        }
        ui.set_status_bar_center(
            format!(
                "{} · {} plugins",
                st.workspace_snapshot.name,
                st.descriptors.len()
            )
            .into(),
        );
    }

    // ── Preferences Modal State & Callbacks ────────────────────────────
    bind_preferences_callbacks(
        ui,
        log_controller,
        Arc::clone(&workspaces),
        Arc::clone(&state),
    );
    crate::plugin_pane::bind(
        ui,
        plugins,
        registry.clone(),
        runtime.handle().clone(),
    );
    {
        let ui_weak = ui.as_weak();
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        ui.on_plugin_registered(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let mut st = state.lock().unwrap();
            st.descriptors = ordered_plugins(&st.registry);
            sync_plugins_to_ui(&ui, &st);
            sync_workspace_to_ui(&ui, &workspaces, &st);
            ui.set_status_bar_center(
                format!("{} · {} plugins", st.workspace_snapshot.name, st.descriptors.len()).into(),
            );
        });
    }

    // ── Custom Frameless Window Controls ──────────────────────────────
    {
        let ui_weak = ui.as_weak();
        ui.on_minimize_window(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.window().set_minimized(true);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_toggle_maximize_window(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let next = !ui.window().is_maximized();
                ui.window().set_maximized(next);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_close_window(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let _ = ui.hide();
            }
        });
    }

    // ── Top Tab Bar Callbacks ──────────────────────────────────────────
    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_select_tab(move |idx| {
            let mut st = state.lock().unwrap();
            let idx = idx as usize;
            if idx < st.tabs.len() {
                st.active_tab = idx;
                if let Some(ui) = ui_weak.upgrade() {
                    sync_tabs_to_ui(&ui, &st);
                    sync_active_tab_to_ui(&ui, &st);
                }
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let sessions = Arc::clone(&sessions);
        let runtime = Arc::clone(&runtime);
        let ui_weak = ui.as_weak();
        ui.on_close_tab(move |idx| {
            let mut st = state.lock().unwrap();
            let idx = idx as usize;
            if idx >= st.tabs.len() {
                return;
            }
            let removed = st.tabs.remove(idx);
            if let Some(session_id) = removed.active_session {
                let sessions = Arc::clone(&sessions);
                runtime.spawn(async move {
                    let _ = sessions
                        .close_session(session_id, Some("tab closed".into()))
                        .await;
                });
            }
            if st.tabs.is_empty()
                && let Some(default_desc) = st.default_plugin_for_workspace()
            {
                st.tabs.push(RequestTab::from_plugin(
                    &default_desc,
                    format!("New {}", default_desc.manifest.name),
                ));
            }
            if st.active_tab >= st.tabs.len() {
                st.active_tab = st.tabs.len().saturating_sub(1);
            }
            if let Some(ui) = ui_weak.upgrade() {
                sync_tabs_to_ui(&ui, &st);
                sync_active_tab_to_ui(&ui, &st);
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_new_tab_for_plugin(move |plugin_idx| {
            let mut st = state.lock().unwrap();
            if let Some(desc) = st.descriptors.get(plugin_idx as usize).cloned() {
                let count = st.tabs.len() + 1;
                let tab = RequestTab::from_plugin(
                    &desc,
                    format!("{} #{count}", category_label(&desc.manifest.category)),
                );
                st.tabs.push(tab);
                st.active_tab = st.tabs.len() - 1;
                if let Some(ui) = ui_weak.upgrade() {
                    sync_tabs_to_ui(&ui, &st);
                    sync_active_tab_to_ui(&ui, &st);
                }
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_set_workspace_default_plugin(move |plugin_idx| {
            let mut st = state.lock().unwrap();
            let Some(desc) = st.descriptors.get(plugin_idx as usize).cloned() else {
                return;
            };
            let ws_id = st.active_workspace_id;
            if let Ok(updated) =
                workspaces.set_default_type(ws_id, Some(desc.manifest.id.clone()))
            {
                st.workspace_snapshot = updated;
                if let Some(ui) = ui_weak.upgrade() {
                    sync_workspace_to_ui(&ui, &workspaces, &st);
                    ui.set_status_bar_left(
                        format!("Default request type set to {}", desc.manifest.name).into(),
                    );
                }
                tracing::info!(
                    workspace_id = %ws_id,
                    default_type = %desc.manifest.id,
                    "Updated workspace default type"
                );
            }
        });
    }

    // ── Workspace Tree & CRUD Callbacks (Select, Expand/Collapse, Create, Import, Delete) ──
    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_select_workspace_by_id(move |raw_id| {
            let Ok(ws_id) = Uuid::parse_str(raw_id.as_str()) else {
                return;
            };
            let Ok(ws) = workspaces.get_workspace(ws_id) else {
                return;
            };
            let mut st = state.lock().unwrap();
            let already_active = st.active_workspace_id == ws_id;
            if already_active {
                if !st.expanded_workspaces.remove(&ws_id) {
                    st.expanded_workspaces.insert(ws_id);
                }
                if let Some(ui) = ui_weak.upgrade() {
                    sync_workspace_to_ui(&ui, &workspaces, &st);
                }
                return;
            }
            st.switch_to_workspace(ws, true);
            persist_last_workspace_id(ws_id);
            if let Some(ui) = ui_weak.upgrade() {
                sync_workspace_list_to_ui(&ui, &workspaces, &st.workspace_snapshot.name);
                sync_workspace_to_ui(&ui, &workspaces, &st);
                sync_history_to_ui(&ui, &st);
                sync_tabs_to_ui(&ui, &st);
                sync_active_tab_to_ui(&ui, &st);
                ui.set_status_bar_center(
                    format!(
                        "{} · {} plugins",
                        st.workspace_snapshot.name,
                        st.descriptors.len()
                    )
                    .into(),
                );
                ui.set_status_bar_left(
                    format!("Switched to workspace '{}'", st.workspace_snapshot.name).into(),
                );
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_toggle_workspace_node(move |raw_id| {
            let Ok(ws_id) = Uuid::parse_str(raw_id.as_str()) else {
                return;
            };
            let mut st = state.lock().unwrap();
            if !st.expanded_workspaces.remove(&ws_id) {
                st.expanded_workspaces.insert(ws_id);
                if let Ok(ws) = workspaces.get_workspace(ws_id) {
                    for col in &ws.collections {
                        st.expanded_collections.insert(col.id);
                    }
                }
            }
            if let Some(ui) = ui_weak.upgrade() {
                sync_workspace_to_ui(&ui, &workspaces, &st);
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_toggle_collection_node(move |raw_id| {
            let Ok(col_id) = Uuid::parse_str(raw_id.as_str()) else {
                return;
            };
            let mut st = state.lock().unwrap();
            if !st.expanded_collections.remove(&col_id) {
                st.expanded_collections.insert(col_id);
            }
            if let Some(ui) = ui_weak.upgrade() {
                sync_workspace_to_ui(&ui, &workspaces, &st);
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_import_workspace(move |source| {
            let trimmed = source.trim();
            if trimmed.is_empty() {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_import_workspace_error(
                        "Please enter a JSON file path or paste JSON.".into(),
                    );
                }
                return;
            }
            let raw_json = if trimmed.starts_with('{') {
                trimmed.to_string()
            } else {
                let cleaned_path = trimmed.trim_matches('"');
                match std::fs::read_to_string(cleaned_path) {
                    Ok(content) => content,
                    Err(err) => {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_import_workspace_error(
                                format!("Failed to read file: {err}").into(),
                            );
                        }
                        return;
                    }
                }
            };

            match workspaces.import_workspace_json(&raw_json) {
                Ok(imported) => {
                    let ws_id = imported.id;
                    let mut st = state.lock().unwrap();
                    st.switch_to_workspace(imported, true);
                    persist_last_workspace_id(ws_id);
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_import_workspace_error("".into());
                        ui.set_import_workspace_open(false);
                        sync_workspace_list_to_ui(&ui, &workspaces, &st.workspace_snapshot.name);
                        sync_workspace_to_ui(&ui, &workspaces, &st);
                        sync_history_to_ui(&ui, &st);
                        sync_tabs_to_ui(&ui, &st);
                        sync_active_tab_to_ui(&ui, &st);
                        ui.set_status_bar_center(
                            format!(
                                "{} · {} plugins",
                                st.workspace_snapshot.name,
                                st.descriptors.len()
                            )
                            .into(),
                        );
                        ui.set_status_bar_left(
                            format!("Imported workspace '{}'", st.workspace_snapshot.name).into(),
                        );
                    }
                }
                Err(err) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_import_workspace_error(format!("Import failed: {err}").into());
                    }
                }
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_create_workspace(move |raw_name| {
            let trimmed = raw_name.trim();
            let ws_name = if trimmed.is_empty() {
                format!("Workspace {}", workspaces.list_workspaces().len() + 1)
            } else {
                trimmed.to_string()
            };

            let initial_default_type = {
                let st = state.lock().unwrap();
                st.descriptors
                    .iter()
                    .find(|d| d.manifest.id == "sipa.http")
                    .or_else(|| st.descriptors.first())
                    .map(|d| d.manifest.id.clone())
            };

            if let Ok(created) = workspaces.create_workspace(&ws_name, None) {
                if initial_default_type.is_some() {
                    let _ = workspaces.set_default_type(created.id, initial_default_type);
                }
                let _ = workspaces.create_collection(created.id, "Default Collection", None);
                if let Ok(full_ws) = workspaces.get_workspace(created.id) {
                    let ws_id = full_ws.id;
                    let mut st = state.lock().unwrap();
                    st.switch_to_workspace(full_ws, true);
                    persist_last_workspace_id(ws_id);
                    if let Some(ui) = ui_weak.upgrade() {
                        sync_workspace_list_to_ui(&ui, &workspaces, &st.workspace_snapshot.name);
                        sync_workspace_to_ui(&ui, &workspaces, &st);
                        sync_history_to_ui(&ui, &st);
                        sync_tabs_to_ui(&ui, &st);
                        sync_active_tab_to_ui(&ui, &st);
                        ui.set_status_bar_center(
                            format!(
                                "{} · {} plugins",
                                st.workspace_snapshot.name,
                                st.descriptors.len()
                            )
                            .into(),
                        );
                        ui.set_status_bar_left(
                            format!("Created workspace '{}'", st.workspace_snapshot.name).into(),
                        );
                    }
                    tracing::info!(workspace = %ws_name, "Created workspace");
                }
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_delete_current_workspace(move || {
            let (ws_id, ws_name) = {
                let st = state.lock().unwrap();
                (st.active_workspace_id, st.workspace_snapshot.name.clone())
            };

            if workspaces.delete_workspace(ws_id).is_ok() {
                let next_ws = ensure_default_workspace(&workspaces);
                let next_id = next_ws.id;
                let mut st = state.lock().unwrap();
                st.switch_to_workspace(next_ws, false);
                persist_last_workspace_id(next_id);
                if let Some(ui) = ui_weak.upgrade() {
                    sync_workspace_list_to_ui(&ui, &workspaces, &st.workspace_snapshot.name);
                    sync_workspace_to_ui(&ui, &workspaces, &st);
                    sync_history_to_ui(&ui, &st);
                    sync_tabs_to_ui(&ui, &st);
                    sync_active_tab_to_ui(&ui, &st);
                    ui.set_status_bar_center(
                        format!(
                            "{} · {} plugins",
                            st.workspace_snapshot.name,
                            st.descriptors.len()
                        )
                        .into(),
                    );
                    ui.set_status_bar_left(format!("Deleted workspace '{ws_name}'").into());
                }
                tracing::info!(workspace = %ws_name, "Deleted workspace");
            }
        });
    }

    // ── Workspace & History Callbacks ──────────────────────────────────
    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_open_workspace_request(move |raw_ws_id, col_idx, req_idx| {
            let Ok(ws_id) = Uuid::parse_str(raw_ws_id.as_str()) else {
                return;
            };
            let mut st = state.lock().unwrap();
            let switched = if st.active_workspace_id != ws_id {
                if let Ok(ws) = workspaces.get_workspace(ws_id) {
                    st.switch_to_workspace(ws, true);
                    persist_last_workspace_id(ws_id);
                    true
                } else {
                    return;
                }
            } else {
                false
            };
            let Some(col) = st.workspace_snapshot.collections.get(col_idx as usize) else {
                return;
            };
            let col_id = col.id;
            let Some(saved) = col.requests.get(req_idx as usize).cloned() else {
                return;
            };

            // Focus existing tab if this saved request is already open
            if let Some(existing_idx) = st
                .tabs
                .iter()
                .position(|t| t.saved_ref == Some((ws_id, col_id, saved.id)))
            {
                st.active_tab = existing_idx;
            } else if let Some(desc) = st.descriptor_for(&saved.plugin_id).cloned() {
                let tab = RequestTab::from_saved(&desc, ws_id, col_id, &saved);
                st.tabs.push(tab);
                st.active_tab = st.tabs.len() - 1;
            }

            if let Some(ui) = ui_weak.upgrade() {
                if switched {
                    sync_workspace_list_to_ui(&ui, &workspaces, &st.workspace_snapshot.name);
                    sync_workspace_to_ui(&ui, &workspaces, &st);
                    sync_history_to_ui(&ui, &st);
                    ui.set_status_bar_center(
                        format!(
                            "{} · {} plugins",
                            st.workspace_snapshot.name,
                            st.descriptors.len()
                        )
                        .into(),
                    );
                }
                sync_tabs_to_ui(&ui, &st);
                sync_active_tab_to_ui(&ui, &st);
            }
        });
    }

    // Rename Saved Request in Workspace Explorer
    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_rename_workspace_request(move |raw_ws_id, col_idx, req_idx, raw_name| {
            let new_name = raw_name.trim();
            if new_name.is_empty() {
                return;
            }
            let Ok(ws_id) = Uuid::parse_str(raw_ws_id.as_str()) else {
                return;
            };
            let Ok(ws) = workspaces.get_workspace(ws_id) else {
                return;
            };
            let Some(col) = ws.collections.get(col_idx as usize) else {
                return;
            };
            let Some(saved) = col.requests.get(req_idx as usize) else {
                return;
            };
            let (col_id, req_id) = (col.id, saved.id);

            if workspaces
                .rename_request(ws_id, col_id, req_id, new_name)
                .is_ok()
            {
                let mut st = state.lock().unwrap();
                if st.active_workspace_id == ws_id
                    && let Ok(refreshed) = workspaces.get_workspace(ws_id)
                {
                    st.workspace_snapshot = refreshed;
                }
                let target = Some((ws_id, col_id, req_id));
                for tab in &mut st.tabs {
                    if tab.saved_ref == target {
                        tab.title = new_name.to_string();
                    }
                }
                if let Some((saved_tabs, _)) = st.workspace_tabs.get_mut(&ws_id) {
                    for tab in saved_tabs {
                        if tab.saved_ref == target {
                            tab.title = new_name.to_string();
                        }
                    }
                }
                if let Some(ui) = ui_weak.upgrade() {
                    sync_workspace_to_ui(&ui, &workspaces, &st);
                    sync_tabs_to_ui(&ui, &st);
                    sync_active_tab_to_ui(&ui, &st);
                    ui.set_status_bar_left(format!("Renamed request to '{new_name}'").into());
                }
                tracing::info!(workspace_id = %ws_id, request_id = %req_id, name = %new_name, "Renamed request");
            }
        });
    }

    // Duplicate Saved Request in Workspace Explorer
    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_duplicate_workspace_request(move |raw_ws_id, col_idx, req_idx| {
            let Ok(ws_id) = Uuid::parse_str(raw_ws_id.as_str()) else {
                return;
            };
            let Ok(ws) = workspaces.get_workspace(ws_id) else {
                return;
            };
            let Some(col) = ws.collections.get(col_idx as usize) else {
                return;
            };
            let Some(saved) = col.requests.get(req_idx as usize) else {
                return;
            };
            let (col_id, req_id, base_name) = (col.id, saved.id, saved.name.clone());
            let mut copy_name = format!("{base_name} (Copy)");
            let mut suffix = 2usize;
            while col.requests.iter().any(|r| r.name == copy_name) {
                copy_name = format!("{base_name} (Copy {suffix})");
                suffix += 1;
            }

            if workspaces
                .duplicate_request(ws_id, col_id, req_id, &copy_name)
                .is_ok()
            {
                let mut st = state.lock().unwrap();
                if st.active_workspace_id == ws_id
                    && let Ok(refreshed) = workspaces.get_workspace(ws_id)
                {
                    st.workspace_snapshot = refreshed;
                }
                if let Some(ui) = ui_weak.upgrade() {
                    sync_workspace_to_ui(&ui, &workspaces, &st);
                    ui.set_status_bar_left(format!("Duplicated request as '{copy_name}'").into());
                }
                tracing::info!(workspace_id = %ws_id, request_id = %req_id, copy_name = %copy_name, "Duplicated request");
            }
        });
    }

    // Delete Saved Request from Collection (prompts confirmation only if request has unsaved edits)
    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let sessions = Arc::clone(&sessions);
        let runtime = Arc::clone(&runtime);
        let ui_weak = ui.as_weak();
        ui.on_request_delete_collection_request(move |raw_ws_id, col_idx, req_idx| {
            let Ok(ws_id) = Uuid::parse_str(raw_ws_id.as_str()) else {
                return;
            };
            let Ok(ws) = workspaces.get_workspace(ws_id) else {
                return;
            };
            let Some(col) = ws.collections.get(col_idx as usize) else {
                return;
            };
            let Some(saved) = col.requests.get(req_idx as usize) else {
                return;
            };
            let (col_id, req_id, req_name) = (col.id, saved.id, saved.name.clone());

            let mut st = state.lock().unwrap();
            if st.is_saved_request_dirty(ws_id, col_id, req_id) {
                st.pending_delete_request = Some((ws_id, col_id, req_id, req_name.clone()));
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_delete_request_confirm_title(req_name.into());
                    ui.set_delete_request_confirm_open(true);
                }
                return;
            }

            delete_saved_request_and_sync(
                &mut st,
                &workspaces,
                &sessions,
                &runtime,
                &ui_weak,
                ws_id,
                col_id,
                req_id,
                &req_name,
            );
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let sessions = Arc::clone(&sessions);
        let runtime = Arc::clone(&runtime);
        let ui_weak = ui.as_weak();
        ui.on_confirm_delete_collection_request(move || {
            let mut st = state.lock().unwrap();
            let Some((ws_id, col_id, req_id, req_name)) = st.pending_delete_request.take() else {
                return;
            };
            delete_saved_request_and_sync(
                &mut st,
                &workspaces,
                &sessions,
                &runtime,
                &ui_weak,
                ws_id,
                col_id,
                req_id,
                &req_name,
            );
        });
    }

    // ── Workspace Environments Callbacks ───────────────────────────────
    bind_environment_callbacks(ui, Arc::clone(&workspaces), Arc::clone(&state));

    // Export Collection as versioned JSON file
    {
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_export_collection(move |raw_ws_id, col_idx| {
            let Ok(ws_id) = Uuid::parse_str(raw_ws_id.as_str()) else {
                return;
            };
            let Ok(ws) = workspaces.get_workspace(ws_id) else {
                return;
            };
            let Some(col) = ws.collections.get(col_idx as usize) else {
                return;
            };
            let (col_id, col_name) = (col.id, col.name.clone());

            let status_msg = match workspaces.export_collection_json(ws_id, col_id) {
                Ok(json) => {
                    let base_dir = workspaces
                        .storage_dir()
                        .unwrap_or_else(|| std::path::PathBuf::from("."));
                    let export_dir = base_dir.join("exports");
                    let safe_name: String = col_name
                        .chars()
                        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
                        .collect();
                    let file_path = export_dir.join(format!("{safe_name}.collection.json"));
                    match std::fs::create_dir_all(&export_dir)
                        .and_then(|_| std::fs::write(&file_path, json))
                    {
                        Ok(()) => {
                            tracing::info!(collection = %col_name, path = %file_path.display(), "Exported collection JSON");
                            format!("Exported '{}' -> {}", col_name, file_path.display())
                        }
                        Err(err) => {
                            tracing::error!(error = %err, "Failed to write exported collection");
                            format!("Export failed: {err}")
                        }
                    }
                }
                Err(err) => format!("Export failed: {err}"),
            };

            if let Some(ui) = ui_weak.upgrade() {
                ui.set_status_bar_left(status_msg.into());
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_save_current_request(move || {
            let mut st = state.lock().unwrap();
            let ws_id = st.active_workspace_id;
            let Some(default_col_id) = st.workspace_snapshot.collections.first().map(|c| c.id)
            else {
                return;
            };

            let Some(tab) = st.current_tab().cloned() else {
                return;
            };
            let Some(desc) = st.descriptor_for(&tab.plugin_id).cloned() else {
                return;
            };
            let Some((_, plugin_req)) = tab.build_request(&desc) else {
                return;
            };

            let save_result = if let Some((saved_ws, saved_col, saved_id)) = tab.saved_ref {
                let mut updated =
                    SavedRequest::new(tab.title.clone(), tab.plugin_id.clone(), plugin_req);
                updated.id = saved_id;
                workspaces
                    .update_request(saved_ws, saved_col, updated)
                    .map(|r| (saved_ws, saved_col, r.id))
            } else {
                let new_saved =
                    SavedRequest::new(tab.title.clone(), tab.plugin_id.clone(), plugin_req);
                workspaces
                    .add_request(ws_id, default_col_id, new_saved)
                    .map(|r| (ws_id, default_col_id, r.id))
            };

            match save_result {
                Ok(saved_ref) => {
                    if let Some(cur) = st.current_tab_mut() {
                        cur.saved_ref = Some(saved_ref);
                        cur.dirty = false;
                    }
                    if let Ok(refreshed_ws) = workspaces.get_workspace(ws_id) {
                        st.workspace_snapshot = refreshed_ws;
                    }
                    if let Some(ui) = ui_weak.upgrade() {
                        sync_workspace_to_ui(&ui, &workspaces, &st);
                        sync_tabs_to_ui(&ui, &st);
                        ui.set_status_bar_left("Saved request to workspace".into());
                    }
                }
                Err(err) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_status_bar_left(format!("Save failed: {err}").into());
                    }
                }
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_save_current_request_as(move |raw_name| {
            let new_name = raw_name.trim();
            if new_name.is_empty() {
                return;
            }
            let mut st = state.lock().unwrap();
            let Some(tab) = st.current_tab().cloned() else {
                return;
            };
            let destination = tab.saved_ref.map(|(ws, col, _)| (ws, col)).or_else(|| {
                st.workspace_snapshot
                    .collections
                    .first()
                    .map(|col| (st.active_workspace_id, col.id))
            });
            let Some((ws_id, col_id)) = destination else {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_status_bar_left("Create a collection before saving a request".into());
                }
                return;
            };
            let Some(desc) = st.descriptor_for(&tab.plugin_id).cloned() else {
                return;
            };
            let Some((_, plugin_req)) = tab.build_request(&desc) else {
                return;
            };
            let new_saved = SavedRequest::new(new_name, tab.plugin_id.clone(), plugin_req);
            match workspaces.add_request(ws_id, col_id, new_saved) {
                Ok(saved) => {
                    if let Some(cur) = st.current_tab_mut() {
                        cur.title = saved.name.clone();
                        cur.saved_ref = Some((ws_id, col_id, saved.id));
                        cur.dirty = false;
                    }
                    if st.active_workspace_id == ws_id
                        && let Ok(refreshed_ws) = workspaces.get_workspace(ws_id)
                    {
                        st.workspace_snapshot = refreshed_ws;
                    }
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_save_as_open(false);
                        sync_workspace_to_ui(&ui, &workspaces, &st);
                        sync_tabs_to_ui(&ui, &st);
                        sync_active_tab_to_ui(&ui, &st);
                        ui.set_status_bar_left(format!("Saved request as '{new_name}'").into());
                    }
                    tracing::info!(workspace_id = %ws_id, name = %new_name, "Saved request as new");
                }
                Err(err) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_status_bar_left(format!("Save As failed: {err}").into());
                    }
                }
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_duplicate_current_request(move || {
            let mut st = state.lock().unwrap();
            let Some(tab) = st.current_tab().cloned() else {
                return;
            };
            let Some(desc) = st.descriptor_for(&tab.plugin_id).cloned() else {
                return;
            };
            let base_name = tab.title.clone();
            if let Some((saved_ws, saved_col, _saved_id)) = tab.saved_ref
                && let Some((_, plugin_req)) = tab.build_request(&desc)
                && let Ok(col) = workspaces.get_collection(saved_ws, saved_col)
            {
                let mut copy_name = format!("{base_name} (Copy)");
                let mut suffix = 2usize;
                while col.requests.iter().any(|r| r.name == copy_name) {
                    copy_name = format!("{base_name} (Copy {suffix})");
                    suffix += 1;
                }
                let copy = SavedRequest::new(&copy_name, tab.plugin_id.clone(), plugin_req);
                if let Ok(saved) = workspaces.add_request(saved_ws, saved_col, copy) {
                    if st.active_workspace_id == saved_ws
                        && let Ok(refreshed) = workspaces.get_workspace(saved_ws)
                    {
                        st.workspace_snapshot = refreshed;
                    }
                    let mut dup_tab = RequestTab::from_saved(&desc, saved_ws, saved_col, &saved);
                    dup_tab.editor_draft = tab.editor_draft.clone();
                    st.tabs.push(dup_tab);
                    st.active_tab = st.tabs.len() - 1;
                    if let Some(ui) = ui_weak.upgrade() {
                        sync_workspace_to_ui(&ui, &workspaces, &st);
                        sync_tabs_to_ui(&ui, &st);
                        sync_active_tab_to_ui(&ui, &st);
                        ui.set_status_bar_left(
                            format!("Duplicated request as '{copy_name}'").into(),
                        );
                    }
                    tracing::info!(workspace_id = %saved_ws, copy_name = %copy_name, "Duplicated current request");
                    return;
                }
            }

            let copy_name = format!("{base_name} (Copy)");
            let mut dup_tab = RequestTab::from_plugin(&desc, &copy_name);
            dup_tab.request = tab.request;
            dup_tab.editor_draft = tab.editor_draft;
            dup_tab.dirty = true;
            st.tabs.push(dup_tab);
            st.active_tab = st.tabs.len() - 1;
            if let Some(ui) = ui_weak.upgrade() {
                sync_tabs_to_ui(&ui, &st);
                sync_active_tab_to_ui(&ui, &st);
                ui.set_status_bar_left(format!("Duplicated tab as '{copy_name}'").into());
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_open_history_item(move |hidx| {
            let mut st = state.lock().unwrap();
            let Some(item) = st.history.get(hidx as usize).cloned() else {
                return;
            };
            if let Some(desc) = st.descriptor_for(&item.plugin_id).cloned() {
                let mut tab = RequestTab::from_plugin(&desc, item.title);
                tab.request = item.request.clone();
                tab.response_status = item.status;
                tab.response_ok = item.ok;
                tab.response_meta = item.meta;
                tab.response_body = item.response_body;
                tab.response_details = item.response_details;
                st.tabs.push(tab);
                st.active_tab = st.tabs.len() - 1;
                if let Some(ui) = ui_weak.upgrade() {
                    sync_tabs_to_ui(&ui, &st);
                    sync_active_tab_to_ui(&ui, &st);
                }
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_delete_history_item(move |hidx| {
            let idx = hidx as usize;
            let mut st = state.lock().unwrap();
            if idx >= st.history.len() {
                return;
            }
            st.history.remove(idx);
            let ws_id = st.active_workspace_id;
            let _ = workspaces.delete_history_entry(ws_id, idx);
            if let Ok(refreshed) = workspaces.get_workspace(ws_id) {
                st.workspace_snapshot = refreshed;
            }
            if let Some(ui) = ui_weak.upgrade() {
                sync_history_to_ui(&ui, &st);
                ui.set_status_bar_left("Deleted history entry".into());
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_clear_all_history(move || {
            let mut st = state.lock().unwrap();
            st.history.clear();
            let ws_id = st.active_workspace_id;
            let _ = workspaces.clear_history(ws_id);
            if let Ok(refreshed) = workspaces.get_workspace(ws_id) {
                st.workspace_snapshot = refreshed;
            }
            if let Some(ui) = ui_weak.upgrade() {
                sync_history_to_ui(&ui, &st);
                ui.set_status_bar_left("Cleared workspace history".into());
            }
        });
    }

    // ── Request Editor Callbacks ───────────────────────────────────────
    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_update_external_request(move |tab_id, json, draft| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.lock().unwrap();
            let Ok(tab_id) = Uuid::parse_str(tab_id.as_str()) else { return };
            let Some(tab) = st.current_tab().filter(|tab| tab.id == tab_id) else { return };
            let Some(desc) = st.descriptor_for(&tab.plugin_id) else { return };
            let request = serde_json::from_str::<PluginRequest>(json.as_str())
                .map_err(|err| format!("Invalid plugin request: {err}"))
                .and_then(|request| {
                    if desc.manifest.operations.iter().any(|op| op.id == request.operation_id) {
                        Ok(request)
                    } else {
                        Err(format!("Unknown plugin operation: {}", request.operation_id))
                    }
                });
            match request {
                Ok(request) => {
                    if let Some(tab) = st.current_tab_mut() {
                        let draft = serde_json::from_str(draft.as_str()).ok();
                        tab.dirty |= tab.request != request || tab.editor_draft != draft;
                        tab.request = request;
                        tab.editor_draft = draft;
                    }
                    ui.set_external_editor_error(SharedString::default());
                    sync_tabs_to_ui(&ui, &st);
                }
                Err(error) => ui.set_external_editor_error(error.into()),
            }
        });
    }
    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_update_request_name(move |name| {
            let mut st = state.lock().unwrap();
            if let Some(tab) = st.current_tab_mut() {
                tab.title = name.to_string();
                tab.dirty = true;
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_active_request_name(name);
                sync_tabs_to_ui(&ui, &st);
            }
        });
    }

    // ── Execute Unary / Open Stream ────────────────────────────────────
    {
        let state = Arc::clone(&state);
        let registry = Arc::clone(&registry);
        let sessions = Arc::clone(&sessions);
        let runtime = Arc::clone(&runtime);
        let ui_weak = ui.as_weak();

        ui.on_execute_current(move || {
            let (
                exec_ws_id, tab_id, tab_title, plugin_id, badge, kind, raw_req, request, stream_variables,
            ) = {
                let mut st = state.lock().unwrap();
                let exec_ws_id = st.active_workspace_id;
                let Some(tab) = st.current_tab().filter(|tab| !tab.is_loading).cloned() else {
                    return;
                };
                let Some(desc) = st.descriptor_for(&tab.plugin_id).cloned() else {
                    return;
                };
                let Some((kind, raw_req)) = tab.build_request(&desc) else {
                    return;
                };
                let vars = st.workspace_snapshot.active_variables();
                let req = match vars {
                    Some(vars) => interpolate_request(&raw_req, vars),
                    None => raw_req.clone(),
                };
                let stream_variables = if kind == OperationKind::Stream {
                    vars.cloned().map(Arc::new)
                } else {
                    None
                };
                let badge = category_label(&desc.manifest.category);
                if let Some(cur) = st.current_tab_mut() {
                    cur.is_loading = true;
                    cur.response_status = "Running...".into();
                    cur.response_ok = true;
                    cur.response_meta.clear();
                    cur.response_details = ResponseDetails::default();
                }
                if let Some(ui) = ui_weak.upgrade() {
                    sync_active_tab_to_ui(&ui, &st);
                    ui.set_status_bar_left(format!("Running {}...", tab.title).into());
                }
                (
                    exec_ws_id,
                    tab.id,
                    tab.title,
                    tab.plugin_id,
                    badge,
                    kind,
                    raw_req,
                    req,
                    stream_variables,
                )
            };

            let registry = Arc::clone(&registry);
            let sessions = Arc::clone(&sessions);
            let workspaces_exec = Arc::clone(&workspaces);
            let state = Arc::clone(&state);
            let ui_weak = ui_weak.clone();

            runtime.spawn(async move {
                match kind {
                    OperationKind::RequestResponse => {
                        let result = registry.execute(&plugin_id, request).await;
                        let (details, pretty) = result
                            .as_ref()
                            .map(|response| ResponseDetails::unary(response))
                            .unwrap_or_default();
                        let _ = slint::invoke_from_event_loop(move || {
                            let mut st = state.lock().unwrap();
                            let (status, ok, elapsed_ms, size_bytes, meta, body) = match result {
                                Ok(resp) => (
                                    resp.status,
                                    resp.ok,
                                    resp.elapsed_ms,
                                    resp.size_bytes,
                                    format!("{} ms · {} B", resp.elapsed_ms, resp.size_bytes),
                                    pretty,
                                ),
                                Err(err) => {
                                    ("Error".into(), false, 0, 0, String::new(), err.to_string())
                                }
                            };

                            let _ = workspaces_exec.record_history(
                                exec_ws_id,
                                WorkspaceHistoryEntry::new(
                                    plugin_id.clone(),
                                    tab_title.clone(),
                                    status.clone(),
                                    ok,
                                    elapsed_ms,
                                    size_bytes,
                                    raw_req.clone(),
                                )
                                .with_response_body(body.clone()),
                            );

                            if st.active_workspace_id == exec_ws_id {
                                st.history.insert(
                                    0,
                                    HistoryRecord {
                                        title: tab_title,
                                        plugin_id,
                                        badge,
                                        status: status.clone(),
                                        ok,
                                        meta: meta.clone(),
                                        request: raw_req,
                                        response_body: body.clone(),
                                        session_id: None,
                                        response_details: details.clone(),
                                    },
                                );
                                if st.history.len() > 200 {
                                    st.history.truncate(200);
                                }
                            }

                            if let Some(tidx) = st.tab_index_by_id(tab_id) {
                                let tab = &mut st.tabs[tidx];
                                tab.is_loading = false;
                                tab.response_status = status.clone();
                                tab.response_ok = ok;
                                tab.response_meta = meta;
                                tab.response_body = body;
                                tab.response_details = details;
                            }

                            if let Some(ui) = ui_weak.upgrade() {
                                sync_history_to_ui(&ui, &st);
                                sync_active_tab_to_ui(&ui, &st);
                                ui.set_status_bar_left(format!("Completed: {status}").into());
                            }
                        });
                    }
                    OperationKind::Stream => {
                        let prev = {
                            let mut st = state.lock().unwrap();
                            st.tab_index_by_id(tab_id)
                                .and_then(|i| {
                                    st.tabs[i].stream_variables = None;
                                    st.tabs[i].active_session.take()
                                })
                        };
                        if let Some(prev) = prev {
                            let _ = sessions
                                .close_session(prev, Some("replaced by new session".into()))
                                .await;
                        }

                        let op_id = request.operation_id.clone();
                        match registry.open_stream(&plugin_id, request).await {
                            Ok(stream) => {
                                let (session_id, mut rx) =
                                    sessions.register(plugin_id.clone(), op_id, stream).await;

                                let state_open = Arc::clone(&state);
                                let workspaces_open = Arc::clone(&workspaces_exec);
                                let ui_weak_open = ui_weak.clone();
                                let tab_title_open = tab_title.clone();
                                let plugin_id_open = plugin_id.clone();
                                let badge_open = badge.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    let mut st = state_open.lock().unwrap();
                                    let msg = format!("[connected] session {session_id}\n");
                                    let _ = workspaces_open.record_history(
                                        exec_ws_id,
                                        WorkspaceHistoryEntry::new(
                                            plugin_id_open.clone(),
                                            tab_title_open.clone(),
                                            "Connected",
                                            true,
                                            0,
                                            0,
                                            raw_req.clone(),
                                        )
                                        .with_response_body(msg.clone()),
                                    );
                                    if st.active_workspace_id == exec_ws_id {
                                        st.history.insert(
                                            0,
                                            HistoryRecord {
                                                title: tab_title_open,
                                                plugin_id: plugin_id_open,
                                                badge: badge_open,
                                                status: "Connected".into(),
                                                ok: true,
                                                meta: format!("stream {session_id}"),
                                                request: raw_req,
                                                response_body: msg.clone(),
                                                session_id: Some(session_id),
                                                response_details: ResponseDetails::default(),
                                            },
                                        );
                                    }
                                    if let Some(tidx) = st.tab_index_by_id(tab_id) {
                                        let tab = &mut st.tabs[tidx];
                                        tab.is_loading = false;
                                        tab.stream_connected = true;
                                        tab.active_session = Some(session_id);
                                        tab.stream_variables = stream_variables;
                                        tab.response_status = "Connected".into();
                                        tab.response_ok = true;
                                        tab.response_meta = format!("session {session_id}");
                                        tab.response_body = msg;
                                    }
                                    if let Some(ui) = ui_weak_open.upgrade() {
                                        sync_history_to_ui(&ui, &st);
                                        sync_active_tab_to_ui(&ui, &st);
                                        ui.set_status_bar_left("Stream connected".into());
                                    }
                                });

                                while let Some(event) = rx.recv().await {
                                    let is_closed = matches!(event, StreamEvent::Closed { .. });
                                    let state_ev = Arc::clone(&state);
                                    let ui_weak_ev = ui_weak.clone();
                                    let _ = slint::invoke_from_event_loop(move || {
                                        let mut st = state_ev.lock().unwrap();
                                        if let Some(tidx) = st.tab_index_by_id(tab_id) {
                                            if st.tabs[tidx].active_session != Some(session_id) {
                                                return;
                                            }
                                            let tab = &mut st.tabs[tidx];
                                            let line = tab
                                                .response_details
                                                .stream_event(&event);
                                            tab.response_body.push_str(&line);
                                            tab.response_body.push('\n');
                                            tab.response_details.set_body(&tab.response_body, true);
                                            if is_closed {
                                                tab.stream_connected = false;
                                                tab.active_session = None;
                                                tab.stream_variables = None;
                                                tab.response_status = "Closed".into();
                                            }
                                            let AppState { history, tabs, .. } = &mut *st;
                                            if let Some(record) =
                                                history.iter_mut().find(|record| {
                                                    record.session_id == Some(session_id)
                                                })
                                            {
                                                record.response_details =
                                                    tabs[tidx].response_details.clone();
                                                record
                                                    .response_body
                                                    .clone_from(&tabs[tidx].response_body);
                                            }
                                        }
                                        if let Some(ui) = ui_weak_ev.upgrade() {
                                            sync_active_tab_to_ui(&ui, &st);
                                        }
                                    });
                                    if is_closed {
                                        break;
                                    }
                                }
                            }
                            Err(err) => {
                                let err_text = err.to_string();
                                let _ = slint::invoke_from_event_loop(move || {
                                    let mut st = state.lock().unwrap();
                                    if let Some(tidx) = st.tab_index_by_id(tab_id) {
                                        let tab = &mut st.tabs[tidx];
                                        tab.is_loading = false;
                                        tab.stream_connected = false;
                                        tab.response_status = "Error".into();
                                        tab.response_ok = false;
                                        tab.response_body = err_text;
                                    }
                                    if let Some(ui) = ui_weak.upgrade() {
                                        sync_active_tab_to_ui(&ui, &st);
                                        ui.set_status_bar_left("Stream connection failed".into());
                                    }
                                });
                            }
                        }
                    }
                }
            });
        });
    }

    // ── Stream Send & Disconnect ───────────────────────────────────────
    {
        let state = Arc::clone(&state);
        let sessions = Arc::clone(&sessions);
        let runtime = Arc::clone(&runtime);
        let ui_weak = ui.as_weak();

        ui.on_send_stream_message(move |text| {
            let msg_text = text.to_string();
            if msg_text.is_empty() {
                return;
            }
            let (tab_id, session_id, variables) = {
                let st = state.lock().unwrap();
                let Some(tab) = st.current_tab() else {
                    return;
                };
                let Some(sid) = tab.active_session else {
                    return;
                };
                (tab.id, sid, tab.stream_variables.clone())
            };

            let draft = match serde_json::from_str::<serde_json::Value>(&msg_text) {
                Ok(value) => Payload::Json(value),
                Err(_) => Payload::Text(msg_text),
            };
            let payload = match (&draft, variables.as_deref()) {
                (Payload::Json(value), Some(vars)) => {
                    Payload::Json(interpolate_json_value(value, vars))
                }
                (Payload::Text(text), Some(vars)) => Payload::Text(interpolate_str(text, vars)),
                _ => draft.clone(),
            };

            let state = Arc::clone(&state);
            let sessions = Arc::clone(&sessions);
            let ui_weak = ui_weak.clone();
            runtime.spawn(async move {
                let res = sessions
                    .send_command(
                        session_id,
                        StreamCommand::Send {
                            metadata: BTreeMap::new(),
                            payload,
                        },
                    )
                    .await;

                let _ = slint::invoke_from_event_loop(move || {
                    let mut st = state.lock().unwrap();
                    if let Some(tidx) = st.tab_index_by_id(tab_id)
                        && st.tabs[tidx].active_session == Some(session_id)
                    {
                        match res {
                            Ok(()) => {
                                let tab = &mut st.tabs[tidx];
                                let line = tab.response_details.stream_sent(&draft);
                                tab.response_body.push_str(&line);
                                tab.response_body.push('\n');
                            }
                            Err(err) => st.tabs[tidx]
                                .response_body
                                .push_str(&format!("[send error] {err}\n")),
                        }
                        let body = st.tabs[tidx].response_body.clone();
                        st.tabs[tidx].response_details.set_body(&body, true);
                    }
                    if let Some(ui) = ui_weak.upgrade() {
                        sync_active_tab_to_ui(&ui, &st);
                    }
                });
            });
        });
    }

    {
        let state = Arc::clone(&state);
        let sessions = Arc::clone(&sessions);
        let runtime = Arc::clone(&runtime);
        let ui_weak = ui.as_weak();

        ui.on_disconnect_stream(move || {
            let (tab_id, session_id) = {
                let mut st = state.lock().unwrap();
                let Some(tab) = st.current_tab_mut() else {
                    return;
                };
                let Some(sid) = tab.active_session.take() else {
                    return;
                };
                tab.stream_variables = None;
                tab.stream_connected = false;
                tab.response_status = "Disconnected".into();
                (tab.id, sid)
            };
            if let Some(ui) = ui_weak.upgrade() {
                sync_active_tab_to_ui(&ui, &state.lock().unwrap());
                ui.set_status_bar_left("Stream disconnected".into());
            }
            let sessions = Arc::clone(&sessions);
            let _ = tab_id;
            runtime.spawn(async move {
                let _ = sessions
                    .close_session(session_id, Some("disconnected by user".into()))
                    .await;
            });
        });
    }

    // ── Status Bar Toggles & Embedded Console ──────────────────────────
    {
        let ui_weak = ui.as_weak();
        ui.on_toggle_sidebar(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_sidebar_visible(!ui.get_sidebar_visible());
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let console = Arc::clone(&console);
        let ui_weak = ui.as_weak();
        ui.on_toggle_console(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let next_visible = !ui.get_console_visible();
            ui.set_console_visible(next_visible);

            if next_visible {
                let maybe_shell = {
                    let mut st = state.lock().unwrap();
                    if !st.console_started {
                        st.console_started = true;
                        st.shells.get(st.selected_shell_idx).cloned()
                    } else {
                        None
                    }
                };
                if let Some(shell) = maybe_shell {
                    start_shell_into_ui(&console, shell, ui_weak.clone());
                }
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let console = Arc::clone(&console);
        let ui_weak = ui.as_weak();
        ui.on_select_shell(move |shell_label| {
            let shell_label = shell_label.to_string();
            let chosen = {
                let mut st = state.lock().unwrap();
                if let Some(idx) = st.shells.iter().position(|s| s.label == shell_label) {
                    st.selected_shell_idx = idx;
                    st.console_started = true;
                    Some(st.shells[idx].clone())
                } else {
                    None
                }
            };
            if let Some(shell) = chosen {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_selected_shell(shell.label.clone().into());
                    ui.set_console_output("".into());
                    ui.set_console_cursor_row(0);
                    ui.set_console_cursor_col(0);
                    ui.set_console_cursor_visible(false);
                }
                start_shell_into_ui(&console, shell, ui_weak.clone());
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let console = Arc::clone(&console);
        let ui_weak = ui.as_weak();
        ui.on_restart_console(move || {
            let chosen = {
                let mut st = state.lock().unwrap();
                st.console_started = true;
                st.shells.get(st.selected_shell_idx).cloned()
            };
            if let Some(shell) = chosen {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_console_output("".into());
                    ui.set_console_cursor_row(0);
                    ui.set_console_cursor_col(0);
                    ui.set_console_cursor_visible(false);
                }
                start_shell_into_ui(&console, shell, ui_weak.clone());
            }
        });
    }

    {
        let console = Arc::clone(&console);
        ui.on_clear_console(move || console.lock().unwrap().clear());
    }
    {
        let console = Arc::clone(&console);
        ui.on_resize_console(move |cols, rows| console.lock().unwrap().resize(cols, rows));
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_console_input(move |text, paste| {
            let data = if paste {
                let Ok(text) = arboard::Clipboard::new().and_then(|mut c| c.get_text()) else {
                    return;
                };
                // Pasting must not implicitly submit commands.
                text.replace(char::is_control, " ")
            } else {
                // Slint also reports modifier presses and unmapped function keys as text.
                if matches!(
                    text.chars().next(),
                    Some('\u{10}'..='\u{19}' | '\u{f700}'..='\u{f8ff}')
                ) {
                    return;
                }
                text.to_string()
            };
            if let Err(error) = console.lock().unwrap().input(data)
                && let Some(ui) = ui_weak.upgrade()
            {
                ui.set_status_bar_left(error.into());
            }
        });
    }

    // ── Response Body Fold Callbacks ───────────────────────────────────
    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_toggle_response_fold(move |source_line| {
            let mut st = state.lock().unwrap();
            if source_line >= 0
                && let Some(tab) = st.current_tab_mut()
            {
                tab.response_details.toggle_fold(source_line as usize);
                if let Some(ui) = ui_weak.upgrade() {
                    tab.response_details.sync(&ui, &tab.response_body);
                }
            }
        });
    }
    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_collapse_all_response(move || {
            let mut st = state.lock().unwrap();
            if let Some(tab) = st.current_tab_mut() {
                tab.response_details.collapse_all();
                if let Some(ui) = ui_weak.upgrade() {
                    tab.response_details.sync(&ui, &tab.response_body);
                }
            }
        });
    }
    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_expand_all_response(move || {
            let mut st = state.lock().unwrap();
            if let Some(tab) = st.current_tab_mut() {
                tab.response_details.expand_all();
                if let Some(ui) = ui_weak.upgrade() {
                    tab.response_details.sync(&ui, &tab.response_body);
                }
            }
        });
    }

    // ── Plugin-Owned View Callbacks ────────────────────────────────────
}

fn bind_preferences_callbacks(
    ui: &AppWindow,
    log_controller: LogController,
    workspaces: Arc<WorkspaceManager>,
    state: Arc<Mutex<AppState>>,
) {
    let prefs_path = Arc::new(UserPreferences::default_path());
    let prefs = Arc::new(Mutex::new(UserPreferences::load_from(&prefs_path)));
    let log_controller = Arc::new(log_controller);

    {
        let p = prefs.lock().unwrap();
        ui.set_pref_default_timeout_ms(p.default_timeout_ms.to_string().into());
        ui.set_pref_auto_save_workspace(p.auto_save_workspace);
        ui.set_pref_restore_tabs(p.restore_tabs_on_startup);
        ui.set_workspaces_path(p.workspaces_dir.clone().into());
        ui.set_pref_profiling_enabled(p.profiling_enabled);
        ui.set_pref_logging_enabled(p.logging_enabled);
        ui.set_pref_log_file_path(p.log_file_path.clone().into());
        ui.set_pref_log_level(p.log_level.clone().into());
        ui.set_pref_theme_mode(p.theme_mode.clone().into());
        ui.set_pref_editor_font_size(p.editor_font_size.clone().into());

        match log_controller.apply(p.logging_enabled, &p.log_file_path, &p.log_level) {
            Ok(msg) => {
                ui.set_pref_logging_status(msg.into());
                ui.set_pref_logging_status_ok(true);
            }
            Err(err) => {
                ui.set_pref_logging_status(err.into());
                ui.set_pref_logging_status_ok(false);
            }
        }
    }

    {
        let ui_weak = ui.as_weak();
        ui.on_toggle_preferences(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_preferences_open(!ui.get_preferences_open());
            }
        });
    }

    {
        let prefs = Arc::clone(&prefs);
        let path = Arc::clone(&prefs_path);
        let ui_weak = ui.as_weak();
        ui.on_pref_default_timeout_changed(move |val| {
            if let Ok(ms) = val.trim().parse::<u64>() {
                let mut p = prefs.lock().unwrap();
                p.default_timeout_ms = ms;
                let _ = p.save_to(&path);
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_pref_default_timeout_ms(ms.to_string().into());
                }
            }
        });
    }

    {
        let prefs = Arc::clone(&prefs);
        let path = Arc::clone(&prefs_path);
        let ui_weak = ui.as_weak();
        ui.on_pref_auto_save_changed(move |checked| {
            let mut p = prefs.lock().unwrap();
            p.auto_save_workspace = checked;
            let _ = p.save_to(&path);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_pref_auto_save_workspace(checked);
            }
        });
    }

    {
        let prefs = Arc::clone(&prefs);
        let path = Arc::clone(&prefs_path);
        let ui_weak = ui.as_weak();
        ui.on_pref_restore_tabs_changed(move |checked| {
            let mut p = prefs.lock().unwrap();
            p.restore_tabs_on_startup = checked;
            let _ = p.save_to(&path);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_pref_restore_tabs(checked);
            }
        });
    }


    {
        let prefs = Arc::clone(&prefs);
        let path = Arc::clone(&prefs_path);
        let workspaces = Arc::clone(&workspaces);
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_pref_workspaces_path_changed(move |val| {
            let new_dir = val.trim().to_string();
            if new_dir.is_empty() {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_workspaces_status("Workspace directory cannot be empty.".into());
                }
                return;
            }
            match workspaces.set_storage_dir(&new_dir) {
                Ok(loaded_count) => {
                    {
                        let mut p = prefs.lock().unwrap();
                        p.workspaces_dir = new_dir.clone();
                        let _ = p.save_to(&path);
                    }
                    let ws = ensure_default_workspace(&workspaces);
                    let ws_id = ws.id;
                    let mut st = state.lock().unwrap();
                    st.switch_to_workspace(ws, false);
                    persist_last_workspace_id(ws_id);
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_workspaces_path(new_dir.clone().into());
                        ui.set_workspaces_status(
                            format!("Loaded {loaded_count} workspace(s) from {new_dir}").into(),
                        );
                        sync_workspace_list_to_ui(&ui, &workspaces, &st.workspace_snapshot.name);
                        sync_workspace_to_ui(&ui, &workspaces, &st);
                        sync_history_to_ui(&ui, &st);
                        sync_tabs_to_ui(&ui, &st);
                        sync_active_tab_to_ui(&ui, &st);
                    }
                    tracing::info!(dir = %new_dir, loaded = loaded_count, "Updated workspaces directory");
                }
                Err(err) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_workspaces_status(format!("Failed to set directory: {err}").into());
                    }
                }
            }
        });
    }

    {
        let prefs = Arc::clone(&prefs);
        let path = Arc::clone(&prefs_path);
        let ui_weak = ui.as_weak();
        ui.on_pref_profiling_enabled_changed(move |enabled| {
            {
                let mut p = prefs.lock().unwrap();
                p.profiling_enabled = enabled;
                let _ = p.save_to(&path);
            }
            tracing::info!(enabled, "Updated kernel profiling preference");
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_pref_profiling_enabled(enabled);
                let msg = if enabled {
                    if cfg!(feature = "profiling") {
                        "Kernel profiling enabled"
                    } else {
                        "Profiling saved (build with --features profiling to collect OS metrics)"
                    }
                } else {
                    "Kernel profiling disabled"
                };
                ui.set_status_bar_left(msg.into());
            }
        });
    }

    {
        let prefs = Arc::clone(&prefs);
        let path = Arc::clone(&prefs_path);
        let logger = Arc::clone(&log_controller);
        let ui_weak = ui.as_weak();
        ui.on_pref_logging_enabled_changed(move |enabled| {
            let (file_path, level) = {
                let mut p = prefs.lock().unwrap();
                p.logging_enabled = enabled;
                let _ = p.save_to(&path);
                (p.log_file_path.clone(), p.log_level.clone())
            };
            let res = logger.apply(enabled, &file_path, &level);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_pref_logging_enabled(enabled);
                match res {
                    Ok(msg) => {
                        ui.set_pref_logging_status(msg.into());
                        ui.set_pref_logging_status_ok(true);
                    }
                    Err(err) => {
                        ui.set_pref_logging_status(err.into());
                        ui.set_pref_logging_status_ok(false);
                    }
                }
            }
        });
    }

    {
        let prefs = Arc::clone(&prefs);
        let path = Arc::clone(&prefs_path);
        let logger = Arc::clone(&log_controller);
        let ui_weak = ui.as_weak();
        ui.on_pref_log_file_path_changed(move |val| {
            let file_path = val.to_string();
            let (enabled, level) = {
                let mut p = prefs.lock().unwrap();
                p.log_file_path = file_path.clone();
                let _ = p.save_to(&path);
                (p.logging_enabled, p.log_level.clone())
            };
            let res = logger.apply(enabled, &file_path, &level);
            if let Some(ui) = ui_weak.upgrade() {
                match res {
                    Ok(msg) => {
                        ui.set_pref_logging_status(msg.into());
                        ui.set_pref_logging_status_ok(true);
                    }
                    Err(err) => {
                        ui.set_pref_logging_status(err.into());
                        ui.set_pref_logging_status_ok(false);
                    }
                }
            }
        });
    }

    {
        let prefs = Arc::clone(&prefs);
        let path = Arc::clone(&prefs_path);
        let logger = Arc::clone(&log_controller);
        let ui_weak = ui.as_weak();
        ui.on_pref_log_level_changed(move |val| {
            let level = val.to_string();
            let (enabled, file_path) = {
                let mut p = prefs.lock().unwrap();
                p.log_level = level.clone();
                let _ = p.save_to(&path);
                (p.logging_enabled, p.log_file_path.clone())
            };
            let res = logger.apply(enabled, &file_path, &level);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_pref_log_level(val);
                match res {
                    Ok(msg) => {
                        ui.set_pref_logging_status(msg.into());
                        ui.set_pref_logging_status_ok(true);
                    }
                    Err(err) => {
                        ui.set_pref_logging_status(err.into());
                        ui.set_pref_logging_status_ok(false);
                    }
                }
            }
        });
    }

    {
        let prefs = Arc::clone(&prefs);
        let path = Arc::clone(&prefs_path);
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_pref_theme_mode_changed(move |val| {
            let theme = GlobalTheme::parse(&val);
            {
                let mut p = prefs.lock().unwrap();
                p.theme_mode = val.to_string();
                let _ = p.save_to(&path);
            }
            let mut st = state.lock().unwrap();
            st.global_theme = theme;
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_pref_theme_mode(val);
                apply_global_theme_to_ui(&ui, theme.palette());
                sync_active_tab_to_ui(&ui, &st);
            }
        });
    }

    {
        let prefs = Arc::clone(&prefs);
        let path = Arc::clone(&prefs_path);
        let ui_weak = ui.as_weak();
        ui.on_pref_editor_font_size_changed(move |val| {
            let mut p = prefs.lock().unwrap();
            p.editor_font_size = val.to_string();
            let _ = p.save_to(&path);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_pref_editor_font_size(val);
            }
        });
    }
}

fn start_shell_into_ui(
    console: &Arc<Mutex<EmbeddedConsole>>,
    shell: ShellInfo,
    ui_weak: slint::Weak<AppWindow>,
) {
    let current = Arc::downgrade(console);
    let window = ui_weak.upgrade();
    let mut con = console.lock().unwrap();
    con.generation += 1;
    let generation = con.generation;
    con.start(shell, move |snapshot| {
        let ui_weak = ui_weak.clone();
        let current = current.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(console) = current.upgrade()
                && console.lock().unwrap().generation == generation
                && let Some(ui) = ui_weak.upgrade()
            {
                ui.set_console_output(snapshot.text.into());
                ui.set_console_cursor_row(snapshot.cursor_row);
                ui.set_console_cursor_col(snapshot.cursor_col);
                ui.set_console_cursor_visible(snapshot.cursor_visible);
            }
        });
    });
    if let Some(ui) = window {
        con.resize(ui.get_console_cols(), ui.get_console_rows());
    }
}

fn apply_global_theme_to_ui(ui: &AppWindow, palette: ThemePalette) {
    ui.set_theme_bg(palette.bg);
    ui.set_theme_surface(palette.surface);
    ui.set_theme_surface_alt(palette.surface_alt);
    ui.set_theme_card(palette.card);
    ui.set_theme_border(palette.border);
    ui.set_theme_text(palette.text);
    ui.set_theme_text_muted(palette.text_muted);
    ui.set_theme_accent(palette.accent);
    ui.set_theme_accent_bg(palette.accent_bg);
}

fn sync_plugins_to_ui(ui: &AppWindow, state: &AppState) {
    let fallback_accent = state.global_theme.palette().accent;
    let items: Vec<UiPluginItem> = state
        .descriptors
        .iter()
        .map(|d| UiPluginItem {
            id: d.manifest.id.clone().into(),
            name: d.manifest.name.clone().into(),
            version: d.manifest.version.clone().into(),
            category: category_label(&d.manifest.category).into(),
            description: d.manifest.description.clone().into(),
            accent_color: parse_hex_color(&d.manifest.accent_color).unwrap_or(fallback_accent),
        })
        .collect();
    ui.set_plugins(ModelRc::new(VecModel::from(items)));
}

fn sync_workspace_list_to_ui(ui: &AppWindow, workspaces: &WorkspaceManager, active_name: &str) {
    let names: Vec<SharedString> = workspaces
        .list_workspaces()
        .into_iter()
        .map(|s| SharedString::from(s.name))
        .collect();
    let active_idx = names
        .iter()
        .position(|n| n.as_str() == active_name)
        .unwrap_or(0) as i32;
    ui.set_workspace_names(ModelRc::new(VecModel::from(names)));
    ui.set_active_workspace_index(active_idx);
    ui.set_workspace_name(active_name.into());
}

fn sync_workspace_to_ui(ui: &AppWindow, workspaces: &WorkspaceManager, state: &AppState) {
    ui.set_workspace_name(state.workspace_snapshot.name.clone().into());
    match state.default_plugin_index_for_workspace() {
        Some((idx, label)) => {
            ui.set_workspace_default_plugin_index(idx as i32);
            ui.set_workspace_default_plugin_label(label.into());
        }
        None => {
            ui.set_workspace_default_plugin_index(-1);
            ui.set_workspace_default_plugin_label("".into());
        }
    }
    let default_col_color = state.global_theme.palette().text_muted;
    let active_env_color = slint::Color::from_rgb_u8(0x22, 0xc5, 0x5e);
    sync_active_env_to_ui(ui, state);
    let mut entries = Vec::new();
    let mut all_ws: Vec<Workspace> = workspaces
        .list_workspaces()
        .into_iter()
        .filter_map(|s| workspaces.get_workspace(s.id).ok())
        .collect();
    all_ws.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    for ws in all_ws {
        let ws_id_str = ws.id.to_string();
        let ws_expanded = state.expanded_workspaces.contains(&ws.id);
        let ws_active = ws.id == state.active_workspace_id;
        let (ws_badge, ws_badge_color) = match ws.active_environment() {
            Some(env) => (env.name.clone(), active_env_color),
            None => (String::new(), default_col_color),
        };

        entries.push(UiWorkspaceEntry {
            kind: 0,
            node_id: ws_id_str.clone().into(),
            workspace_id: ws_id_str.clone().into(),
            title: ws.name.clone().into(),
            badge: ws_badge.into(),
            badge_color: ws_badge_color,
            expanded: ws_expanded,
            active: ws_active,
            collection_index: -1,
            request_index: -1,
        });

        if !ws_expanded {
            continue;
        }

        // When a workspace has a single collection, place its requests directly
        // under the workspace root instead of showing an extra folder level.
        if ws.collections.len() == 1 {
            let col = &ws.collections[0];
            for (r_idx, req) in col.requests.iter().enumerate() {
                entries.push(UiWorkspaceEntry {
                    kind: 2,
                    node_id: req.id.to_string().into(),
                    workspace_id: ws_id_str.clone().into(),
                    title: req.name.clone().into(),
                    badge: state.badge_for(&req.plugin_id).into(),
                    badge_color: state.accent_color_for(&req.plugin_id),
                    expanded: false,
                    active: ws_active,
                    collection_index: 0,
                    request_index: r_idx as i32,
                });
            }
            continue;
        }

        for (c_idx, col) in ws.collections.iter().enumerate() {
            let col_expanded = state.expanded_collections.contains(&col.id);
            entries.push(UiWorkspaceEntry {
                kind: 1,
                node_id: col.id.to_string().into(),
                workspace_id: ws_id_str.clone().into(),
                title: col.name.clone().into(),
                badge: "".into(),
                badge_color: default_col_color,
                expanded: col_expanded,
                active: ws_active,
                collection_index: c_idx as i32,
                request_index: -1,
            });

            if !col_expanded {
                continue;
            }

            for (r_idx, req) in col.requests.iter().enumerate() {
                entries.push(UiWorkspaceEntry {
                    kind: 2,
                    node_id: req.id.to_string().into(),
                    workspace_id: ws_id_str.clone().into(),
                    title: req.name.clone().into(),
                    badge: state.badge_for(&req.plugin_id).into(),
                    badge_color: state.accent_color_for(&req.plugin_id),
                    expanded: false,
                    active: ws_active,
                    collection_index: c_idx as i32,
                    request_index: r_idx as i32,
                });
            }
        }
    }
    ui.set_workspace_entries(ModelRc::new(VecModel::from(entries)));
}

fn sync_history_to_ui(ui: &AppWindow, state: &AppState) {
    let items: Vec<UiHistoryItem> = state
        .history
        .iter()
        .map(|h| UiHistoryItem {
            title: h.title.clone().into(),
            badge: h.badge.clone().into(),
            badge_color: state.accent_color_for(&h.plugin_id),
            status: h.status.clone().into(),
            ok: h.ok,
            meta: h.meta.clone().into(),
        })
        .collect();
    ui.set_history_items(ModelRc::new(VecModel::from(items)));
}

fn sync_tabs_to_ui(ui: &AppWindow, state: &AppState) {
    let items: Vec<UiRequestTab> = state
        .tabs
        .iter()
        .map(|t| UiRequestTab {
            title: t.title.clone().into(),
            badge: state.badge_for(&t.plugin_id).into(),
            badge_color: state.accent_color_for(&t.plugin_id),
            dirty: t.dirty,
        })
        .collect();
    ui.set_tabs(ModelRc::new(VecModel::from(items)));
    ui.set_active_tab_index(state.active_tab as i32);
}

fn sync_shells_to_ui(ui: &AppWindow, state: &AppState) {
    let names: Vec<SharedString> = state
        .shells
        .iter()
        .map(|s| SharedString::from(s.label.as_str()))
        .collect();
    ui.set_available_shells(ModelRc::new(VecModel::from(names)));
    if let Some(first) = state.shells.get(state.selected_shell_idx) {
        ui.set_selected_shell(first.label.clone().into());
    }
}

fn sync_active_tab_to_ui(ui: &AppWindow, state: &AppState) {
    let stream_variables = state.current_tab().and_then(|tab| tab.stream_variables.clone());
    ui.on_detect_stream_variable(move |_, _, text| {
        detect_variable_status(text.as_str(), stream_variables.as_deref())
    });
    let Some(tab) = state.current_tab() else {
        ui.set_external_editor_tab_id(SharedString::default());
        ui.set_external_editor(Default::default());
        ui.set_external_editor_error(SharedString::default());
        return;
    };

    ui.set_active_request_name(tab.title.clone().into());
    ui.set_is_loading(tab.is_loading);
    ui.set_stream_connected(tab.stream_connected);
    ui.set_response_status(tab.response_status.clone().into());
    ui.set_response_ok(tab.response_ok);
    ui.set_response_meta(tab.response_meta.clone().into());
    ui.set_response_body(tab.response_body.clone().into());
    tab.response_details.sync(ui, &tab.response_body);

    if let Some(desc) = state.descriptor_for(&tab.plugin_id) {
        // Resolve effective theme for THIS plugin only (global + optional plugin override)
        let plugin_palette = state
            .global_theme
            .palette()
            .with_plugin_override(desc.ui_definition.theme_override.as_ref());
        ui.set_plugin_theme_surface(plugin_palette.surface);
        ui.set_plugin_theme_surface_alt(plugin_palette.surface_alt);
        ui.set_plugin_theme_card(plugin_palette.card);
        ui.set_plugin_theme_border(plugin_palette.border);
        ui.set_plugin_theme_text(plugin_palette.text);
        ui.set_plugin_theme_text_muted(plugin_palette.text_muted);
        ui.set_plugin_theme_accent(plugin_palette.accent);
        ui.set_plugin_theme_accent_bg(plugin_palette.accent_bg);
        ui.set_active_plugin_accent(state.accent_color_for(&tab.plugin_id));

        ui.set_active_plugin_name(desc.manifest.name.clone().into());
        ui.set_active_plugin_badge(category_label(&desc.manifest.category).into());
        let interactive = desc.ui_definition.interactive_editor.as_ref();
        ui.set_details_label(interactive.map_or("Details", |editor| editor.details_label.as_str()).into());
        ui.set_count_response_fields(interactive.is_some_and(|editor| editor.count_details));
        ui.set_dump_note(interactive.map_or("Plugin metadata and payload", |editor| editor.dump_note.as_str()).into());

        let tab_id: SharedString = tab.id.to_string().into();
        if ui.get_external_editor_tab_id() != tab_id
            && let Some(plugin) = state.registry.get(&tab.plugin_id)
        {
            ui.on_sync_external_editor(|| {});
            ui.set_has_interactive_editor(interactive.is_some());
            ui.set_external_editor_tab_id(tab_id.clone());
            crate::external_editor::mount(
                ui,
                tab_id,
                &desc.ui_definition,
                sipa_plugin_sdk::ui::EditorUpdate {
                    request: tab.request.clone(),
                    draft: tab.editor_draft.clone(),
                    event: None,
                },
                plugin,
                state.runtime.clone(),
            );
        }
    }
    ui.invoke_sync_external_editor();
}

fn env_items_for_workspace(ws: &Workspace) -> Vec<UiEnvironmentItem> {
    ws.environments
        .iter()
        .map(|env| UiEnvironmentItem {
            id: env.id.to_string().into(),
            name: env.name.clone().into(),
            var_count: env.variables.len() as i32,
            active: ws.active_environment_id == Some(env.id),
        })
        .collect()
}

fn sync_active_env_to_ui(ui: &AppWindow, state: &AppState) {
    let variables = state.workspace_snapshot.active_variables().cloned();
    ui.on_detect_env_variable(move |_rev, text| {
        detect_variable_status(text.as_str(), variables.as_ref())
    });
    let active_name = state
        .workspace_snapshot
        .active_environment()
        .map(|e| e.name.clone())
        .unwrap_or_default();
    ui.set_active_env_name(active_name.into());
    let items = env_items_for_workspace(&state.workspace_snapshot);
    ui.set_active_workspace_environments(ModelRc::new(VecModel::from(items)));
    ui.set_env_revision(ui.get_env_revision().wrapping_add(1));
    ui.invoke_sync_external_editor();
}

fn vars_from_env(env: &WorkspaceEnvironment) -> Vec<(String, String)> {
    env.variables
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn sync_env_modal_vars_model(ui: &AppWindow, vars: &[(String, String)]) {
    let rows: Vec<UiEnvironmentVariable> = vars
        .iter()
        .map(|(k, v)| UiEnvironmentVariable {
            key: k.clone().into(),
            value: v.clone().into(),
        })
        .collect();
    ui.set_env_modal_variables(ModelRc::new(VecModel::from(rows)));
}

fn sync_env_modal_to_ui(
    ui: &AppWindow,
    workspaces: &WorkspaceManager,
    state: &mut AppState,
    sync_name: bool,
    sync_vars_model: bool,
) {
    let Some(ws_id) = state.env_modal_workspace_id else {
        return;
    };
    let Ok(ws) = workspaces.get_workspace(ws_id) else {
        return;
    };

    if state
        .env_modal_selected_env_id
        .is_none_or(|id| !ws.environments.iter().any(|e| e.id == id))
    {
        state.env_modal_selected_env_id = ws
            .active_environment_id
            .filter(|id| ws.environments.iter().any(|e| e.id == *id))
            .or_else(|| ws.environments.first().map(|e| e.id));
    }

    ui.set_env_modal_workspace_name(ws.name.clone().into());
    ui.set_env_modal_environments(ModelRc::new(VecModel::from(env_items_for_workspace(&ws))));

    if let Some(env_id) = state.env_modal_selected_env_id
        && let Some(env) = ws.environments.iter().find(|e| e.id == env_id)
    {
        let is_active = ws.active_environment_id == Some(env.id);
        ui.set_env_modal_selected_id(env.id.to_string().into());
        if sync_name {
            ui.set_env_modal_selected_name(env.name.clone().into());
        }
        ui.set_env_modal_selected_active(is_active);
        if sync_vars_model {
            sync_env_modal_vars_model(ui, &state.env_modal_vars);
        }
        let status = if is_active {
            format!("{} variable(s) · Active", env.variables.len())
        } else {
            format!("{} variable(s)", env.variables.len())
        };
        ui.set_env_modal_status(status.into());
    } else {
        ui.set_env_modal_selected_id("".into());
        if sync_name {
            ui.set_env_modal_selected_name("".into());
        }
        ui.set_env_modal_selected_active(false);
        if sync_vars_model {
            state.env_modal_vars.clear();
            sync_env_modal_vars_model(ui, &[]);
        }
        ui.set_env_modal_status("No environments in this workspace".into());
    }
}

fn persist_env_modal_vars(
    workspaces: &WorkspaceManager,
    state: &mut AppState,
) -> Result<(), String> {
    let ws_id = state.env_modal_workspace_id.ok_or("No workspace selected")?;
    let env_id = state
        .env_modal_selected_env_id
        .ok_or("No environment selected")?;
    let ws = workspaces.get_workspace(ws_id).map_err(|err| err.to_string())?;
    let existing = ws
        .environments
        .iter()
        .find(|e| e.id == env_id)
        .ok_or("Environment no longer exists")?;
    let mut map = BTreeMap::new();
    for (k, v) in &state.env_modal_vars {
        let key = k.trim();
        if !key.is_empty() && map.insert(key.to_owned(), v.clone()).is_some() {
            return Err(format!("Variable name '{key}' is already in use"));
        }
    }
    if map == existing.variables {
        return Ok(());
    }
    workspaces
        .update_environment(ws_id, env_id, &existing.name, map)
        .map_err(|err| err.to_string())?;
    if state.active_workspace_id == ws_id {
        state.workspace_snapshot = workspaces.get_workspace(ws_id).map_err(|err| err.to_string())?;
    }
    Ok(())
}

fn apply_env_modal_vars(
    ui: &AppWindow,
    workspaces: &WorkspaceManager,
    state: &mut AppState,
    sync_rows: bool,
) {
    if sync_rows {
        sync_env_modal_vars_model(ui, &state.env_modal_vars);
    }
    match persist_env_modal_vars(workspaces, state) {
        Ok(()) => {
            sync_env_modal_to_ui(ui, workspaces, state, false, false);
            sync_active_env_to_ui(ui, state);
        }
        Err(err) => ui.set_env_modal_status(format!("Variables were not saved. {err}").into()),
    }
}

fn resolve_app_shortcut(
    text: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
    is_macos: bool,
) -> i32 {
    let is_modifier_only = text.chars().all(|c| ('\u{e000}'..='\u{f8ff}').contains(&c));
    if text.is_empty() || is_modifier_only {
        return 0;
    }

    if ctrl && alt && !meta && !shift {
        if text.eq_ignore_ascii_case("e") || (is_macos && (text == "´" || text == "\u{0301}")) {
            return 6;
        }
        if text.eq_ignore_ascii_case("n") || (is_macos && (text == "˜" || text == "\u{02dc}")) {
            return 8;
        }
        if text.eq_ignore_ascii_case("s") || (is_macos && text == "ß") {
            return 12;
        }
    }
    if ctrl && !alt && !meta {
        if text == "`" || text == "~" {
            return 5;
        }
        if text == "?" || text == "/" {
            return 13;
        }
        if !shift {
            if text.eq_ignore_ascii_case("s") {
                return 1;
            }
            if text.eq_ignore_ascii_case("n") {
                return 2;
            }
            if text.eq_ignore_ascii_case("b") {
                return 3;
            }
            if text == "," {
                return 4;
            }
            if text.eq_ignore_ascii_case("d") {
                return 7;
            }
            if text.eq_ignore_ascii_case("w") {
                return 9;
            }
            if text.eq_ignore_ascii_case("l") {
                return 10;
            }
            if text == "\n" || text == "\r" {
                return 11;
            }
        }
    }
    if is_macos && !ctrl && !alt && meta && (text == "`" || text == "~") {
        return 5;
    }

    0
}

fn bind_environment_callbacks(
    ui: &AppWindow,
    workspaces: Arc<WorkspaceManager>,
    state: Arc<Mutex<AppState>>,
) {
    ui.on_resolve_shortcut(move |text, ctrl, alt, shift, meta| {
        resolve_app_shortcut(
            text.as_str(),
            ctrl,
            alt,
            shift,
            meta,
            cfg!(target_os = "macos"),
        )
    });

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_open_workspace_environments(move |raw_ws_id| {
            let mut st = state.lock().unwrap();
            let ws_id = if raw_ws_id.trim().is_empty() {
                st.active_workspace_id
            } else if let Ok(id) = Uuid::parse_str(raw_ws_id.as_str()) {
                id
            } else {
                return;
            };
            let Ok(ws) = workspaces.get_workspace(ws_id) else {
                return;
            };
            let selected = ws
                .active_environment_id
                .filter(|id| ws.environments.iter().any(|e| e.id == *id))
                .or_else(|| ws.environments.first().map(|e| e.id));
            st.env_modal_workspace_id = Some(ws_id);
            st.env_modal_selected_env_id = selected;
            st.env_modal_vars = selected
                .and_then(|id| ws.environments.iter().find(|e| e.id == id))
                .map(vars_from_env)
                .unwrap_or_default();
            if let Some(ui) = ui_weak.upgrade() {
                sync_env_modal_to_ui(&ui, &workspaces, &mut st, true, true);
                ui.set_env_modal_open(true);
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_switch_active_workspace_environment(move |raw_env_id| {
            let env_id = if raw_env_id.trim().is_empty() {
                None
            } else if let Ok(id) = Uuid::parse_str(raw_env_id.as_str()) {
                Some(id)
            } else {
                return;
            };
            let mut st = state.lock().unwrap();
            let ws_id = st.active_workspace_id;
            let updated = match workspaces.set_active_environment(ws_id, env_id) {
                Ok(updated) => updated,
                Err(err) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_status_bar_left(format!("Environment change failed. {err}").into());
                    }
                    return;
                }
            };
            let msg = match updated.active_environment() {
                Some(env) => format!("Active environment: {}", env.name),
                None => "No active environment".into(),
            };
            st.workspace_snapshot = updated;
            if let Some(ui) = ui_weak.upgrade() {
                sync_workspace_to_ui(&ui, &workspaces, &st);
                ui.set_status_bar_left(msg.into());
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_env_create(move |raw_name| {
            let mut st = state.lock().unwrap();
            let Some(ws_id) = st.env_modal_workspace_id else {
                return;
            };
            let Ok(ws) = workspaces.get_workspace(ws_id) else {
                return;
            };
            let trimmed = raw_name.trim();
            let name = if trimmed.is_empty() {
                format!("Environment {}", ws.environments.len() + 1)
            } else {
                trimmed.to_owned()
            };
            let created = match workspaces.add_environment(ws_id, WorkspaceEnvironment::new(&name)) {
                Ok(created) => created,
                Err(err) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_env_modal_status(format!("Create failed. {err}").into());
                    }
                    return;
                }
            };
            if st.active_workspace_id == ws_id
                && let Ok(refreshed) = workspaces.get_workspace(ws_id)
            {
                st.workspace_snapshot = refreshed;
            }
            st.env_modal_selected_env_id = Some(created.id);
            st.env_modal_vars = vec![(String::new(), String::new())];
            if let Some(ui) = ui_weak.upgrade() {
                sync_env_modal_to_ui(&ui, &workspaces, &mut st, true, true);
                sync_workspace_to_ui(&ui, &workspaces, &st);
                ui.set_status_bar_left(format!("Created environment '{name}'").into());
            }
            tracing::info!(workspace_id = %ws_id, environment = %name, "Created environment");
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_env_select(move |raw_env_id| {
            let Ok(env_id) = Uuid::parse_str(raw_env_id.as_str()) else {
                return;
            };
            let mut st = state.lock().unwrap();
            let Some(ws_id) = st.env_modal_workspace_id else {
                return;
            };
            let Ok(ws) = workspaces.get_workspace(ws_id) else {
                return;
            };
            let Some(env) = ws.environments.iter().find(|e| e.id == env_id) else {
                return;
            };
            st.env_modal_selected_env_id = Some(env_id);
            st.env_modal_vars = vars_from_env(env);
            if let Some(ui) = ui_weak.upgrade() {
                sync_env_modal_to_ui(&ui, &workspaces, &mut st, true, true);
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_env_set_active(move |raw_env_id| {
            let env_id = if raw_env_id.trim().is_empty() {
                None
            } else if let Ok(id) = Uuid::parse_str(raw_env_id.as_str()) {
                Some(id)
            } else {
                return;
            };
            let mut st = state.lock().unwrap();
            let Some(ws_id) = st.env_modal_workspace_id else {
                return;
            };
            let updated = match workspaces.set_active_environment(ws_id, env_id) {
                Ok(updated) => updated,
                Err(err) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_env_modal_status(format!("Environment change failed. {err}").into());
                    }
                    return;
                }
            };
            if st.active_workspace_id == ws_id {
                st.workspace_snapshot = updated;
            }
            if let Some(ui) = ui_weak.upgrade() {
                sync_env_modal_to_ui(&ui, &workspaces, &mut st, false, false);
                sync_workspace_to_ui(&ui, &workspaces, &st);
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_env_rename(move |raw_env_id, raw_name| {
            let trimmed = raw_name.trim();
            if trimmed.is_empty() {
                return;
            }
            let Ok(env_id) = Uuid::parse_str(raw_env_id.as_str()) else {
                return;
            };
            let mut st = state.lock().unwrap();
            let ws_id = if st.env_modal_workspace_id.is_some()
                && ui_weak
                    .upgrade()
                    .is_some_and(|ui| ui.get_env_modal_open())
            {
                st.env_modal_workspace_id.unwrap()
            } else {
                st.active_workspace_id
            };
            if let Ok(ws) = workspaces.get_workspace(ws_id)
                && let Some(existing) = ws.environments.iter().find(|e| e.id == env_id)
            {
                match workspaces.update_environment(ws_id, env_id, trimmed, existing.variables.clone()) {
                    Ok(_) => {
                        if st.active_workspace_id == ws_id
                            && let Ok(refreshed) = workspaces.get_workspace(ws_id)
                        {
                            st.workspace_snapshot = refreshed;
                        }
                        if let Some(ui) = ui_weak.upgrade() {
                            if ui.get_env_modal_open() {
                                sync_env_modal_to_ui(&ui, &workspaces, &mut st, false, false);
                            }
                            sync_workspace_to_ui(&ui, &workspaces, &st);
                        }
                    }
                    Err(err) => {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_env_modal_status(format!("Rename failed. {err}").into());
                        }
                    }
                }
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_env_delete(move |raw_env_id| {
            let Ok(env_id) = Uuid::parse_str(raw_env_id.as_str()) else {
                return;
            };
            let mut st = state.lock().unwrap();
            let Some(ws_id) = st.env_modal_workspace_id else {
                return;
            };
            let updated = match workspaces.delete_environment(ws_id, env_id) {
                Ok(updated) => updated,
                Err(err) => {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_env_modal_status(format!("Delete failed. {err}").into());
                    }
                    return;
                }
            };
            if st.active_workspace_id == ws_id {
                st.workspace_snapshot = updated.clone();
            }
            if st.env_modal_selected_env_id == Some(env_id) {
                let next = updated
                    .active_environment_id
                    .or_else(|| updated.environments.first().map(|e| e.id));
                st.env_modal_selected_env_id = next;
                st.env_modal_vars = next
                    .and_then(|id| updated.environments.iter().find(|e| e.id == id))
                    .map(vars_from_env)
                    .unwrap_or_default();
            }
            if let Some(ui) = ui_weak.upgrade() {
                sync_env_modal_to_ui(&ui, &workspaces, &mut st, true, true);
                sync_workspace_to_ui(&ui, &workspaces, &st);
                ui.set_status_bar_left("Deleted environment".into());
            }
            tracing::info!(workspace_id = %ws_id, environment_id = %env_id, "Deleted environment");
        });
    }

    {
        let state = Arc::clone(&state);
        let ui_weak = ui.as_weak();
        ui.on_env_add_variable(move || {
            let mut st = state.lock().unwrap();
            if st.env_modal_selected_env_id.is_none() {
                return;
            }
            st.env_modal_vars.push((String::new(), String::new()));
            if let Some(ui) = ui_weak.upgrade() {
                sync_env_modal_vars_model(&ui, &st.env_modal_vars);
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_env_edit_variable_key(move |idx, val| {
            let mut st = state.lock().unwrap();
            if let Some(slot) = st.env_modal_vars.get_mut(idx as usize) {
                slot.0 = val.to_string();
                if let Some(ui) = ui_weak.upgrade() {
                    apply_env_modal_vars(&ui, &workspaces, &mut st, false);
                }
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_env_edit_variable_value(move |idx, val| {
            let mut st = state.lock().unwrap();
            if let Some(slot) = st.env_modal_vars.get_mut(idx as usize) {
                slot.1 = val.to_string();
                if let Some(ui) = ui_weak.upgrade() {
                    apply_env_modal_vars(&ui, &workspaces, &mut st, false);
                }
            }
        });
    }

    {
        let state = Arc::clone(&state);
        let workspaces = Arc::clone(&workspaces);
        let ui_weak = ui.as_weak();
        ui.on_env_remove_variable(move |idx| {
            let mut st = state.lock().unwrap();
            let idx = idx as usize;
            if idx < st.env_modal_vars.len() {
                st.env_modal_vars.remove(idx);
                if let Some(ui) = ui_weak.upgrade() {
                    apply_env_modal_vars(&ui, &workspaces, &mut st, true);
                }
            }
        });
    }
}

fn category_label(category: &PluginCategory) -> String {
    match category {
        PluginCategory::Http => "HTTP".into(),
        PluginCategory::WebSocket => "WS".into(),
        PluginCategory::Rpc => "RPC".into(),
        PluginCategory::Messaging => "MSG".into(),
        PluginCategory::Database => "DB".into(),
        PluginCategory::Ai => "AI".into(),
        PluginCategory::Custom(s) => s.to_uppercase(),
    }
}

#[cfg(test)]
mod response_tests {
    use super::*;

    #[test]
    fn details_preserve_protocol_specific_fields() {
        assert!(
            ResponseDetails::from_fields(&BTreeMap::new())
                .fields
                .is_empty()
        );
        let fields = BTreeMap::from([
            ("path".into(), "/service/Call".into()),
            ("metadata.trace-id".into(), "a\nb".into()),
        ]);
        let details = ResponseDetails::from_fields(&fields);
        assert_eq!(details.fields.len(), 3);
        assert_eq!(
            details.raw_fields,
            "trace-id: a\r\ntrace-id: b\r\npath: /service/Call\r\n"
        );
    }

    #[test]
    fn shortcut_resolver_handles_cross_platform_modifiers_and_edge_cases() {
        assert_eq!(resolve_app_shortcut("s", true, false, false, false, false), 1);
        assert_eq!(resolve_app_shortcut("S", true, false, false, false, false), 1);
        assert_eq!(resolve_app_shortcut("s", true, false, true, false, false), 0);
        assert_eq!(resolve_app_shortcut("n", true, false, false, false, false), 2);
        assert_eq!(resolve_app_shortcut("b", true, false, false, false, false), 3);
        assert_eq!(resolve_app_shortcut(",", true, false, false, false, false), 4);
        assert_eq!(resolve_app_shortcut("`", true, false, false, false, false), 5);
        assert_eq!(resolve_app_shortcut("~", true, false, true, false, false), 5);
        assert_eq!(resolve_app_shortcut("`", false, false, false, true, true), 5);
        assert_eq!(resolve_app_shortcut("e", true, true, false, false, false), 6);
        assert_eq!(resolve_app_shortcut("´", true, true, false, false, true), 6);
        assert_eq!(resolve_app_shortcut("d", true, false, false, false, false), 7);
        assert_eq!(resolve_app_shortcut("n", true, true, false, false, false), 8);
        assert_eq!(resolve_app_shortcut("˜", true, true, false, false, true), 8);
        assert_eq!(resolve_app_shortcut("w", true, false, false, false, false), 9);
        assert_eq!(resolve_app_shortcut("l", true, false, false, false, false), 10);
        assert_eq!(resolve_app_shortcut("\n", true, false, false, false, false), 11);
        assert_eq!(resolve_app_shortcut("s", true, true, false, false, false), 12);
        assert_eq!(resolve_app_shortcut("ß", true, true, false, false, true), 12);
        assert_eq!(resolve_app_shortcut("?", true, false, true, false, false), 13);
        assert_eq!(resolve_app_shortcut("/", true, false, false, false, false), 13);
        assert_eq!(resolve_app_shortcut("\u{e000}", true, true, false, false, false), 0);
    }
}

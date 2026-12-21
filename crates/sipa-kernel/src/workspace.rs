use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sipa_plugin_sdk::{FieldValue, PluginRequest, PluginResponse, PluginStream};
use uuid::Uuid;

use crate::error::KernelError;
use crate::registry::PluginRegistry;

/// Current JSON schema version for persisted [`Workspace`] and exported [`Collection`] trees.
pub const WORKSPACE_SCHEMA_VERSION: u32 = 1;

fn default_schema_version() -> u32 {
    WORKSPACE_SCHEMA_VERSION
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A saved request inside a [`Collection`], mapped 1:1 to a single registered plugin
/// (e.g. `"sipa.http"`, `"sipa.websocket"`, `"sipa.grpc"`, `"sipa.mcp"`, `"sipa.kafka"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedRequest {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// The single plugin ID that executes this request.
    pub plugin_id: String,
    /// Full plugin operation, connection, and parameter payload.
    pub request: PluginRequest,
    #[serde(default)]
    pub tags: Vec<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl SavedRequest {
    pub fn new(
        name: impl Into<String>,
        plugin_id: impl Into<String>,
        request: PluginRequest,
    ) -> Self {
        let now = now_ms();
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            description: None,
            plugin_id: plugin_id.into(),
            request,
            tags: Vec::new(),
            created_at_ms: now,
            updated_at_ms: now,
        }
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tags = tags.into_iter().map(Into::into).collect();
        self
    }
}

/// A named set of [`SavedRequest`]s inside a [`Workspace`] supporting requests from any plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Collection {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub requests: Vec<SavedRequest>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl Collection {
    pub fn new(name: impl Into<String>, description: Option<String>) -> Self {
        let now = now_ms();
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            description,
            requests: Vec::new(),
            created_at_ms: now,
            updated_at_ms: now,
        }
    }

    pub fn get_request(&self, request_id: Uuid) -> Option<&SavedRequest> {
        self.requests.iter().find(|r| r.id == request_id)
    }

    pub fn requests_for_plugin(&self, plugin_id: &str) -> Vec<&SavedRequest> {
        self.requests
            .iter()
            .filter(|r| r.plugin_id == plugin_id)
            .collect()
    }
}

/// Inspects `input` for `{{VAR}}` placeholders against `vars`.
/// Returns `0` when none are found, `1` when all exist in `vars`, and `2` when any are undefined.
pub fn detect_variable_status(input: &str, vars: Option<&BTreeMap<String, String>>) -> i32 {
    if !input.contains("{{") {
        return 0;
    }
    let mut found = false;
    let mut all_defined = true;
    let mut rest = input;
    while let Some(start) = rest.find("{{") {
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            break;
        };
        let key = after_open[..end].trim();
        if !key.is_empty() {
            found = true;
            if !vars.is_some_and(|map| map.contains_key(key)) {
                all_defined = false;
            }
        }
        rest = &after_open[end + 2..];
    }
    if !found {
        0
    } else if all_defined {
        1
    } else {
        2
    }
}

/// Replaces `{{VAR}}` placeholders in `input` using `vars` in a single pass.
/// Unmatched placeholders are preserved unchanged.
pub fn interpolate_str(input: &str, vars: &BTreeMap<String, String>) -> String {
    if vars.is_empty() || !input.contains("{{") {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("}}") {
            let key = after_open[..end].trim();
            if !key.is_empty() && let Some(value) = vars.get(key) {
                out.push_str(value);
            } else {
                out.push_str(&rest[start..start + 2 + end + 2]);
            }
            rest = &after_open[end + 2..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

pub fn interpolate_json_value(
    value: &serde_json::Value,
    vars: &BTreeMap<String, String>,
) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => serde_json::Value::String(interpolate_str(s, vars)),
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|v| interpolate_json_value(v, vars))
                .collect(),
        ),
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), interpolate_json_value(v, vars)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Applies `{{VAR}}` substitution to a [`FieldValue`].
fn interpolate_field_value(
    value: &FieldValue,
    vars: &BTreeMap<String, String>,
) -> FieldValue {
    if vars.is_empty() {
        return value.clone();
    }
    match value {
        FieldValue::Text(s) => FieldValue::Text(interpolate_str(s, vars)),
        FieldValue::KeyValues(pairs) => FieldValue::KeyValues(
            pairs
                .iter()
                .map(|(k, v)| (interpolate_str(k, vars), interpolate_str(v, vars)))
                .collect(),
        ),
        FieldValue::Json(v) => FieldValue::Json(interpolate_json_value(v, vars)),
        other => other.clone(),
    }
}

/// Applies `{{VAR}}` substitution across all connection and parameter fields of a [`PluginRequest`].
pub fn interpolate_request(
    request: &PluginRequest,
    vars: &BTreeMap<String, String>,
) -> PluginRequest {
    if vars.is_empty() {
        return request.clone();
    }
    PluginRequest {
        operation_id: request.operation_id.clone(),
        connection: request
            .connection
            .iter()
            .map(|(k, v)| (k.clone(), interpolate_field_value(v, vars)))
            .collect(),
        params: request
            .params
            .iter()
            .map(|(k, v)| (k.clone(), interpolate_field_value(v, vars)))
            .collect(),
    }
}

/// Named set of key-value variables scoped to a [`Workspace`] (e.g. `dev`, `staging`, `prod`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEnvironment {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
}

impl WorkspaceEnvironment {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            variables: BTreeMap::new(),
        }
    }

    pub fn with_variable(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.variables.insert(key.into(), value.into());
        self
    }
}

/// Extensible metadata attached to a [`Workspace`] JSON tree.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WorkspaceMetadata {
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub custom: BTreeMap<String, String>,
}

/// Recorded execution entry stored inside a [`Workspace`]'s history tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceHistoryEntry {
    pub id: Uuid,
    pub timestamp_ms: u64,
    pub plugin_id: String,
    pub operation_id: String,
    pub request_name: String,
    pub status: String,
    pub ok: bool,
    pub elapsed_ms: u64,
    pub size_bytes: usize,
    pub request: PluginRequest,
    #[serde(default)]
    pub response_body: String,
}

impl WorkspaceHistoryEntry {
    pub fn new(
        plugin_id: impl Into<String>,
        request_name: impl Into<String>,
        status: impl Into<String>,
        ok: bool,
        elapsed_ms: u64,
        size_bytes: usize,
        request: PluginRequest,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            timestamp_ms: now_ms(),
            plugin_id: plugin_id.into(),
            operation_id: request.operation_id.clone(),
            request_name: request_name.into(),
            status: status.into(),
            ok,
            elapsed_ms,
            size_bytes,
            request,
            response_body: String::new(),
        }
    }

    pub fn with_response_body(mut self, response_body: impl Into<String>) -> Self {
        self.response_body = response_body.into();
        self
    }
}

/// Portable JSON envelope returned by [`WorkspaceManager::export_collection_json`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectionExport {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub exported_at_ms: u64,
    pub workspace_name: String,
    pub collection: Collection,
}

/// Lightweight summary of a [`Workspace`] for listing in the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSummary {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub collection_count: usize,
    pub request_count: usize,
    pub updated_at_ms: u64,
}

/// A versioned JSON tree representing a workspace: schema version, metadata,
/// collections of requests, execution history, and environments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub default_type: Option<String>,
    #[serde(default)]
    pub metadata: WorkspaceMetadata,
    #[serde(default)]
    pub collections: Vec<Collection>,
    #[serde(default)]
    pub history: Vec<WorkspaceHistoryEntry>,
    #[serde(default)]
    pub environments: Vec<WorkspaceEnvironment>,
    #[serde(default)]
    pub active_environment_id: Option<Uuid>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl Workspace {
    pub fn new(name: impl Into<String>, description: Option<String>) -> Self {
        let now = now_ms();
        Self {
            schema_version: WORKSPACE_SCHEMA_VERSION,
            id: Uuid::new_v4(),
            name: name.into(),
            description,
            default_type: None,
            metadata: WorkspaceMetadata::default(),
            collections: Vec::new(),
            history: Vec::new(),
            environments: Vec::new(),
            active_environment_id: None,
            created_at_ms: now,
            updated_at_ms: now,
        }
    }

    pub fn total_requests(&self) -> usize {
        self.collections.iter().map(|c| c.requests.len()).sum()
    }

    pub fn summary(&self) -> WorkspaceSummary {
        WorkspaceSummary {
            id: self.id,
            name: self.name.clone(),
            description: self.description.clone(),
            collection_count: self.collections.len(),
            request_count: self.total_requests(),
            updated_at_ms: self.updated_at_ms,
        }
    }

    pub fn get_collection(&self, collection_id: Uuid) -> Option<&Collection> {
        self.collections.iter().find(|c| c.id == collection_id)
    }

    pub fn active_environment(&self) -> Option<&WorkspaceEnvironment> {
        let active_id = self.active_environment_id?;
        self.environments.iter().find(|e| e.id == active_id)
    }

    pub fn active_variables(&self) -> Option<&BTreeMap<String, String>> {
        self.active_environment().map(|e| &e.variables)
    }

    pub fn requests_for_plugin(&self, plugin_id: &str) -> Vec<&SavedRequest> {
        self.collections
            .iter()
            .flat_map(|c| c.requests_for_plugin(plugin_id))
            .collect()
    }
}

/// Kernel manager for `Workspace -> Collection -> SavedRequest (1:1 plugin)` persistence
/// and execution through [`PluginRegistry`].
#[derive(Default)]
pub struct WorkspaceManager {
    workspaces: RwLock<BTreeMap<Uuid, Workspace>>,
    storage_dir: RwLock<Option<PathBuf>>,
}

impl WorkspaceManager {
    /// Creates an in-memory [`WorkspaceManager`] without disk persistence.
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Creates a [`WorkspaceManager`] backed by JSON files in `storage_dir`
    /// (`<storage_dir>/<workspace_id>.json`) and loads any existing workspaces.
    pub fn with_storage_dir(storage_dir: impl Into<PathBuf>) -> Result<Self, KernelError> {
        let dir = storage_dir.into();
        let manager = Self {
            workspaces: RwLock::new(BTreeMap::new()),
            storage_dir: RwLock::new(Some(dir)),
        };
        manager.load_from_disk()?;
        Ok(manager)
    }

    pub fn storage_dir(&self) -> Option<PathBuf> {
        self.storage_dir
            .read()
            .expect("storage_dir lock poisoned")
            .clone()
    }

    /// Updates the backing workspace directory at runtime and reloads all `*.json`
    /// workspace trees from the new location.
    pub fn set_storage_dir(&self, new_dir: impl Into<PathBuf>) -> Result<usize, KernelError> {
        let dir = new_dir.into();
        std::fs::create_dir_all(&dir)?;
        *self
            .storage_dir
            .write()
            .expect("storage_dir lock poisoned") = Some(dir);
        self.workspaces
            .write()
            .expect("workspace manager lock poisoned")
            .clear();
        self.load_from_disk()
    }

    /// Loads all `*.json` workspace files from `storage_dir` (no-op if in-memory).
    pub fn load_from_disk(&self) -> Result<usize, KernelError> {
        let Some(dir) = self.storage_dir() else {
            return Ok(0);
        };
        if !dir.exists() {
            return Ok(0);
        }

        let mut loaded = 0;
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");

        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let raw = std::fs::read_to_string(&path)?;
            let ws: Workspace = serde_json::from_str(&raw).map_err(|err| {
                KernelError::ManifestError(format!("{}: {err}", path.display()))
            })?;
            guard.insert(ws.id, ws);
            loaded += 1;
        }
        Ok(loaded)
    }

    // ── Workspaces ───────────────────────────────────────────────────────────

    pub fn create_workspace(
        &self,
        name: impl Into<String>,
        description: Option<String>,
    ) -> Result<Workspace, KernelError> {
        let ws = Workspace::new(name, description);
        self.persist_workspace(&ws)?;
        self.workspaces
            .write()
            .expect("workspace manager lock poisoned")
            .insert(ws.id, ws.clone());
        Ok(ws)
    }

    pub fn list_workspaces(&self) -> Vec<WorkspaceSummary> {
        let guard = self
            .workspaces
            .read()
            .expect("workspace manager lock poisoned");
        let mut summaries: Vec<WorkspaceSummary> = guard.values().map(Workspace::summary).collect();
        summaries.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        summaries
    }

    pub fn get_workspace(&self, workspace_id: Uuid) -> Result<Workspace, KernelError> {
        self.workspaces
            .read()
            .expect("workspace manager lock poisoned")
            .get(&workspace_id)
            .cloned()
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))
    }

    pub fn rename_workspace(
        &self,
        workspace_id: Uuid,
        name: impl Into<String>,
        description: Option<String>,
    ) -> Result<Workspace, KernelError> {
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        ws.name = name.into();
        ws.description = description;
        ws.updated_at_ms = now_ms();
        self.persist_workspace(ws)?;
        Ok(ws.clone())
    }

    pub fn set_default_type(
        &self,
        workspace_id: Uuid,
        default_type: Option<String>,
    ) -> Result<Workspace, KernelError> {
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        ws.default_type = default_type;
        ws.updated_at_ms = now_ms();
        self.persist_workspace(ws)?;
        Ok(ws.clone())
    }

    pub fn delete_workspace(&self, workspace_id: Uuid) -> Result<(), KernelError> {
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        if !guard.contains_key(&workspace_id) {
            return Err(KernelError::WorkspaceNotFound(workspace_id));
        }
        if let Some(dir) = self.storage_dir() {
            let file = dir.join(format!("{workspace_id}.json"));
            if file.exists() {
                std::fs::remove_file(file)?;
            }
        }
        guard.remove(&workspace_id);
        Ok(())
    }

    // ── Collections ──────────────────────────────────────────────────────────

    pub fn create_collection(
        &self,
        workspace_id: Uuid,
        name: impl Into<String>,
        description: Option<String>,
    ) -> Result<Collection, KernelError> {
        let col = Collection::new(name, description);
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        ws.collections.push(col.clone());
        ws.updated_at_ms = now_ms();
        self.persist_workspace(ws)?;
        Ok(col)
    }

    pub fn get_collection(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
    ) -> Result<Collection, KernelError> {
        let guard = self
            .workspaces
            .read()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        ws.get_collection(collection_id)
            .cloned()
            .ok_or(KernelError::CollectionNotFound {
                workspace_id,
                collection_id,
            })
    }

    pub fn rename_collection(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
        name: impl Into<String>,
        description: Option<String>,
    ) -> Result<Collection, KernelError> {
        let now = now_ms();
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        let col = ws
            .collections
            .iter_mut()
            .find(|c| c.id == collection_id)
            .ok_or(KernelError::CollectionNotFound {
                workspace_id,
                collection_id,
            })?;
        col.name = name.into();
        col.description = description;
        col.updated_at_ms = now;
        let cloned_col = col.clone();
        ws.updated_at_ms = now;
        self.persist_workspace(ws)?;
        Ok(cloned_col)
    }

    pub fn delete_collection(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
    ) -> Result<(), KernelError> {
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        let before = ws.collections.len();
        ws.collections.retain(|c| c.id != collection_id);
        if ws.collections.len() == before {
            return Err(KernelError::CollectionNotFound {
                workspace_id,
                collection_id,
            });
        }
        ws.updated_at_ms = now_ms();
        self.persist_workspace(ws)?;
        Ok(())
    }

    // ── Requests (inside a Collection) ───────────────────────────────────────

    pub fn add_request(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
        mut saved_request: SavedRequest,
    ) -> Result<SavedRequest, KernelError> {
        let now = now_ms();
        saved_request.updated_at_ms = now;

        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        let mut updated = ws.clone();
        let col = updated
            .collections
            .iter_mut()
            .find(|c| c.id == collection_id)
            .ok_or(KernelError::CollectionNotFound {
                workspace_id,
                collection_id,
            })?;
        col.requests.push(saved_request.clone());
        col.updated_at_ms = now;
        updated.updated_at_ms = now;
        self.persist_workspace(&updated)?;
        *ws = updated;
        Ok(saved_request)
    }

    pub fn update_request(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
        mut saved_request: SavedRequest,
    ) -> Result<SavedRequest, KernelError> {
        let now = now_ms();
        saved_request.updated_at_ms = now;

        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        let col = ws
            .collections
            .iter_mut()
            .find(|c| c.id == collection_id)
            .ok_or(KernelError::CollectionNotFound {
                workspace_id,
                collection_id,
            })?;
        let slot = col
            .requests
            .iter_mut()
            .find(|r| r.id == saved_request.id)
            .ok_or(KernelError::RequestNotFound {
                workspace_id,
                collection_id,
                request_id: saved_request.id,
            })?;
        *slot = saved_request.clone();
        col.updated_at_ms = now;
        ws.updated_at_ms = now;
        self.persist_workspace(ws)?;
        Ok(saved_request)
    }

    pub fn remove_request(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
        request_id: Uuid,
    ) -> Result<(), KernelError> {
        let now = now_ms();
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        let col = ws
            .collections
            .iter_mut()
            .find(|c| c.id == collection_id)
            .ok_or(KernelError::CollectionNotFound {
                workspace_id,
                collection_id,
            })?;
        let before = col.requests.len();
        col.requests.retain(|r| r.id != request_id);
        if col.requests.len() == before {
            return Err(KernelError::RequestNotFound {
                workspace_id,
                collection_id,
                request_id,
            });
        }
        col.updated_at_ms = now;
        ws.updated_at_ms = now;
        self.persist_workspace(ws)?;
        Ok(())
    }

    pub fn rename_request(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
        request_id: Uuid,
        new_name: impl Into<String>,
    ) -> Result<SavedRequest, KernelError> {
        let now = now_ms();
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        let col = ws
            .collections
            .iter_mut()
            .find(|c| c.id == collection_id)
            .ok_or(KernelError::CollectionNotFound {
                workspace_id,
                collection_id,
            })?;
        let req = col
            .requests
            .iter_mut()
            .find(|r| r.id == request_id)
            .ok_or(KernelError::RequestNotFound {
                workspace_id,
                collection_id,
                request_id,
            })?;
        req.name = new_name.into();
        req.updated_at_ms = now;
        let cloned_req = req.clone();
        col.updated_at_ms = now;
        ws.updated_at_ms = now;
        self.persist_workspace(ws)?;
        Ok(cloned_req)
    }

    pub fn duplicate_request(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
        request_id: Uuid,
        new_name: impl Into<String>,
    ) -> Result<SavedRequest, KernelError> {
        let original = self.get_request(workspace_id, collection_id, request_id)?;
        let now = now_ms();
        let copy = SavedRequest {
            id: Uuid::new_v4(),
            name: new_name.into(),
            created_at_ms: now,
            updated_at_ms: now,
            ..original
        };
        self.add_request(workspace_id, collection_id, copy)
    }

    pub fn get_request(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
        request_id: Uuid,
    ) -> Result<SavedRequest, KernelError> {
        let guard = self
            .workspaces
            .read()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        let col = ws
            .get_collection(collection_id)
            .ok_or(KernelError::CollectionNotFound {
                workspace_id,
                collection_id,
            })?;
        col.get_request(request_id)
            .cloned()
            .ok_or(KernelError::RequestNotFound {
                workspace_id,
                collection_id,
                request_id,
            })
    }

    // ── Environments & Execution ─────────────────────────────────────────────

    pub fn add_environment(
        &self,
        workspace_id: Uuid,
        env: WorkspaceEnvironment,
    ) -> Result<WorkspaceEnvironment, KernelError> {
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        let mut updated = ws.clone();
        if updated.environments.is_empty() && updated.active_environment_id.is_none() {
            updated.active_environment_id = Some(env.id);
        }
        updated.environments.push(env.clone());
        updated.updated_at_ms = now_ms();
        self.persist_workspace(&updated)?;
        *ws = updated;
        Ok(env)
    }

    pub fn update_environment(
        &self,
        workspace_id: Uuid,
        environment_id: Uuid,
        name: impl Into<String>,
        variables: BTreeMap<String, String>,
    ) -> Result<WorkspaceEnvironment, KernelError> {
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        let mut updated = ws.clone();
        let env = updated
            .environments
            .iter_mut()
            .find(|e| e.id == environment_id)
            .ok_or(KernelError::EnvironmentNotFound {
                workspace_id,
                environment_id,
            })?;
        env.name = name.into();
        env.variables = variables;
        let cloned_env = env.clone();
        updated.updated_at_ms = now_ms();
        self.persist_workspace(&updated)?;
        *ws = updated;
        Ok(cloned_env)
    }

    pub fn set_active_environment(
        &self,
        workspace_id: Uuid,
        environment_id: Option<Uuid>,
    ) -> Result<Workspace, KernelError> {
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        if let Some(env_id) = environment_id
            && !ws.environments.iter().any(|e| e.id == env_id)
        {
            return Err(KernelError::EnvironmentNotFound {
                workspace_id,
                environment_id: env_id,
            });
        }
        let mut updated = ws.clone();
        updated.active_environment_id = environment_id;
        updated.updated_at_ms = now_ms();
        self.persist_workspace(&updated)?;
        *ws = updated.clone();
        Ok(updated)
    }

    pub fn delete_environment(
        &self,
        workspace_id: Uuid,
        environment_id: Uuid,
    ) -> Result<Workspace, KernelError> {
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        let Some(index) = ws.environments.iter().position(|e| e.id == environment_id) else {
            return Err(KernelError::EnvironmentNotFound {
                workspace_id,
                environment_id,
            });
        };
        let mut updated = ws.clone();
        updated.environments.remove(index);
        if updated.active_environment_id == Some(environment_id) {
            updated.active_environment_id = None;
        }
        updated.updated_at_ms = now_ms();
        self.persist_workspace(&updated)?;
        *ws = updated.clone();
        Ok(updated)
    }

    /// Executes a saved unary request from a collection through [`PluginRegistry`].
    pub async fn execute_request(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
        request_id: Uuid,
        registry: &PluginRegistry,
    ) -> Result<PluginResponse, KernelError> {
        let (plugin_id, request) = self.resolve_saved_request(workspace_id, collection_id, request_id)?;
        registry.execute(&plugin_id, request).await
    }

    /// Opens a saved streaming request from a collection through [`PluginRegistry`].
    pub async fn open_request_stream(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
        request_id: Uuid,
        registry: &PluginRegistry,
    ) -> Result<PluginStream, KernelError> {
        let (plugin_id, request) = self.resolve_saved_request(workspace_id, collection_id, request_id)?;
        registry.open_stream(&plugin_id, request).await
    }

    fn resolve_saved_request(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
        request_id: Uuid,
    ) -> Result<(String, PluginRequest), KernelError> {
        let guard = self.workspaces.read().expect("workspace manager lock poisoned");
        let ws = guard.get(&workspace_id).ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        let collection = ws.get_collection(collection_id).ok_or(KernelError::CollectionNotFound {
            workspace_id,
            collection_id,
        })?;
        let saved = collection.get_request(request_id).ok_or(KernelError::RequestNotFound {
            workspace_id,
            collection_id,
            request_id,
        })?;
        let request = match ws.active_variables() {
            Some(vars) => interpolate_request(&saved.request, vars),
            None => saved.request.clone(),
        };
        Ok((saved.plugin_id.clone(), request))
    }

    /// Appends an execution history record to a workspace (newest first, capped at 200)
    /// and persists the updated workspace JSON tree.
    pub fn record_history(
        &self,
        workspace_id: Uuid,
        entry: WorkspaceHistoryEntry,
    ) -> Result<(), KernelError> {
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        ws.history.insert(0, entry);
        if ws.history.len() > 200 {
            ws.history.truncate(200);
        }
        ws.updated_at_ms = now_ms();
        self.persist_workspace(ws)?;
        Ok(())
    }

    /// Removes a single history entry by index and persists the workspace JSON.
    pub fn delete_history_entry(
        &self,
        workspace_id: Uuid,
        index: usize,
    ) -> Result<(), KernelError> {
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        if index < ws.history.len() {
            ws.history.remove(index);
            ws.updated_at_ms = now_ms();
            self.persist_workspace(ws)?;
        }
        Ok(())
    }

    /// Clears all history entries in a workspace and persists the workspace JSON.
    pub fn clear_history(&self, workspace_id: Uuid) -> Result<(), KernelError> {
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        if !ws.history.is_empty() {
            ws.history.clear();
            ws.updated_at_ms = now_ms();
            self.persist_workspace(ws)?;
        }
        Ok(())
    }

    /// Exports a single [`Collection`] as a versioned portable JSON document.
    pub fn export_collection_json(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
    ) -> Result<String, KernelError> {
        let ws = self.get_workspace(workspace_id)?;
        let col = ws
            .get_collection(collection_id)
            .cloned()
            .ok_or(KernelError::CollectionNotFound {
                workspace_id,
                collection_id,
            })?;
        let export = CollectionExport {
            schema_version: WORKSPACE_SCHEMA_VERSION,
            exported_at_ms: now_ms(),
            workspace_name: ws.name,
            collection: col,
        };
        serde_json::to_string_pretty(&export)
            .map_err(|err| KernelError::ManifestError(err.to_string()))
    }

    /// Imports an exported [`CollectionExport`] JSON document into `workspace_id`.
    pub fn import_collection_json(
        &self,
        workspace_id: Uuid,
        raw_json: &str,
    ) -> Result<Collection, KernelError> {
        let export: CollectionExport = serde_json::from_str(raw_json)
            .map_err(|err| KernelError::ManifestError(err.to_string()))?;
        let mut col = export.collection;
        col.id = Uuid::new_v4();
        col.updated_at_ms = now_ms();

        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        ws.collections.push(col.clone());
        ws.updated_at_ms = now_ms();
        self.persist_workspace(ws)?;
        Ok(col)
    }

    /// Imports a [`Workspace`] JSON document (or a portable [`CollectionExport`]
    /// JSON wrapped into a new workspace) and persists it to disk.
    pub fn import_workspace_json(&self, raw_json: &str) -> Result<Workspace, KernelError> {
        let mut ws = if let Ok(ws) = serde_json::from_str::<Workspace>(raw_json) {
            ws
        } else if let Ok(export) = serde_json::from_str::<CollectionExport>(raw_json) {
            let mut ws = Workspace::new(
                if export.workspace_name.trim().is_empty() {
                    export.collection.name.clone()
                } else {
                    export.workspace_name
                },
                Some("Imported from collection JSON".into()),
            );
            let mut col = export.collection;
            col.id = Uuid::new_v4();
            col.updated_at_ms = now_ms();
            ws.collections.push(col);
            ws
        } else {
            return Err(KernelError::ManifestError(
                "Invalid workspace or collection JSON".into(),
            ));
        };

        let now = now_ms();
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        if guard.contains_key(&ws.id) {
            ws.id = Uuid::new_v4();
        }
        if ws.name.trim().is_empty() {
            ws.name = format!("Imported Workspace {}", guard.len() + 1);
        }
        ws.updated_at_ms = now;
        self.persist_workspace(&ws)?;
        guard.insert(ws.id, ws.clone());
        Ok(ws)
    }

    /// Serializes a workspace to pretty-printed JSON for sharing or backup.
    pub fn export_workspace_json(&self, workspace_id: Uuid) -> Result<String, KernelError> {
        let ws = self.get_workspace(workspace_id)?;
        serde_json::to_string_pretty(&ws)
            .map_err(|err| KernelError::ManifestError(err.to_string()))
    }

    fn persist_workspace(&self, ws: &Workspace) -> Result<(), KernelError> {
        let Some(dir) = self.storage_dir() else {
            return Ok(());
        };
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.json", ws.id));
        let json = serde_json::to_string_pretty(ws)
            .map_err(|err| KernelError::ManifestError(err.to_string()))?;
        let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
        temporary.write_all(json.as_bytes())?;
        temporary.persist(path).map_err(|err| err.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use sipa_plugin_sdk::FieldValue;

    use super::*;

    #[test]
    fn test_workspace_collections_and_mixed_plugin_requests() {
        let manager = WorkspaceManager::in_memory();
        let ws = manager
            .create_workspace("Backend", Some("Mixed protocol workspace".into()))
            .unwrap();
        let col = manager
            .create_collection(
                ws.id,
                "Core Services",
                Some("HTTP + MCP requests".into()),
            )
            .unwrap();

        let mut http_req = PluginRequest::new("send");
        http_req
            .params
            .insert("url".into(), FieldValue::Text("https://httpbin.org/get".into()));
        let saved_http = manager
            .add_request(
                ws.id,
                col.id,
                SavedRequest::new("Health Check", "sipa.http", http_req)
                    .with_tags(["health", "rest"]),
            )
            .unwrap();

        let mut mcp_req = PluginRequest::new("list_tools");
        mcp_req
            .connection
            .insert("transport".into(), FieldValue::Text("stdio".into()));
        mcp_req
            .connection
            .insert("command".into(), FieldValue::Text("npx".into()));
        let saved_mcp = manager
            .add_request(
                ws.id,
                col.id,
                SavedRequest::new("Discover MCP Tools", "sipa.mcp", mcp_req),
            )
            .unwrap();

        let loaded_ws = manager.get_workspace(ws.id).unwrap();
        assert_eq!(loaded_ws.collections.len(), 1);
        assert_eq!(loaded_ws.total_requests(), 2);
        assert_eq!(loaded_ws.requests_for_plugin("sipa.http").len(), 1);
        assert_eq!(loaded_ws.requests_for_plugin("sipa.mcp").len(), 1);

        let dup = manager
            .duplicate_request(ws.id, col.id, saved_http.id, "Health Check Copy")
            .unwrap();
        assert_ne!(dup.id, saved_http.id);
        assert_eq!(
            manager.get_collection(ws.id, col.id).unwrap().requests.len(),
            3
        );

        manager.remove_request(ws.id, col.id, saved_mcp.id).unwrap();
        assert_eq!(
            manager.get_collection(ws.id, col.id).unwrap().requests.len(),
            2
        );

        let exported = manager.export_workspace_json(ws.id).unwrap();
        let imported = manager.import_workspace_json(&exported).unwrap();
        assert_ne!(imported.id, ws.id);
        assert_eq!(imported.schema_version, WORKSPACE_SCHEMA_VERSION);
        assert_eq!(imported.collections.len(), 1);
        assert_eq!(imported.total_requests(), 2);

        // Export & import a single collection + record workspace history
        let exported_col = manager.export_collection_json(ws.id, col.id).unwrap();
        let imported_col = manager
            .import_collection_json(imported.id, &exported_col)
            .unwrap();
        assert_ne!(imported_col.id, col.id);
        assert_eq!(imported_col.requests.len(), 2);

        manager
            .record_history(
                ws.id,
                WorkspaceHistoryEntry::new(
                    "sipa.http",
                    "Health Check",
                    "200 OK",
                    true,
                    12,
                    128,
                    PluginRequest::new("send"),
                ),
            )
            .unwrap();
        assert_eq!(manager.get_workspace(ws.id).unwrap().history.len(), 1);
    }

    #[test]
    fn test_workspace_disk_persistence_roundtrip() {
        let temp_dir = std::env::temp_dir().join(format!("sipa-ws-test-{}", Uuid::new_v4()));
        {
            let manager = WorkspaceManager::with_storage_dir(&temp_dir).unwrap();
            let ws = manager.create_workspace("Persisted", None).unwrap();
            let ws = manager
                .set_default_type(ws.id, Some("sipa.grpc".into()))
                .unwrap();
            assert_eq!(ws.default_type.as_deref(), Some("sipa.grpc"));
            let col = manager
                .create_collection(ws.id, "gRPC Suite", None)
                .unwrap();
            let mut grpc_req = PluginRequest::new("unary");
            grpc_req.params.insert(
                "path".into(),
                FieldValue::Text("/helloworld.Greeter/SayHello".into()),
            );
            let saved = manager
                .add_request(
                    ws.id,
                    col.id,
                    SavedRequest::new("SayHello", "sipa.grpc", grpc_req),
                )
                .unwrap();
            let renamed = manager
                .rename_request(ws.id, col.id, saved.id, "SayHelloV2")
                .unwrap();
            assert_eq!(renamed.name, "SayHelloV2");
        }

        let reloaded = WorkspaceManager::with_storage_dir(&temp_dir).unwrap();
        let list = reloaded.list_workspaces();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Persisted");
        assert_eq!(list[0].collection_count, 1);
        assert_eq!(list[0].request_count, 1);
        let ws = reloaded.get_workspace(list[0].id).unwrap();
        assert_eq!(ws.default_type.as_deref(), Some("sipa.grpc"));
        assert_eq!(ws.collections[0].requests[0].name, "SayHelloV2");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_workspace_environments_and_variable_interpolation() {
        let storage = tempfile::tempdir().unwrap();
        let manager = WorkspaceManager::with_storage_dir(storage.path()).unwrap();
        let ws = manager.create_workspace("API", None).unwrap();

        let local = manager
            .add_environment(
                ws.id,
                WorkspaceEnvironment::new("Local")
                    .with_variable("BASE_URL", "http://localhost:8080")
                    .with_variable("TOKEN", "dev-secret"),
            )
            .unwrap();
        let prod = manager
            .add_environment(
                ws.id,
                WorkspaceEnvironment::new("Prod")
                    .with_variable("BASE_URL", "https://api.example.com"),
            )
            .unwrap();

        let loaded = manager.get_workspace(ws.id).unwrap();
        assert_eq!(loaded.active_environment_id, Some(local.id));

        let mut req = PluginRequest::new("send");
        req.params.insert(
            "url".into(),
            FieldValue::Text("{{BASE_URL}}/v1/users?raw={{UNKNOWN}}".into()),
        );
        req.params.insert(
            "headers".into(),
            FieldValue::KeyValues(vec![(
                "Authorization".into(),
                "Bearer {{ TOKEN }}".into(),
            )]),
        );
        req.params.insert(
            "body".into(),
            FieldValue::Json(serde_json::json!({ "host": "{{BASE_URL}}" })),
        );

        let resolved_local = interpolate_request(&req, loaded.active_variables().unwrap());
        assert_eq!(
            resolved_local.params.get("url").and_then(FieldValue::as_str),
            Some("http://localhost:8080/v1/users?raw={{UNKNOWN}}")
        );
        assert_eq!(
            resolved_local
                .params
                .get("headers")
                .and_then(FieldValue::as_key_values),
            Some(&[("Authorization".to_string(), "Bearer dev-secret".to_string())][..])
        );
        assert_eq!(
            resolved_local.params.get("body").and_then(FieldValue::as_json),
            Some(&serde_json::json!({ "host": "http://localhost:8080" }))
        );

        let updated_prod = manager
            .update_environment(
                ws.id,
                prod.id,
                "Production",
                BTreeMap::from([("BASE_URL".into(), "https://prod.example.com".into())]),
            )
            .unwrap();
        assert_eq!(updated_prod.name, "Production");

        let switched = manager
            .set_active_environment(ws.id, Some(prod.id))
            .unwrap();
        let resolved_prod = interpolate_request(&req, switched.active_variables().unwrap());
        assert_eq!(
            resolved_prod.params.get("url").and_then(FieldValue::as_str),
            Some("https://prod.example.com/v1/users?raw={{UNKNOWN}}")
        );

        let after_delete = manager.delete_environment(ws.id, prod.id).unwrap();
        assert_eq!(after_delete.environments.len(), 1);
        assert_eq!(after_delete.active_environment_id, None);

        let cleared = manager.set_active_environment(ws.id, None).unwrap();
        assert!(cleared.active_environment().is_none());
        let restored = WorkspaceManager::with_storage_dir(storage.path()).unwrap();
        let restored_ws = restored.get_workspace(ws.id).unwrap();
        assert!(restored_ws.active_environment().is_none());
        assert_eq!(restored_ws.environments, cleared.environments);

        let blocked = storage.path().join("blocked");
        std::fs::write(&blocked, "file in place of directory").unwrap();
        *manager.storage_dir.write().unwrap() = Some(blocked);
        assert!(manager.delete_environment(ws.id, local.id).is_err());
        assert_eq!(manager.get_workspace(ws.id).unwrap().environments, cleared.environments);

        let vars = BTreeMap::from([("BASE_URL".into(), "http://localhost:8080".into())]);
        assert_eq!(detect_variable_status("https://example.com", Some(&vars)), 0);
        assert_eq!(detect_variable_status("{{BASE_URL}}/users", Some(&vars)), 1);
        assert_eq!(detect_variable_status("{{BASE_URL}}/{{MISSING}}", Some(&vars)), 2);
        assert_eq!(detect_variable_status("{{BASE_URL}}/users", None), 2);
        assert_eq!(detect_variable_status("{{ }}", Some(&vars)), 0);
    }
}

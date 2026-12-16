use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sipa_plugin_sdk::{PluginRequest, PluginResponse, PluginStream};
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

/// Determines whether a [`Collection`] accepts requests from any plugin or is locked to one.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CollectionKind {
    /// Allows mixing requests from any registered plugin (HTTP, WebSocket, gRPC, MCP, etc.).
    #[default]
    Multi,
    /// Scoped to a single plugin ID (e.g. `"sipa.http"`). When adding a new request,
    /// the UI can directly create a request of this plugin type without prompting.
    Single(String),
}

impl CollectionKind {
    pub fn accepts_plugin(&self, plugin_id: &str) -> bool {
        match self {
            Self::Multi => true,
            Self::Single(expected) => expected == plugin_id,
        }
    }

    pub fn default_plugin_id(&self) -> Option<&str> {
        match self {
            Self::Multi => None,
            Self::Single(id) => Some(id.as_str()),
        }
    }
}

/// A named set of [`SavedRequest`]s inside a [`Workspace`].
/// Can be [`CollectionKind::Multi`] (mixed plugins) or [`CollectionKind::Single`] (one plugin).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Collection {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub kind: CollectionKind,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub requests: Vec<SavedRequest>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl Collection {
    pub fn new(
        name: impl Into<String>,
        kind: CollectionKind,
        description: Option<String>,
    ) -> Self {
        let now = now_ms();
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            kind,
            description,
            requests: Vec::new(),
            created_at_ms: now,
            updated_at_ms: now,
        }
    }

    pub fn multi(name: impl Into<String>, description: Option<String>) -> Self {
        Self::new(name, CollectionKind::Multi, description)
    }

    pub fn single(
        name: impl Into<String>,
        plugin_id: impl Into<String>,
        description: Option<String>,
    ) -> Self {
        Self::new(name, CollectionKind::Single(plugin_id.into()), description)
    }

    pub fn accepts_plugin(&self, plugin_id: &str) -> bool {
        self.kind.accepts_plugin(plugin_id)
    }

    pub fn default_plugin_id(&self) -> Option<&str> {
        self.kind.default_plugin_id()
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
        let cloned = ws.clone();
        drop(guard);
        self.persist_workspace(&cloned)?;
        Ok(cloned)
    }

    pub fn delete_workspace(&self, workspace_id: Uuid) -> Result<(), KernelError> {
        let removed = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned")
            .remove(&workspace_id);
        if removed.is_none() {
            return Err(KernelError::WorkspaceNotFound(workspace_id));
        }
        if let Some(dir) = self.storage_dir() {
            let file = dir.join(format!("{workspace_id}.json"));
            if file.exists() {
                std::fs::remove_file(file)?;
            }
        }
        Ok(())
    }

    // ── Collections ──────────────────────────────────────────────────────────

    pub fn create_collection(
        &self,
        workspace_id: Uuid,
        name: impl Into<String>,
        kind: CollectionKind,
        description: Option<String>,
    ) -> Result<Collection, KernelError> {
        let col = Collection::new(name, kind, description);
        let mut guard = self
            .workspaces
            .write()
            .expect("workspace manager lock poisoned");
        let ws = guard
            .get_mut(&workspace_id)
            .ok_or(KernelError::WorkspaceNotFound(workspace_id))?;
        ws.collections.push(col.clone());
        ws.updated_at_ms = now_ms();
        let cloned_ws = ws.clone();
        drop(guard);

        self.persist_workspace(&cloned_ws)?;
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
        let cloned_ws = ws.clone();
        drop(guard);

        self.persist_workspace(&cloned_ws)?;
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
        let cloned_ws = ws.clone();
        drop(guard);

        self.persist_workspace(&cloned_ws)?;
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
        let col = ws
            .collections
            .iter_mut()
            .find(|c| c.id == collection_id)
            .ok_or(KernelError::CollectionNotFound {
                workspace_id,
                collection_id,
            })?;
        if let CollectionKind::Single(expected) = &col.kind
            && expected != &saved_request.plugin_id
        {
            return Err(KernelError::PluginMismatch {
                collection_id,
                expected_plugin: expected.clone(),
                actual_plugin: saved_request.plugin_id,
            });
        }
        col.requests.push(saved_request.clone());
        col.updated_at_ms = now;
        ws.updated_at_ms = now;
        let cloned_ws = ws.clone();
        drop(guard);

        self.persist_workspace(&cloned_ws)?;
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
        if let CollectionKind::Single(expected) = &col.kind
            && expected != &saved_request.plugin_id
        {
            return Err(KernelError::PluginMismatch {
                collection_id,
                expected_plugin: expected.clone(),
                actual_plugin: saved_request.plugin_id,
            });
        }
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
        let cloned_ws = ws.clone();
        drop(guard);

        self.persist_workspace(&cloned_ws)?;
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
        let cloned_ws = ws.clone();
        drop(guard);

        self.persist_workspace(&cloned_ws)?;
        Ok(())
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
        ws.environments.push(env.clone());
        if ws.active_environment_id.is_none() {
            ws.active_environment_id = Some(env.id);
        }
        ws.updated_at_ms = now_ms();
        let cloned_ws = ws.clone();
        drop(guard);

        self.persist_workspace(&cloned_ws)?;
        Ok(env)
    }

    /// Executes a saved unary request from a collection through [`PluginRegistry`].
    pub async fn execute_request(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
        request_id: Uuid,
        registry: &PluginRegistry,
    ) -> Result<PluginResponse, KernelError> {
        let saved = self.get_request(workspace_id, collection_id, request_id)?;
        registry.execute(&saved.plugin_id, saved.request).await
    }

    /// Opens a saved streaming request from a collection through [`PluginRegistry`].
    pub async fn open_request_stream(
        &self,
        workspace_id: Uuid,
        collection_id: Uuid,
        request_id: Uuid,
        registry: &PluginRegistry,
    ) -> Result<PluginStream, KernelError> {
        let saved = self.get_request(workspace_id, collection_id, request_id)?;
        registry.open_stream(&saved.plugin_id, saved.request).await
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
        let cloned = ws.clone();
        drop(guard);

        self.persist_workspace(&cloned)?;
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
            let cloned = ws.clone();
            drop(guard);
            self.persist_workspace(&cloned)?;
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
            let cloned = ws.clone();
            drop(guard);
            self.persist_workspace(&cloned)?;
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
        let cloned_ws = ws.clone();
        drop(guard);

        self.persist_workspace(&cloned_ws)?;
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
        guard.insert(ws.id, ws.clone());
        drop(guard);

        self.persist_workspace(&ws)?;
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
        std::fs::write(path, json)?;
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
                CollectionKind::Multi,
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
        let col = manager
            .create_collection(
                ws.id,
                "gRPC Suite",
                CollectionKind::Single("sipa.grpc".into()),
                None,
            )
            .unwrap();
            assert_eq!(col.default_plugin_id(), Some("sipa.grpc"));
            // Single-plugin collection rejects mismatched plugins
            let bad = manager.add_request(
                ws.id,
                col.id,
                SavedRequest::new("Wrong", "sipa.http", PluginRequest::new("send")),
            );
            assert!(matches!(bad, Err(KernelError::PluginMismatch { .. })));
            let mut grpc_req = PluginRequest::new("unary");
            grpc_req.params.insert(
                "path".into(),
                FieldValue::Text("/helloworld.Greeter/SayHello".into()),
            );
            manager
                .add_request(
                    ws.id,
                    col.id,
                    SavedRequest::new("SayHello", "sipa.grpc", grpc_req),
                )
                .unwrap();
        }

        let reloaded = WorkspaceManager::with_storage_dir(&temp_dir).unwrap();
        let list = reloaded.list_workspaces();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Persisted");
        assert_eq!(list[0].collection_count, 1);
        assert_eq!(list[0].request_count, 1);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}

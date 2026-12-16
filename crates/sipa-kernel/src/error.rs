use std::fmt;

use sipa_plugin_sdk::PluginError;
use uuid::Uuid;

/// Errors returned by the Sipa microkernel.
#[derive(Debug)]
pub enum KernelError {
    PluginNotFound(String),
    DuplicatePlugin(String),
    IncompatibleApiVersion {
        plugin_id: String,
        found: u32,
        expected: u32,
    },
    ChecksumMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    ManifestError(String),
    ProcessSpawn(String),
    SessionNotFound(Uuid),
    WorkspaceNotFound(Uuid),
    CollectionNotFound {
        workspace_id: Uuid,
        collection_id: Uuid,
    },
    RequestNotFound {
        workspace_id: Uuid,
        collection_id: Uuid,
        request_id: Uuid,
    },
    PluginMismatch {
        collection_id: Uuid,
        expected_plugin: String,
        actual_plugin: String,
    },
    Plugin(PluginError),
    Io(std::io::Error),
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PluginNotFound(id) => write!(f, "plugin not found: '{id}'"),
            Self::DuplicatePlugin(id) => write!(f, "plugin already registered: '{id}'"),
            Self::IncompatibleApiVersion {
                plugin_id,
                found,
                expected,
            } => write!(
                f,
                "plugin '{plugin_id}' targets kernel API v{found}, expected v{expected}"
            ),
            Self::ChecksumMismatch {
                path,
                expected,
                actual,
            } => write!(
                f,
                "SHA-256 mismatch for '{path}': expected {expected}, got {actual}"
            ),
            Self::ManifestError(msg) => write!(f, "plugin manifest error: {msg}"),
            Self::ProcessSpawn(msg) => write!(f, "failed to spawn plugin process: {msg}"),
            Self::SessionNotFound(id) => write!(f, "streaming session not found: {id}"),
            Self::WorkspaceNotFound(id) => write!(f, "workspace not found: {id}"),
            Self::CollectionNotFound {
                workspace_id,
                collection_id,
            } => write!(
                f,
                "collection '{collection_id}' not found in workspace '{workspace_id}'"
            ),
            Self::RequestNotFound {
                workspace_id,
                collection_id,
                request_id,
            } => write!(
                f,
                "request '{request_id}' not found in collection '{collection_id}' of workspace '{workspace_id}'"
            ),
            Self::PluginMismatch {
                collection_id,
                expected_plugin,
                actual_plugin,
            } => write!(
                f,
                "collection '{collection_id}' only accepts plugin '{expected_plugin}', got '{actual_plugin}'"
            ),
            Self::Plugin(err) => write!(f, "plugin error: {err}"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
        }
    }
}

impl std::error::Error for KernelError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Plugin(err) => Some(err),
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<PluginError> for KernelError {
    fn from(err: PluginError) -> Self {
        Self::Plugin(err)
    }
}

impl From<std::io::Error> for KernelError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

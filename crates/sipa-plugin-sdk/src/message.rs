use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::schema::ValueMap;

/// Keep repeated HTTP fields and gRPC metadata in wire order within a single
/// map entry. Neither protocol permits a literal LF inside a field value.
pub fn append_metadata(fields: &mut BTreeMap<String, String>, key: String, value: &str) {
    use std::collections::btree_map::Entry;
    match fields.entry(key) {
        Entry::Vacant(entry) => {
            entry.insert(value.to_owned());
        }
        Entry::Occupied(mut entry) => {
            entry.get_mut().push('\n');
            entry.get_mut().push_str(value);
        }
    }
}

/// Structured error returned across the microkernel <-> plugin boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginError {
    InvalidInput(String),
    UnsupportedOperation(String),
    ConnectionFailed(String),
    ExecutionFailed(String),
    StreamClosed(String),
    Serialization(String),
    Ipc(String),
    Timeout(String),
    Internal(String),
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(m) => write!(f, "invalid input: {m}"),
            Self::UnsupportedOperation(m) => write!(f, "unsupported operation: {m}"),
            Self::ConnectionFailed(m) => write!(f, "connection failed: {m}"),
            Self::ExecutionFailed(m) => write!(f, "execution failed: {m}"),
            Self::StreamClosed(m) => write!(f, "stream closed: {m}"),
            Self::Serialization(m) => write!(f, "serialization error: {m}"),
            Self::Ipc(m) => write!(f, "IPC error: {m}"),
            Self::Timeout(m) => write!(f, "timeout: {m}"),
            Self::Internal(m) => write!(f, "internal plugin error: {m}"),
        }
    }
}

impl std::error::Error for PluginError {}

/// Generic payload carried in plugin responses and stream events/commands.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub enum Payload {
    #[default]
    Empty,
    Json(serde_json::Value),
    Text(String),
    Binary(Vec<u8>),
}

/// Request dispatched by the kernel to a plugin operation.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PluginRequest {
    pub operation_id: String,
    pub connection: ValueMap,
    pub params: ValueMap,
}

impl PluginRequest {
    pub fn new(operation_id: impl Into<String>) -> Self {
        Self {
            operation_id: operation_id.into(),
            connection: ValueMap::new(),
            params: ValueMap::new(),
        }
    }
}

/// Response returned by a unary (`RequestResponse`) plugin operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginResponse {
    pub status: String,
    pub ok: bool,
    pub metadata: BTreeMap<String, String>,
    pub payload: Payload,
    pub elapsed_ms: u64,
    pub size_bytes: usize,
}

/// Commands sent from the kernel/UI into an active streaming session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum StreamCommand {
    Send {
        metadata: BTreeMap<String, String>,
        payload: Payload,
    },
    Ping,
    Close {
        reason: Option<String>,
    },
}

/// Events emitted from an active streaming session back to the kernel/UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum StreamEvent {
    Connected {
        metadata: BTreeMap<String, String>,
    },
    Message {
        metadata: BTreeMap<String, String>,
        payload: Payload,
    },
    Error {
        message: String,
    },
    Closed {
        reason: Option<String>,
    },
}

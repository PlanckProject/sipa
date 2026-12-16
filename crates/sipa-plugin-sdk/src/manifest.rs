use serde::{Deserialize, Serialize};

use crate::schema::FormSchema;

/// Current microkernel <-> plugin ABI/protocol version.
pub const KERNEL_API_VERSION: u32 = 1;

/// High-level protocol category for grouping plugins in the UI.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PluginCategory {
    Http,
    WebSocket,
    Rpc,
    Messaging,
    Database,
    Ai,
    Custom(String),
}

/// Capabilities declared by a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PluginCapability {
    RequestResponse,
    Streaming,
    PubSub,
    BidirectionalStream,
    SchemaDiscovery,
}

/// How a plugin is executed by the microkernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PluginRuntime {
    BuiltIn,
    ExternalProcess,
}

/// Execution mode of a single plugin operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OperationKind {
    RequestResponse,
    Stream,
}

/// Metadata and input schema for one operation exposed by a plugin
/// (e.g. HTTP `send`, Kafka `produce`/`consume`, RabbitMQ `publish`/`subscribe`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationSpec {
    pub id: String,
    pub label: String,
    pub description: String,
    pub kind: OperationKind,
    pub input_schema: FormSchema,
}

/// Declarative metadata describing a Sipa plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub category: PluginCategory,
    /// Plugin-controlled brand/accent hex color (e.g. `"#ef4444"` for HTTP),
    /// used in `+` new-tab buttons, tab badges, and sidebar indicators.
    #[serde(default = "default_accent_color")]
    pub accent_color: String,
    pub capabilities: Vec<PluginCapability>,
    pub kernel_api_version: u32,
    pub operations: Vec<OperationSpec>,
}

fn default_accent_color() -> String {
    "#4f8cff".into()
}

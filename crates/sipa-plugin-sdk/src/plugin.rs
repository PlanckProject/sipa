use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::manifest::PluginManifest;
use crate::message::{PluginError, PluginRequest, PluginResponse, StreamCommand, StreamEvent};
use crate::schema::FormSchema;
use crate::ui::{EditorState, EditorUpdate, PluginUiDefinition};

/// Bidirectional channel pair representing an open streaming session
/// (e.g. WebSocket connection, Kafka consumer, RabbitMQ subscriber, MCP session).
pub struct PluginStream {
    pub tx: mpsc::Sender<StreamCommand>,
    pub rx: mpsc::Receiver<StreamEvent>,
}

impl PluginStream {
    pub fn new(tx: mpsc::Sender<StreamCommand>, rx: mpsc::Receiver<StreamEvent>) -> Self {
        Self { tx, rx }
    }
}

/// Unified contract implemented by every Sipa client plugin — both built-in
/// in-process plugins (HTTP, WebSocket, gRPC, MCP) and external out-of-process
/// plugins (Kafka, RabbitMQ, NATS, etc.) via the kernel's IPC adapter.
#[async_trait]
pub trait ClientPlugin: Send + Sync {
    /// Static metadata and supported operations for this plugin.
    fn manifest(&self) -> PluginManifest;

    /// Schema for connection-level settings (URL/brokers, auth, TLS, timeouts).
    fn connection_schema(&self) -> FormSchema;

    /// Returns the UI component definition owned and shipped by this plugin.
    /// Every plugin must supply its own Slint UI in bring-your-own-UI format.
    fn ui_definition(&self) -> PluginUiDefinition;

    /// Applies one UI event and returns the plugin's typed editor properties.
    async fn update_editor(&self, _update: EditorUpdate) -> Result<EditorState, PluginError> {
        Err(PluginError::UnsupportedOperation("interactive editor".into()))
    }

    /// Returns the OS process ID if this plugin runs out-of-process, or `None` if built-in.
    fn process_id(&self) -> Option<u32> {
        None
    }

    /// Executes a unary request/response operation.
    async fn execute(&self, request: PluginRequest) -> Result<PluginResponse, PluginError>;

    /// Opens a long-lived streaming / pub-sub session.
    async fn open_stream(&self, request: PluginRequest) -> Result<PluginStream, PluginError> {
        Err(PluginError::UnsupportedOperation(format!(
            "plugin '{}' does not support streaming operation '{}'",
            self.manifest().id,
            request.operation_id
        )))
    }
}

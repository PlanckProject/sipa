pub mod editor;
pub mod ipc;
pub mod manifest;
pub mod message;
pub mod plugin;
pub mod schema;
pub mod ui;

pub use async_trait::async_trait;
pub use ipc::{IpcEnvelope, serve_stdio};
pub use manifest::{
    KERNEL_API_VERSION, OperationKind, OperationSpec, PluginCapability, PluginCategory,
    PluginManifest, PluginRuntime,
};
pub use message::{
    Payload, PluginError, PluginRequest, PluginResponse, StreamCommand, StreamEvent,
};
pub use plugin::{ClientPlugin, PluginStream};
pub use schema::{CodeFormat, FieldSpec, FieldType, FieldValue, FormSchema, SelectOption, ValueMap};
pub use ui::{PluginThemeOverride, PluginUiComponent, PluginUiDefinition};

pub mod error;
pub mod manager;
pub mod process_adapter;
#[cfg(feature = "profiling")]
pub mod profiler;
pub mod registry;
pub mod session;
pub mod workspace;

pub use error::KernelError;
pub use manager::{InstalledPluginMeta, PluginManager};
pub use process_adapter::ProcessPluginAdapter;
#[cfg(feature = "profiling")]
pub use profiler::{
    KernelResourceSnapshot, PluginExecutionMetrics, PluginResourceReport, ProcessMetrics,
    ProcessState, ResourceProfiler,
};
pub use registry::{PluginDescriptor, PluginRegistry};
pub use session::{SessionInfo, SessionManager};
pub use workspace::{
    Collection, CollectionExport, SavedRequest, WORKSPACE_SCHEMA_VERSION, Workspace,
    WorkspaceEnvironment, WorkspaceHistoryEntry, WorkspaceManager, WorkspaceMetadata,
    WorkspaceSummary, detect_variable_status, interpolate_json_value, interpolate_request,
    interpolate_str,
};

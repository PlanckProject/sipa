use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
#[cfg(feature = "profiling")]
use std::time::Instant;

use sipa_plugin_sdk::{
    ClientPlugin, FormSchema, KERNEL_API_VERSION, PluginManifest, PluginRequest, PluginResponse,
    PluginRuntime, PluginStream, PluginUiDefinition,
};

use crate::error::KernelError;
#[cfg(feature = "profiling")]
use crate::profiler::ResourceProfiler;

/// Summary of a registered plugin exposed to the UI and profiler.
#[derive(Debug, Clone)]
pub struct PluginDescriptor {
    pub manifest: PluginManifest,
    pub runtime: PluginRuntime,
    pub pid: Option<u32>,
    pub connection_schema: FormSchema,
    pub ui_definition: PluginUiDefinition,
}

struct RegisteredPlugin {
    runtime: PluginRuntime,
    plugin: Arc<dyn ClientPlugin>,
}

/// Central registry managing both built-in and externally spawned plugins,
/// with built-in resource and execution profiling.
pub struct PluginRegistry {
    plugins: RwLock<BTreeMap<String, RegisteredPlugin>>,
    #[cfg(feature = "profiling")]
    profiler: Arc<ResourceProfiler>,
}

impl Default for PluginRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self {
            plugins: RwLock::new(BTreeMap::new()),
            #[cfg(feature = "profiling")]
            profiler: Arc::new(ResourceProfiler::new()),
        }
    }

    /// Returns the kernel's shared [`ResourceProfiler`].
    #[cfg(feature = "profiling")]
    pub fn profiler(&self) -> Arc<ResourceProfiler> {
        Arc::clone(&self.profiler)
    }

    pub fn register_builtin(&self, plugin: Arc<dyn ClientPlugin>) -> Result<(), KernelError> {
        self.register(PluginRuntime::BuiltIn, plugin)
    }

    pub fn register_external(&self, plugin: Arc<dyn ClientPlugin>) -> Result<(), KernelError> {
        self.register(PluginRuntime::ExternalProcess, plugin)
    }

    fn register(
        &self,
        runtime: PluginRuntime,
        plugin: Arc<dyn ClientPlugin>,
    ) -> Result<(), KernelError> {
        let manifest = plugin.manifest();
        if manifest.kernel_api_version != KERNEL_API_VERSION {
            return Err(KernelError::IncompatibleApiVersion {
                plugin_id: manifest.id,
                found: manifest.kernel_api_version,
                expected: KERNEL_API_VERSION,
            });
        }

        let mut guard = self.plugins.write().expect("plugin registry lock poisoned");
        if guard.contains_key(&manifest.id) {
            return Err(KernelError::DuplicatePlugin(manifest.id));
        }

        guard.insert(manifest.id.clone(), RegisteredPlugin { runtime, plugin });
        tracing::info!(
            plugin_id = %manifest.id,
            version = %manifest.version,
            runtime = ?runtime,
            "Registered plugin"
        );
        Ok(())
    }

    pub fn unregister(&self, plugin_id: &str) -> Result<(), KernelError> {
        let mut guard = self.plugins.write().expect("plugin registry lock poisoned");
        guard
            .remove(plugin_id)
            .map(|_| ())
            .ok_or_else(|| KernelError::PluginNotFound(plugin_id.to_string()))
    }

    pub fn get(&self, plugin_id: &str) -> Option<Arc<dyn ClientPlugin>> {
        let guard = self.plugins.read().expect("plugin registry lock poisoned");
        guard.get(plugin_id).map(|entry| Arc::clone(&entry.plugin))
    }

    pub fn list(&self) -> Vec<PluginDescriptor> {
        let guard = self.plugins.read().expect("plugin registry lock poisoned");
        guard
            .values()
            .map(|entry| PluginDescriptor {
                manifest: entry.plugin.manifest(),
                runtime: entry.runtime,
                pid: entry.plugin.process_id(),
                connection_schema: entry.plugin.connection_schema(),
                ui_definition: entry.plugin.ui_definition(),
            })
            .collect()
    }

    pub async fn execute(
        &self,
        plugin_id: &str,
        request: PluginRequest,
    ) -> Result<PluginResponse, KernelError> {
        let plugin = self
            .get(plugin_id)
            .ok_or_else(|| KernelError::PluginNotFound(plugin_id.to_string()))?;

        tracing::debug!(
            plugin_id = %plugin_id,
            operation = %request.operation_id,
            "Executing plugin operation"
        );
        #[cfg(feature = "profiling")]
        let operation = request.operation_id.clone();
        #[cfg(feature = "profiling")]
        let started = Instant::now();
        let execution = plugin.execute(request);
        #[cfg(feature = "profiling")]
        let execution = self.profiler.measure_dispatch(plugin_id, execution);
        let result = execution.await;

        match &result {
            Ok(resp) => {
                tracing::info!(
                    plugin_id = %plugin_id,
                    status = %resp.status,
                    ok = resp.ok,
                    elapsed_ms = resp.elapsed_ms,
                    size_bytes = resp.size_bytes,
                    "Plugin execution completed"
                );
            }
            Err(err) => {
                tracing::error!(plugin_id = %plugin_id, error = %err, "Plugin execution failed");
            }
        }

        #[cfg(feature = "profiling")]
        {
            let elapsed = started.elapsed();
            match &result {
                Ok(resp) => {
                    self.profiler
                        .record_operation(plugin_id, &operation, elapsed, resp.size_bytes, resp.ok);
                }
                Err(_) => {
                    self.profiler.record_operation(plugin_id, &operation, elapsed, 0, false);
                }
            }
        }

        Ok(result?)
    }

    pub async fn open_stream(
        &self,
        plugin_id: &str,
        request: PluginRequest,
    ) -> Result<PluginStream, KernelError> {
        let plugin = self
            .get(plugin_id)
            .ok_or_else(|| KernelError::PluginNotFound(plugin_id.to_string()))?;
        tracing::info!(
            plugin_id = %plugin_id,
            operation = %request.operation_id,
            "Opening plugin stream"
        );
        let opening = plugin.open_stream(request);
        #[cfg(feature = "profiling")]
        let opening = self.profiler.measure_dispatch(plugin_id, opening);
        let stream = opening.await?;
        #[cfg(feature = "profiling")]
        self.profiler.record_stream_opened(plugin_id);
        Ok(stream)
    }
}

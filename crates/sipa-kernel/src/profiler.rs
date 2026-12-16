use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sipa_plugin_sdk::PluginRuntime;
use sysinfo::{MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};
use tokio::sync::watch;

use crate::registry::PluginRegistry;
use crate::session::SessionManager;

/// Execution state of a tracked process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessState {
    Running,
    InProcess,
    Exited,
}

/// OS-level resource metrics for a single process (host kernel or external plugin).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessMetrics {
    pub pid: u32,
    pub state: ProcessState,
    pub cpu_usage_percent: f32,
    pub memory_rss_bytes: u64,
    pub virtual_memory_bytes: u64,
    pub disk_read_bytes: u64,
    pub disk_written_bytes: u64,
    pub run_time_secs: u64,
}

/// Accumulated request/response and streaming execution metrics for one plugin.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PluginExecutionMetrics {
    /// CPU time on the host while polling execute/open_stream futures.
    #[serde(default)]
    pub dispatch_cpu_us: Option<u64>,
    #[serde(default)]
    pub operations: BTreeMap<String, u64>,
    pub total_requests: u64,
    pub failed_requests: u64,
    pub total_bytes_received: u64,
    pub last_latency_ms: u64,
    pub min_latency_ms: Option<u64>,
    pub max_latency_ms: u64,
    pub avg_latency_ms: f64,
    pub total_streams_opened: u64,
    pub active_sessions: usize,
}

#[derive(Debug, Default)]
struct MutablePluginStats {
    dispatch_cpu_us: Option<u64>,
    operations: BTreeMap<String, u64>,
    total_requests: u64,
    failed_requests: u64,
    total_bytes_received: u64,
    total_latency_ms: u128,
    last_latency_ms: u64,
    min_latency_ms: Option<u64>,
    max_latency_ms: u64,
    total_streams_opened: u64,
}

impl MutablePluginStats {
    fn snapshot(&self, active_sessions: usize) -> PluginExecutionMetrics {
        let avg_latency_ms = if self.total_requests > 0 {
            self.total_latency_ms as f64 / self.total_requests as f64
        } else {
            0.0
        };
        PluginExecutionMetrics {
            dispatch_cpu_us: self.dispatch_cpu_us,
            operations: self.operations.clone(),
            total_requests: self.total_requests,
            failed_requests: self.failed_requests,
            total_bytes_received: self.total_bytes_received,
            last_latency_ms: self.last_latency_ms,
            min_latency_ms: self.min_latency_ms,
            max_latency_ms: self.max_latency_ms,
            avg_latency_ms,
            total_streams_opened: self.total_streams_opened,
            active_sessions,
        }
    }
}

/// Combined OS process + execution telemetry for a single registered plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginResourceReport {
    pub plugin_id: String,
    pub runtime: PluginRuntime,
    pub pid: Option<u32>,
    pub process_metrics: Option<ProcessMetrics>,
    pub execution_metrics: PluginExecutionMetrics,
}

/// Point-in-time resource profiling snapshot of the entire Sipa microkernel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KernelResourceSnapshot {
    pub captured_at_ms: u64,
    pub uptime_ms: u64,
    pub system_memory_used_bytes: u64,
    pub system_memory_total_bytes: u64,
    pub kernel_process: ProcessMetrics,
    pub plugins: Vec<PluginResourceReport>,
    pub total_active_sessions: usize,
}

/// Microkernel resource profiler tracking host CPU/memory/disk, external plugin
/// child processes, and per-plugin execution latency & throughput.
pub struct ResourceProfiler {
    started_at: Instant,
    sys: Mutex<System>,
    stats: Mutex<BTreeMap<String, MutablePluginStats>>,
}

impl Default for ResourceProfiler {
    fn default() -> Self {
        Self::new()
    }
}

impl ResourceProfiler {
    pub fn current_thread_cpu_us() -> Option<u64> {
        cpu_time::ThreadTime::try_now().ok().map(|t| t.as_duration().as_micros() as u64)
    }

    /// A future can migrate across Tokio workers. Measure each synchronous poll
    /// on its own worker so waiting for I/O does not count as CPU usage.
    pub(crate) async fn measure_dispatch<F: Future>(&self, id: &str, future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut total = Some(0u64);
        let result = std::future::poll_fn(|cx| {
            let start = Self::current_thread_cpu_us();
            let result = future.as_mut().poll(cx);
            let end = Self::current_thread_cpu_us();
            total = total.and_then(|us| Some(us + end?.saturating_sub(start?)));
            result
        }).await;
        if let Some(total) = total {
            let mut stats = self.stats.lock().expect("profiler stats lock poisoned");
            let entry = stats.entry(id.into()).or_default();
            *entry.dispatch_cpu_us.get_or_insert(0) += total;
        }
        result
    }

    pub fn new() -> Self {
        let sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_memory(MemoryRefreshKind::everything())
                .with_processes(
                    ProcessRefreshKind::nothing()
                        .with_cpu()
                        .with_memory()
                        .with_disk_usage(),
                ),
        )
        .expect("failed to initialize sysinfo System");
        Self {
            started_at: Instant::now(),
            sys: Mutex::new(sys),
            stats: Mutex::new(BTreeMap::new()),
        }
    }

    /// Records the outcome, latency, and response size of a unary plugin execution.
    pub fn record_execution(
        &self,
        plugin_id: &str,
        latency: Duration,
        bytes_received: usize,
        ok: bool,
    ) {
        self.record_operation(plugin_id, "request", latency, bytes_received, ok);
    }

    pub fn record_operation(
        &self,
        plugin_id: &str,
        operation: &str,
        latency: Duration,
        bytes_received: usize,
        ok: bool,
    ) {
        let ms = latency.as_millis() as u64;
        let mut guard = self.stats.lock().expect("profiler stats lock poisoned");
        let entry = guard.entry(plugin_id.to_string()).or_default();
        *entry.operations.entry(operation.to_owned()).or_default() += 1;
        entry.total_requests += 1;
        if !ok {
            entry.failed_requests += 1;
        }
        entry.total_bytes_received += bytes_received as u64;
        entry.total_latency_ms += ms as u128;
        entry.last_latency_ms = ms;
        entry.min_latency_ms = Some(entry.min_latency_ms.map_or(ms, |cur| cur.min(ms)));
        entry.max_latency_ms = entry.max_latency_ms.max(ms);
    }

    /// Records a new streaming session opened on `plugin_id`.
    pub fn record_stream_opened(&self, plugin_id: &str) {
        let mut guard = self.stats.lock().expect("profiler stats lock poisoned");
        let entry = guard.entry(plugin_id.to_string()).or_default();
        entry.total_streams_opened += 1;
    }

    /// Resets accumulated per-plugin execution counters.
    pub fn reset_stats(&self) {
        self.stats
            .lock()
            .expect("profiler stats lock poisoned")
            .clear();
    }

    /// Captures a fresh [`KernelResourceSnapshot`] across the host process, all registered
    /// plugins (including external child PIDs), and active streaming sessions.
    pub async fn snapshot(
        &self,
        registry: &PluginRegistry,
        sessions: &SessionManager,
    ) -> KernelResourceSnapshot {
        let active_sessions_list = sessions.list().await;
        let mut session_counts: BTreeMap<String, usize> = BTreeMap::new();
        for s in &active_sessions_list {
            *session_counts.entry(s.plugin_id.clone()).or_insert(0) += 1;
        }

        let descriptors = registry.list();
        let host_pid_u32 = std::process::id();
        let mut pids_to_refresh = vec![Pid::from_u32(host_pid_u32)];
        for desc in &descriptors {
            if let Some(pid) = desc.pid {
                pids_to_refresh.push(Pid::from_u32(pid));
            }
        }

        let (sys_used, sys_total, kernel_process, plugin_proc_metrics) = {
            let mut sys = self.sys.lock().expect("profiler system lock poisoned");
            sys.refresh_memory();
            sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&pids_to_refresh),
                true,
                ProcessRefreshKind::nothing()
                    .with_cpu()
                    .with_memory()
                    .with_disk_usage(),
            );

            let host_metrics = read_process_metrics(&sys, host_pid_u32);
            let mut per_plugin = BTreeMap::new();
            for desc in &descriptors {
                if let Some(pid) = desc.pid {
                    per_plugin.insert(desc.manifest.id.clone(), read_process_metrics(&sys, pid));
                }
            }
            (
                sys.used_memory(),
                sys.total_memory(),
                host_metrics,
                per_plugin,
            )
        };

        let stats_guard = self.stats.lock().expect("profiler stats lock poisoned");
        let plugins = descriptors
            .into_iter()
            .map(|desc| {
                let id = desc.manifest.id;
                let active = session_counts.get(&id).copied().unwrap_or(0);
                let exec_metrics = stats_guard
                    .get(&id)
                    .map(|s| s.snapshot(active))
                    .unwrap_or(PluginExecutionMetrics {
                        active_sessions: active,
                        ..Default::default()
                    });
                let process_metrics = plugin_proc_metrics.get(&id).cloned();
                PluginResourceReport {
                    plugin_id: id,
                    runtime: desc.runtime,
                    pid: desc.pid,
                    process_metrics,
                    execution_metrics: exec_metrics,
                }
            })
            .collect();

        let captured_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        KernelResourceSnapshot {
            captured_at_ms,
            uptime_ms: self.started_at.elapsed().as_millis() as u64,
            system_memory_used_bytes: sys_used,
            system_memory_total_bytes: sys_total,
            kernel_process,
            plugins,
            total_active_sessions: active_sessions_list.len(),
        }
    }

    /// Spawns a background Tokio polling task that periodically refreshes resource metrics
    /// and publishes them over a [`watch::Receiver`] (e.g. for live Slint status bar updates).
    /// Polling stops automatically once all receivers are dropped.
    pub fn start_polling(
        self: &Arc<Self>,
        registry: Arc<PluginRegistry>,
        sessions: Arc<SessionManager>,
        interval: Duration,
    ) -> watch::Receiver<Option<KernelResourceSnapshot>> {
        let (tx, rx) = watch::channel(None);
        let profiler = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            loop {
                ticker.tick().await;
                let snap = profiler.snapshot(&registry, &sessions).await;
                if tx.send(Some(snap)).is_err() {
                    break;
                }
            }
        });
        rx
    }
}

fn read_process_metrics(sys: &System, pid_u32: u32) -> ProcessMetrics {
    match sys.process(Pid::from_u32(pid_u32)) {
        Some(proc_info) => {
            let disk = proc_info.disk_usage();
            ProcessMetrics {
                pid: pid_u32,
                state: ProcessState::Running,
                cpu_usage_percent: proc_info.cpu_usage(),
                memory_rss_bytes: proc_info.memory(),
                virtual_memory_bytes: proc_info.virtual_memory(),
                disk_read_bytes: disk.total_read_bytes,
                disk_written_bytes: disk.total_written_bytes,
                run_time_secs: proc_info.run_time(),
            }
        }
        None => ProcessMetrics {
            pid: pid_u32,
            state: ProcessState::Exited,
            cpu_usage_percent: 0.0,
            memory_rss_bytes: 0,
            virtual_memory_bytes: 0,
            disk_read_bytes: 0,
            disk_written_bytes: 0,
            run_time_secs: 0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_profiler_snapshot_and_execution_metrics() {
        let registry = PluginRegistry::new();
        let sessions = SessionManager::new();
        let profiler = registry.profiler();

        profiler.record_execution("sipa.http", Duration::from_millis(20), 512, true);
        profiler.record_execution("sipa.http", Duration::from_millis(60), 1024, false);
        profiler.record_stream_opened("sipa.websocket");

        let snap = profiler.snapshot(&registry, &sessions).await;
        assert_eq!(snap.kernel_process.pid, std::process::id());
        assert_eq!(snap.kernel_process.state, ProcessState::Running);
        assert!(snap.kernel_process.memory_rss_bytes > 0);
        assert!(snap.system_memory_total_bytes > 0);

        let guard = profiler.stats.lock().unwrap();
        let http_stats = guard.get("sipa.http").unwrap().snapshot(0);
        assert_eq!(http_stats.total_requests, 2);
        assert_eq!(http_stats.failed_requests, 1);
        assert_eq!(http_stats.total_bytes_received, 1536);
        assert_eq!(http_stats.min_latency_ms, Some(20));
        assert_eq!(http_stats.max_latency_ms, 60);
        assert!((http_stats.avg_latency_ms - 40.0).abs() < f64::EPSILON);
    }
}

use std::collections::VecDeque;
use std::io;
use std::path::Path;

use sipa_kernel::KernelResourceSnapshot;

// Keep the most recent 30 minutes at two-second intervals.
#[derive(serde::Serialize)]
struct Sample {
    #[serde(flatten)]
    snapshot: KernelResourceSnapshot,
    ui_thread_cpu_us: Option<u64>,
}

#[derive(Default)]
pub struct Report {
    samples: VecDeque<Sample>,
}

impl Report {
    pub fn push(&mut self, snapshot: KernelResourceSnapshot, ui_thread_cpu_us: Option<u64>) {
        if self.samples.len() >= 900 {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample {
            snapshot,
            ui_thread_cpu_us,
        });
    }

    pub fn write(&self, path: &Path, demo: bool) -> io::Result<()> {
        let data = serde_json::to_string(&self.samples)?.replace('<', "\\u003c");
        let html = include_str!("profile_report.html")
            .replace(
                "__SOURCE__",
                if demo {
                    "Example · Simulated requests, measured process metrics"
                } else {
                    "Desktop session"
                },
            )
            .replace("__DATA__", &data);
        let temporary = path.with_extension("html.tmp");
        std::fs::write(&temporary, html)?;
        std::fs::rename(temporary, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sipa_kernel::{PluginRegistry, SessionManager};
    #[tokio::test]
    async fn report_escapes_operation_names_and_keeps_counters() {
        let registry = PluginRegistry::new();
        let mut snapshot = registry.profiler().snapshot(&registry, &SessionManager::new()).await;
        snapshot.plugins.push(sipa_kernel::profiler::PluginResourceReport {
            plugin_id: "example.plugin".into(),
            runtime: sipa_plugin_sdk::PluginRuntime::ExternalProcess,
            pid: None,
            process_metrics: None,
            execution_metrics: sipa_kernel::profiler::PluginExecutionMetrics {
                operations: [("</script><b>".into(), 1)].into(),
                total_bytes_received: 45,
                ..Default::default()
            },
        });
        let mut report = Report::default();
        report.push(snapshot, None);
        let path = std::env::temp_dir().join(format!("sipa-{}.html", uuid::Uuid::new_v4()));
        report.write(&path, false).unwrap();
        let html = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(html.contains("\\u003c/script>"));
        assert!(html.contains("\"total_bytes_received\":45"));
        assert!(!html.contains("</script><b>"));
    }
}

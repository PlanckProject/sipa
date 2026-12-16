#[cfg(feature = "profiling")]
#[path = "../src/profile_report.rs"]
mod profile_report;

#[cfg(feature = "profiling")]
#[tokio::main]
async fn main() {
    use sipa_kernel::{PluginRegistry, SessionManager};
    use sipa_kernel::profiler::{PluginExecutionMetrics, PluginResourceReport};
    use sipa_plugin_sdk::PluginRuntime;
    use std::time::Duration;

    let registry = PluginRegistry::new();
    let sessions = SessionManager::new();
    let profiler = registry.profiler();
    let mut report = profile_report::Report::default();
    let mut snapshot = profiler.snapshot(&registry, &sessions).await;
    let mut sample = PluginResourceReport {
        plugin_id: "example.request".into(),
        runtime: PluginRuntime::ExternalProcess,
        pid: None,
        process_metrics: None,
        execution_metrics: PluginExecutionMetrics::default(),
    };
    snapshot.plugins.push(sample.clone());
    report.push(snapshot.clone(), None);
    for i in 1..=24 {
        let op = if i % 4 == 0 { "query" } else { "fetch" };
        let latency = 10 + (i * 37) % 125;
        let metrics = &mut sample.execution_metrics;
        *metrics.operations.entry(op.into()).or_default() += 1;
        metrics.total_requests += 1;
        metrics.failed_requests += u64::from(i == 9);
        metrics.total_bytes_received += 1024 * i;
        metrics.last_latency_ms = latency;
        metrics.min_latency_ms = Some(metrics.min_latency_ms.map_or(latency, |min| min.min(latency)));
        metrics.max_latency_ms = metrics.max_latency_ms.max(latency);
        metrics.avg_latency_ms += (latency as f64 - metrics.avg_latency_ms) / i as f64;
        tokio::time::sleep(Duration::from_millis(400)).await;
        snapshot = profiler.snapshot(&registry, &sessions).await;
        snapshot.plugins.push(sample.clone());
        report.push(snapshot.clone(), None);
    }
    report
        .write(std::path::Path::new("sipa-profile-example.html"), true)
        .unwrap();
    println!("{}", serde_json::to_string_pretty(&snapshot).unwrap());
}

#[cfg(not(feature = "profiling"))]
fn main() {
    eprintln!("Run this example with --features profiling");
}

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sipa_kernel::{PluginRegistry, SessionManager};
use slint::ComponentHandle;
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use crate::{AppWindow, preferences::UserPreferences, profile_report::Report};

pub struct Capture {
    tx: mpsc::UnboundedSender<Option<bool>>,
    task: tokio::task::JoinHandle<()>,
}

impl Capture {
    pub fn attach(
        ui: &AppWindow,
        runtime: &Runtime,
        registry: Arc<PluginRegistry>,
        sessions: Arc<SessionManager>,
        enabled: bool,
    ) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let notify = tx.clone();
        ui.on_capture_profiling(move |value| {
            let _ = notify.send(Some(value));
        });
        let weak = ui.as_weak();
        let directory = UserPreferences::default_path().with_file_name("profiles");
        let task = runtime.spawn(async move {
            let mut current: Option<(Report, PathBuf)> = None;
            let mut timer = tokio::time::interval(Duration::from_secs(2));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let profiler = registry.profiler();
            let mut ticks = 0u32;
            loop {
                let change = tokio::select! {
                    event = rx.recv() => Some(event.flatten()),
                    _ = timer.tick(), if current.is_some() => None,
                };
                if change == Some(Some(true)) {
                    if current.is_some() {
                        continue;
                    }
                    profiler.reset_stats();
                    let name = format!("sipa-{}.html", uuid::Uuid::new_v4());
                    current = Some((Report::default(), directory.join(name)));
                    ticks = 0;
                    timer.reset();
                }
                let stopping = matches!(change, Some(None | Some(false)));
                if let Some((report, path)) = &mut current {
                    let ui_cpu = if change == Some(None) {
                        None
                    } else {
                        let (send, receive) = tokio::sync::oneshot::channel();
                        let _ = weak.upgrade_in_event_loop(move |_| {
                            let _ =
                                send.send(sipa_kernel::ResourceProfiler::current_thread_cpu_us());
                        });
                        tokio::time::timeout(Duration::from_millis(250), receive)
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .flatten()
                    };
                    report.push(profiler.snapshot(&registry, &sessions).await, ui_cpu);
                    if ticks.is_multiple_of(5) || stopping {
                        let result = std::fs::create_dir_all(&directory)
                            .and_then(|_| report.write(path, false));
                        let message = match result {
                            Ok(()) => format!(
                                "{} · {}",
                                if stopping { "Saved" } else { "Recording" },
                                path.display()
                            ),
                            Err(e) => {
                                tracing::error!(%e, "Could not write profiling report");
                                format!("Report write failed · {e}")
                            }
                        };
                        let _ = weak
                            .upgrade_in_event_loop(move |ui| ui.set_profile_status(message.into()));
                    }
                    ticks = ticks.wrapping_add(1);
                }
                if stopping {
                    current = None;
                }
                if change == Some(None) {
                    break;
                }
            }
        });
        if enabled {
            let _ = tx.send(Some(true));
        }
        Self { tx, task }
    }

    pub fn finish(self, runtime: &Runtime) {
        let _ = self.tx.send(None);
        if let Err(error) = runtime.block_on(self.task) {
            tracing::error!(%error, "Could not finish profiling report");
        }
    }
}

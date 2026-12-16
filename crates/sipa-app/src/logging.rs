use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, RwLock};

use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Registry, fmt, reload};

/// Supported application log levels configurable in General Preferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogLevel {
    Debug,
    #[default]
    Info,
    Warning,
    Error,
}

impl LogLevel {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "DEBUG" => Self::Debug,
            "INFO" => Self::Info,
            "WARNING" | "WARN" => Self::Warning,
            "ERROR" => Self::Error,
            _ => Self::Info,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
        }
    }

    pub fn to_level_filter(self) -> LevelFilter {
        match self {
            Self::Debug => LevelFilter::DEBUG,
            Self::Info => LevelFilter::INFO,
            Self::Warning => LevelFilter::WARN,
            Self::Error => LevelFilter::ERROR,
        }
    }
}

#[derive(Clone, Default)]
struct SharedLogFile {
    inner: Arc<RwLock<Option<File>>>,
}

impl SharedLogFile {
    fn set_file(&self, file: Option<File>) {
        if let Ok(mut guard) = self.inner.write() {
            *guard = file;
        }
    }
}

struct SharedLogWriter {
    inner: Arc<RwLock<Option<File>>>,
}

impl Write for SharedLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Ok(mut guard) = self.inner.write()
            && let Some(file) = guard.as_mut()
        {
            file.write_all(buf)?;
            let _ = file.flush();
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Ok(mut guard) = self.inner.write()
            && let Some(file) = guard.as_mut()
        {
            file.flush()?;
        }
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for SharedLogFile {
    type Writer = SharedLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        SharedLogWriter {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// Runtime controller for project-wide file logging (`tracing` + `tracing-subscriber`).
/// Starts completely disabled (`OFF`) until enabled with a valid file path in settings.
#[derive(Clone)]
pub struct LogController {
    filter_handle: reload::Handle<EnvFilter, Registry>,
    file_sink: SharedLogFile,
}

impl LogController {
    /// Installs the global `tracing` subscriber with logging turned OFF by default.
    pub fn init_global() -> Self {
        let file_sink = SharedLogFile::default();
        let (filter_layer, filter_handle) = reload::Layer::new(EnvFilter::new("off"));

        let fmt_layer = fmt::layer()
            .with_ansi(false)
            .with_target(true)
            .with_thread_names(false)
            .with_writer(file_sink.clone());

        let _ = tracing_subscriber::registry()
            .with(filter_layer)
            .with(fmt_layer)
            .try_init();

        Self {
            filter_handle,
            file_sink,
        }
    }

    /// Dynamically applies logging settings at runtime without restarting the app.
    /// Returns a human-readable status message on success, or a validation/I/O error.
    pub fn apply(&self, enabled: bool, file_path: &str, level_str: &str) -> Result<String, String> {
        if !enabled {
            let _ = self.filter_handle.reload(EnvFilter::new("off"));
            self.file_sink.set_file(None);
            return Ok("Logging is off".into());
        }

        let trimmed_path = file_path.trim();
        if trimmed_path.is_empty() {
            let _ = self.filter_handle.reload(EnvFilter::new("off"));
            self.file_sink.set_file(None);
            return Err("Provide a log file path to enable logging.".into());
        }

        let path = Path::new(trimmed_path);
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("Failed to create log directory: {err}"))?;
        }

        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|err| format!("Failed to open log file '{}': {err}", path.display()))?;

        let level = LogLevel::parse(level_str);
        self.file_sink.set_file(Some(file));
        self.filter_handle
            .reload(EnvFilter::new(level.to_level_filter().to_string()))
            .map_err(|err| format!("Failed to update log level: {err}"))?;

        tracing::info!(
            level = level.as_str(),
            path = %path.display(),
            "Sipa logging enabled"
        );

        Ok(format!(
            "Logging {} to {}",
            level.as_str(),
            path.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_log_level_parsing() {
        assert_eq!(LogLevel::parse("DEBUG"), LogLevel::Debug);
        assert_eq!(LogLevel::parse("INFO"), LogLevel::Info);
        assert_eq!(LogLevel::parse("WARNING"), LogLevel::Warning);
        assert_eq!(LogLevel::parse("WARN"), LogLevel::Warning);
        assert_eq!(LogLevel::parse("ERROR"), LogLevel::Error);
        assert_eq!(LogLevel::parse("unknown"), LogLevel::Info);
    }

    #[test]
    fn test_shared_log_file_writes_only_when_attached() {
        let path = std::env::temp_dir().join(format!("sipa-log-test-{}.log", uuid::Uuid::new_v4()));
        let sink = SharedLogFile::default();

        // Off by default: writing is a silent no-op
        let mut w = sink.make_writer();
        w.write_all(b"ignored\n").unwrap();
        assert!(!path.exists());

        // Enable file sink
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        sink.set_file(Some(file));
        let mut w2 = sink.make_writer();
        w2.write_all(b"hello log\n").unwrap();

        let contents = std::fs::read_to_string(&path).unwrap();
        assert!(contents.contains("hello log"));

        // Detach file sink
        sink.set_file(None);
        let _ = std::fs::remove_file(&path);
    }
}

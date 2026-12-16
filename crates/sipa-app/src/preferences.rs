use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

fn default_log_level() -> String {
    "INFO".into()
}

fn default_workspaces_dir_string() -> String {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".sipa")
        .join("workspaces")
        .display()
        .to_string()
}

/// Persisted user preferences for the Sipa desktop app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPreferences {
    pub default_timeout_ms: u64,
    pub auto_save_workspace: bool,
    pub restore_tabs_on_startup: bool,
    #[serde(default = "default_workspaces_dir_string")]
    pub workspaces_dir: String,
    #[serde(default)]
    pub last_workspace_id: Option<String>,
    #[serde(default)]
    pub profiling_enabled: bool,
    #[serde(default)]
    pub logging_enabled: bool,
    #[serde(default)]
    pub log_file_path: String,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    pub theme_mode: String,
    pub editor_font_size: String,
}

impl Default for UserPreferences {
    fn default() -> Self {
        Self {
            default_timeout_ms: 30_000,
            auto_save_workspace: true,
            restore_tabs_on_startup: true,
            workspaces_dir: default_workspaces_dir_string(),
            last_workspace_id: None,
            profiling_enabled: false,
            logging_enabled: false,
            log_file_path: String::new(),
            log_level: default_log_level(),
            theme_mode: "Dark".into(),
            editor_font_size: "12px".into(),
        }
    }
}

impl UserPreferences {
    pub fn default_path() -> PathBuf {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".sipa")
            .join("preferences.json")
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> Result<(), std::io::Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_preferences_save_and_reload() {
        let path = std::env::temp_dir().join(format!("sipa-prefs-{}.json", uuid::Uuid::new_v4()));
        let mut prefs = UserPreferences::default();
        assert!(!prefs.logging_enabled);
        assert_eq!(prefs.log_level, "INFO");
        assert!(prefs.log_file_path.is_empty());

        prefs.theme_mode = "Midnight".into();
        prefs.default_timeout_ms = 15_000;
        prefs.logging_enabled = true;
        prefs.log_file_path = "C:/logs/sipa.log".into();
        prefs.log_level = "DEBUG".into();
        prefs.save_to(&path).unwrap();

        let reloaded = UserPreferences::load_from(&path);
        assert_eq!(reloaded, prefs);
        let _ = std::fs::remove_file(&path);
    }
}

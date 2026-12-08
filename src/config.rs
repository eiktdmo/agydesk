use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub search_root: String,
    pub dark_mode: bool,
    pub respect_gitignore: bool,
    pub include_hidden: bool,
    pub max_content_file_mb: u64,
    pub max_results: usize,
    pub exclude_dirs: Vec<String>,
    pub hotkey_focus_search: String,
    pub hotkey_tab_search: String,
    pub hotkey_tab_duplicates: String,
    pub hotkey_tab_settings: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        Self {
            search_root: home,
            dark_mode: true,
            respect_gitignore: true,
            include_hidden: false,
            max_content_file_mb: 2,
            max_results: 500,
            exclude_dirs: vec![
                ".git".into(),
                ".cache".into(),
                ".cargo".into(),
                ".rustup".into(),
                ".npm".into(),
                "node_modules".into(),
                "target".into(),
                ".venv".into(),
                "__pycache__".into(),
            ],
            hotkey_focus_search: "Ctrl+K".into(),
            hotkey_tab_search: "Ctrl+1".into(),
            hotkey_tab_duplicates: "Ctrl+2".into(),
            hotkey_tab_settings: "Ctrl+,".into(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> Option<PathBuf> {
        ProjectDirs::from("local", "agyapps", "agydesk")
            .map(|dirs| dirs.config_dir().join("config.json"))
    }

    pub fn load() -> Self {
        if let Some(path) = Self::config_path() {
            if let Ok(text) = fs::read_to_string(&path) {
                if let Ok(cfg) = serde_json::from_str::<Self>(&text) {
                    return cfg;
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        if let Some(path) = Self::config_path() {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(self) {
                let _ = fs::write(path, json);
            }
        }
    }
}

#[cfg(feature = "egui-ui")]
use crate::kde_theme::ThemeMode;
#[cfg(feature = "egui-ui")]
use directories::ProjectDirs;
#[cfg(feature = "egui-ui")]
use serde::{Deserialize, Serialize};
#[cfg(feature = "egui-ui")]
use std::fs;
#[cfg(feature = "egui-ui")]
use std::path::PathBuf;

pub fn default_bad_extensions() -> Vec<String> {
    vec![
        ".tmp".into(),
        ".bak".into(),
        ".part".into(),
        ".crdownload".into(),
        "~".into(),
        ".dmp".into(),
        ".chk".into(),
    ]
}

#[cfg(feature = "egui-ui")]
fn default_theme_mode() -> String {
    "system".into()
}

#[cfg(feature = "egui-ui")]
fn default_hotkey_toggle_preview() -> String {
    "Space".into()
}

#[cfg(feature = "egui-ui")]
fn default_hotkey_open_selected() -> String {
    "Enter".into()
}

#[cfg(feature = "egui-ui")]
fn default_hotkey_trash_selected() -> String {
    "Delete".into()
}

#[cfg(feature = "egui-ui")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub search_root: String,
    pub dark_mode: bool,
    #[serde(default = "default_theme_mode")]
    pub theme_mode: String,
    pub respect_gitignore: bool,
    pub include_hidden: bool,
    pub max_content_file_mb: u64,
    pub max_results: usize,
    pub exclude_dirs: Vec<String>,
    #[serde(default = "default_bad_extensions")]
    pub bad_extensions: Vec<String>,
    pub hotkey_focus_search: String,
    pub hotkey_tab_search: String,
    pub hotkey_tab_duplicates: String,
    pub hotkey_tab_settings: String,
    #[serde(default = "default_hotkey_toggle_preview")]
    pub hotkey_toggle_preview: String,
    #[serde(default = "default_hotkey_open_selected")]
    pub hotkey_open_selected: String,
    #[serde(default = "default_hotkey_trash_selected")]
    pub hotkey_trash_selected: String,
}

#[cfg(feature = "egui-ui")]
impl Default for AppConfig {
    fn default() -> Self {
        let home = directories::UserDirs::new()
            .map(|u| u.home_dir().to_string_lossy().to_string())
            .unwrap_or_else(|| ".".to_string());
        Self {
            search_root: home,
            dark_mode: true,
            theme_mode: default_theme_mode(),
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
            bad_extensions: default_bad_extensions(),
            hotkey_focus_search: "Ctrl+K".into(),
            hotkey_tab_search: "Ctrl+1".into(),
            hotkey_tab_duplicates: "Ctrl+2".into(),
            hotkey_tab_settings: "Ctrl+,".into(),
            hotkey_toggle_preview: default_hotkey_toggle_preview(),
            hotkey_open_selected: default_hotkey_open_selected(),
            hotkey_trash_selected: default_hotkey_trash_selected(),
        }
    }
}

#[cfg(feature = "egui-ui")]
impl AppConfig {
    pub fn resolved_theme_mode(&self) -> ThemeMode {
        let m = ThemeMode::from_str(&self.theme_mode);
        if self.theme_mode.is_empty() {
            if self.dark_mode {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            }
        } else {
            m
        }
    }

    pub fn set_theme_mode(&mut self, mode: ThemeMode) {
        self.theme_mode = mode.as_str().to_string();
        self.dark_mode = match mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::SystemKde => crate::kde_theme::load_kde_palette()
                .map(|p| p.is_dark)
                .unwrap_or(true),
        };
    }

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

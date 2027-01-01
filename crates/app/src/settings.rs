use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowPos {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSize {
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub appearance: String,
    pub theme: String,
    pub color: String,
    pub program_icons: bool,
    pub view: i32,
    pub sort: i32,
    pub descending: bool,
    pub details: bool,
    pub folder_sizes: bool,
    pub hidden_files: bool,
    pub file_extensions: bool,
    pub folder_colors: BTreeMap<String, String>,
    pub pinned: Vec<String>,
    pub menu_pins: BTreeMap<String, bool>,
    pub compress_format: String,
    pub compress_level: String,
    pub progress_details: BTreeMap<String, bool>,
    pub window_positions: BTreeMap<String, WindowPos>,
    pub window_sizes: BTreeMap<String, WindowSize>,
    pub quick_look_size: Option<WindowSize>,
    pub quick_look_details: bool,
    pub batch_rename_tab: i32,
    pub details_hint_shown: u32,
    pub games_view: i32,
    pub games_sort: i32,
    pub games_descending: bool,
    pub games_group_launcher: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            appearance: "system".to_string(),
            theme: "relief".to_string(),
            color: "forest".to_string(),
            program_icons: true,
            view: 4,
            sort: 0,
            descending: false,
            details: true,
            folder_sizes: false,
            hidden_files: false,
            file_extensions: true,
            folder_colors: BTreeMap::new(),
            pinned: Vec::new(),
            menu_pins: BTreeMap::new(),
            compress_format: "zip".to_string(),
            compress_level: "normal".to_string(),
            progress_details: BTreeMap::new(),
            window_positions: BTreeMap::new(),
            window_sizes: BTreeMap::new(),
            quick_look_size: None,
            quick_look_details: false,
            batch_rename_tab: 0,
            details_hint_shown: 0,
            games_view: 1,
            games_sort: 3,
            games_descending: true,
            games_group_launcher: false,
        }
    }
}

pub fn home() -> Option<PathBuf> {
    if let Some(folder) = std::env::var_os("LYNKO_SETTINGS") {
        return Some(PathBuf::from(folder));
    }
    dirs::config_dir().map(|folder| folder.join("Lynko"))
}

impl Settings {
    pub fn load() -> Self {
        home()
            .and_then(|folder| std::fs::read_to_string(folder.join("settings.json")).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(folder) = home() else { return };
        let Ok(text) = serde_json::to_string_pretty(self) else { return };
        let _ = std::fs::create_dir_all(&folder);
        let fresh = folder.join("settings.new");
        if std::fs::write(&fresh, text).is_ok() {
            let _ = std::fs::rename(fresh, folder.join("settings.json"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_option_defaults_match_explorer() {
        let defaults = Settings::default();
        assert!(!defaults.folder_sizes);
        assert!(!defaults.hidden_files);
        assert!(defaults.file_extensions);
        let parsed: Settings = serde_json::from_str("{}").unwrap();
        assert!(!parsed.folder_sizes);
        assert!(!parsed.hidden_files);
        assert!(parsed.file_extensions);
        assert!(parsed.menu_pins.is_empty());
        assert_eq!(parsed.compress_format, "zip");
        assert_eq!(parsed.compress_level, "normal");
    }

    #[test]
    fn menu_pins_roundtrip_in_settings_json() {
        let mut settings = Settings::default();
        settings.menu_pins.insert("shellex:{00000000-0000-0000-0000-000000000001}:archive".to_string(), true);
        settings.menu_pins.insert("pkg:example.app_1234567890abc:share".to_string(), false);
        settings.compress_format = "7z".to_string();
        settings.compress_level = "maximum".to_string();
        settings.progress_details.insert("compress".to_string(), true);
        settings.progress_details.insert("extract".to_string(), false);
        settings.window_positions.insert("compress".to_string(), WindowPos { x: 180, y: 240 });
        settings.quick_look_details = true;
        let raw = serde_json::to_string(&settings).unwrap();
        let loaded: Settings = serde_json::from_str(&raw).unwrap();
        assert_eq!(loaded.menu_pins, settings.menu_pins);
        assert_eq!(loaded.compress_format, "7z");
        assert_eq!(loaded.compress_level, "maximum");
        assert_eq!(loaded.progress_details.get("compress"), Some(&true));
        assert_eq!(loaded.progress_details.get("extract"), Some(&false));
        assert_eq!(loaded.window_positions.get("compress"), Some(&WindowPos { x: 180, y: 240 }));
        assert!(loaded.quick_look_details);
    }
}

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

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
    }
}

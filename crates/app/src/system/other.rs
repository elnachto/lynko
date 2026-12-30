use super::{Drive, Picture};
use std::fs::Metadata;

pub fn drives() -> Vec<Drive> {
    let drive = |label: &str, path: &str, removable, format: &str, total: u64, free: u64| Drive {
        label: label.to_string(),
        path: path.to_string(),
        removable,
        system: path == "/",
        format: format.to_string(),
        total: total << 30,
        free: free << 30,
    };
    vec![
        drive("Disk (/)", "/", false, "NTFS", 931, 194),
        drive("Kingston (/tmp)", "/tmp", true, "exFAT", 58, 40),
    ]
}

pub fn hidden(_data: &Metadata) -> bool {
    false
}

pub fn online_only(_data: &Metadata) -> bool {
    false
}

pub fn local_time(seconds: i64) -> i64 {
    seconds
}

pub fn prepare_thread() {}

pub fn picture(_path: &str, _size: u32, _thumbnail: bool) -> Option<Picture> {
    None
}

pub fn kind(_extension: &str, _folder: bool) -> Option<String> {
    None
}

pub fn opens_with(_extension: &str) -> Option<String> {
    None
}

pub fn open(_path: &str) {}

pub fn open_terminal(_folder: &str) {}

pub fn animations() -> bool {
    true
}

pub fn spanish() -> bool {
    std::env::var("LANG").is_ok_and(|language| language.starts_with("es"))
}

pub fn text_scale() -> f32 {
    std::env::var("LYNKO_TEXT")
        .ok()
        .and_then(|scale| scale.parse().ok())
        .unwrap_or(1.0)
}

pub fn dark() -> Option<bool> {
    None
}

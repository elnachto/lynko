use crate::{Picture, Place};
use std::fs::Metadata;

pub const BIG_FOLDER: &str = "/usr/bin";

pub fn drives() -> Vec<Place> {
    vec![Place {
        name: "Local disk (/)".to_string(),
        path: "/".to_string(),
        icon: "drive",
        drive: true,
    }]
}

pub fn hidden(_data: &Metadata) -> bool {
    false
}

pub fn local_time(seconds: i64) -> i64 {
    seconds
}

pub fn program_icon(_extension: &str) -> Option<Picture> {
    None
}

pub fn open_file(_path: &str) {}

pub fn animations_enabled() -> bool {
    true
}

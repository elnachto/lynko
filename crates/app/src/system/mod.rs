#[cfg(windows)]
mod files;
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use {files::*, pipe::*, windows::*};

#[cfg(not(windows))]
mod other;
#[cfg(not(windows))]
pub use other::*;

#[derive(PartialEq)]
pub struct Drive {
    pub label: String,
    pub path: String,
    pub removable: bool,
    pub system: bool,
    pub format: String,
    pub total: u64,
    pub free: u64,
}

pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

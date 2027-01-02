#[cfg(windows)]
mod documents;
#[cfg(windows)]
mod drag;
#[cfg(windows)]
mod files;
#[cfg(windows)]
mod frames;
#[cfg(windows)]
mod holders;
#[cfg(windows)]
mod install;
#[cfg(windows)]
mod keys;
#[cfg(windows)]
mod menu;
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use {documents::*, drag::*, files::*, frames::*, holders::*, install::*, keys::*, menu::*, pipe::*, windows::*};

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

#[derive(Clone)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ejected {
    Done,
    Busy,
    Failed,
}

pub struct RecentLink {
    pub link: String,
    pub target: String,
    pub opened: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Holder {
    pub process: u32,
    pub started: u64,
    pub name: String,
    pub program: String,
    pub closes: bool,
}

pub struct OpenWithApp {
    pub id: String,
    pub name: String,
    pub icon: Option<Picture>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MenuOutcome {
    Closed,
    Invoked,
    Busy,
    Elevated,
    Crashed,
    Hung,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskbarState {
    None,
    Indeterminate,
    Normal,
    Paused,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegHive {
    CurrentUser,
    LocalMachine,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegistryApp {
    pub key: String,
    pub display_name: String,
    pub install_location: String,
    pub display_icon: String,
    pub uninstall_string: String,
    pub publisher: String,
    pub url_info_about: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MenuLocation {
    pub parent: String,
    pub volume: String,
    pub drive_type: u32,
    pub sfgao: u32,
    pub cloud_attrs: u32,
    pub sync_root_id: Option<i64>,
}

#[derive(Clone)]
pub struct ShellItem {
    pub id: u32,
    pub index: u32,
    pub text: String,
    pub icon: Option<Picture>,
    pub builtin_shape: String,
    pub enabled: bool,
    pub submenu: bool,
    pub separator: bool,
    pub modern: bool,
    pub pin_id: String,
}

pub enum ShellMenuEvent {
    Items {
        items: Vec<ShellItem>,
        timed_out: Vec<String>,
    },
    LateItems(Vec<ShellItem>),
    Submenu { index: u32, items: Vec<ShellItem> },
    Done(MenuOutcome),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaMeta {
    pub duration_secs: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShortcutTarget {
    pub path: String,
    pub exists: bool,
    pub folder: bool,
}

#[derive(Clone, Default)]
pub struct Held {
    pub control: bool,
    pub shift: bool,
    pub allowed: u32,
}

#[cfg_attr(not(windows), allow(dead_code))]
pub enum Visit {
    Over {
        paths: std::sync::Arc<Vec<String>>,
        x: i32,
        y: i32,
        held: Held,
    },
    Drop {
        paths: std::sync::Arc<Vec<String>>,
        x: i32,
        y: i32,
        held: Held,
    },
    Leave,
}

pub fn key_settles() -> bool {
    (0..8).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(250));
        keys_ready()
    })
}

use serde::Serialize;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

#[cfg(windows)]
#[path = "windows.rs"]
mod system;
#[cfg(not(windows))]
#[path = "other.rs"]
mod system;

pub use system::{animations_enabled, open_file, program_icon};

pub const THEME: &str = include_str!("../../../themes/relief.lynkotheme");

#[derive(Clone, Serialize)]
pub struct Place {
    pub name: String,
    pub path: String,
    pub icon: &'static str,
    pub drive: bool,
}

#[derive(Clone, Serialize)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub folder: bool,
    pub size: String,
    pub modified: String,
    pub kind: String,
}

pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub fn theme_icons() -> HashMap<String, String> {
    #[derive(serde::Deserialize)]
    struct Theme {
        icons: HashMap<String, String>,
    }
    serde_json::from_str::<Theme>(THEME)
        .map(|theme| theme.icons)
        .unwrap_or_default()
}

pub fn places() -> Vec<Place> {
    let known: [(&str, Option<PathBuf>, &'static str); 6] = [
        ("Desktop", dirs::desktop_dir(), "folder-desktop"),
        ("Downloads", dirs::download_dir(), "folder-downloads"),
        ("Documents", dirs::document_dir(), "folder-documents"),
        ("Pictures", dirs::picture_dir(), "folder-pictures"),
        ("Music", dirs::audio_dir(), "folder-music"),
        ("Videos", dirs::video_dir(), "folder-videos"),
    ];
    let mut places: Vec<Place> = known
        .into_iter()
        .filter_map(|(name, path, icon)| {
            let path = path.filter(|path| path.is_dir())?;
            Some(Place {
                name: name.to_string(),
                path: path.to_string_lossy().into_owned(),
                icon,
                drive: false,
            })
        })
        .collect();
    places.extend(system::drives());
    places
}

pub fn list(folder: &str) -> std::io::Result<Vec<Entry>> {
    let mut found: Vec<(bool, String, Entry)> = Vec::new();
    for item in std::fs::read_dir(folder)?.flatten() {
        let Ok(data) = item.metadata() else { continue };
        if system::hidden(&data) {
            continue;
        }
        let name = item.file_name().to_string_lossy().into_owned();
        let is_folder = data.is_dir();
        let modified = data
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|time| stamp(system::local_time(time.as_secs() as i64)))
            .unwrap_or_default();
        found.push((
            !is_folder,
            name.to_lowercase(),
            Entry {
                path: item.path().to_string_lossy().into_owned(),
                kind: kind(&name, is_folder),
                size: if is_folder { String::new() } else { size(data.len()) },
                folder: is_folder,
                modified,
                name,
            },
        ));
    }
    found.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    Ok(found.into_iter().map(|(_, _, entry)| entry).collect())
}

pub fn parent(path: &str) -> Option<String> {
    Path::new(path)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .filter(|parent| !parent.is_empty())
}

pub fn extension(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn kind(name: &str, folder: bool) -> String {
    if folder {
        return "Folder".to_string();
    }
    match extension(name).as_str() {
        "" => "File".to_string(),
        other => format!("{} file", other.to_uppercase()),
    }
}

fn size(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit > 1 && value < 10.0 {
        format!("{value:.1} {}", units[unit])
    } else {
        format!("{value:.0} {}", units[unit])
    }
}

fn stamp(seconds: i64) -> String {
    let days = seconds.div_euclid(86400);
    let rest = seconds.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year}-{month:02}-{day:02} {:02}:{:02}", rest / 3600, rest % 3600 / 60)
}

pub fn testing() -> bool {
    flag("--test")
}

pub fn flag(name: &str) -> bool {
    std::env::args().any(|argument| argument == name)
}

fn watched() -> bool {
    testing() || flag("--trace")
}

pub fn big_folder() -> String {
    std::env::var("LYNKO_BIG_FOLDER").unwrap_or_else(|_| system::BIG_FOLDER.to_string())
}

pub fn report(line: &str) {
    if watched() {
        let mut output = std::io::stdout().lock();
        let _ = writeln!(output, "{line}");
        let _ = output.flush();
    }
}

pub fn quit_with_parent() {
    if watched() {
        std::thread::spawn(|| {
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            std::process::exit(0);
        });
    }
}

#[derive(Default)]
pub struct Meter {
    last: Option<Instant>,
    gaps: Vec<f64>,
}

impl Meter {
    pub fn frame(&mut self) {
        let now = Instant::now();
        if let Some(last) = self.last.replace(now) {
            self.gaps.push(now.duration_since(last).as_secs_f64() * 1000.0);
        }
    }

    pub fn pause(&mut self) {
        self.last = None;
    }

    pub fn finish(&mut self, label: &str) {
        report(&summary(label, &mut self.gaps));
        self.gaps.clear();
        self.last = None;
    }
}

pub fn summary(label: &str, values: &mut [f64]) -> String {
    values.sort_by(f64::total_cmp);
    let at = |share: f64| {
        values
            .get(((values.len() as f64 * share) as usize).min(values.len().saturating_sub(1)))
            .copied()
            .unwrap_or(0.0)
    };
    format!("{label} {:.2} {:.2} {:.2} {}", at(0.5), at(0.95), at(1.0), values.len())
}

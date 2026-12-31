use super::{Drive, Picture};
use crate::work::{free_name, join, name_of, Change, Job, Outcome};
use std::fs::Metadata;
use std::sync::Mutex;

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

static CLIPBOARD: Mutex<Option<(Vec<String>, bool)>> = Mutex::new(None);

fn copy(from: &str, to: &str) -> std::io::Result<()> {
    if !std::fs::metadata(from)?.is_dir() {
        return std::fs::copy(from, to).map(|_| ());
    }
    std::fs::create_dir_all(to)?;
    for item in std::fs::read_dir(from)?.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        copy(&join(from, &name), &join(to, &name))?;
    }
    Ok(())
}

pub fn perform(job: &Job, _owner: isize) -> Outcome {
    let bin = std::env::temp_dir().join("lynko-bin").to_string_lossy().into_owned();
    let _ = std::fs::create_dir_all(&bin);
    let mut outcome = Outcome::default();
    let mut note = |from: &str, to: String, trace: Vec<u8>, result: std::io::Result<()>| match result {
        Ok(()) => outcome.changes.push(Change {
            from: from.to_string(),
            to,
            trace,
        }),
        Err(error) => outcome.error = Some(error.to_string()),
    };
    match job {
        Job::Copy { paths, to } => {
            for path in paths {
                let target = join(to, &free_name(to, &name_of(path)));
                let result = copy(path, &target);
                note(path, target, Vec::new(), result);
            }
        }
        Job::Move { paths, to } => {
            for path in paths {
                let target = join(to, &free_name(to, &name_of(path)));
                let result = std::fs::rename(path, &target);
                note(path, target, Vec::new(), result);
            }
        }
        Job::Delete { paths, forever } => {
            for path in paths {
                let target = join(&bin, &free_name(&bin, &name_of(path)));
                let result = std::fs::rename(path, &target);
                let trace = if *forever { Vec::new() } else { target.into_bytes() };
                note(path, String::new(), trace, result);
            }
        }
        Job::Rename { path, name } => {
            let target = join(&crate::folder::parent(path).unwrap_or_default(), name);
            let result = std::fs::rename(path, &target);
            note(path, target, Vec::new(), result);
        }
        Job::Create { folder, name } => {
            let target = join(folder, name);
            let result = std::fs::create_dir(&target);
            note(folder, target, Vec::new(), result);
        }
        Job::Return(changes) => {
            for change in changes {
                let result = std::fs::rename(&change.to, &change.from);
                note(&change.to, change.from.clone(), Vec::new(), result);
            }
        }
        Job::Restore(changes) => {
            for change in changes {
                let kept = String::from_utf8_lossy(&change.trace).into_owned();
                let result = std::fs::rename(kept, &change.from);
                note(&change.from, change.from.clone(), Vec::new(), result);
            }
        }
    }
    outcome
}

pub fn put_files(paths: &[String], cut: bool, _owner: isize) -> bool {
    *CLIPBOARD.lock().unwrap() = Some((paths.to_vec(), cut));
    true
}

pub fn get_files(_owner: isize) -> Option<(Vec<String>, bool)> {
    CLIPBOARD.lock().unwrap().clone()
}

pub fn clear_files(_owner: isize) {
    CLIPBOARD.lock().unwrap().take();
}

pub fn has_files() -> bool {
    CLIPBOARD.lock().unwrap().is_some()
}

pub fn clipboard_turn() -> u32 {
    0
}

pub fn properties(_path: &str, _owner: isize) {}

pub struct Watch;

pub fn watch(_folder: &str, _changed: impl Fn() + Send + 'static) -> Option<Watch> {
    None
}

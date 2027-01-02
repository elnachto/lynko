use std::collections::HashSet;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub from: String,
    pub to: String,
    pub trace: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    Copy { paths: Vec<String>, to: String },
    Move { paths: Vec<String>, to: String },
    Delete { paths: Vec<String>, forever: bool },
    Rename { path: String, name: String },
    RenameMany(Vec<(String, String)>),
    Create { folder: String, name: String },
    Return(Vec<Change>),
    Restore(Vec<Change>),
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub changes: Vec<Change>,
    pub stopped: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Binned {
    pub path: String,
    pub folder: bool,
    pub size: u64,
    pub date: i64,
    pub trace: Vec<u8>,
}

#[cfg(any(windows, test))]
pub fn bin_record(bytes: &[u8]) -> Option<(String, u64, i64)> {
    let number = |at: usize| Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
    let start = match number(0)? {
        1 => 24,
        2 => 28,
        _ => return None,
    };
    let units: Vec<u16> = bytes
        .get(start..)?
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|unit| *unit != 0)
        .collect();
    let path = String::from_utf16(&units).ok().filter(|path| !path.is_empty())?;
    Some((path, number(8)?, number(16)? as i64 / 10_000_000 - 11_644_473_600))
}

pub fn name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn join(folder: &str, name: &str) -> String {
    Path::new(folder).join(name).to_string_lossy().into_owned()
}

pub fn key(path: &str) -> String {
    path.trim_end_matches(['\\', '/']).to_lowercase()
}

impl Job {
    fn targets(&self) -> Vec<String> {
        match self {
            Job::Copy { paths, to } | Job::Move { paths, to } => {
                paths.iter().map(|path| join(to, &name_of(path))).collect()
            }
            _ => Vec::new(),
        }
    }

    fn sources(&self) -> Option<HashSet<String>> {
        match self {
            Job::Copy { paths, .. } | Job::Move { paths, .. } | Job::Delete { paths, .. } => {
                Some(paths.iter().map(|path| key(path)).collect())
            }
            _ => None,
        }
    }

    pub fn occupied(&self) -> HashSet<String> {
        self.targets()
            .into_iter()
            .filter(|path| std::fs::symlink_metadata(path).is_ok())
            .map(|path| key(&path))
            .collect()
    }

    pub fn own_changes(&self, changes: Vec<Change>) -> Vec<Change> {
        match self.sources() {
            Some(sources) => changes
                .into_iter()
                .filter(|change| sources.contains(&key(&change.from)))
                .collect(),
            None => changes,
        }
    }

    pub fn undo(&self, changes: &[Change], occupied: &HashSet<String>) -> Option<Job> {
        let clean: Vec<Change> = changes
            .iter()
            .filter(|change| !occupied.contains(&key(&change.to)))
            .cloned()
            .collect();
        if clean.is_empty() {
            return None;
        }
        match self {
            Job::Copy { .. } | Job::Create { .. } => Some(Job::Delete {
                paths: clean.into_iter().map(|change| change.to).collect(),
                forever: false,
            }),
            Job::Move { .. } | Job::Rename { .. } => Some(Job::Return(clean)),
            Job::RenameMany(_) => Some(Job::RenameMany(
                clean
                    .into_iter()
                    .rev()
                    .map(|change| (change.to, name_of(&change.from)))
                    .collect(),
            )),
            Job::Delete { forever: false, .. } => {
                let kept: Vec<Change> =
                    clean.into_iter().filter(|change| !change.trace.is_empty()).collect();
                (!kept.is_empty()).then_some(Job::Restore(kept))
            }
            _ => None,
        }
    }
}

pub fn protected(path: &str) -> bool {
    let path = path.trim_end_matches(['\\', '/']).to_lowercase();
    let mut parts = path.split(['\\', '/']);
    if !parts.next().is_some_and(|drive| drive.ends_with(':')) {
        return false;
    }
    let (Some(first), second, third) = (parts.next(), parts.next(), parts.next()) else {
        return true;
    };
    let names = [
        "windows",
        "program files",
        "program files (x86)",
        "programdata",
        "users",
        "recovery",
        "system volume information",
        "$recycle.bin",
        "pagefile.sys",
        "hiberfil.sys",
        "swapfile.sys",
    ];
    match (second, third) {
        (None, _) => names.contains(&first),
        (Some(_), None) => first == "users",
        (Some(_), Some(third)) => first == "users" && third == "appdata" && path.ends_with("\\appdata"),
    }
}

pub fn free_name(folder: &str, wanted: &str) -> String {
    let taken = |name: &str| std::fs::symlink_metadata(Path::new(folder).join(name)).is_ok();
    if !taken(wanted) {
        return wanted.to_string();
    }
    (2..)
        .map(|number| format!("{wanted} ({number})"))
        .find(|name| !taken(name))
        .unwrap_or_default()
}

pub fn zip_stem(name: &str, folder: bool) -> String {
    let trimmed = name.trim_end_matches(['\\', '/']);
    let end = stem_length(trimmed, folder);
    let stem = trimmed.get(..end).unwrap_or(trimmed).trim();
    if stem.is_empty() {
        "Archive".to_string()
    } else {
        stem.to_string()
    }
}

pub fn free_archive_name(folder: &str, stem: &str, extension: &str) -> String {
    let stem = if stem.trim().is_empty() { "Archive" } else { stem.trim() };
    let ext = extension.trim_start_matches('.');
    let taken = |name: &str| std::fs::symlink_metadata(Path::new(folder).join(name)).is_ok();
    let first = format!("{stem}.{ext}");
    if !taken(&first) {
        return first;
    }
    (2..)
        .map(|number| format!("{stem} ({number}).{ext}"))
        .find(|name| !taken(name))
        .unwrap_or(first)
}

pub fn strip_archive_extension(name: &str, extension: &str) -> String {
    let trimmed = name.trim();
    let suffix = format!(".{}", extension.trim_start_matches('.'));
    if trimmed.len() > suffix.len()
        && trimmed[trimmed.len() - suffix.len()..].eq_ignore_ascii_case(&suffix)
    {
        trimmed[..trimmed.len() - suffix.len()].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn zip_destination(paths: &[String], focused: Option<&str>, location: &str, virtual_location: bool) -> Option<String> {
    if !virtual_location && !location.is_empty() {
        return Some(location.to_string());
    }
    let parents: Vec<String> = paths
        .iter()
        .filter_map(|path| crate::folder::outer(path))
        .collect();
    if let Some(first) = parents.first() {
        if parents.iter().all(|parent| parent.eq_ignore_ascii_case(first)) {
            return Some(first.clone());
        }
    }
    focused
        .and_then(crate::folder::outer)
        .or_else(|| parents.into_iter().next())
}

pub fn valid_name(name: &str) -> bool {
    let reserved = [
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
        "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];
    let stem = name.split('.').next().unwrap_or_default().trim().to_lowercase();
    !name.trim().is_empty()
        && !name.ends_with(['.', ' '])
        && !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        && !name.chars().any(char::is_control)
        && !reserved.contains(&stem.as_str())
}

pub fn stem_length(name: &str, folder: bool) -> usize {
    if folder {
        return name.len();
    }
    name.rfind('.').filter(|dot| *dot > 0).unwrap_or(name.len())
}

pub fn renamed_name(original: &str, typed: &str, folder: bool, extensions: bool) -> String {
    let typed = typed.trim();
    if typed.is_empty() || extensions || folder {
        return typed.to_string();
    }
    match original.rfind('.').filter(|dot| *dot > 0) {
        Some(dot) => format!("{typed}{}", &original[dot..]),
        None => typed.to_string(),
    }
}

pub fn inside_itself(paths: &[String], to: &str) -> bool {
    let target = key(to);
    paths.iter().any(|path| {
        let source = key(path);
        target == source || target.starts_with(&format!("{source}\\")) || target.starts_with(&format!("{source}/"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(from: &str, to: &str, trace: &[u8]) -> Change {
        Change {
            from: from.to_string(),
            to: to.to_string(),
            trace: trace.to_vec(),
        }
    }

    #[test]
    fn undo_never_touches_what_was_already_there() {
        let job = Job::Copy {
            paths: vec!["/a/new".into(), "/a/old".into()],
            to: "/b".into(),
        };
        let changes = [change("/a/new", "/b/new", &[]), change("/a/old", "/b/old", &[])];
        let occupied = HashSet::from(["/b/old".to_string()]);
        assert_eq!(
            job.undo(&changes, &occupied),
            Some(Job::Delete {
                paths: vec!["/b/new".into()],
                forever: false
            })
        );
        let occupied = HashSet::from(["/b/old".to_string(), "/b/new".to_string()]);
        assert_eq!(job.undo(&changes, &occupied), None);
    }

    #[test]
    fn deleted_forever_has_no_undo() {
        let job = Job::Delete {
            paths: vec!["/a".into()],
            forever: true,
        };
        assert_eq!(job.undo(&[change("/a", "", &[1])], &HashSet::new()), None);
        let job = Job::Delete {
            paths: vec!["/a".into()],
            forever: false,
        };
        assert_eq!(job.undo(&[change("/a", "", &[])], &HashSet::new()), None);
        assert!(job.undo(&[change("/a", "", &[1])], &HashSet::new()).is_some());
    }

    #[test]
    fn keeps_only_what_was_asked_for() {
        let job = Job::Copy {
            paths: vec!["C:\\Fotos".into()],
            to: "D:\\".into(),
        };
        let changes = vec![
            change("c:\\fotos\\1.jpg", "D:\\Fotos\\1.jpg", &[]),
            change("C:\\Fotos", "D:\\Fotos", &[]),
        ];
        assert_eq!(job.own_changes(changes).len(), 1);
    }

    #[test]
    fn reads_what_the_recycle_bin_wrote() {
        let path: Vec<u8> = "D:\\Año.txt\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let date = (1_700_000_000_u64 + 11_644_473_600) * 10_000_000;
        let mut bytes = [2_u64.to_le_bytes(), 9_u64.to_le_bytes(), date.to_le_bytes()].concat();
        bytes.extend(11_u32.to_le_bytes());
        bytes.extend(&path);
        assert_eq!(bin_record(&bytes), Some(("D:\\Año.txt".to_string(), 9, 1_700_000_000)));
        assert_eq!(bin_record(&bytes[..20]), None);
        assert_eq!(bin_record(&[0; 64]), None);
    }

    #[test]
    fn protects_what_windows_needs() {
        for path in ["C:\\", "C:\\Windows", "c:\\USERS\\", "C:\\Users\\me", "C:\\pagefile.sys", "C:\\Users\\me\\AppData"] {
            assert!(protected(path), "{path}");
        }
        for path in ["C:\\Users\\me\\Windows", "D:\\Photos", "C:\\Windows.old", "C:\\Users\\me\\AppData\\Local", "/home/me"] {
            assert!(!protected(path), "{path}");
        }
    }

    #[test]
    fn checks_names() {
        assert!(valid_name("Notas 2027.txt") && valid_name(".gitignore"));
        for name in ["", " ", "a/b", "a:b", "CON", "nul.txt", "x.", "a?"] {
            assert!(!valid_name(name), "{name}");
        }
        assert_eq!(stem_length("foto.final.jpg", false), 10);
        assert_eq!(stem_length(".gitignore", false), 10);
        assert_eq!(stem_length("v1.2", true), 4);
        assert_eq!(renamed_name("report.pdf", "summary", false, false), "summary.pdf");
        assert_eq!(renamed_name("report.pdf", "summary.txt", false, true), "summary.txt");
        assert_eq!(renamed_name("archive.tar.gz", "pack.tar", false, false), "pack.tar.gz");
        assert_eq!(renamed_name(".gitignore", ".env", false, false), ".env");
        assert_eq!(renamed_name("v1.2", "v2.0", true, false), "v2.0");
    }

    #[test]
    fn a_folder_cannot_go_inside_itself() {
        let paths = ["C:\\Fotos".to_string()];
        assert!(inside_itself(&paths, "c:\\fotos\\viaje"));
        assert!(inside_itself(&paths, "C:\\Fotos"));
        assert!(!inside_itself(&paths, "C:\\Fotos 2"));
    }

    #[test]
    fn picks_zip_stems_destinations_and_collision_free_names() {
        assert_eq!(zip_stem("report.pdf", false), "report");
        assert_eq!(zip_stem("archive.tar.gz", false), "archive.tar");
        assert_eq!(zip_stem(".gitignore", false), ".gitignore");
        assert_eq!(zip_stem("Photos", true), "Photos");
        assert_eq!(zip_stem("v1.2", true), "v1.2");
        assert_eq!(
            zip_destination(&["C:\\A\\x.txt".into(), "C:\\A\\y.txt".into()], None, ":search:x", true),
            Some("C:\\A".to_string())
        );
        assert_eq!(
            zip_destination(&["C:\\A\\x.txt".into(), "D:\\B\\y.txt".into()], Some("D:\\B\\y.txt"), ":search:x", true),
            Some("D:\\B".to_string())
        );
        assert_eq!(
            zip_destination(&["C:\\A\\x.txt".into()], None, "C:\\A", false),
            Some("C:\\A".to_string())
        );
        let root = std::env::temp_dir().join(format!("lynko-zip-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::create_dir_all(&root);
        let folder = root.to_string_lossy().into_owned();
        assert_eq!(free_archive_name(&folder, "notes", "zip"), "notes.zip");
        let _ = std::fs::write(root.join("notes.zip"), b"");
        assert_eq!(free_archive_name(&folder, "notes", "zip"), "notes (2).zip");
        let _ = std::fs::write(root.join("notes (2).zip"), b"");
        assert_eq!(free_archive_name(&folder, "notes", "zip"), "notes (3).zip");
        let _ = std::fs::write(root.join("notes.7z"), b"a");
        assert_eq!(free_archive_name(&folder, "notes", "7z"), "notes (2).7z");
        assert_eq!(free_archive_name(&folder, "notes", "tar.gz"), "notes.tar.gz");
        assert_eq!(strip_archive_extension("pack.tar.gz", "tar.gz"), "pack");
        assert_eq!(strip_archive_extension("pack.7Z", "7z"), "pack");
        assert_eq!(strip_archive_extension("pack", "zip"), "pack");
        let _ = std::fs::remove_dir_all(&root);
    }
}

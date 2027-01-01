use crate::system;
use crate::work::{join, name_of, Change, Outcome};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaseMode {
    #[default]
    Unchanged,
    Lower,
    Upper,
    Title,
}

impl CaseMode {
    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Lower,
            2 => Self::Upper,
            3 => Self::Title,
            _ => Self::Unchanged,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NumberPosition {
    #[default]
    Nowhere,
    Before,
    After,
}

impl NumberPosition {
    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Before,
            2 => Self::After,
            _ => Self::Nowhere,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct BatchOptions {
    pub name: String,
    pub find: String,
    pub replace: String,
    pub match_case: bool,
    pub number: NumberPosition,
    pub start: u32,
    pub prefix: String,
    pub suffix: String,
    pub case_mode: CaseMode,
    pub extension: String,
}

#[derive(Clone, Debug)]
pub struct BatchInput {
    pub path: String,
    pub name: String,
    pub folder: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictKind {
    None,
    Empty,
    InvalidChars,
    ReservedName,
    TooLong,
    DuplicateInBatch,
    ExistsOnDisk,
}

#[derive(Clone, Debug)]
pub struct PreviewItem {
    pub path: String,
    pub proposed: String,
    pub changed: bool,
    pub conflict: ConflictKind,
}

#[derive(Clone, Debug)]
pub struct BatchPlan {
    pub items: Vec<PreviewItem>,
    pub changed_count: usize,
    pub conflict_count: usize,
}

fn parent_dir(path: &str) -> String {
    Path::new(path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn norm_key(path: &str) -> String {
    path.trim_end_matches(['\\', '/']).to_lowercase()
}

fn split_stem_ext(name: &str, folder: bool) -> (&str, &str) {
    if folder {
        return (name, "");
    }
    if let Some(dot) = name.rfind('.') {
        if dot > 0 && dot + 1 < name.len() {
            return (&name[..dot], &name[dot + 1..]);
        }
    }
    (name, "")
}

fn replace_case_insensitive(text: &str, find: &str, replace: &str) -> String {
    if find.is_empty() {
        return text.to_string();
    }
    let needle: Vec<char> = find.chars().flat_map(|c| c.to_lowercase()).collect();
    if needle.is_empty() {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < chars.len() {
        if i + needle.len() <= lower.len() && lower[i..i + needle.len()] == needle[..] {
            out.push_str(replace);
            i += needle.len();
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn numbered(stem: &str, number: u32, width: usize, place: NumberPosition) -> String {
    let gap = |edge: Option<char>| if edge.is_none_or(|edge| " _-".contains(edge)) { "" } else { " " };
    match place {
        NumberPosition::Nowhere => stem.to_string(),
        NumberPosition::Before => format!("{number:0width$}{}{stem}", gap(stem.chars().next())),
        NumberPosition::After => format!("{stem}{}{number:0width$}", gap(stem.chars().last())),
    }
}

fn apply_case(text: &str, mode: CaseMode) -> String {
    match mode {
        CaseMode::Unchanged => text.to_string(),
        CaseMode::Lower => text.to_lowercase(),
        CaseMode::Upper => text.to_uppercase(),
        CaseMode::Title => {
            let mut out = String::with_capacity(text.len());
            let mut word_start = true;
            for ch in text.chars() {
                if ch.is_alphanumeric() {
                    if word_start {
                        for up in ch.to_uppercase() {
                            out.push(up);
                        }
                        word_start = false;
                    } else {
                        for lo in ch.to_lowercase() {
                            out.push(lo);
                        }
                    }
                } else {
                    out.push(ch);
                    word_start = true;
                }
            }
            out
        }
    }
}

pub fn is_reserved_windows_name(name: &str) -> bool {
    let trimmed = name.trim_end_matches(['.', ' ']);
    let base = trimmed.split('.').next().unwrap_or(trimmed);
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

fn validate_single_name(parent: &str, name: &str) -> ConflictKind {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.trim().is_empty()
        || name.ends_with(['.', ' '])
    {
        return ConflictKind::Empty;
    }
    if name
        .chars()
        .any(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 0x20)
    {
        return ConflictKind::InvalidChars;
    }
    if is_reserved_windows_name(name) {
        return ConflictKind::ReservedName;
    }
    let full = join(parent, name);
    if name.encode_utf16().count() > 255 || full.encode_utf16().count() > 259 {
        return ConflictKind::TooLong;
    }
    ConflictKind::None
}

pub fn compute_plan(inputs: &[BatchInput], opts: &BatchOptions) -> BatchPlan {
    compute_plan_with_exists(inputs, opts, |p| fs::symlink_metadata(p).is_ok())
}

pub fn compute_plan_with_exists(
    inputs: &[BatchInput],
    opts: &BatchOptions,
    exists: impl Fn(&str) -> bool,
) -> BatchPlan {
    let source_keys: HashSet<String> = inputs.iter().map(|i| norm_key(&i.path)).collect();
    let mut proposed_names: Vec<(String, String, String, ConflictKind)> = Vec::with_capacity(inputs.len());
    let mut target_counts: HashMap<String, usize> = HashMap::new();

    let last = opts.start.saturating_add(inputs.len().saturating_sub(1) as u32);
    let width = last.to_string().len();
    for (idx, item) in inputs.iter().enumerate() {
        let (orig_stem, orig_ext) = split_stem_ext(&item.name, item.folder);
        let mut stem = if opts.name.is_empty() { orig_stem.to_string() } else { opts.name.clone() };
        if !opts.find.is_empty() {
            stem = if opts.match_case {
                stem.replace(&opts.find, &opts.replace)
            } else {
                replace_case_insensitive(&stem, &opts.find, &opts.replace)
            };
        }
        stem = numbered(&stem, opts.start.saturating_add(idx as u32), width, opts.number);
        stem = apply_case(&format!("{}{}{}", opts.prefix, stem, opts.suffix), opts.case_mode);
        let final_name = if item.folder {
            stem
        } else {
            let ext = if opts.extension.is_empty() { orig_ext } else { &opts.extension };
            if ext.is_empty() {
                stem
            } else {
                format!("{stem}.{ext}")
            }
        };
        let parent = parent_dir(&item.path);
        let target_path = join(&parent, &final_name);
        let tkey = norm_key(&target_path);
        let mut conflict = validate_single_name(&parent, &final_name);
        if conflict == ConflictKind::None
            && tkey != norm_key(&item.path)
            && !source_keys.contains(&tkey)
            && exists(&target_path)
        {
            conflict = ConflictKind::ExistsOnDisk;
        }
        *target_counts.entry(tkey.clone()).or_insert(0) += 1;
        proposed_names.push((parent, final_name, tkey, conflict));
    }

    let mut items = Vec::with_capacity(inputs.len());
    let mut changed_count = 0usize;
    let mut conflict_count = 0usize;
    for (item, (_, proposed, tkey, mut conflict)) in inputs.iter().zip(proposed_names.into_iter()) {
        if conflict == ConflictKind::None && target_counts.get(&tkey).copied().unwrap_or(0) > 1 {
            conflict = ConflictKind::DuplicateInBatch;
        }
        let changed = proposed != item.name;
        if changed {
            changed_count += 1;
        }
        if conflict != ConflictKind::None {
            conflict_count += 1;
        }
        items.push(PreviewItem {
            path: item.path.clone(),
            proposed,
            changed,
            conflict,
        });
    }
    BatchPlan {
        items,
        changed_count,
        conflict_count,
    }
}

pub fn execute_batch_rename(pairs: &[(String, String)]) -> Outcome {
    let active: Vec<(String, String)> = pairs
        .iter()
        .filter(|(from, name)| !name.is_empty() && name_of(from) != *name)
        .map(|(from, name)| (from.clone(), join(&parent_dir(from), name)))
        .collect();
    let sources: HashSet<String> = active.iter().map(|(from, _)| norm_key(from)).collect();
    let (waiting, direct): (Vec<_>, Vec<_>) =
        active.into_iter().partition(|(_, to)| sources.contains(&norm_key(to)));

    let mut done: Vec<Change> = Vec::with_capacity(waiting.len() + direct.len());
    for (from, to) in &direct {
        if let Err(error) = system::rename_new(from, to) {
            return give_back(done, Vec::new(), error);
        }
        done.push(renamed(from, to));
    }
    let mut staged: Vec<(String, String, String)> = Vec::with_capacity(waiting.len());
    for (from, to) in waiting {
        let step = free_step(&from, staged.len());
        if let Err(error) = system::rename_new(&from, &step) {
            return give_back(done, staged, error);
        }
        staged.push((from, step, to));
    }
    while let Some((from, step, to)) = staged.pop() {
        if let Err(error) = system::rename_new(&step, &to) {
            staged.push((from, step, to));
            return give_back(done, staged, error);
        }
        done.push(renamed(&from, &to));
    }
    Outcome {
        changes: done,
        stopped: false,
        error: None,
    }
}

fn renamed(from: &str, to: &str) -> Change {
    Change {
        from: from.to_string(),
        to: to.to_string(),
        trace: Vec::new(),
    }
}

fn free_step(from: &str, number: usize) -> String {
    let (parent, process) = (parent_dir(from), std::process::id());
    (0..)
        .map(|salt| join(&parent, &format!(".lynko-ren-{process}-{number}-{salt}")))
        .find(|step| fs::symlink_metadata(step).is_err())
        .unwrap_or_default()
}

fn give_back(done: Vec<Change>, staged: Vec<(String, String, String)>, error: std::io::Error) -> Outcome {
    let steps: Vec<(String, String)> = staged
        .iter()
        .map(|(from, step, _)| (step.clone(), from.clone()))
        .chain(done.iter().map(|change| (change.to.clone(), change.from.clone())))
        .collect();
    let mut left: Vec<(String, String)> = steps;
    loop {
        let before = left.len();
        left.retain(|(now, original)| system::rename_new(now, original).is_err());
        if left.is_empty() || left.len() == before {
            break;
        }
    }
    let changes = left.iter().map(|(now, original)| renamed(original, now)).collect();
    Outcome {
        changes,
        stopped: false,
        error: Some(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work::Job;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lynko-batch-ren-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn sample(names: &[&str]) -> Vec<BatchInput> {
        names
            .iter()
            .map(|name| BatchInput {
                path: format!("C:\\Pics\\{name}"),
                name: name.to_string(),
                folder: false,
            })
            .collect()
    }

    fn proposed(names: &[&str], opts: &BatchOptions) -> Vec<String> {
        compute_plan_with_exists(&sample(names), opts, |_| false).items.into_iter().map(|item| item.proposed).collect()
    }

    #[test]
    fn names_numbers_and_additions_combine() {
        let mut opts = BatchOptions {
            name: "Trip".into(),
            number: NumberPosition::After,
            start: 9,
            ..Default::default()
        };
        assert_eq!(proposed(&["a.JPG", "b.JPG"], &opts), ["Trip 09.JPG", "Trip 10.JPG"]);
        opts.number = NumberPosition::Before;
        opts.prefix = "x_".into();
        opts.suffix = "_y".into();
        opts.extension = "png".into();
        assert_eq!(proposed(&["a.JPG", "b.JPG"], &opts), ["x_09 Trip_y.png", "x_10 Trip_y.png"]);
        let hash = BatchOptions { name: "C# notes".into(), number: NumberPosition::After, start: 1, ..Default::default() };
        assert_eq!(proposed(&["a.txt"], &hash), ["C# notes 1.txt"]);
    }

    #[test]
    fn replaces_with_or_without_matching_case() {
        let mut opts = BatchOptions { find: "img".into(), replace: "Photo".into(), ..Default::default() };
        assert_eq!(proposed(&["IMG_1.jpg", "img_2.jpg"], &opts), ["Photo_1.jpg", "Photo_2.jpg"]);
        opts.match_case = true;
        assert_eq!(proposed(&["IMG_1.jpg", "img_2.jpg"], &opts), ["IMG_1.jpg", "Photo_2.jpg"]);
        let title = BatchOptions { case_mode: CaseMode::Title, ..Default::default() };
        assert_eq!(proposed(&["my TRIP.JPG"], &title), ["My Trip.JPG"]);
    }

    #[test]
    fn detects_names_that_cannot_be_used() {
        let found = |opts: &BatchOptions| {
            compute_plan_with_exists(&sample(&["a.txt", "b.txt"]), opts, |path| path.ends_with("taken a.txt")).items[0].conflict
        };
        assert_eq!(found(&BatchOptions { name: "same".into(), ..Default::default() }), ConflictKind::DuplicateInBatch);
        assert_eq!(found(&BatchOptions { find: "a".into(), replace: "CON".into(), ..Default::default() }), ConflictKind::ReservedName);
        assert_eq!(found(&BatchOptions { prefix: "bad:".into(), ..Default::default() }), ConflictKind::InvalidChars);
        assert_eq!(found(&BatchOptions { prefix: "x".repeat(260), ..Default::default() }), ConflictKind::TooLong);
        assert_eq!(found(&BatchOptions { prefix: "taken ".into(), ..Default::default() }), ConflictKind::ExistsOnDisk);
        assert_eq!(found(&BatchOptions::default()), ConflictKind::None);
    }

    #[test]
    fn handles_intra_batch_collisions_swaps_chains_and_single_undo() {
        let dir = temp_dir("swap");
        let a = dir.join("1.txt");
        let b = dir.join("2.txt");
        let c = dir.join("3.txt");
        let _ = fs::write(&a, b"content-one");
        let _ = fs::write(&b, b"content-two");
        let _ = fs::write(&c, b"content-three");

        let pairs = vec![
            (a.to_string_lossy().into_owned(), "2.txt".to_string()),
            (b.to_string_lossy().into_owned(), "3.txt".to_string()),
            (c.to_string_lossy().into_owned(), "1.txt".to_string()),
        ];
        let job = Job::RenameMany(pairs.clone());
        let out = execute_batch_rename(&pairs);
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.changes.len(), 3);
        assert_eq!(fs::read(&a).unwrap_or_default(), b"content-three");
        assert_eq!(fs::read(&b).unwrap_or_default(), b"content-one");
        assert_eq!(fs::read(&c).unwrap_or_default(), b"content-two");

        let undo_job = job.undo(&out.changes, &HashSet::new());
        let Some(Job::RenameMany(undo_pairs)) = undo_job else {
            panic!("expected Job::RenameMany for batch undo");
        };
        let undone = execute_batch_rename(&undo_pairs);
        assert!(undone.error.is_none(), "{:?}", undone.error);
        assert_eq!(fs::read(&a).unwrap_or_default(), b"content-one");
        assert_eq!(fs::read(&b).unwrap_or_default(), b"content-two");
        assert_eq!(fs::read(&c).unwrap_or_default(), b"content-three");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shifting_numbers_never_overwrites_a_file() {
        let dir = std::env::temp_dir().join(format!("lynko-shift-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        let at = |number: usize| dir.join(format!("Photo {number}.txt")).to_string_lossy().into_owned();
        for number in 1..=3 {
            let _ = fs::write(at(number), format!("content {number}"));
        }
        let pairs: Vec<(String, String)> = (1..=3).map(|n| (at(n), format!("Photo {}.txt", n + 1))).collect();
        let outcome = execute_batch_rename(&pairs);
        assert!(outcome.error.is_none());
        for number in 1..=3 {
            assert_eq!(fs::read_to_string(at(number + 1)).unwrap_or_default(), format!("content {number}"));
        }
        let _ = fs::write(at(1), "someone else");
        let back: Vec<(String, String)> = (1..=3).rev().map(|n| (at(n + 1), format!("Photo {n}.txt"))).collect();
        let undone = execute_batch_rename(&back);
        assert!(undone.error.is_some());
        assert_eq!(fs::read_to_string(at(1)).unwrap_or_default(), "someone else");
        for number in 1..=3 {
            assert_eq!(fs::read_to_string(at(number + 1)).unwrap_or_default(), format!("content {number}"));
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

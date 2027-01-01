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

#[derive(Clone, Debug, Default)]
pub struct BatchOptions {
    pub find: String,
    pub replace: String,
    pub match_case: bool,
    pub numbering: bool,
    pub pattern: String,
    pub start: i64,
    pub step: i64,
    pub prefix: String,
    pub suffix: String,
    pub case_mode: CaseMode,
    pub change_ext: bool,
    pub new_ext: String,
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
    pub current: String,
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

fn format_number(value: i64, width: usize) -> String {
    if value < 0 {
        let abs = value.unsigned_abs();
        format!("-{abs:0>width$}")
    } else {
        format!("{value:0>width$}")
    }
}

fn apply_numbering_pattern(pattern: &str, original_stem: &str, number: i64) -> String {
    if pattern.is_empty() {
        return format!("{original_stem}_{}", format_number(number, 3));
    }
    let expanded = pattern.replace("{name}", original_stem);
    if let Some(start) = expanded.find('#') {
        let mut end = start;
        let bytes = expanded.as_bytes();
        while end < bytes.len() && bytes[end] == b'#' {
            end += 1;
        }
        let width = end - start;
        let formatted = format_number(number, width);
        let mut out = String::with_capacity(expanded.len() + 8);
        out.push_str(&expanded[..start]);
        out.push_str(&formatted);
        out.push_str(&expanded[end..]);
        out
    } else {
        let sep = if expanded.ends_with([' ', '_', '-']) { "" } else { " " };
        format!("{expanded}{sep}{number}")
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

    for (idx, item) in inputs.iter().enumerate() {
        let (orig_stem, orig_ext) = split_stem_ext(&item.name, item.folder);
        let mut stem = if opts.numbering {
            let num = opts.start.saturating_add((idx as i64).saturating_mul(opts.step));
            apply_numbering_pattern(&opts.pattern, orig_stem, num)
        } else {
            orig_stem.to_string()
        };
        if !opts.find.is_empty() {
            stem = if opts.match_case {
                stem.replace(&opts.find, &opts.replace)
            } else {
                replace_case_insensitive(&stem, &opts.find, &opts.replace)
            };
        }
        if !opts.prefix.is_empty() || !opts.suffix.is_empty() {
            stem = format!("{}{}{}", opts.prefix, stem, opts.suffix);
        }
        stem = apply_case(&stem, opts.case_mode);
        let final_name = if item.folder {
            stem
        } else {
            let ext = if opts.change_ext {
                opts.new_ext.trim().trim_start_matches('.')
            } else {
                orig_ext
            };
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
            current: item.name.clone(),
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
    let mut active: Vec<(String, String)> = Vec::new();
    for (from, new_name) in pairs {
        if new_name.is_empty() {
            continue;
        }
        let cur_name = name_of(from);
        if cur_name == *new_name {
            continue;
        }
        let to = join(&parent_dir(from), new_name);
        active.push((from.clone(), to));
    }
    if active.is_empty() {
        return Outcome::default();
    }

    let src_keys: HashSet<String> = active.iter().map(|(f, _)| norm_key(f)).collect();
    let pid = std::process::id();
    let mut staged: Vec<Option<String>> = vec![None; active.len()];

    for (idx, (from, to)) in active.iter().enumerate() {
        let same_ci = norm_key(from) == norm_key(to);
        let collides = same_ci || src_keys.contains(&norm_key(to));
        if !collides {
            continue;
        }
        let parent = parent_dir(from);
        let mut salt = 0u32;
        let temp = loop {
            let candidate = join(&parent, &format!(".lynko-ren-{pid}-{idx}-{salt}"));
            if fs::symlink_metadata(&candidate).is_err() {
                break candidate;
            }
            salt += 1;
        };
        if let Err(err) = fs::rename(from, &temp) {
            for (prev_idx, maybe_tmp) in staged.iter().enumerate() {
                if let Some(tmp) = maybe_tmp {
                    let _ = fs::rename(tmp, &active[prev_idx].0);
                }
            }
            return Outcome {
                changes: Vec::new(),
                stopped: false,
                error: Some(err.to_string()),
            };
        }
        staged[idx] = Some(temp);
    }

    let mut changes = Vec::with_capacity(active.len());
    for (idx, (from, to)) in active.iter().enumerate() {
        let current_src = staged[idx].as_deref().unwrap_or(from.as_str());
        match fs::rename(current_src, to) {
            Ok(()) => {
                staged[idx] = None;
                changes.push(Change {
                    from: from.clone(),
                    to: to.clone(),
                    trace: Vec::new(),
                });
            }
            Err(err) => {
                for (rem_idx, maybe_tmp) in staged.iter().enumerate() {
                    if let Some(tmp) = maybe_tmp {
                        let _ = fs::rename(tmp, &active[rem_idx].0);
                    }
                }
                return Outcome {
                    changes,
                    stopped: false,
                    error: Some(err.to_string()),
                };
            }
        }
    }

    Outcome {
        changes,
        stopped: false,
        error: None,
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

    #[test]
    fn numbering_pattern_prefix_suffix_case_and_extension_combine() {
        let inputs = vec![
            BatchInput { path: "C:\\Pics\\img_a.JPG".into(), name: "img_a.JPG".into(), folder: false },
            BatchInput { path: "C:\\Pics\\img_b.JPG".into(), name: "img_b.JPG".into(), folder: false },
            BatchInput { path: "C:\\Pics\\img_c.JPG".into(), name: "img_c.JPG".into(), folder: false },
        ];
        let opts = BatchOptions {
            numbering: true,
            pattern: "photo ###".into(),
            start: 10,
            step: 5,
            prefix: "trip_".into(),
            suffix: "_final".into(),
            case_mode: CaseMode::Title,
            change_ext: true,
            new_ext: "png".into(),
            ..Default::default()
        };
        let plan = compute_plan_with_exists(&inputs, &opts, |_| false);
        assert_eq!(plan.conflict_count, 0);
        assert_eq!(plan.changed_count, 3);
        assert_eq!(plan.items[0].proposed, "Trip_Photo 010_Final.png");
        assert_eq!(plan.items[1].proposed, "Trip_Photo 015_Final.png");
        assert_eq!(plan.items[2].proposed, "Trip_Photo 020_Final.png");
    }

    #[test]
    fn detects_duplicates_invalid_chars_reserved_names_and_too_long() {
        let inputs = vec![
            BatchInput { path: "C:\\Test\\a.txt".into(), name: "a.txt".into(), folder: false },
            BatchInput { path: "C:\\Test\\b.txt".into(), name: "b.txt".into(), folder: false },
        ];

        let dup_opts = BatchOptions {
            numbering: true,
            pattern: "same".into(),
            start: 1,
            step: 0,
            ..Default::default()
        };
        let dup_plan = compute_plan_with_exists(&inputs, &dup_opts, |_| false);
        assert_eq!(dup_plan.conflict_count, 2);
        assert_eq!(dup_plan.items[0].conflict, ConflictKind::DuplicateInBatch);
        assert_eq!(dup_plan.items[1].conflict, ConflictKind::DuplicateInBatch);

        let res_opts = BatchOptions {
            find: "a".into(),
            replace: "CON".into(),
            match_case: true,
            ..Default::default()
        };
        let res_plan = compute_plan_with_exists(&inputs, &res_opts, |_| false);
        assert_eq!(res_plan.items[0].conflict, ConflictKind::ReservedName);
        assert_eq!(res_plan.items[1].conflict, ConflictKind::None);

        let bad_opts = BatchOptions {
            prefix: "bad:name?".into(),
            ..Default::default()
        };
        let bad_plan = compute_plan_with_exists(&inputs, &bad_opts, |_| false);
        assert_eq!(bad_plan.items[0].conflict, ConflictKind::InvalidChars);

        let long_opts = BatchOptions {
            prefix: "x".repeat(260),
            ..Default::default()
        };
        let long_plan = compute_plan_with_exists(&inputs, &long_opts, |_| false);
        assert_eq!(long_plan.items[0].conflict, ConflictKind::TooLong);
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
}

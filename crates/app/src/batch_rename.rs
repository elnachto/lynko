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
    Replace,
    Before,
    After,
}

impl NumberPosition {
    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Before,
            2 => Self::After,
            _ => Self::Replace,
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
    pub number_pos: NumberPosition,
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
    pub diff_before: String,
    pub diff_changed: String,
    pub diff_after: String,
    pub changed: bool,
    pub conflict: ConflictKind,
}

#[derive(Clone, Debug)]
pub struct BatchPlan {
    pub items: Vec<PreviewItem>,
    pub changed_count: usize,
    pub conflict_count: usize,
}

pub fn diff_parts(current: &str, proposed: &str) -> (String, String, String) {
    if current == proposed {
        return (proposed.to_string(), String::new(), String::new());
    }
    let cur: Vec<char> = current.chars().collect();
    let prop: Vec<char> = proposed.chars().collect();
    let mut prefix = 0usize;
    while prefix < cur.len() && prefix < prop.len() && cur[prefix] == prop[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < cur.len() - prefix
        && suffix < prop.len() - prefix
        && cur[cur.len() - 1 - suffix] == prop[prop.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let before: String = prop[..prefix].iter().collect();
    let changed: String = prop[prefix..prop.len() - suffix].iter().collect();
    let after: String = prop[prop.len() - suffix..].iter().collect();
    (before, changed, after)
}

pub fn active_flags(opts: &BatchOptions) -> [bool; 5] {
    [
        !opts.find.is_empty(),
        opts.numbering,
        !opts.prefix.is_empty() || !opts.suffix.is_empty(),
        opts.case_mode != CaseMode::Unchanged,
        opts.change_ext,
    ]
}

pub fn active_summaries(opts: &BatchOptions, spanish: bool) -> Vec<(i32, String)> {
    let mut out = Vec::new();
    if !opts.find.is_empty() {
        let label = if opts.replace.is_empty() {
            if spanish {
                format!("Quitar \"{}\"", opts.find)
            } else {
                format!("Remove \"{}\"", opts.find)
            }
        } else if spanish {
            format!("Reemplazar \"{}\" por \"{}\"", opts.find, opts.replace)
        } else {
            format!("Replace \"{}\" with \"{}\"", opts.find, opts.replace)
        };
        out.push((0, label));
    }
    if opts.numbering {
        let label = if spanish {
            if opts.step != 1 {
                format!("Numerar desde {} (paso {})", opts.start, opts.step)
            } else {
                format!("Numerar desde {}", opts.start)
            }
        } else if opts.step != 1 {
            format!("Number from {} (step {})", opts.start, opts.step)
        } else {
            format!("Number from {}", opts.start)
        };
        out.push((1, label));
    }
    if !opts.prefix.is_empty() || !opts.suffix.is_empty() {
        let label = match (opts.prefix.is_empty(), opts.suffix.is_empty()) {
            (false, true) => {
                if spanish {
                    format!("Agregar \"{}\" antes", opts.prefix)
                } else {
                    format!("Add \"{}\" before", opts.prefix)
                }
            }
            (true, false) => {
                if spanish {
                    format!("Agregar \"{}\" después", opts.suffix)
                } else {
                    format!("Add \"{}\" after", opts.suffix)
                }
            }
            (false, false) => {
                if spanish {
                    format!("Agregar \"{}\" y \"{}\"", opts.prefix, opts.suffix)
                } else {
                    format!("Add \"{}\" and \"{}\"", opts.prefix, opts.suffix)
                }
            }
            (true, true) => String::new(),
        };
        if !label.is_empty() {
            out.push((2, label));
        }
    }
    if opts.case_mode != CaseMode::Unchanged {
        let label = match opts.case_mode {
            CaseMode::Lower => if spanish { "Minúsculas" } else { "Lowercase" },
            CaseMode::Upper => if spanish { "Mayúsculas" } else { "Uppercase" },
            CaseMode::Title => if spanish { "Tipo título" } else { "Title case" },
            CaseMode::Unchanged => "",
        };
        out.push((3, label.to_string()));
    }
    if opts.change_ext {
        let ext = opts.new_ext.trim().trim_start_matches('.');
        let label = if ext.is_empty() {
            if spanish { "Quitar extensión".to_string() } else { "Remove extension".to_string() }
        } else if spanish {
            format!("Extensión .{ext}")
        } else {
            format!("Extension .{ext}")
        };
        out.push((4, label));
    }
    out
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

fn expand_hash_pattern(pattern: &str, number: i64) -> String {
    if let Some(start) = pattern.find('#') {
        let mut end = start;
        let bytes = pattern.as_bytes();
        while end < bytes.len() && bytes[end] == b'#' {
            end += 1;
        }
        let width = end - start;
        let formatted = format_number(number, width);
        let mut out = String::with_capacity(pattern.len() + 8);
        out.push_str(&pattern[..start]);
        out.push_str(&formatted);
        out.push_str(&pattern[end..]);
        out
    } else {
        let sep = if pattern.ends_with([' ', '_', '-']) { "" } else { " " };
        format!("{pattern}{sep}{number}")
    }
}

fn apply_numbering_pattern(
    pattern: &str,
    original_stem: &str,
    number: i64,
    pos: NumberPosition,
) -> String {
    match pos {
        NumberPosition::Replace => {
            if pattern.is_empty() {
                return format!("{original_stem}_{}", format_number(number, 3));
            }
            let expanded = pattern.replace("{name}", original_stem);
            expand_hash_pattern(&expanded, number)
        }
        NumberPosition::Before => {
            if pattern.is_empty() {
                format!("{number} {original_stem}")
            } else {
                let piece = expand_hash_pattern(pattern, number);
                let sep = if piece.ends_with([' ', '_', '-']) || original_stem.starts_with([' ', '_', '-']) {
                    ""
                } else {
                    " "
                };
                format!("{piece}{sep}{original_stem}")
            }
        }
        NumberPosition::After => {
            if pattern.is_empty() {
                format!("{original_stem} {number}")
            } else {
                let piece = expand_hash_pattern(pattern, number);
                let sep = if original_stem.ends_with([' ', '_', '-']) || piece.starts_with([' ', '_', '-']) {
                    ""
                } else {
                    " "
                };
                format!("{original_stem}{sep}{piece}")
            }
        }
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
        let mut stem = orig_stem.to_string();
        if opts.numbering && opts.number_pos == NumberPosition::Replace {
            let num = opts.start.saturating_add((idx as i64).saturating_mul(opts.step));
            stem = apply_numbering_pattern(&opts.pattern, orig_stem, num, opts.number_pos);
        }
        if !opts.find.is_empty() {
            stem = if opts.match_case {
                stem.replace(&opts.find, &opts.replace)
            } else {
                replace_case_insensitive(&stem, &opts.find, &opts.replace)
            };
        }
        if opts.numbering && opts.number_pos != NumberPosition::Replace {
            let num = opts.start.saturating_add((idx as i64).saturating_mul(opts.step));
            stem = apply_numbering_pattern(&opts.pattern, &stem, num, opts.number_pos);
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
        let (diff_before, diff_changed, diff_after) = if changed {
            diff_parts(&item.name, &proposed)
        } else {
            (proposed.clone(), String::new(), String::new())
        };
        items.push(PreviewItem {
            path: item.path.clone(),
            current: item.name.clone(),
            proposed,
            diff_before,
            diff_changed,
            diff_after,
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

    #[test]
    fn numbering_positions_diff_highlights_and_active_summaries() {
        let inputs = vec![
            BatchInput { path: "C:\\Pics\\IMG_01.jpg".into(), name: "IMG_01.jpg".into(), folder: false },
            BatchInput { path: "C:\\Pics\\IMG_02.jpg".into(), name: "IMG_02.jpg".into(), folder: false },
        ];
        let opts = BatchOptions {
            find: "IMG".into(),
            replace: "Foto".into(),
            numbering: true,
            pattern: "##".into(),
            start: 1,
            step: 1,
            number_pos: NumberPosition::Before,
            ..Default::default()
        };
        let plan = compute_plan_with_exists(&inputs, &opts, |_| false);
        assert_eq!(plan.items[0].proposed, "01 Foto_01.jpg");
        assert_eq!(plan.items[1].proposed, "02 Foto_02.jpg");
        assert_eq!(plan.items[0].diff_before, "");
        assert_eq!(plan.items[0].diff_changed, "01 Foto");
        assert_eq!(plan.items[0].diff_after, "_01.jpg");
        assert_eq!(active_flags(&opts), [true, true, false, false, false]);
        let summaries = active_summaries(&opts, true);
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0], (0, "Reemplazar \"IMG\" por \"Foto\"".to_string()));
        assert_eq!(summaries[1], (1, "Numerar desde 1".to_string()));

        let after_opts = BatchOptions {
            numbering: true,
            pattern: "v#".into(),
            start: 2,
            step: 2,
            number_pos: NumberPosition::After,
            ..Default::default()
        };
        let after_plan = compute_plan_with_exists(&inputs, &after_opts, |_| false);
        assert_eq!(after_plan.items[0].proposed, "IMG_01 v2.jpg");
        assert_eq!(after_plan.items[1].proposed, "IMG_02 v4.jpg");
        assert_eq!(after_plan.items[0].diff_before, "IMG_01");
        assert_eq!(after_plan.items[0].diff_changed, " v2");
        assert_eq!(after_plan.items[0].diff_after, ".jpg");
    }
}

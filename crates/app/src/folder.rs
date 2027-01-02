use crate::layout::Group;
use crate::system;
use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrder};
use std::time::UNIX_EPOCH;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Here,
    Recycled,
    Gone,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub state: State,
    pub name: String,
    pub path: String,
    pub folder: bool,
    pub hidden: bool,
    pub online: bool,
    pub size: u64,
    pub modified: i64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sort {
    Name,
    Modified,
    Kind,
    Size,
}

pub fn list(folder: &str) -> std::io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in std::fs::read_dir(folder)?.flatten() {
        let Ok(data) = item.metadata() else { continue };
        if system::system_file(&data) || item.file_name().to_str().is_some_and(crate::copies::unfinished) {
            continue;
        }
        let is_folder = if data.is_symlink() {
            item.path().is_dir()
        } else {
            data.is_dir()
        };
        let modified = data
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |time| time.as_secs() as i64);
        entries.push(Entry {
            state: State::Here,
            name: item.file_name().to_string_lossy().into_owned(),
            path: item.path().to_string_lossy().into_owned(),
            folder: is_folder,
            hidden: system::hidden(&data),
            online: system::online_only(&data),
            size: if is_folder { 0 } else { data.len() },
            modified,
        });
    }
    Ok(entries)
}

struct Row {
    index: usize,
    name: String,
    kind: String,
    key: u8,
}

pub fn arrange(
    entries: &[Entry],
    filter: &str,
    sort: Sort,
    descending: bool,
    grouped: bool,
    show_hidden: bool,
    spanish: bool,
    now: i64,
    mut kind: impl FnMut(&Entry) -> String,
    say: impl Fn(&str, &str) -> String,
) -> (Vec<usize>, Vec<Group>) {
    let words: Vec<String> = filter.to_lowercase().split_whitespace().map(String::from).collect();
    let calendar = (grouped && sort == Sort::Modified).then(|| Calendar::new(now, spanish));
    let mut rows: Vec<Row> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| show_hidden || !entry.hidden)
        .map(|(index, entry)| (index, entry.name.to_lowercase(), entry))
        .filter(|(_, name, _)| words.iter().all(|word| name.contains(word.as_str())))
        .map(|(index, name, entry)| {
            let kind = if sort == Sort::Kind && (!grouped || !entry.folder) {
                kind(entry)
            } else {
                String::new()
            };
            let key = if !grouped {
                0
            } else {
                match sort {
                    Sort::Name => if entry.folder { 0 } else { name_bucket(&entry.name, spanish) },
                    Sort::Modified => calendar.as_ref().map_or(0, |calendar| calendar.age(entry.modified) as u8),
                    Sort::Kind => 0,
                    Sort::Size => size_bucket(entry),
                }
            };
            Row { index, name, kind, key }
        })
        .collect();
    let top = if grouped && sort == Sort::Kind {
        let top = top_kinds(&rows, entries);
        for row in &mut rows {
            row.key = if entries[row.index].folder {
                0
            } else {
                top.iter().position(|name| *name == row.kind).map_or(7, |position| position as u8 + 1)
            };
        }
        top
    } else {
        Vec::new()
    };
    rows.sort_by(|a, b| compare_rows(a, b, entries, sort, descending, grouped));
    let groups = if !grouped || rows.is_empty() {
        vec![Group {
            title: String::new(),
            start: 0,
            count: rows.len(),
        }]
    } else {
        let mut groups = Vec::new();
        let mut start = 0;
        while start < rows.len() {
            let key = rows[start].key;
            let mut end = start + 1;
            while end < rows.len() && rows[end].key == key {
                end += 1;
            }
            groups.push(Group {
                title: group_title(sort, key, &top, &say),
                start,
                count: end - start,
            });
            start = end;
        }
        if groups.len() == 1 {
            groups[0].title.clear();
        }
        groups
    };
    (rows.into_iter().map(|row| row.index).collect(), groups)
}

fn compare_rows(a: &Row, b: &Row, entries: &[Entry], sort: Sort, descending: bool, grouped: bool) -> Ordering {
    let (first, second) = (&entries[a.index], &entries[b.index]);
    if !grouped {
        let compared = match sort {
            Sort::Name => natural(&a.name, &b.name),
            Sort::Modified => first.modified.cmp(&second.modified),
            Sort::Kind => a.kind.cmp(&b.kind),
            Sort::Size => first.size.cmp(&second.size),
        };
        let compared = if descending { compared.reverse() } else { compared };
        return compared.then_with(|| natural(&a.name, &b.name));
    }
    match sort {
        Sort::Name => (a.key > 0).cmp(&(b.key > 0)).then_with(|| {
            let compared = a.key.cmp(&b.key).then_with(|| natural(&a.name, &b.name));
            if descending { compared.reverse() } else { compared }
        }),
        Sort::Modified => {
            let compared = first.modified.cmp(&second.modified);
            let compared = if descending { compared.reverse() } else { compared };
            compared.then_with(|| natural(&a.name, &b.name))
        }
        Sort::Kind => {
            let band = |key: u8| match key {
                0 => 0u8,
                7 => 2u8,
                _ => 1u8,
            };
            band(a.key)
                .cmp(&band(b.key))
                .then_with(|| {
                    let compared = match band(a.key) {
                        1 => a.key.cmp(&b.key),
                        2 => a.kind.cmp(&b.kind),
                        _ => Ordering::Equal,
                    };
                    if descending { compared.reverse() } else { compared }
                })
                .then_with(|| natural(&a.name, &b.name))
        }
        Sort::Size => a
            .key
            .saturating_sub(6)
            .cmp(&b.key.saturating_sub(6))
            .then_with(|| {
                let compared = first.size.cmp(&second.size);
                if descending { compared.reverse() } else { compared }
            })
            .then_with(|| natural(&a.name, &b.name)),
    }
}

fn top_kinds(rows: &[Row], entries: &[Entry]) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for row in rows {
        if !entries[row.index].folder {
            *counts.entry(row.kind.as_str()).or_insert(0) += 1;
        }
    }
    let mut ranked: Vec<(&str, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    ranked.truncate(6);
    ranked.into_iter().map(|(name, _)| name.to_string()).collect()
}

fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (x, rest_a) = number(a);
                let (y, rest_b) = number(b);
                let compared = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
                if compared != Ordering::Equal {
                    return compared;
                }
                (a, b) = (rest_a, rest_b);
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(y);
                }
                (a, b) = (&a[1..], &b[1..]);
            }
        }
    }
}

fn number(text: &[u8]) -> (&[u8], &[u8]) {
    let end = text.iter().take_while(|c| c.is_ascii_digit()).count();
    let zeros = text[..end].iter().take_while(|c| **c == b'0').count();
    (&text[zeros..end], &text[end..])
}

pub fn extension(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

pub fn is_shortcut(name: &str) -> bool {
    extension(name) == "lnk"
}

pub fn shown_name(name: &str, folder: bool, extensions: bool) -> &str {
    if extensions || folder {
        return name;
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 => &name[..dot],
        _ => name,
    }
}

pub fn folder_size(path: &str, stop: &AtomicBool) -> Option<u64> {
    let mut stack = vec![std::path::PathBuf::from(path)];
    let mut total = 0u64;
    while let Some(dir) = stack.pop() {
        if stop.load(AtomicOrder::Relaxed) {
            return None;
        }
        let Ok(items) = std::fs::read_dir(dir) else { continue };
        for item in items.flatten() {
            let Ok(kind) = item.file_type() else { continue };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                stack.push(item.path());
            } else if let Ok(data) = item.metadata() {
                total = total.saturating_add(data.len());
            }
        }
    }
    (!stop.load(AtomicOrder::Relaxed)).then_some(total)
}

const MAX_FOLDER_SIZES: usize = 5000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CachedSize {
    pub size: u64,
    pub modified: i64,
    pub stale: bool,
}

pub struct FolderSizes {
    entries: HashMap<String, CachedSize>,
    order: VecDeque<String>,
    cap: usize,
}

impl Default for FolderSizes {
    fn default() -> Self {
        Self::with_cap(MAX_FOLDER_SIZES)
    }
}

fn cache_key(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() || trimmed.ends_with(':') {
        path.to_lowercase()
    } else {
        trimmed.to_lowercase()
    }
}

impl FolderSizes {
    pub fn with_cap(cap: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    pub fn get(&self, path: &str) -> Option<CachedSize> {
        self.entries.get(&cache_key(path)).copied()
    }

    pub fn needs_measure(&self, path: &str, modified: i64) -> bool {
        match self.get(path) {
            None => true,
            Some(cached) => {
                cached.stale || (cached.modified != 0 && modified != 0 && cached.modified != modified)
            }
        }
    }

    pub fn put(&mut self, path: &str, size: u64, modified: i64) {
        let key = cache_key(path);
        let value = CachedSize {
            size,
            modified,
            stale: false,
        };
        if self.entries.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
        }
        while self.entries.len() > self.cap {
            let Some(oldest) = self.order.pop_front() else { break };
            self.entries.remove(&oldest);
        }
    }

    pub fn mark_stale(&mut self, path: &str) {
        if let Some(entry) = self.entries.get_mut(&cache_key(path)) {
            entry.stale = true;
        }
    }

    pub fn mark_ancestors_stale(&mut self, path: &str) {
        let mut current = Some(path.to_string());
        while let Some(folder) = current {
            self.mark_stale(&folder);
            current = outer(&folder);
        }
    }
}

pub fn parent(path: &str) -> Option<String> {
    Path::new(path)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .filter(|parent| !parent.is_empty())
}

pub fn outer(path: &str) -> Option<String> {
    let path = path.trim_end_matches(['\\', '/']);
    let cut = path.rfind(['\\', '/'])?;
    let whole = cut == 0 || path[..cut].ends_with(':');
    Some(path[..cut + usize::from(whole)].to_string())
}

pub fn last_name(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    match trimmed.rsplit(['\\', '/']).next() {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => path.to_string(),
    }
}

pub fn size(bytes: u64, spanish: bool) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let text = if unit > 1 && value < 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    };
    let text = if spanish { text.replace('.', ",") } else { text };
    format!("{text} {}", units[unit])
}

fn civil(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719468;
    let era = shifted.div_euclid(146097);
    let of_era = shifted.rem_euclid(146097);
    let year = (of_era - of_era / 1460 + of_era / 36524 - of_era / 146096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let part = (5 * of_year + 2) / 153;
    let day = of_year - (153 * part + 2) / 5 + 1;
    let month = if part < 10 { part + 3 } else { part - 9 };
    (year + era * 400 + i64::from(month <= 2), month, day)
}

pub struct Calendar {
    limits: [i64; 8],
}

impl Calendar {
    pub fn new(now: i64, from_monday: bool) -> Self {
        let today = system::local_time(now).div_euclid(86400);
        let (_, month, day) = civil(today);
        let weekday = (today + if from_monday { 3 } else { 4 }).rem_euclid(7);
        let this_month = today - day + 1;
        let last_month = this_month - civil(this_month - 1).2;
        let mut this_year = this_month;
        for _ in 1..month {
            this_year -= civil(this_year - 1).2;
        }
        let week = today - weekday;
        Self {
            limits: [today + 1, today, today - 1, week, week - 7, this_month, last_month, this_year],
        }
    }

    pub fn age(&self, seconds: i64) -> usize {
        if seconds == 0 {
            return 9;
        }
        let day = system::local_time(seconds).div_euclid(86400);
        self.limits.iter().position(|limit| day >= *limit).unwrap_or(8)
    }
}

pub fn age_name(age: usize) -> (&'static str, &'static str) {
    [
        ("Later", "Más adelante"),
        ("Today", "Hoy"),
        ("Yesterday", "Ayer"),
        ("Earlier this week", "Al principio de esta semana"),
        ("Last week", "La semana pasada"),
        ("Earlier this month", "Al principio de este mes"),
        ("Last month", "El mes pasado"),
        ("Earlier this year", "Al principio de este año"),
        ("A long time ago", "Hace mucho tiempo"),
        ("No date", "Sin fecha"),
    ][age.min(9)]
}

fn plain_letter(c: char) -> char {
    match c {
        'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
        'ú' | 'ù' | 'ü' | 'û' => 'u',
        'ç' => 'c',
        'ý' | 'ÿ' => 'y',
        other => other,
    }
}

fn name_bucket(name: &str, spanish: bool) -> u8 {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return 1;
    };
    if first.is_ascii_digit() {
        return 2;
    }
    let lowered = first.to_lowercase().next().unwrap_or(first);
    if lowered == 'ñ' || (lowered == 'n' && chars.next() == Some('\u{303}')) {
        return if spanish { 17 } else { 16 };
    }
    match plain_letter(lowered) {
        c @ 'a'..='n' => 3 + (c as u8 - b'a'),
        c @ 'o'..='z' => 18 + (c as u8 - b'o'),
        _ => 1,
    }
}

fn size_bucket(entry: &Entry) -> u8 {
    if entry.size == 0 && entry.folder {
        return 7;
    }
    if entry.size == 0 && entry.state != State::Here {
        return 8;
    }
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if entry.size == 0 {
        0
    } else if entry.size <= 16 * KB {
        1
    } else if entry.size <= MB {
        2
    } else if entry.size <= 128 * MB {
        3
    } else if entry.size <= GB {
        4
    } else if entry.size <= 4 * GB {
        5
    } else {
        6
    }
}

fn size_name(bucket: usize) -> (&'static str, &'static str) {
    [
        ("Empty (0 KB)", "Vacío (0 KB)"),
        ("Tiny (0 - 16 KB)", "Diminuto (0 - 16 KB)"),
        ("Small (16 KB - 1 MB)", "Pequeño (16 KB - 1 MB)"),
        ("Medium (1 - 128 MB)", "Mediano (1 - 128 MB)"),
        ("Large (128 MB - 1 GB)", "Grande (128 MB - 1 GB)"),
        ("Huge (1 - 4 GB)", "Enorme (1 - 4 GB)"),
        ("Gigantic (> 4 GB)", "Gigante (> 4 GB)"),
        ("Folders", "Carpetas"),
        ("No size", "Sin tamaño"),
    ][bucket.min(8)]
}

fn group_title(sort: Sort, key: u8, top: &[String], say: &impl Fn(&str, &str) -> String) -> String {
    match sort {
        Sort::Name => match key {
            0 => say("Folders", "Carpetas"),
            1 => say("Symbols", "Símbolos"),
            2 => "0 - 9".to_string(),
            3..=16 => ((b'A' + key - 3) as char).to_string(),
            17 => "Ñ".to_string(),
            18..=29 => ((b'O' + key - 18) as char).to_string(),
            _ => say("Symbols", "Símbolos"),
        },
        Sort::Modified => {
            let (english, spanish) = age_name(key as usize);
            say(english, spanish)
        }
        Sort::Kind => match key {
            0 => say("Folders", "Carpetas"),
            1..=6 => top.get((key - 1) as usize).cloned().unwrap_or_default(),
            _ => say("Others", "Otros"),
        },
        Sort::Size => {
            let (english, spanish) = size_name(key as usize);
            say(english, spanish)
        }
    }
}

pub fn date(seconds: i64, spanish: bool) -> String {
    if seconds == 0 {
        return String::new();
    }
    let seconds = system::local_time(seconds);
    let (days, rest) = (seconds.div_euclid(86400), seconds.rem_euclid(86400));
    let (year, month, day) = civil(days);
    let (hour, minute) = (rest / 3600, rest % 3600 / 60);
    if spanish {
        format!("{day:02}/{month:02}/{year} {hour:02}:{minute:02}")
    } else {
        format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}")
    }
}

pub fn ago(seconds: i64, now: i64, spanish: bool) -> String {
    let day = |moment: i64| system::local_time(moment).div_euclid(86400);
    let days = day(now) - day(seconds);
    match (days, spanish) {
        (i64::MIN..=0, true) => "Hoy".to_string(),
        (i64::MIN..=0, false) => "Today".to_string(),
        (1, true) => "Ayer".to_string(),
        (1, false) => "Yesterday".to_string(),
        (2..=30, true) => format!("Hace {days} días"),
        (2..=30, false) => format!("{days} days ago"),
        _ => date(seconds, spanish).split(' ').next().unwrap_or_default().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_how_long_ago_in_days() {
        let noon = 1_798_800_000 / 86400 * 86400 + 43200;
        assert_eq!(ago(noon, noon, true), "Hoy");
        assert_eq!(ago(noon - 86400, noon, false), "Yesterday");
        assert_eq!(ago(noon - 5 * 86400, noon, true), "Hace 5 días");
        assert!(ago(noon - 90 * 86400, noon, true).contains('/'));
    }

    fn entry(name: &str, folder: bool, size: u64) -> Entry {
        Entry {
            state: State::Here,
            name: name.to_string(),
            path: name.to_string(),
            folder,
            hidden: false,
            online: false,
            size,
            modified: size as i64,
        }
    }

    fn names(entries: &[Entry], order: Vec<usize>) -> Vec<&str> {
        order.into_iter().map(|i| entries[i].name.as_str()).collect()
    }

    fn say(spanish: bool) -> impl Fn(&str, &str) -> String {
        move |english, translated| if spanish { translated } else { english }.to_string()
    }

    fn grouped_names<'a>(entries: &'a [Entry], order: &[usize], groups: &[Group]) -> Vec<(String, Vec<&'a str>)> {
        groups
            .iter()
            .map(|group| {
                let items = order[group.start..group.start + group.count]
                    .iter()
                    .map(|i| entries[*i].name.as_str())
                    .collect();
                (group.title.clone(), items)
            })
            .collect()
    }

    #[test]
    fn sorts_numbers_by_value_and_folders_first() {
        let entries = [
            entry("file10.txt", false, 1),
            entry("file2.txt", false, 3),
            entry("zoo", true, 0),
            entry("File1.txt", false, 2),
        ];
        let (order, _) = arrange(&entries, "", Sort::Name, false, true, false, false, 0, |_| String::new(), say(false));
        assert_eq!(names(&entries, order), ["zoo", "File1.txt", "file2.txt", "file10.txt"]);
        let (order, _) = arrange(&entries, "", Sort::Size, true, true, false, false, 0, |_| String::new(), say(false));
        assert_eq!(names(&entries, order), ["file2.txt", "File1.txt", "file10.txt", "zoo"]);
    }

    #[test]
    fn filters_by_every_word() {
        let entries = [entry("Thesis final.docx", false, 1), entry("Thesis draft.docx", false, 1)];
        let (order, _) = arrange(&entries, "FINAL thes", Sort::Name, false, true, false, false, 0, |_| String::new(), say(false));
        assert_eq!(names(&entries, order), ["Thesis final.docx"]);
    }

    #[test]
    fn groups_names_with_accents_digits_and_symbols() {
        let entries = [
            entry("Árbol.txt", false, 1),
            entry("apple.txt", false, 1),
            entry("éxito.txt", false, 1),
            entry("Übung.txt", false, 1),
            entry("9lives.txt", false, 1),
            entry("_notes.txt", false, 1),
            entry("~temp.txt", false, 1),
            entry("Work", true, 0),
        ];
        let (order, groups) = arrange(&entries, "", Sort::Name, false, true, false, false, 0, |_| String::new(), say(false));
        assert_eq!(
            grouped_names(&entries, &order, &groups),
            vec![
                ("Folders".into(), vec!["Work"]),
                ("Symbols".into(), vec!["_notes.txt", "~temp.txt"]),
                ("0 - 9".into(), vec!["9lives.txt"]),
                ("A".into(), vec!["apple.txt", "Árbol.txt"]),
                ("E".into(), vec!["éxito.txt"]),
                ("U".into(), vec!["Übung.txt"]),
            ]
        );
        let (order, groups) = arrange(&entries, "", Sort::Name, true, true, false, true, 0, |_| String::new(), say(true));
        assert_eq!(
            grouped_names(&entries, &order, &groups),
            vec![
                ("Carpetas".into(), vec!["Work"]),
                ("U".into(), vec!["Übung.txt"]),
                ("E".into(), vec!["éxito.txt"]),
                ("A".into(), vec!["Árbol.txt", "apple.txt"]),
                ("0 - 9".into(), vec!["9lives.txt"]),
                ("Símbolos".into(), vec!["~temp.txt", "_notes.txt"]),
            ]
        );
    }

    #[test]
    fn places_n_tilde_by_language() {
        let entries = [
            entry("oso.txt", false, 1),
            entry("Ñandú.txt", false, 1),
            entry("nube.txt", false, 1),
            entry("ñame.txt", false, 1),
            entry("N\u{303}u.txt", false, 1),
        ];
        let (order, groups) = arrange(&entries, "", Sort::Name, false, true, false, true, 0, |_| String::new(), say(true));
        assert_eq!(
            grouped_names(&entries, &order, &groups),
            vec![
                ("N".into(), vec!["nube.txt"]),
                ("Ñ".into(), vec!["N\u{303}u.txt", "ñame.txt", "Ñandú.txt"]),
                ("O".into(), vec!["oso.txt"]),
            ]
        );
        let (order, groups) = arrange(&entries, "", Sort::Name, true, true, false, true, 0, |_| String::new(), say(true));
        assert_eq!(
            grouped_names(&entries, &order, &groups),
            vec![
                ("O".into(), vec!["oso.txt"]),
                ("Ñ".into(), vec!["Ñandú.txt", "ñame.txt", "N\u{303}u.txt"]),
                ("N".into(), vec!["nube.txt"]),
            ]
        );
        let (order, groups) = arrange(&entries, "", Sort::Name, false, true, false, false, 0, |_| String::new(), say(false));
        assert_eq!(
            grouped_names(&entries, &order, &groups),
            vec![
                ("N".into(), vec!["nube.txt", "N\u{303}u.txt", "ñame.txt", "Ñandú.txt"]),
                ("O".into(), vec!["oso.txt"]),
            ]
        );
    }

    #[test]
    fn groups_by_size_and_puts_unsized_last() {
        let mut gone = entry("missing.bin", false, 0);
        gone.state = State::Gone;
        let entries = [
            entry("empty.txt", false, 0),
            entry("tiny.txt", false, 100),
            entry("small.txt", false, 20_000),
            entry("sized_folder", true, 20_001),
            entry("medium.txt", false, 2 << 20),
            entry("large.txt", false, 200 << 20),
            entry("huge.txt", false, 2 << 30),
            entry("gigantic.txt", false, 5 << 30),
            entry("folder_a", true, 0),
            gone,
        ];
        let (order, groups) = arrange(&entries, "", Sort::Size, false, true, false, false, 0, |_| String::new(), say(false));
        assert_eq!(
            grouped_names(&entries, &order, &groups),
            vec![
                ("Empty (0 KB)".into(), vec!["empty.txt"]),
                ("Tiny (0 - 16 KB)".into(), vec!["tiny.txt"]),
                ("Small (16 KB - 1 MB)".into(), vec!["small.txt", "sized_folder"]),
                ("Medium (1 - 128 MB)".into(), vec!["medium.txt"]),
                ("Large (128 MB - 1 GB)".into(), vec!["large.txt"]),
                ("Huge (1 - 4 GB)".into(), vec!["huge.txt"]),
                ("Gigantic (> 4 GB)".into(), vec!["gigantic.txt"]),
                ("Folders".into(), vec!["folder_a"]),
                ("No size".into(), vec!["missing.bin"]),
            ]
        );
        let (order, groups) = arrange(&entries, "", Sort::Size, true, true, false, true, 0, |_| String::new(), say(true));
        assert_eq!(
            grouped_names(&entries, &order, &groups),
            vec![
                ("Gigante (> 4 GB)".into(), vec!["gigantic.txt"]),
                ("Enorme (1 - 4 GB)".into(), vec!["huge.txt"]),
                ("Grande (128 MB - 1 GB)".into(), vec!["large.txt"]),
                ("Mediano (1 - 128 MB)".into(), vec!["medium.txt"]),
                ("Pequeño (16 KB - 1 MB)".into(), vec!["sized_folder", "small.txt"]),
                ("Diminuto (0 - 16 KB)".into(), vec!["tiny.txt"]),
                ("Vacío (0 KB)".into(), vec!["empty.txt"]),
                ("Carpetas".into(), vec!["folder_a"]),
                ("Sin tamaño".into(), vec!["missing.bin"]),
            ]
        );
    }

    #[test]
    fn groups_by_type_top_six_and_others() {
        let entries = [
            entry("Docs", true, 0),
            entry("a1.png", false, 1),
            entry("a2.png", false, 1),
            entry("a3.png", false, 1),
            entry("b1.txt", false, 1),
            entry("b2.txt", false, 1),
            entry("c1.pdf", false, 1),
            entry("c2.pdf", false, 1),
            entry("d.a", false, 1),
            entry("e.b", false, 1),
            entry("f.c", false, 1),
            entry("g.d", false, 1),
            entry("h.e", false, 1),
        ];
        let kind = |entry: &Entry| extension(&entry.name).to_uppercase();
        let (order, groups) = arrange(&entries, "", Sort::Kind, false, true, false, false, 0, kind, say(false));
        assert_eq!(
            grouped_names(&entries, &order, &groups),
            vec![
                ("Folders".into(), vec!["Docs"]),
                ("PNG".into(), vec!["a1.png", "a2.png", "a3.png"]),
                ("PDF".into(), vec!["c1.pdf", "c2.pdf"]),
                ("TXT".into(), vec!["b1.txt", "b2.txt"]),
                ("A".into(), vec!["d.a"]),
                ("B".into(), vec!["e.b"]),
                ("C".into(), vec!["f.c"]),
                ("Others".into(), vec!["g.d", "h.e"]),
            ]
        );
        let (order, groups) = arrange(&entries, "", Sort::Kind, true, true, false, true, 0, kind, say(true));
        assert_eq!(
            grouped_names(&entries, &order, &groups),
            vec![
                ("Carpetas".into(), vec!["Docs"]),
                ("C".into(), vec!["f.c"]),
                ("B".into(), vec!["e.b"]),
                ("A".into(), vec!["d.a"]),
                ("TXT".into(), vec!["b1.txt", "b2.txt"]),
                ("PDF".into(), vec!["c1.pdf", "c2.pdf"]),
                ("PNG".into(), vec!["a1.png", "a2.png", "a3.png"]),
                ("Otros".into(), vec!["h.e", "g.d"]),
            ]
        );
    }

    #[test]
    fn groups_dates_and_hides_single_or_empty_titles() {
        let day = |days: i64| 1_798_675_200 + 43_200 + days * 86400;
        let now = day(0);
        let mut today = entry("new.txt", false, 1);
        today.modified = now;
        let mut timeless = entry("old.txt", false, 1);
        timeless.modified = 0;
        let dated = [timeless, today];
        let (order, groups) = arrange(&dated, "", Sort::Modified, true, true, false, false, now, |_| String::new(), say(false));
        assert_eq!(
            grouped_names(&dated, &order, &groups),
            vec![("Today".into(), vec!["new.txt"]), ("No date".into(), vec!["old.txt"])]
        );
        let (order, groups) = arrange(&dated, "", Sort::Modified, false, true, false, true, now, |_| String::new(), say(true));
        assert_eq!(
            grouped_names(&dated, &order, &groups),
            vec![("Sin fecha".into(), vec!["old.txt"]), ("Hoy".into(), vec!["new.txt"])]
        );
        let same_letter = [entry("alpha.txt", false, 10), entry("Ángel.txt", false, 20)];
        let (_, groups) = arrange(&same_letter, "", Sort::Name, false, true, false, false, now, |_| String::new(), say(false));
        assert_eq!(groups, vec![Group { title: String::new(), start: 0, count: 2 }]);
        let (_, groups) = arrange(&same_letter, "", Sort::Size, false, true, false, false, now, |_| String::new(), say(false));
        assert_eq!(groups, vec![Group { title: String::new(), start: 0, count: 2 }]);
        let (_, groups) = arrange(&[], "", Sort::Name, false, true, false, false, now, |_| String::new(), say(false));
        assert_eq!(groups, vec![Group { title: String::new(), start: 0, count: 0 }]);
        let ungrouped = [entry("a.txt", false, 1), entry("b.png", false, 1)];
        let (_, groups) = arrange(&ungrouped, "", Sort::Kind, false, false, false, false, now, |entry| extension(&entry.name), say(false));
        assert_eq!(groups, vec![Group { title: String::new(), start: 0, count: 2 }]);
    }

    #[test]
    fn walks_up_from_any_path() {
        assert_eq!(outer("C:\\Users\\me").as_deref(), Some("C:\\Users"));
        assert_eq!(outer("C:\\Users").as_deref(), Some("C:\\"));
        assert_eq!(outer("C:\\"), None);
        assert_eq!(last_name("C:\\Users\\me.txt"), "me.txt");
        assert_eq!(last_name("C:\\"), "C:");
    }

    #[test]
    fn names_how_old_things_are() {
        let day = |days: i64| 1_798_675_200 + 43_200 + days * 86400;
        assert!(date(day(0), false).starts_with("2026-12-31"));
        let calendar = Calendar::new(day(0), true);
        let ages: Vec<_> = [1, 0, -1, -2, -3, -4, -10, -11, -30, -31, -60, -61, -364, -365]
            .map(|days| calendar.age(day(days)))
            .to_vec();
        assert_eq!(ages, [0, 1, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8]);
        assert_eq!(calendar.age(0), 9);
        assert_eq!(Calendar::new(day(0), false).age(day(-4)), 3);
        let january = Calendar::new(day(1), true);
        assert_eq!([0, -1, -4, -5, -12].map(|days| january.age(day(days))), [2, 3, 4, 4, 6]);
    }

    #[test]
    fn formats_sizes_and_dates() {
        assert_eq!(size(2_516_582, true), "2,4 MB");
        assert_eq!(size(999, false), "999 B");
        assert_eq!(size(71 << 20, false), "71 MB");
        assert!(date(1_798_661_895, false).starts_with("2026-12-30"));
        assert_eq!(date(0, true), "");
    }

    #[test]
    fn recognizes_shortcuts() {
        assert!(is_shortcut("App.lnk"));
        assert!(is_shortcut("Folder.LNK"));
        assert!(!is_shortcut("notes.txt"));
        assert!(!is_shortcut("lnk"));
    }

    #[test]
    fn hides_extensions_without_touching_folders_or_dotfiles() {
        assert_eq!(shown_name("report.pdf", false, true), "report.pdf");
        assert_eq!(shown_name("report.pdf", false, false), "report");
        assert_eq!(shown_name("archive.tar.gz", false, false), "archive.tar");
        assert_eq!(shown_name(".gitignore", false, false), ".gitignore");
        assert_eq!(shown_name("README", false, false), "README");
        assert_eq!(shown_name("v1.2", true, false), "v1.2");
    }

    #[test]
    fn filters_hidden_entries_by_switch_and_measures_folder_size() {
        let mut secret = entry(".secret", false, 1);
        secret.hidden = true;
        let entries = [entry("notes.txt", false, 1), secret];
        let (hidden_off, _) = arrange(&entries, "", Sort::Name, false, true, false, false, 0, |_| String::new(), say(false));
        assert_eq!(names(&entries, hidden_off), ["notes.txt"]);
        let (hidden_on, _) = arrange(&entries, "", Sort::Name, false, true, true, false, 0, |_| String::new(), say(false));
        assert_eq!(names(&entries, hidden_on), [".secret", "notes.txt"]);

        let root = std::env::temp_dir().join("lynko folder size test");
        let inner = root.join("sub");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(root.join("a.bin"), [0u8; 10]).unwrap();
        std::fs::write(inner.join("b.bin"), [0u8; 25]).unwrap();
        let stop = AtomicBool::new(false);
        assert_eq!(folder_size(&root.to_string_lossy(), &stop), Some(35));
        stop.store(true, AtomicOrder::Relaxed);
        assert_eq!(folder_size(&root.to_string_lossy(), &stop), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn caches_folder_sizes_with_cap_and_staleness() {
        let mut cache = FolderSizes::with_cap(2);
        assert!(cache.needs_measure("C:\\Work\\A", 10));
        cache.put("C:\\Work\\A", 500, 10);
        assert_eq!(cache.get("c:\\work\\a\\").map(|entry| entry.size), Some(500));
        assert!(!cache.needs_measure("C:\\Work\\A", 10));
        assert!(cache.needs_measure("C:\\Work\\A", 11));
        cache.mark_ancestors_stale("C:\\Work\\A\\Sub");
        assert_eq!(cache.get("C:\\Work\\A").map(|entry| entry.size), Some(500));
        assert!(cache.needs_measure("C:\\Work\\A", 10));
        cache.put("C:\\Work\\A", 650, 10);
        assert!(!cache.needs_measure("C:\\Work\\A", 10));
        cache.put("C:\\Work\\B", 200, 20);
        cache.put("C:\\Work\\C", 300, 30);
        assert_eq!(cache.get("C:\\Work\\A"), None);
        assert_eq!(cache.get("C:\\Work\\B").map(|entry| entry.size), Some(200));
        assert_eq!(cache.get("C:\\Work\\C").map(|entry| entry.size), Some(300));
        assert_eq!(FolderSizes::default().cap, 5000);
    }
}

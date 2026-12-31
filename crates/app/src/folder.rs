use crate::system;
use std::cmp::Ordering;
use std::path::Path;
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
        if system::hidden(&data) {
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
            online: system::online_only(&data),
            size: if is_folder { 0 } else { data.len() },
            modified,
        });
    }
    Ok(entries)
}

pub fn arrange(
    entries: &[Entry],
    filter: &str,
    sort: Sort,
    descending: bool,
    folders_first: bool,
    mut kind: impl FnMut(&Entry) -> String,
) -> Vec<usize> {
    let words: Vec<String> = filter.to_lowercase().split_whitespace().map(String::from).collect();
    let mut order: Vec<(usize, String, String)> = entries
        .iter()
        .enumerate()
        .map(|(i, entry)| (i, entry.name.to_lowercase(), entry))
        .filter(|(_, name, _)| words.iter().all(|word| name.contains(word.as_str())))
        .map(|(i, name, entry)| {
            let kind = if sort == Sort::Kind { kind(entry) } else { String::new() };
            (i, name, kind)
        })
        .collect();
    order.sort_by(|(a, a_name, a_kind), (b, b_name, b_kind)| {
        let (first, second) = (&entries[*a], &entries[*b]);
        let compared = match sort {
            Sort::Name => natural(a_name, b_name),
            Sort::Modified => first.modified.cmp(&second.modified),
            Sort::Kind => a_kind.cmp(b_kind),
            Sort::Size => first.size.cmp(&second.size),
        };
        let compared = if descending { compared.reverse() } else { compared };
        (folders_first && second.folder)
            .cmp(&(folders_first && first.folder))
            .then(compared)
            .then_with(|| natural(a_name, b_name))
    });
    order.into_iter().map(|(i, _, _)| i).collect()
}

pub fn inside(x1: f32, y1: f32, x2: f32, y2: f32, columns: usize, count: usize) -> Vec<usize> {
    let span = |a: f32, b: f32, limit: usize| {
        let (low, high) = (a.min(b), a.max(b));
        if high < 0.0 || low >= limit as f32 {
            return 0..0;
        }
        low.max(0.0) as usize..(high as usize + 1).min(limit)
    };
    let across = span(x1, x2, columns);
    span(y1, y2, count.div_ceil(columns))
        .flat_map(|line| across.clone().map(move |column| line * columns + column))
        .filter(|row| *row < count)
        .collect()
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

pub fn date(seconds: i64, spanish: bool) -> String {
    if seconds == 0 {
        return String::new();
    }
    let seconds = system::local_time(seconds);
    let (days, rest) = (seconds.div_euclid(86400), seconds.rem_euclid(86400));
    let shifted = days + 719468;
    let era = shifted.div_euclid(146097);
    let of_era = shifted.rem_euclid(146097);
    let year = (of_era - of_era / 1460 + of_era / 36524 - of_era / 146096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let part = (5 * of_year + 2) / 153;
    let day = of_year - (153 * part + 2) / 5 + 1;
    let month = if part < 10 { part + 3 } else { part - 9 };
    let year = year + era * 400 + i64::from(month <= 2);
    let (hour, minute) = (rest / 3600, rest % 3600 / 60);
    if spanish {
        format!("{day:02}/{month:02}/{year} {hour:02}:{minute:02}")
    } else {
        format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, folder: bool, size: u64) -> Entry {
        Entry {
            state: State::Here,
            name: name.to_string(),
            path: name.to_string(),
            folder,
            online: false,
            size,
            modified: size as i64,
        }
    }

    fn names(entries: &[Entry], order: Vec<usize>) -> Vec<&str> {
        order.into_iter().map(|i| entries[i].name.as_str()).collect()
    }

    #[test]
    fn sorts_numbers_by_value_and_folders_first() {
        let entries = [
            entry("file10.txt", false, 1),
            entry("file2.txt", false, 3),
            entry("zoo", true, 0),
            entry("File1.txt", false, 2),
        ];
        let order = arrange(&entries, "", Sort::Name, false, true, |_| String::new());
        assert_eq!(names(&entries, order), ["zoo", "File1.txt", "file2.txt", "file10.txt"]);
        let order = arrange(&entries, "", Sort::Size, true, true, |_| String::new());
        assert_eq!(names(&entries, order), ["zoo", "file2.txt", "File1.txt", "file10.txt"]);
    }

    #[test]
    fn finds_what_the_rectangle_touches() {
        assert_eq!(inside(1.2, 0.5, 0.4, 2.2, 1, 9), [0, 1, 2]);
        assert_eq!(inside(1.5, 3.0, 1.1, 0.0, 1, 9), Vec::<usize>::new());
        assert_eq!(inside(0.5, 0.5, 1.5, 1.5, 3, 5), [0, 1, 3, 4]);
        assert_eq!(inside(2.5, 1.5, 9.0, 9.0, 3, 5), Vec::<usize>::new());
    }

    #[test]
    fn filters_by_every_word() {
        let entries = [entry("Thesis final.docx", false, 1), entry("Thesis draft.docx", false, 1)];
        let order = arrange(&entries, "FINAL thes", Sort::Name, false, true, |_| String::new());
        assert_eq!(names(&entries, order), ["Thesis final.docx"]);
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
    fn formats_sizes_and_dates() {
        assert_eq!(size(2_516_582, true), "2,4 MB");
        assert_eq!(size(999, false), "999 B");
        assert_eq!(size(71 << 20, false), "71 MB");
        assert!(date(1_798_661_895, false).starts_with("2026-12-30"));
        assert_eq!(date(0, true), "");
    }
}

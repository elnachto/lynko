use crate::engine::Row;
use crate::system;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

const EDGE: usize = 64 << 10;
const MOST_CHUNK: usize = 4 << 20;
const ROOM: usize = 64 << 20;
const MOST_ALIKE: usize = 4000;

type Memory = HashMap<Vec<(String, u64, i64)>, Vec<Vec<usize>>>;

static KNOWN: Mutex<Option<Memory>> = Mutex::new(None);

fn split(groups: Vec<Vec<usize>>, mut read: impl FnMut(usize) -> Option<Vec<u8>>) -> Vec<Vec<usize>> {
    let mut output = Vec::new();
    for group in groups {
        let mut kinds: Vec<(Vec<u8>, Vec<usize>)> = Vec::new();
        for file in group {
            let Some(part) = read(file) else { continue };
            match kinds.iter_mut().find(|(known, _)| *known == part) {
                Some((_, files)) => files.push(file),
                None => kinds.push((part, vec![file])),
            }
        }
        output.extend(kinds.into_iter().map(|(_, files)| files).filter(|files| files.len() > 1));
    }
    output
}

fn part(file: &mut File, at: u64, length: usize) -> Option<Vec<u8>> {
    file.seek(SeekFrom::Start(at)).ok()?;
    let mut bytes = vec![0; length];
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn compare(paths: &[&str], size: u64, wanted: &impl Fn() -> bool) -> Option<Vec<Vec<usize>>> {
    let all: Vec<usize> = (0..paths.len()).collect();
    let edge = (EDGE as u64).min(size) as usize;
    let mut groups = vec![all];
    for at in [0, size - edge as u64] {
        groups = split(groups, |i| wanted().then(|| part(&mut File::open(paths[i]).ok()?, at, edge)).flatten());
    }
    let mut output = Vec::new();
    for group in groups {
        if group.len() > MOST_ALIKE {
            continue;
        }
        let chunk = (ROOM / group.len()).min(MOST_CHUNK) as u64;
        let mut files: HashMap<usize, File> =
            group.iter().filter_map(|i| Some((*i, File::open(paths[*i]).ok()?))).collect();
        let mut left = vec![group];
        let mut at = 0;
        while at < size && !left.is_empty() {
            if !wanted() {
                return None;
            }
            let length = chunk.min(size - at);
            left = split(left, |i| part(files.get_mut(&i)?, at, length as usize));
            at += length;
        }
        output.extend(left);
    }
    wanted().then_some(output)
}

fn state(path: &str) -> Option<(u64, i64)> {
    let data = std::fs::symlink_metadata(path).ok()?;
    if !data.is_file() || system::online_only(&data) || system::is_reparse_point(&data) {
        return None;
    }
    let date = data.modified().ok()?.duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs() as i64);
    Some((data.len(), date))
}

pub fn find(
    rows: Vec<Row>,
    wanted: impl Fn() -> bool,
    mut found: impl FnMut(Vec<Vec<Row>>, usize, usize),
) {
    let mut groups: Vec<Vec<Row>> = Vec::new();
    for row in rows {
        match groups.last_mut() {
            Some(group) if group[0].size == row.size => group.push(row),
            _ => groups.push(vec![row]),
        }
    }
    let total = groups.len();
    for (done, group) in groups.into_iter().enumerate() {
        if !wanted() {
            return;
        }
        let size = group[0].size;
        let mut key = Vec::new();
        let mut alive = Vec::new();
        for mut row in group {
            if let Some((now, date)) = state(&row.path).filter(|(now, _)| *now == size) {
                row.date = date;
                key.push((row.path.clone(), now, date));
                alive.push(row);
            }
        }
        if alive.len() < 2 {
            found(Vec::new(), done + 1, total);
            continue;
        }
        let known = KNOWN.lock().ok().and_then(|known| known.as_ref()?.get(&key).cloned());
        let same = match known {
            Some(same) => same,
            None => {
                let paths: Vec<&str> = alive.iter().map(|row| row.path.as_str()).collect();
                let Some(same) = compare(&paths, size, &wanted) else { return };
                if let Ok(mut known) = KNOWN.lock() {
                    known.get_or_insert_default().insert(key, same.clone());
                }
                same
            }
        };
        let sets = same
            .into_iter()
            .map(|set| {
                let mut set: Vec<Row> = set.into_iter().map(|i| alive[i].clone()).collect();
                set.sort_by_cached_key(|row| standing(&row.path, row.date));
                set
            })
            .collect();
        found(sets, done + 1, total);
    }
}

fn standing(path: &str, date: i64) -> (bool, bool, i64, usize) {
    let lower = path.to_lowercase();
    let (folder, name) = lower.rsplit_once(['\\', '/']).unwrap_or(("", &lower));
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem).trim_end();
    let numbered = stem.strip_suffix(')').and_then(|stem| stem.rsplit_once('(')).is_some_and(|(before, number)| {
        !before.is_empty() && !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
    });
    let copied = [" - copia", " - copy", "copia de ", "copy of "].iter().any(|mark| stem.contains(mark));
    let passing = ["downloads", "descargas", "temp", "tmp"].iter().any(|place| {
        folder.split(['\\', '/']).any(|part| part == *place)
    });
    (numbered || copied, passing, date, path.len())
}

pub fn spare(sets: &[Vec<Row>]) -> u64 {
    sets.iter().map(|set| set[0].size * (set.len() as u64 - 1)).sum()
}

pub fn emptied(sets: &[Vec<Row>], leaving: &[String]) -> bool {
    let leaving: HashSet<&str> = leaving.iter().map(String::as_str).collect();
    sets.iter().any(|set| set.iter().all(|row| leaving.contains(row.path.as_str())))
}

pub fn still_kept(sets: &[Vec<Row>], leaving: &[String]) -> bool {
    let leaving: HashSet<&str> = leaving.iter().map(String::as_str).collect();
    sets.iter().filter(|set| set.iter().any(|row| leaving.contains(row.path.as_str()))).all(|set| {
        set.iter()
            .filter(|row| !leaving.contains(row.path.as_str()))
            .any(|row| state(&row.path) == Some((row.size, row.date)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn lab(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("lynko-twins-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn row(path: &std::path::Path) -> Row {
        Row {
            path: path.to_string_lossy().into_owned(),
            size: std::fs::metadata(path).unwrap().len(),
            ..Default::default()
        }
    }

    #[test]
    fn groups_only_files_that_are_identical() {
        let folder = lab("same");
        let long = vec![7u8; 9 << 20];
        let mut other = long.clone();
        other[5 << 20] = 8;
        let files = [("a", &long), ("b", &other), ("a (1)", &long), ("c", &other), ("d", &long)];
        let mut rows = Vec::new();
        for (name, bytes) in files {
            let path = folder.join(format!("{name}.bin"));
            std::fs::write(&path, bytes).unwrap();
            rows.push(row(&path));
        }
        let mut odd = long.clone();
        odd[0] = 1;
        std::fs::write(folder.join("odd.bin"), &odd).unwrap();
        rows.push(row(&folder.join("odd.bin")));
        let mut sets = Vec::new();
        find(rows.clone(), || true, |fresh, _, _| sets.extend(fresh));
        let names: Vec<Vec<String>> = sets
            .iter()
            .map(|set| set.iter().map(|row| crate::folder::last_name(&row.path)).collect())
            .collect();
        assert_eq!(names.len(), 2);
        assert!(names.iter().any(|set| set.len() == 3 && set[2] == "a (1).bin"));
        assert_eq!(spare(&sets), 3 * (9 << 20));
        let gone = vec![sets[0][0].path.clone()];
        assert!(!emptied(&sets, &gone) && still_kept(&sets, &gone));
        let all: Vec<String> = sets[0].iter().map(|row| row.path.clone()).collect();
        assert!(emptied(&sets, &all));
        for row in &sets[0][1..] {
            std::fs::write(&row.path, b"changed").unwrap();
        }
        assert!(!still_kept(&sets, &gone));
        let mut again = Vec::new();
        find(rows, || true, |fresh, _, _| again.extend(fresh));
        assert_eq!(again.len(), 1);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn stops_when_nobody_waits() {
        let folder = lab("stop");
        let rows: Vec<Row> = ["a", "b"]
            .iter()
            .map(|name| {
                std::fs::write(folder.join(name), [1, 2, 3]).unwrap();
                row(&folder.join(name))
            })
            .collect();
        find(rows, || false, |_, _, _| panic!("nobody waits"));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn keeps_the_original_first() {
        let mut paths = [
            ("C:\\Users\\me\\Downloads\\trip.mp4", 5),
            ("C:\\Users\\me\\Videos\\trip (1).mp4", 1),
            ("C:\\Users\\me\\Videos\\trip.mp4", 9),
            ("C:\\Users\\me\\Videos\\trip - copia.mp4", 2),
        ];
        paths.sort_by_key(|(path, date)| standing(path, *date));
        assert_eq!(paths[0].0, "C:\\Users\\me\\Videos\\trip.mp4");
        assert_eq!(paths[1].0, "C:\\Users\\me\\Downloads\\trip.mp4");
    }
}

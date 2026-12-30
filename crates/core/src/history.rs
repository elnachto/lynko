use crate::index::is_noise;
use crate::text::folded;
use memchr::memmem;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Deletion {
    pub date: i64,
    pub recycled: bool,
    pub folder: bool,
    pub size: Option<u64>,
    pub path: String,
}

impl Deletion {
    pub fn seconds(&self) -> i64 {
        self.date / 10_000_000 - 11_644_473_600
    }
}

struct Noted {
    deletion: Deletion,
    folded_name: Vec<u8>,
    returned: bool,
}

#[derive(Default)]
pub struct History {
    file: Option<PathBuf>,
    notes: Vec<Noted>,
    seen_keys: HashSet<(i64, String)>,
    by_path: HashMap<String, Vec<usize>>,
    unsaved: String,
}

impl History {
    pub fn load(file: Option<PathBuf>) -> io::Result<Self> {
        let text = match &file {
            Some(path) => match fs::read(path) {
                Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(e),
            },
            None => String::new(),
        };
        let mut history = History {
            file,
            ..Default::default()
        };
        for line in text.lines() {
            history.parse_line(line);
        }
        if !text.is_empty() && !text.ends_with('\n') {
            history.unsaved.push('\n');
        }
        Ok(history)
    }

    fn parse_line(&mut self, line: &str) -> Option<()> {
        let (kind, rest) = line.split_once('\t')?;
        match kind {
            "B" => {
                let mut fields = rest.splitn(5, '\t');
                let date = fields.next()?.parse().ok()?;
                let recycled = fields.next()? == "1";
                let folder = fields.next()? == "1";
                let size = fields.next()?.parse().ok();
                let path = fields.next()?.to_string();
                if is_noise(&path) {
                    return None;
                }
                self.insert(Deletion {
                    date,
                    recycled,
                    folder,
                    size,
                    path,
                });
            }
            "V" => {
                let (date, path) = rest.split_once('\t')?;
                self.mark_returned(path, date.parse().ok()?);
            }
            _ => {}
        }
        Some(())
    }

    fn insert(&mut self, deletion: Deletion) -> bool {
        let path = deletion.path.to_lowercase();
        if !self.seen_keys.insert((deletion.date, path.clone())) {
            return false;
        }
        self.by_path.entry(path).or_default().push(self.notes.len());
        self.notes.push(Noted {
            folded_name: folded(&deletion.path),
            deletion,
            returned: false,
        });
        true
    }

    pub fn record_deletion(&mut self, mut deletion: Deletion) -> bool {
        deletion.path = deletion.path.replace(['\t', '\n', '\r'], " ");
        let line = format!(
            "B\t{}\t{}\t{}\t{}\t{}\n",
            deletion.date,
            deletion.recycled as u8,
            deletion.folder as u8,
            deletion.size.map_or("-".to_string(), |t| t.to_string()),
            deletion.path
        );
        let fresh = self.insert(deletion);
        if fresh {
            self.unsaved.push_str(&line);
        }
        fresh
    }

    pub fn returned(&mut self, path: &str, date: i64) {
        if self.mark_returned(path, date) {
            let _ = writeln!(self.unsaved, "V\t{date}\t{path}");
        }
    }

    fn mark_returned(&mut self, path: &str, date: i64) -> bool {
        let path = path.to_lowercase();
        let Some(own_items) = self.by_path.get(&path) else {
            return false;
        };
        let mut did_change = false;
        let mut from_bin = Vec::new();
        for &i in own_items {
            let noted = &mut self.notes[i];
            if !noted.returned && noted.deletion.date <= date {
                noted.returned = true;
                did_change = true;
                if noted.deletion.folder && noted.deletion.recycled {
                    from_bin.push(noted.deletion.date);
                }
            }
        }
        if !from_bin.is_empty() {
            let prefix = format!("{path}\\");
            for noted in &mut self.notes {
                if from_bin.contains(&noted.deletion.date)
                    && noted.deletion.path.to_lowercase().starts_with(&prefix)
                {
                    noted.returned = true;
                }
            }
        }
        did_change
    }

    pub(crate) fn names(&self) -> HashSet<String> {
        self.by_path
            .keys()
            .filter_map(|r| r.rsplit('\\').next())
            .map(str::to_string)
            .collect()
    }

    pub fn has_pending(&self) -> bool {
        !self.unsaved.is_empty()
    }

    pub fn save(&mut self) -> io::Result<()> {
        if self.unsaved.is_empty() {
            return Ok(());
        }
        if let Some(path) = &self.file {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?
                .write_all(self.unsaved.as_bytes())?;
        }
        self.unsaved.clear();
        Ok(())
    }

    pub fn count(&self) -> usize {
        self.notes.iter().filter(|a| !a.returned).count()
    }

    pub fn search(&self, text: &str, limit: usize) -> (usize, Vec<&Deletion>) {
        let (extensions, terms): (Vec<&str>, Vec<&str>) =
            text.split_whitespace().partition(|t| t.starts_with("ext:"));
        let endings: Vec<Vec<u8>> = extensions
            .iter()
            .map(|e| folded(&format!(".{}", e[4..].trim_start_matches('.'))))
            .filter(|e| e.len() > 1)
            .collect();
        let terms: Vec<Vec<u8>> = terms.into_iter().map(folded).collect();
        let finders: Vec<_> = terms.iter().map(memmem::Finder::new).collect();
        let mut found: Vec<&Deletion> = self
            .notes
            .iter()
            .filter(|a| {
                !a.returned
                    && finders.iter().all(|b| b.find(&a.folded_name).is_some())
                    && endings.iter().all(|f| a.folded_name.ends_with(f))
            })
            .map(|a| &a.deletion)
            .collect();
        let total = found.len();
        found.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.path.cmp(&b.path)));
        found.truncate(limit);
        (total, found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deletion(date: i64, path: &str) -> Deletion {
        Deletion {
            date,
            recycled: true,
            folder: !path.contains('.'),
            size: Some(10),
            path: path.to_string(),
        }
    }

    #[test]
    fn skips_duplicates_and_forgets_what_returns() {
        let mut h = History::default();
        assert!(h.record_deletion(deletion(5, "C:\\Photos")));
        assert!(!h.record_deletion(deletion(5, "C:\\photos")));
        h.record_deletion(deletion(5, "C:\\Photos\\Perú.jpg"));
        assert_eq!(h.search("peru", 10).0, 1);
        assert_eq!(h.search("photos ext:jpg", 10).0, 1);
        assert_eq!(h.search("photos ext:png", 10).0, 0);
        h.returned("C:\\PHOTOS", 4);
        assert_eq!(h.count(), 2);
        h.returned("C:\\PHOTOS", 9);
        assert_eq!(h.count(), 0);
        assert!(h.record_deletion(deletion(12, "C:\\Photos\\Perú.jpg")));
        assert_eq!(h.count(), 1);
    }

    #[test]
    fn saves_and_loads_again() {
        let path = std::env::temp_dir().join(format!("lynko-{}.tsv", std::process::id()));
        let _ = fs::remove_file(&path);
        let mut h = History::load(Some(path.clone())).unwrap();
        h.record_deletion(deletion(1, "C:\\a.txt"));
        h.record_deletion(deletion(2, "C:\\b.txt"));
        h.returned("C:\\a.txt", 3);
        h.save().unwrap();
        let mut other_one = History::load(Some(path.clone())).unwrap();
        assert_eq!(other_one.search("", 9).1, vec![&deletion(2, "C:\\b.txt")]);
        assert!(!other_one.record_deletion(deletion(2, "C:\\b.txt")));
        fs::remove_file(&path).unwrap();
    }
}

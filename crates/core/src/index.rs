use crate::ntfs::{Batch, Current, Volume};
use crate::snapshot::{self, as_raw, Origin, Pod};
use crate::text::{decode, encode, fold, folded, FULL_NAME, NO_DETAIL};
use memchr::memmem;
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::io::{self, Read, Seek};
use std::path::Path;
use std::sync::OnceLock;

pub(crate) const ROOT: u32 = 5;
const BAD_CLUSTERS: usize = 8;
const NONE: u32 = u32::MAX;
const RESERVED: u32 = 16;
const GROUP: usize = 32 * 1024;
const MAX_DEPTH: usize = 512;
const SECONDARY: [&str; 14] = [
    ".next",
    ".venv",
    ".vs",
    "appdata",
    "node_modules",
    "$recycle.bin",
    "windowsapps",
    "__pycache__",
    ".git",
    ".cache",
    ".cargo",
    ".rustup",
    ".gradle",
    ".nuget",
];
const SECONDARY_AT_ROOT: [&str; 4] = ["windows", "windows.old", "programdata", "$extend"];

#[derive(Clone, Copy)]
#[repr(C)]
struct Entry {
    record: u32,
    parent: u32,
    detail: u32,
    folded_name: u32,
}

unsafe impl Pod for Entry {
    const ZEROED: Entry = Entry {
        record: 0,
        parent: 0,
        detail: 0,
        folded_name: 0,
    };
}

#[derive(Default)]
struct Amounts {
    low: Vec<u32>,
    high: HashMap<u32, u64>,
}

impl Amounts {
    fn new(length: usize) -> Self {
        Amounts {
            low: vec![0; length],
            high: HashMap::new(),
        }
    }

    fn at(&self, i: usize) -> u64 {
        match self.low[i] {
            u32::MAX => self.high.get(&(i as u32)).copied().unwrap_or(0),
            value => value as u64,
        }
    }

    fn set(&mut self, i: usize, value: u64) {
        if self.low[i] == u32::MAX {
            self.high.remove(&(i as u32));
        }
        self.low[i] = if value < u32::MAX as u64 {
            value as u32
        } else {
            self.high.insert(i as u32, value);
            u32::MAX
        };
    }
}

pub type Rank = (u8, u16, Reverse<i64>);

#[derive(Clone, Copy)]
pub struct Hit {
    pub rank: Rank,
    pub entry_id: u32,
}

pub struct Search {
    pub total: usize,
    pub best: Vec<Hit>,
}

pub struct Index {
    label: String,
    entries: Vec<Entry>,
    details: Vec<u8>,
    folds: Vec<u8>,
    primary: Vec<u32>,
    extras: Vec<[u32; 2]>,
    new_extras: HashMap<u32, Vec<u32>>,
    sequence: Vec<u16>,
    size: Amounts,
    allocated: Amounts,
    date: Vec<u32>,
    folder: Vec<bool>,
    secondary: Vec<bool>,
    accumulated: OnceLock<Vec<u64>>,
    dead: usize,
    pub damaged: usize,
    pub mft_bytes: u64,
}

struct Query {
    lead: Vec<u8>,
    others: Vec<Vec<u8>>,
    ext: Option<Vec<u8>>,
    whole: Vec<u8>,
}

impl Query {
    fn new(text: &str) -> Option<Self> {
        let mut terms = Vec::new();
        let mut ext = None;
        for part in text.split_whitespace() {
            match part.strip_prefix("ext:") {
                Some(e) if !e.is_empty() => {
                    let mut dotted = vec![b'.'];
                    dotted.extend(folded(e.trim_start_matches('.')));
                    ext = Some(dotted);
                }
                Some(_) => {}
                None => terms.push(folded(part)),
            }
        }
        terms.retain(|t| !t.is_empty());
        let whole = terms.join(&b' ');
        terms.sort_by_key(|t| Reverse(t.len()));
        let lead = if terms.is_empty() {
            ext.clone()?
        } else {
            terms.remove(0)
        };
        Some(Query {
            lead,
            others: terms,
            ext,
            whole,
        })
    }
}

impl Index {
    pub fn build<R: Read + Seek + Send>(label: &str, reader: R) -> io::Result<Self> {
        let volume = Volume::open(reader)?;
        let records = volume.records();
        let mft_bytes = volume.mft_length();
        let batches = volume.scan()?;
        Self::from_batches(label, records, mft_bytes, batches)
    }

    pub fn from_batches(
        label: &str,
        records: usize,
        mft_bytes: u64,
        batches: Vec<Batch>,
    ) -> io::Result<Self> {
        let count = batches.iter().map(|l| l.links.len()).sum();
        let details_length: usize = batches.iter().map(|l| l.details.len()).sum();
        let folds_length: usize = batches.iter().map(|l| l.folds.len()).sum();
        if details_length >= FULL_NAME as usize || folds_length >= u32::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the drive has too many names",
            ));
        }

        let mut index = Index {
            label: label.to_string(),
            entries: Vec::with_capacity(with_slack(count)),
            details: Vec::with_capacity(with_slack(details_length)),
            folds: Vec::with_capacity(with_slack(folds_length)),
            primary: vec![NONE; records],
            extras: Vec::new(),
            new_extras: HashMap::new(),
            sequence: vec![0; records],
            size: Amounts::new(records),
            allocated: Amounts::new(records),
            date: vec![0; records],
            folder: vec![false; records],
            secondary: Vec::new(),
            accumulated: OnceLock::new(),
            dead: 0,
            damaged: 0,
            mft_bytes,
        };

        for batch in batches {
            let detail_base = index.details.len() as u32;
            let fold_base = index.folds.len();
            for link in &batch.links {
                let record = link.record as usize;
                if record >= records {
                    continue;
                }
                if index.primary[record] == NONE {
                    index.primary[record] = index.entries.len() as u32;
                } else {
                    index.extras.push([link.record, index.entries.len() as u32]);
                }
                index.entries.push(Entry {
                    record: link.record,
                    parent: link.parent,
                    detail: match link.detail {
                        NO_DETAIL => NO_DETAIL,
                        detail => detail + detail_base,
                    },
                    folded_name: (fold_base + link.folded_name) as u32,
                });
            }
            for datum in &batch.data {
                let record = datum.record as usize;
                if record < records {
                    let size = index.size.at(record).max(datum.size);
                    let allocated = index.allocated.at(record) + datum.allocated;
                    index.size.set(record, size);
                    index.allocated.set(record, allocated);
                }
            }
            for info in &batch.infos {
                let record = info.record as usize;
                if record < records {
                    index.date[record] = short_date(info.date);
                    index.folder[record] = info.folder;
                    index.sequence[record] = info.sequence;
                }
            }
            index.details.extend_from_slice(&batch.details);
            index.folds.extend_from_slice(&batch.folds);
            index.damaged += batch.damaged;
        }
        if records > BAD_CLUSTERS {
            index.allocated.set(BAD_CLUSTERS, 0);
        }
        index.extras.sort_unstable();
        index.secondary = index.mark_secondary();
        Ok(index)
    }

    pub fn save(&self, path: &Path, origin: Origin, pending: &[u32]) -> io::Result<()> {
        let mut extras = self.extras.clone();
        for (&record, entries) in &self.new_extras {
            extras.extend(entries.iter().map(|&e| [record, e]));
        }
        extras.retain(|&[record, e]| self.entries[e as usize].record == record);
        extras.sort_unstable();
        let high = |c: &Amounts| -> Vec<u64> {
            c.high
                .iter()
                .flat_map(|(&i, &value)| [i as u64, value])
                .collect()
        };
        let marks: Vec<u8> = self
            .folder
            .iter()
            .zip(&self.secondary)
            .map(|(&c, &s)| c as u8 | (s as u8) << 1)
            .collect();
        snapshot::write_file(
            path,
            origin,
            self.dead as u64,
            [
                self.label.as_bytes(),
                as_raw(&self.entries),
                &self.details,
                &self.folds,
                as_raw(&self.primary),
                as_raw(&extras),
                as_raw(&self.sequence),
                as_raw(&self.size.low),
                as_raw(&high(&self.size)),
                as_raw(&self.allocated.low),
                as_raw(&high(&self.allocated)),
                as_raw(&self.date),
                &marks,
                as_raw(pending),
            ],
        )
    }

    pub fn read_from(path: &Path) -> io::Result<(Self, Vec<u32>)> {
        let reading = &snapshot::open(path)?;
        let (mut entries, mut details, mut folds) = (Ok(vec![]), Ok(vec![]), Ok(vec![]));
        let (mut primary, mut sequence, mut date) = (Ok(vec![]), Ok(vec![]), Ok(vec![]));
        let (mut size, mut allocated, mut marks) = (Ok(vec![]), Ok(vec![]), Ok(vec![]));
        rayon::scope(|s| {
            s.spawn(|_| entries = reading.section::<Entry>(1, true));
            s.spawn(|_| details = reading.section::<u8>(2, true));
            s.spawn(|_| folds = reading.section::<u8>(3, true));
            s.spawn(|_| primary = reading.section::<u32>(4, true));
            s.spawn(|_| sequence = reading.section::<u16>(6, true));
            s.spawn(|_| size = reading.section::<u32>(7, true));
            s.spawn(|_| allocated = reading.section::<u32>(9, true));
            s.spawn(|_| date = reading.section::<u32>(11, true));
            s.spawn(|_| marks = reading.section::<u8>(12, false));
        });
        let high = |i: usize| -> io::Result<HashMap<u32, u64>> {
            let pairs = reading.section::<u64>(i, false)?;
            Ok(pairs.chunks_exact(2).map(|p| (p[0] as u32, p[1])).collect())
        };
        let marks = marks?;
        let mark = |bit: u8| -> Vec<bool> {
            let mut list = Vec::with_capacity(with_slack(marks.len()));
            list.extend(marks.iter().map(|m| m & bit != 0));
            list
        };
        let index = Index {
            label: String::from_utf8_lossy(&reading.section::<u8>(0, false)?).into_owned(),
            entries: entries?,
            details: details?,
            folds: folds?,
            primary: primary?,
            extras: reading.section::<[u32; 2]>(5, false)?,
            new_extras: HashMap::new(),
            sequence: sequence?,
            size: Amounts {
                low: size?,
                high: high(8)?,
            },
            allocated: Amounts {
                low: allocated?,
                high: high(10)?,
            },
            date: date?,
            folder: mark(1),
            secondary: mark(2),
            accumulated: OnceLock::new(),
            dead: reading.extra as usize,
            damaged: 0,
            mft_bytes: 0,
        };
        let records = index.primary.len();
        let consistent = [
            index.sequence.len(),
            index.size.low.len(),
            index.allocated.low.len(),
            index.date.len(),
            marks.len(),
        ]
        .iter()
        .all(|&length| length == records);
        if !consistent {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid saved index",
            ));
        }
        Ok((index, reading.section::<u32>(13, false)?))
    }

    pub(crate) fn worn(&self) -> bool {
        self.dead > self.entries.len() / 10
    }

    fn is_secondary(&self, entry_id: u32) -> bool {
        let name = self.folded_name(entry_id as usize);
        let at_root = self.entries[entry_id as usize].parent == ROOT;
        SECONDARY.iter().any(|s| s.as_bytes() == name)
            || (at_root && SECONDARY_AT_ROOT.iter().any(|s| s.as_bytes() == name))
    }

    fn mark_secondary(&self) -> Vec<bool> {
        let own_flags: Vec<bool> = self
            .primary
            .par_iter()
            .enumerate()
            .map(|(record, &primary)| {
                if primary == NONE || !self.folder[record] {
                    return false;
                }
                self.is_secondary(primary)
            })
            .collect();
        (0..own_flags.len())
            .into_par_iter()
            .map(|record| {
                if !self.folder[record] {
                    return false;
                }
                let mut current = record;
                for _ in 0..MAX_DEPTH {
                    if current == ROOT as usize {
                        return false;
                    }
                    match self.primary.get(current) {
                        Some(&p) if p != NONE => {
                            if own_flags[current] {
                                return true;
                            }
                            current = self.entries[p as usize].parent as usize;
                        }
                        _ => return false,
                    }
                }
                false
            })
            .collect()
    }

    pub fn count(&self) -> usize {
        self.entries.len() - self.dead
    }

    pub fn memory(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<Entry>()
            + self.details.capacity()
            + self.folds.capacity()
            + self.primary.capacity() * (4 + 2 + 4 + 4 + 4 + 1 + 1)
            + self.extras.capacity() * 8
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn name(&self, entry_id: u32) -> String {
        decode(
            self.folded_name(entry_id as usize),
            &self.details,
            self.entries[entry_id as usize].detail,
        )
    }

    fn folded_name(&self, entry_id: usize) -> &[u8] {
        let start = self.entries[entry_id].folded_name as usize;
        let end = match self.entries.get(entry_id + 1) {
            Some(following) => following.folded_name as usize,
            None => self.folds.len(),
        };
        &self.folds[start..end - 1]
    }

    pub fn is_folder(&self, entry_id: u32) -> bool {
        self.folder[self.entries[entry_id as usize].record as usize]
    }

    pub fn size(&self, entry_id: u32) -> u64 {
        self.size
            .at(self.entries[entry_id as usize].record as usize)
    }

    pub fn allocated_size(&self, entry_id: u32) -> u64 {
        let record = self.entries[entry_id as usize].record as usize;
        if self.folder[record] {
            self.accumulated()[record]
        } else {
            self.allocated.at(record)
        }
    }

    pub fn date(&self, entry_id: u32) -> i64 {
        self.date[self.entries[entry_id as usize].record as usize] as i64
    }

    pub fn path(&self, entry_id: u32) -> String {
        let mut parts = vec![self.name(entry_id)];
        let mut parent = self.entries[entry_id as usize].parent;
        for _ in 0..MAX_DEPTH {
            if parent == ROOT {
                break;
            }
            match self.primary.get(parent as usize) {
                Some(&p) if p != NONE => {
                    parts.push(self.name(p));
                    parent = self.entries[p as usize].parent;
                }
                _ => {
                    parts.push("?".to_string());
                    break;
                }
            }
        }
        if self.entries[entry_id as usize].record == ROOT {
            parts.clear();
        }
        parts.push(self.label.clone());
        parts.reverse();
        parts.join("\\")
    }

    pub fn search(&self, text: &str, limit: usize) -> Search {
        let empty = Search {
            total: 0,
            best: Vec::new(),
        };
        let Some(query) = Query::new(text) else {
            return empty;
        };
        let finder = memmem::Finder::new(&query.lead);
        let groups = self.entries.len().div_ceil(GROUP);

        let partials: Vec<(usize, Vec<Hit>)> = (0..groups)
            .into_par_iter()
            .map(|g| {
                let from = g * GROUP;
                let to = (from + GROUP).min(self.entries.len());
                let mut hits = self.search_in(from, to, &finder, &query);
                let total = hits.len();
                keep_best(&mut hits, limit);
                (total, hits)
            })
            .collect();

        let total = partials.iter().map(|p| p.0).sum();
        let mut best: Vec<Hit> = partials.into_iter().flat_map(|p| p.1).collect();
        keep_best(&mut best, limit);
        best.sort_unstable_by_key(|a| (a.rank, a.entry_id));
        Search { total, best }
    }

    fn search_in(
        &self,
        from: usize,
        to: usize,
        finder: &memmem::Finder,
        query: &Query,
    ) -> Vec<Hit> {
        let entries = &self.entries[from..to];
        let limit = match self.entries.get(to) {
            Some(e) => e.folded_name as usize,
            None => self.folds.len(),
        };
        let mut position = entries[0].folded_name as usize;
        let mut cursor = 0;
        let mut hits = Vec::new();

        while let Some(offset) = finder.find(&self.folds[position..limit]) {
            let found = (position + offset) as u32;
            cursor += entries[cursor..].partition_point(|e| e.folded_name <= found) - 1;
            let index = from + cursor;
            let name = self.folded_name(index);
            position = entries[cursor].folded_name as usize + name.len() + 1;
            if let Some(rank) = self.evaluate(index, name, query) {
                hits.push(Hit {
                    rank,
                    entry_id: index as u32,
                });
            }
            cursor += 1;
            if cursor >= entries.len() {
                break;
            }
        }
        hits
    }

    fn evaluate(&self, index: usize, name: &[u8], query: &Query) -> Option<Rank> {
        let record = self.entries[index].record;
        if record < RESERVED || record == NONE {
            return None;
        }
        if !query.others.iter().all(|t| memmem::find(name, t).is_some()) {
            return None;
        }
        if let Some(ext) = &query.ext {
            if !name.ends_with(ext) || self.folder[record as usize] {
                return None;
            }
        }
        let parent = self.entries[index].parent as usize;
        let penalty = if self.secondary.get(parent) == Some(&true) {
            2
        } else {
            0
        };
        let class = if query.whole.is_empty() {
            return Some((penalty, 0, Reverse(self.date[record as usize] as i64)));
        } else if name == query.whole {
            0
        } else if name.starts_with(&query.whole) {
            1
        } else {
            2
        };
        Some((
            class + penalty,
            name.len() as u16,
            Reverse(self.date[record as usize] as i64),
        ))
    }

    pub fn locate(&self, path: &str) -> Option<u32> {
        let mut current = *self.primary.get(ROOT as usize)?;
        if current == NONE {
            return None;
        }
        let relative = match path.get(..self.label.len()) {
            Some(start) if start.eq_ignore_ascii_case(&self.label) => &path[self.label.len()..],
            _ => path,
        };
        for part in relative.split(['\\', '/']).filter(|p| !p.is_empty()) {
            let parent = self.entries[current as usize].record;
            let wanted = part.to_lowercase();
            let folded_name = folded(part);
            current = self
                .entries
                .par_iter()
                .enumerate()
                .find_first(|(i, e)| {
                    e.parent == parent
                        && e.record != NONE
                        && self.folded_name(*i) == folded_name
                        && self.name(*i as u32).to_lowercase() == wanted
                })
                .map(|(i, _)| i as u32)?;
        }
        Some(current)
    }

    pub fn children_by_size(&self, folder: u32, limit: usize) -> Vec<(u32, u64)> {
        let parent = self.entries[folder as usize].record;
        self.accumulated();
        let children = self
            .entries
            .par_iter()
            .enumerate()
            .filter(|(i, e)| {
                e.parent == parent
                    && e.record != ROOT
                    && e.record != NONE
                    && self.primary[e.record as usize] == *i as u32
            })
            .map(|(i, _)| (i as u32, self.allocated_size(i as u32)))
            .collect();
        top_by_size(children, limit)
    }

    pub fn folders_named(&self, wanted: impl Fn(&str) -> bool + Sync) -> Vec<u32> {
        let mut found: Vec<(u32, String)> = self
            .entries
            .par_iter()
            .enumerate()
            .filter(|(i, e)| {
                e.record >= RESERVED
                    && e.record != NONE
                    && self.folder[e.record as usize]
                    && self.primary[e.record as usize] == *i as u32
                    && std::str::from_utf8(self.folded_name(*i)).is_ok_and(&wanted)
            })
            .map(|(i, _)| (i as u32, format!("{}\\", self.path(i as u32))))
            .collect();
        found.sort_by(|a, b| a.1.cmp(&b.1));
        let mut last = String::from("\0");
        found.retain(|(_, path)| {
            let outer = !path.starts_with(&last);
            if outer {
                last.clone_from(path);
            }
            outer
        });
        found.into_iter().map(|(i, _)| i).collect()
    }

    pub fn has_child(&self, folder: u32, name: &str) -> bool {
        let parent = self.entries[folder as usize].record;
        let wanted = folded(name);
        self.entries
            .par_iter()
            .enumerate()
            .any(|(i, e)| e.parent == parent && e.record != NONE && self.folded_name(i) == wanted)
    }

    pub fn largest_files(&self, limit: usize) -> Vec<(u32, u64)> {
        let files = self
            .entries
            .par_iter()
            .enumerate()
            .filter(|(i, e)| {
                e.record >= RESERVED
                    && e.record != NONE
                    && !self.folder[e.record as usize]
                    && self.primary[e.record as usize] == *i as u32
            })
            .map(|(i, e)| (i as u32, self.allocated.at(e.record as usize)))
            .collect();
        top_by_size(files, limit)
    }

    pub fn same_size(&self, least: u64, wanted: impl Fn(&str) -> bool + Sync) -> Vec<(u32, u64)> {
        let mut files: Vec<(u32, u64)> = self
            .entries
            .par_iter()
            .enumerate()
            .filter(|(i, e)| {
                e.record >= RESERVED
                    && e.record != NONE
                    && !self.folder[e.record as usize]
                    && self.primary[e.record as usize] == *i as u32
                    && self.size.at(e.record as usize) >= least
            })
            .map(|(i, e)| (i as u32, self.size.at(e.record as usize)))
            .filter(|(i, _)| wanted(&self.path(*i)))
            .collect();
        files.par_sort_unstable_by_key(|&(entry_id, size)| (Reverse(size), entry_id));
        files
    }

    pub fn files_ending(&self, endings: &[&str], wanted: impl Fn(&str) -> bool + Sync) -> Vec<u32> {
        self.entries
            .par_iter()
            .enumerate()
            .filter(|(i, e)| {
                e.record >= RESERVED
                    && e.record != NONE
                    && !self.folder[e.record as usize]
                    && self.primary[e.record as usize] == *i as u32
                    && ending(self.folded_name(*i)).is_some_and(|found| endings.iter().any(|end| end.as_bytes() == found))
            })
            .map(|(i, _)| i as u32)
            .filter(|i| wanted(&self.path(*i)))
            .collect()
    }

    pub(crate) fn is_alive(&self, record: u32, sequence: u16) -> bool {
        self.exists(record) && self.sequence[record as usize] == sequence
    }

    pub(crate) fn exists(&self, record: u32) -> bool {
        matches!(self.primary.get(record as usize), Some(&p) if p != NONE)
    }

    pub(crate) fn sequence(&self, record: u32) -> u16 {
        self.sequence[record as usize]
    }

    pub(crate) fn record_path(&self, record: u32) -> Option<String> {
        self.exists(record)
            .then(|| self.path(self.primary[record as usize]))
    }

    pub(crate) fn is_folder_record(&self, record: u32) -> bool {
        self.folder[record as usize]
    }

    pub(crate) fn weight(&self, record: u32) -> u64 {
        if self.folder[record as usize] {
            self.accumulated()[record as usize]
        } else {
            self.size.at(record as usize)
        }
    }

    pub(crate) fn links(&self, record: u32) -> Vec<u32> {
        let from = self.extras.partition_point(|e| e[0] < record);
        let mut links: Vec<u32> = self.extras[from..]
            .iter()
            .take_while(|e| e[0] == record)
            .map(|e| e[1])
            .collect();
        if let Some(new_ids) = self.new_extras.get(&record) {
            links.extend(new_ids);
        }
        if let Some(&primary) = self.primary.get(record as usize) {
            if primary != NONE {
                links.push(primary);
            }
        }
        links.retain(|&e| self.entries[e as usize].record == record);
        links.sort_unstable();
        links.dedup();
        links
    }

    pub(crate) fn find_link(&self, record: u32, parent: u32, name: &str) -> Option<u32> {
        self.links(record)
            .into_iter()
            .find(|&e| self.entries[e as usize].parent == parent && self.name(e) == name)
    }

    pub(crate) fn descendants(&self, roots: &HashMap<u32, usize>) -> Vec<(usize, u32, String)> {
        self.entries
            .par_iter()
            .enumerate()
            .filter(|(_, e)| e.record != NONE && e.record != ROOT)
            .filter_map(|(i, e)| {
                let mut parent = e.parent;
                let mut trail = Vec::new();
                for _ in 0..MAX_DEPTH {
                    if let Some(&group) = roots.get(&parent) {
                        let mut parts: Vec<String> =
                            trail.iter().rev().map(|&c| self.name(c)).collect();
                        parts.push(self.name(i as u32));
                        return Some((group, e.record, parts.join("\\")));
                    }
                    if parent == ROOT {
                        return None;
                    }
                    let primary = *self.primary.get(parent as usize)?;
                    if primary == NONE {
                        return None;
                    }
                    trail.push(primary);
                    parent = self.entries[primary as usize].parent;
                }
                None
            })
            .collect()
    }

    pub(crate) fn present(&self, wanted: &HashMap<(u32, String), usize>) -> Vec<usize> {
        let parents: std::collections::HashSet<u32> = wanted.keys().map(|k| k.0).collect();
        self.entries
            .par_iter()
            .enumerate()
            .filter(|(_, e)| e.record != NONE && parents.contains(&e.parent))
            .filter_map(|(i, e)| {
                wanted
                    .get(&(e.parent, self.name(i as u32).to_lowercase()))
                    .copied()
            })
            .collect()
    }

    fn grow(&mut self, record: u32) {
        let length = record as usize + 1;
        let needed = length.saturating_sub(self.primary.len());
        if needed > 0 {
            reserve(&mut self.primary, needed);
            reserve(&mut self.sequence, needed);
            reserve(&mut self.size.low, needed);
            reserve(&mut self.allocated.low, needed);
            reserve(&mut self.date, needed);
            reserve(&mut self.folder, needed);
            reserve(&mut self.secondary, needed);
            self.primary.resize(length, NONE);
            self.sequence.resize(length, 0);
            self.size.low.resize(length, 0);
            self.allocated.low.resize(length, 0);
            self.date.resize(length, 0);
            self.folder.resize(length, false);
            self.secondary.resize(length, false);
        }
    }

    pub(crate) fn add_link(&mut self, record: u32, parent: u32, name: &str) -> Option<u32> {
        let margin = name.len() * 4 + 8;
        if self.details.len() + margin >= FULL_NAME as usize
            || self.folds.len() + margin >= u32::MAX as usize
        {
            return None;
        }
        self.grow(record);
        reserve(&mut self.entries, 1);
        reserve(&mut self.details, margin);
        reserve(&mut self.folds, margin);
        let entry_id = self.entries.len() as u32;
        self.entries.push(Entry {
            record,
            parent,
            detail: encode(name, &mut self.details),
            folded_name: self.folds.len() as u32,
        });
        fold(name, &mut self.folds);
        self.folds.push(0);
        if self.primary[record as usize] == NONE {
            self.primary[record as usize] = entry_id;
        } else {
            self.new_extras.entry(record).or_default().push(entry_id);
        }
        Some(entry_id)
    }

    pub(crate) fn remove_link(&mut self, record: u32, entry_id: u32) {
        self.entries[entry_id as usize].record = NONE;
        self.dead += 1;
        if self.primary[record as usize] == entry_id {
            let next = self.links(record).first().copied();
            self.primary[record as usize] = next.unwrap_or(NONE);
        }
    }

    pub(crate) fn remove_record(&mut self, record: u32) {
        for entry_id in self.links(record) {
            self.entries[entry_id as usize].record = NONE;
            self.dead += 1;
        }
        self.new_extras.remove(&record);
        let i = record as usize;
        self.primary[i] = NONE;
        self.size.set(i, 0);
        self.allocated.set(i, 0);
        self.date[i] = 0;
        self.folder[i] = false;
        self.secondary[i] = false;
        self.accumulated.take();
    }

    pub(crate) fn refresh(&mut self, record: u32, current: &Current) -> Vec<u32> {
        self.grow(record);
        let i = record as usize;
        self.sequence[i] = current.sequence;
        self.folder[i] = current.folder;
        self.date[i] = short_date(current.date);
        self.size.set(i, current.size);
        self.allocated.set(i, current.allocated);
        let before = self.links(record);
        let mut new_ids = Vec::new();
        for (parent, name) in &current.names {
            if self.find_link(record, *parent, name).is_none() {
                new_ids.extend(self.add_link(record, *parent, name));
            }
        }
        for entry_id in before {
            let parent = self.entries[entry_id as usize].parent;
            let remains = current
                .names
                .iter()
                .any(|(p, n)| *p == parent && *n == self.name(entry_id));
            if !remains {
                self.remove_link(record, entry_id);
            }
        }
        self.accumulated.take();
        new_ids
    }

    pub(crate) fn check_secondary(&mut self, record: u32) -> bool {
        let i = record as usize;
        if !self.exists(record) || !self.folder[i] {
            return false;
        }
        let primary = self.primary[i];
        let parent = self.entries[primary as usize].parent as usize;
        let is_now = self.secondary.get(parent) == Some(&true) || self.is_secondary(primary);
        let did_change = self.secondary[i] != is_now;
        self.secondary[i] = is_now;
        did_change
    }

    pub(crate) fn rebuild_secondary(&mut self) {
        self.secondary = self.mark_secondary();
    }

    fn accumulated(&self) -> &Vec<u64> {
        self.accumulated.get_or_init(|| {
            let mut digest = vec![0u64; self.primary.len()];
            for (record, &primary) in self.primary.iter().enumerate() {
                let own = self.allocated.at(record);
                if primary == NONE || own == 0 {
                    continue;
                }
                let mut parent = self.entries[primary as usize].parent as usize;
                for _ in 0..MAX_DEPTH {
                    let Some(&following) = self.primary.get(parent) else {
                        break;
                    };
                    digest[parent] += own;
                    if parent == ROOT as usize || following == NONE {
                        break;
                    }
                    parent = self.entries[following as usize].parent as usize;
                }
            }
            digest
        })
    }
}

fn with_slack(length: usize) -> usize {
    length + length / 64 + 1024
}

fn reserve<T>(list: &mut Vec<T>, needed: usize) {
    if list.capacity() - list.len() < needed {
        list.reserve_exact(needed + list.len() / 32 + 1024);
    }
}

fn short_date(seconds: i64) -> u32 {
    seconds.clamp(0, u32::MAX as i64) as u32
}

pub(crate) fn is_temporary(name: &str) -> bool {
    name.starts_with('~')
        || [
            ".tmp",
            ".temp",
            ".crdownload",
            ".part",
            ".lock",
            "-wal",
            "-shm",
            "-journal",
        ]
        .iter()
        .any(|e| name.ends_with(e))
}

pub(crate) fn is_noise(path: &str) -> bool {
    let parts: Vec<String> = path.split('\\').skip(1).map(str::to_lowercase).collect();
    let Some((name, folders)) = parts.split_last() else {
        return true;
    };
    let is_internal = folders
        .iter()
        .any(|c| c == "target" || SECONDARY.contains(&c.as_str()));
    let is_system = parts
        .first()
        .is_some_and(|p| SECONDARY_AT_ROOT.contains(&p.as_str()));
    let is_program = folders
        .first()
        .is_some_and(|c| c.starts_with("program files"));
    let is_config = parts[0] == "users" && folders.get(2).is_some_and(|c| c.starts_with('.'));
    is_temporary(name) || is_internal || is_system || is_program || is_config
}

#[cfg(test)]
mod tests {
    use super::is_noise;

    #[test]
    fn tells_user_files_from_program_files() {
        for path in [
            "C:\\Program Files (x86)\\Steam\\.writable",
            "C:\\Users\\me\\.codex\\state.json",
            "C:\\Users\\me\\Desktop\\app\\data.sqlite-journal",
            "C:\\Users\\me\\AppData\\Local\\some.txt",
            "C:\\Windows\\some.dll",
        ] {
            assert!(is_noise(path), "{path}");
        }
        for path in [
            "C:\\Users\\me\\Desktop\\thesis.docx",
            "C:\\Users\\me\\Desktop\\web\\.github\\ci.yml",
            "C:\\Users\\me\\.gitconfig",
            "D:\\Photos",
        ] {
            assert!(!is_noise(path), "{path}");
        }
    }
}

fn ending(name: &[u8]) -> Option<&[u8]> {
    let dot = name.iter().rposition(|byte| *byte == b'.')?;
    (dot > 0).then(|| &name[dot + 1..])
}

fn keep_best(hits: &mut Vec<Hit>, limit: usize) {
    if limit == 0 {
        hits.clear();
    } else if hits.len() > limit {
        hits.select_nth_unstable_by_key(limit - 1, |a| (a.rank, a.entry_id));
        hits.truncate(limit);
    }
}

fn top_by_size(mut list: Vec<(u32, u64)>, limit: usize) -> Vec<(u32, u64)> {
    list.par_sort_unstable_by_key(|&(entry_id, size)| (Reverse(size), entry_id));
    list.truncate(limit);
    list
}

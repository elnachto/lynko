use crate::history::{Deletion, History};
use crate::index::{is_noise, is_temporary, Index, ROOT};
use crate::journal::{Adjustment, Event, Journal, CREATED, DELETED, RENAME_NEW, RENAME_OLD};
use crate::ntfs::{Current, Volume};
use crate::snapshot::{self, Origin};
use crate::volume;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PAUSE: Duration = Duration::from_millis(300);
const SAVE_INTERVAL: Duration = Duration::from_secs(60);
const MARGIN: i64 = 5 * 60 * 10_000_000;
const FIRST_SAVE: Duration = Duration::from_secs(5);
const NAME_CHANGES: u32 = DELETED | RENAME_OLD | RENAME_NEW | CREATED;
const MAX_AGE: i64 = 7 * 24 * 3600 * 10_000_000;
const SMALL_LAG: i64 = 4 * 1024 * 1024;
pub(crate) const MAX_LAG: i64 = 64 * 1024 * 1024;
const MAX_PER_FOLDER: usize = 20_000;

struct Rename {
    path: String,
    entry_id: u32,
    sequence: u16,
}

pub struct Catalog {
    pub index: Index,
    pub history: History,
    pub notice: Option<String>,
    renames: HashMap<u32, Rename>,
}

#[derive(Clone, Default)]
pub struct Options {
    pub data: Option<PathBuf>,
    pub adjust: bool,
    pub reindex: bool,
}

pub struct Opening {
    pub catalog: Arc<RwLock<Catalog>>,
    pub watcher: Option<Watcher>,
    pub journal_error: Option<io::Error>,
    pub since: Option<i64>,
    pub recovered: usize,
    pub adjustment: Option<Adjustment>,
    pub from_snapshot: bool,
}

pub struct Watcher {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(crate) struct Files {
    deletions: PathBuf,
    state: PathBuf,
    pub(crate) index: PathBuf,
}

impl Files {
    pub(crate) fn of(origin: &str, data: Option<&Path>) -> Option<Files> {
        let letter = volume::drive_letter(origin)?;
        let data = data?;
        Some(Files {
            deletions: data.join(format!("{letter}.deleted")),
            state: data.join(format!("{letter}.state")),
            index: data.join(format!("{letter}.index")),
        })
    }
}

struct Saved {
    index: Index,
    origin: Origin,
    pending: Vec<u32>,
}

fn read_snapshot(path: &Path, name: &str, journal: &Journal) -> Option<Saved> {
    let origin = snapshot::open(path).ok()?.origin;
    let valid = origin.journal == journal.id
        && origin.position >= journal.first_usn
        && origin.position <= journal.position
        && journal.position - origin.position <= MAX_LAG
        && (0..MAX_AGE).contains(&(now_ticks() - origin.scanned_at));
    if !valid {
        return None;
    }
    let (index, pending) = Index::read_from(path).ok()?;
    (index.label() == name && !index.worn()).then_some(Saved {
        index,
        origin,
        pending,
    })
}

impl Catalog {
    pub fn new(index: Index, history: History) -> Self {
        Catalog {
            index,
            history,
            notice: None,
            renames: HashMap::new(),
        }
    }

    pub fn open(origin: &str, options: &Options) -> io::Result<Opening> {
        let name = match volume::drive_letter(origin) {
            Some(letter) => format!("{letter}:"),
            None => origin.to_string(),
        };
        let reader = volume::open(origin)?;
        let mut journal = Journal::open(origin, options.adjust);
        let files = Files::of(origin, options.data.as_deref());
        let previous = match (&journal, &files) {
            (Ok(journal), Some(files)) if !options.reindex => {
                read_snapshot(&files.index, &name, journal)
            }
            _ => None,
        };
        let from_snapshot = previous.is_some();
        let scanned_at = previous
            .as_ref()
            .map_or_else(now_ticks, |p| p.origin.scanned_at);
        let saved_position = previous.as_ref().map(|p| p.origin.position);
        let (index, mut pending) = match previous {
            Some(previous) => (previous.index, previous.pending),
            None => (Index::build(&name, reader)?, Vec::new()),
        };

        let history = History::load(files.as_ref().map(|a| a.deletions.clone()))?;
        let mut catalog = Catalog::new(index, history);
        let mut recovered = 0;
        let mut since = None;
        let mut recent = Vec::new();
        let mut query = None;

        if let Ok(journal) = &mut journal {
            let mut volume = Volume::open(volume::open(origin)?)?;
            let end = journal.position;
            journal.position = saved_position
                .or_else(|| {
                    read_state(&files.as_ref()?.state, journal.id)
                        .filter(|&p| p >= journal.first_usn && p <= end)
                })
                .unwrap_or(journal.first_usn);
            let cutoff = now_ticks() - MARGIN;
            let known = catalog.history.names();
            let mut events = Vec::new();
            let mut changed: BTreeSet<u32> = pending.drain(..).collect();
            while journal.position < end {
                let before = journal.position;
                for e in journal.read()? {
                    since.get_or_insert(e.date / 10_000_000 - 11_644_473_600);
                    if from_snapshot {
                        if e.reason & DELETED == 0 && e.record != ROOT {
                            changed.insert(e.record);
                        }
                        if e.reason & NAME_CHANGES != 0 {
                            events.push(e);
                        }
                        continue;
                    }
                    if e.date >= cutoff {
                        recent.push(e.clone());
                    }
                    if relevant(&e, &known) {
                        events.push(e);
                    }
                }
                if journal.position <= before {
                    break;
                }
            }
            let had = catalog.history.count();
            if from_snapshot {
                let currents = changed
                    .into_iter()
                    .filter_map(|r| Some((r, volume.lookup(r)?)))
                    .collect();
                pending = catalog.apply(&events, currents).into_iter().collect();
            }
            catalog.recover(&events);
            recovered = catalog.history.count().saturating_sub(had);
            catalog.history.save()?;
            query = Some(volume);
        }

        let adjustment = journal.as_ref().ok().and_then(|d| d.adjustment);
        let catalog = Arc::new(RwLock::new(catalog));
        let (watcher, journal_error) = match (journal, query) {
            (Ok(journal), Some(query)) => {
                let watcher = Watcher::start(Patrol {
                    catalog: Arc::clone(&catalog),
                    journal,
                    query,
                    files,
                    scanned_at,
                    saved_position,
                    events: recent,
                    pending: pending.into_iter().collect(),
                });
                (Some(watcher), None)
            }
            (Err(e), _) => (None, Some(e)),
            _ => (None, None),
        };
        Ok(Opening {
            catalog,
            watcher,
            journal_error,
            since,
            recovered,
            adjustment,
            from_snapshot,
        })
    }

    pub fn recover(&mut self, events: &[Event]) -> usize {
        let mut folders: HashMap<(u32, u16), (u32, u16, &str)> = HashMap::new();
        for e in events.iter().filter(|e| e.folder) {
            if e.reason & RENAME_OLD == 0 {
                folders.insert(
                    (e.record, e.sequence),
                    (e.parent, e.parent_sequence, &e.name),
                );
            }
        }
        let mut resolved: HashMap<(u32, u16), Option<String>> = HashMap::new();
        let mut path = |index: &Index, e: &Event| -> Option<String> {
            let key = (e.parent, e.parent_sequence);
            let base = resolved
                .entry(key)
                .or_insert_with(|| resolve(index, &folders, key))
                .as_ref()?;
            Some(format!("{base}\\{}", e.name))
        };

        let mut candidates: Vec<(Deletion, &Event)> = Vec::new();
        let mut before: HashMap<(u32, u16), &Event> = HashMap::new();
        let mut created: Vec<(String, i64)> = Vec::new();
        let mut seen = HashSet::new();
        for e in events {
            let key = (e.record, e.sequence);
            if e.reason & DELETED != 0 {
                if !seen.insert(key) {
                    continue;
                }
                if let Some(path) = path(&self.index, e).filter(|r| !is_noise(r)) {
                    candidates.push((
                        Deletion {
                            date: e.date,
                            recycled: false,
                            folder: e.folder,
                            size: None,
                            path,
                        },
                        e,
                    ));
                }
            } else if e.reason & RENAME_OLD != 0 {
                before.insert(key, e);
            } else if e.reason & (RENAME_NEW | CREATED) != 0 {
                let previous = before.remove(&key);
                let Some(new_path) = path(&self.index, e) else {
                    continue;
                };
                if !is_discard(&new_path) {
                    created.push((new_path, e.date));
                    continue;
                }
                let Some((old_path, previous)) =
                    previous.and_then(|p| Some((path(&self.index, p)?, p)))
                else {
                    continue;
                };
                if !is_noise(&old_path) {
                    let is_alive = self.index.is_alive(e.record, e.sequence);
                    candidates.push((
                        Deletion {
                            date: e.date,
                            recycled: is_recycle_bin(&new_path),
                            folder: e.folder,
                            size: is_alive.then(|| self.index.weight(e.record)),
                            path: old_path,
                        },
                        previous,
                    ));
                }
            }
        }

        let wanted: HashMap<(u32, String), usize> = candidates
            .iter()
            .enumerate()
            .filter(|(_, (_, e))| self.index.is_alive(e.parent, e.parent_sequence))
            .map(|(i, (_, e))| ((e.parent, e.name.to_lowercase()), i))
            .collect();
        let present: HashSet<(u32, String)> = self
            .index
            .present(&wanted)
            .into_iter()
            .map(|i| {
                let e = candidates[i].1;
                (e.parent, e.name.to_lowercase())
            })
            .collect();
        candidates.retain(|(_, e)| !present.contains(&(e.parent, e.name.to_lowercase())));

        let roots: HashMap<u32, usize> = candidates
            .iter()
            .enumerate()
            .filter(|(_, (b, e))| {
                b.recycled && b.folder && self.index.is_alive(e.record, e.sequence)
            })
            .map(|(i, (_, e))| (e.record, i))
            .collect();
        let mut inside = Vec::new();
        if !roots.is_empty() {
            for (group, record, relative) in self.index.descendants(&roots) {
                inside.push(self.inherit(&candidates[group].0, record, &relative));
            }
        }

        for (path, date) in created {
            self.history.returned(&path, date);
        }
        candidates
            .into_iter()
            .map(|(b, _)| b)
            .chain(inside)
            .filter(|b| !is_noise(&b.path))
            .filter(|b| self.history.record_deletion(b.clone()))
            .count()
    }

    fn inherit(&self, parent: &Deletion, record: u32, relative: &str) -> Deletion {
        let folder = self.index.is_folder_record(record);
        Deletion {
            date: parent.date,
            recycled: parent.recycled,
            folder,
            size: (!folder).then(|| self.index.weight(record)),
            path: format!("{}\\{relative}", parent.path),
        }
    }

    pub fn apply(&mut self, events: &[Event], currents: HashMap<u32, Current>) -> BTreeSet<u32> {
        let mut removed: HashMap<u32, u16> = HashMap::new();
        let mut rebuild = false;
        let latest = events.last().map_or_else(now_ticks, |e| e.date);

        for e in events {
            if e.record == ROOT {
                continue;
            }
            let is_alive = self.index.is_alive(e.record, e.sequence);
            if e.reason & DELETED != 0 {
                removed.insert(e.record, e.sequence);
                self.renames.remove(&e.record);
                if is_alive {
                    if let Some(path) = self.index.record_path(e.record).filter(|r| !is_noise(r)) {
                        self.history.record_deletion(Deletion {
                            date: e.date,
                            recycled: false,
                            folder: e.folder,
                            size: (!e.folder).then(|| self.index.weight(e.record)),
                            path,
                        });
                    }
                    self.index.remove_record(e.record);
                }
            } else if e.reason & RENAME_OLD != 0 {
                if !is_alive {
                    continue;
                }
                if let Some(entry_id) = self.index.find_link(e.record, e.parent, &e.name) {
                    self.renames.insert(
                        e.record,
                        Rename {
                            path: self.index.path(entry_id),
                            entry_id,
                            sequence: e.sequence,
                        },
                    );
                }
            } else if e.reason & RENAME_NEW != 0 {
                let Some(previous) = self.renames.remove(&e.record) else {
                    continue;
                };
                if is_alive && previous.sequence == e.sequence {
                    self.rename_link(e, previous);
                    rebuild |= e.folder && self.index.check_secondary(e.record);
                }
            }
        }

        let mut deferred = BTreeSet::new();
        let mut new_folders = Vec::new();
        for (record, current) in currents {
            if removed.get(&record) == Some(&current.sequence) {
                continue;
            }
            let existed = self.index.exists(record);
            if existed && self.index.sequence(record) != current.sequence {
                deferred.insert(record);
                continue;
            }
            let new_ids = self.index.refresh(record, &current);
            if current.folder && !new_ids.is_empty() {
                new_folders.push((record, existed));
            }
            for entry_id in new_ids {
                let path = self.index.path(entry_id);
                self.history.returned(&path, latest);
            }
        }
        loop {
            let mut did_change = false;
            for &(record, existed) in &new_folders {
                if self.index.check_secondary(record) {
                    did_change = true;
                    rebuild |= existed;
                }
            }
            if !did_change {
                break;
            }
        }
        if rebuild {
            self.index.rebuild_secondary();
        }
        deferred
    }

    fn rename_link(&mut self, e: &Event, previous: Rename) {
        let link = match self.index.find_link(e.record, e.parent, &e.name) {
            Some(entry_id) => entry_id,
            None => match self.index.add_link(e.record, e.parent, &e.name) {
                Some(entry_id) => entry_id,
                None => return,
            },
        };
        if link != previous.entry_id {
            self.index.remove_link(e.record, previous.entry_id);
        }
        let path = self.index.path(link);
        if !is_discard(&path) {
            self.history.returned(&path, e.date);
            return;
        }
        if is_noise(&previous.path) {
            return;
        }
        let deletion = Deletion {
            date: e.date,
            recycled: is_recycle_bin(&path),
            folder: e.folder,
            size: Some(self.index.weight(e.record)),
            path: previous.path,
        };
        if e.folder {
            let roots = HashMap::from([(e.record, 0)]);
            for (_, record, relative) in self
                .index
                .descendants(&roots)
                .into_iter()
                .take(MAX_PER_FOLDER)
            {
                let child = self.inherit(&deletion, record, &relative);
                if !is_noise(&child.path) {
                    self.history.record_deletion(child);
                }
            }
        }
        self.history.record_deletion(deletion);
    }
}

fn relevant(e: &Event, known: &HashSet<String>) -> bool {
    if e.folder {
        return e.reason & (DELETED | RENAME_OLD | RENAME_NEW | CREATED) != 0;
    }
    if e.reason & (RENAME_OLD | RENAME_NEW) != 0 {
        return true;
    }
    let name = e.name.to_lowercase();
    if e.reason & DELETED != 0 {
        return !is_temporary(&name);
    }
    e.reason & CREATED != 0 && known.contains(&name)
}

fn resolve(
    index: &Index,
    folders: &HashMap<(u32, u16), (u32, u16, &str)>,
    mut key: (u32, u16),
) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for _ in 0..512 {
        if key.0 == ROOT || index.is_alive(key.0, key.1) {
            let mut path = index.record_path(key.0)?;
            for part in parts.iter().rev() {
                path.push('\\');
                path.push_str(part);
            }
            return Some(path);
        }
        let (parent, sequence, name) = folders.get(&key)?;
        parts.push(name);
        key = (*parent, *sequence);
    }
    None
}

fn first_folder(path: &str) -> String {
    path.split('\\').nth(1).unwrap_or("").to_lowercase()
}

fn is_recycle_bin(path: &str) -> bool {
    first_folder(path) == "$recycle.bin"
}

fn is_discard(path: &str) -> bool {
    is_recycle_bin(path) || first_folder(path) == "$extend"
}

fn now_ticks() -> i64 {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    (seconds + 11_644_473_600) * 10_000_000
}

fn read_state(file: &Path, id: u64) -> Option<i64> {
    let text = fs::read_to_string(file).ok()?;
    let (saved_id, position) = text.trim().split_once(' ')?;
    (saved_id.parse::<u64>().ok()? == id)
        .then(|| position.parse().ok())
        .flatten()
}

struct Patrol {
    catalog: Arc<RwLock<Catalog>>,
    journal: Journal,
    query: Volume<File>,
    files: Option<Files>,
    scanned_at: i64,
    saved_position: Option<i64>,
    events: Vec<Event>,
    pending: BTreeSet<u32>,
}

impl Patrol {
    fn apply(&mut self) {
        if self.events.is_empty() && self.pending.is_empty() {
            return;
        }
        let mut changed = std::mem::take(&mut self.pending);
        changed.extend(
            self.events
                .iter()
                .filter(|e| e.reason & DELETED == 0 && e.record != ROOT)
                .map(|e| e.record),
        );
        let currents = changed
            .into_iter()
            .filter_map(|r| Some((r, self.query.lookup(r)?)))
            .collect();
        if let Ok(mut catalog) = self.catalog.write() {
            self.pending = catalog.apply(&self.events, currents);
            if catalog.history.has_pending() {
                if let Err(e) = catalog.history.save() {
                    catalog.notice = Some(format!("could not save the history: {e}"));
                }
            }
        }
        self.events.clear();
    }

    fn lag(&self) -> i64 {
        self.saved_position
            .map_or(i64::MAX, |p| self.journal.position - p)
    }

    fn save_index(&mut self) {
        let Some(files) = &self.files else {
            return;
        };
        let origin = Origin {
            journal: self.journal.id,
            position: self.journal.position,
            scanned_at: self.scanned_at,
        };
        let pending: Vec<u32> = self.pending.iter().copied().collect();
        let outcome = match self.catalog.read() {
            Ok(catalog) => catalog.index.save(&files.index, origin, &pending),
            Err(_) => return,
        };
        match outcome {
            Ok(()) => self.saved_position = Some(origin.position),
            Err(e) => {
                if let Ok(mut catalog) = self.catalog.write() {
                    catalog.notice = Some(format!("could not save the index: {e}"));
                }
            }
        }
    }

    fn save_state(&self) {
        if let Some(files) = &self.files {
            let text = format!("{} {}", self.journal.id, self.journal.position);
            let _ = fs::write(&files.state, text);
        }
    }

    fn watch(mut self, stop: &AtomicBool) {
        let mut last_check = Instant::now();
        let mut state = self.journal.position;
        let mut wait = FIRST_SAVE;
        loop {
            self.apply();
            if stop.load(Ordering::Relaxed) {
                if self.lag() > SMALL_LAG {
                    self.save_index();
                }
                self.save_state();
                return;
            }
            if last_check.elapsed() >= wait {
                if self.lag() > MAX_LAG / 2 {
                    self.save_index();
                }
                if self.journal.position != state {
                    self.save_state();
                    state = self.journal.position;
                }
                wait = SAVE_INTERVAL;
                last_check = Instant::now();
            }
            match self.journal.read() {
                Ok(events) => self.events = events,
                Err(e) => {
                    if let Ok(mut catalog) = self.catalog.write() {
                        catalog.notice = Some(format!("live updates stopped, restart Lynko: {e}"));
                    }
                    return;
                }
            }
            if self.events.is_empty() {
                std::thread::sleep(PAUSE);
            }
        }
    }
}

impl Watcher {
    fn start(patrol: Patrol) -> Watcher {
        let stop = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&stop);
        Watcher {
            stop,
            thread: Some(std::thread::spawn(move || patrol.watch(&signal))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ntfs::{Batch, Data, Info};

    const RECYCLE_BIN: u32 = 40;
    const DOCUMENTS: u32 = 50;

    fn catalog() -> Catalog {
        let mut batch = Batch::default();
        for (record, parent, name, folder) in [
            (5, 5, ".", true),
            (39, 5, "$Recycle.Bin", true),
            (RECYCLE_BIN, 39, "S-1-5-21", true),
            (45, 5, "Windows", true),
            (DOCUMENTS, 5, "Documents", true),
            (51, DOCUMENTS, "report.docx", false),
            (52, DOCUMENTS, "Photos", true),
            (53, 52, "dog.jpg", false),
            (54, 45, "system.dll", false),
        ] {
            batch.add_link(record, parent, name);
            batch.infos.push(Info {
                record,
                date: 0,
                folder,
                sequence: 1,
            });
            if !folder {
                batch.data.push(Data {
                    record,
                    size: 100,
                    allocated: 4096,
                });
            }
        }
        let index = Index::from_batches("C:", 60, 0, vec![batch]).unwrap();
        Catalog::new(index, History::default())
    }

    fn event(reason: u32, record: u32, parent: u32, name: &str, date: i64) -> Event {
        Event {
            record,
            sequence: 1,
            parent,
            parent_sequence: 1,
            date,
            reason,
            folder: !name.contains('.') && record != 53,
            name: name.to_string(),
        }
    }

    fn move_event(record: u32, of: (u32, &str), a: (u32, &str), date: i64) -> [Event; 2] {
        [
            event(RENAME_OLD, record, of.0, of.1, date),
            event(RENAME_NEW, record, a.0, a.1, date),
        ]
    }

    fn paths(u: &Catalog) -> Vec<String> {
        let mut paths: Vec<String> = u
            .history
            .search("", 100)
            .1
            .iter()
            .map(|b| b.path.clone())
            .collect();
        paths.sort();
        paths
    }

    fn current(sequence: u16, parent: u32, name: &str) -> Current {
        Current {
            folder: false,
            sequence,
            date: 9,
            size: 7,
            allocated: 0,
            names: vec![(parent, name.to_string())],
        }
    }

    #[test]
    fn remembers_a_deletion_and_drops_it_from_the_index() {
        let mut u = catalog();
        let e = [event(DELETED, 51, DOCUMENTS, "report.docx", 10)];
        u.apply(&e, HashMap::new());
        assert_eq!(u.index.search("report", 9).total, 0);
        let found = u.history.search("report", 9).1[0].clone();
        assert_eq!(found.path, "C:\\Documents\\report.docx");
        assert_eq!((found.size, found.recycled), (Some(100), false));
    }

    #[test]
    fn folder_to_the_bin_and_back() {
        let mut u = catalog();
        u.apply(
            &move_event(52, (DOCUMENTS, "Photos"), (RECYCLE_BIN, "$RABC"), 10),
            HashMap::new(),
        );
        assert_eq!(
            paths(&u),
            ["C:\\Documents\\Photos", "C:\\Documents\\Photos\\dog.jpg"]
        );
        assert!(u.history.search("dog", 1).1[0].recycled);
        u.apply(
            &move_event(52, (RECYCLE_BIN, "$RABC"), (DOCUMENTS, "Photos"), 20),
            HashMap::new(),
        );
        assert!(paths(&u).is_empty());
        let dog = u.index.search("dog", 1).best[0].entry_id;
        assert_eq!(u.index.path(dog), "C:\\Documents\\Photos\\dog.jpg");
    }

    #[test]
    fn saving_from_an_editor_is_not_a_deletion() {
        let mut u = catalog();
        let mut events = move_event(
            51,
            (DOCUMENTS, "report.docx"),
            (DOCUMENTS, "~WRL01.tmp"),
            10,
        )
        .to_vec();
        events.push(event(DELETED, 51, DOCUMENTS, "~WRL01.tmp", 11));
        u.apply(
            &events,
            HashMap::from([(58, current(3, DOCUMENTS, "report.docx"))]),
        );
        assert!(paths(&u).is_empty());
        assert_eq!(u.index.search("report", 9).total, 1);
        assert_eq!(u.index.search("wrl01", 9).total, 0);
    }

    #[test]
    fn reused_record_waits_for_its_deletion() {
        let mut u = catalog();
        let fresh = || HashMap::from([(51, current(2, DOCUMENTS, "other.txt"))]);
        let needed = u.apply(&[], fresh());
        assert!(needed.contains(&51));
        let e = [event(DELETED, 51, DOCUMENTS, "report.docx", 10)];
        assert!(u.apply(&e, fresh()).is_empty());
        assert_eq!(paths(&u), ["C:\\Documents\\report.docx"]);
        assert_eq!(u.index.search("other", 9).total, 1);
        u.apply(&e, HashMap::new());
        assert_eq!(u.index.search("other", 9).total, 1);
    }

    #[test]
    fn ignores_system_files() {
        let mut u = catalog();
        u.apply(&[event(DELETED, 54, 45, "system.dll", 10)], HashMap::new());
        assert!(paths(&u).is_empty());
        assert_eq!(u.index.search("system", 9).total, 0);
    }

    #[test]
    fn recovers_past_deletions_from_the_journal() {
        let mut u = catalog();
        let mut events = vec![
            event(DELETED, 71, 70, "thesis.pdf", 1),
            event(DELETED, 70, DOCUMENTS, "Old", 2),
            event(DELETED, 72, DOCUMENTS, "report.docx", 3),
            event(DELETED, 73, 999, "lost.txt", 4),
        ];
        events.extend(move_event(
            74,
            (DOCUMENTS, "note.txt"),
            (RECYCLE_BIN, "$R1.txt"),
            5,
        ));
        assert_eq!(u.recover(&events), 3);
        assert_eq!(
            paths(&u),
            [
                "C:\\Documents\\Old",
                "C:\\Documents\\Old\\thesis.pdf",
                "C:\\Documents\\note.txt"
            ]
        );
        assert_eq!(u.recover(&events), 0);
    }

    #[test]
    fn saved_index_keeps_working() {
        let path = std::env::temp_dir().join(format!("lynko-{}.index", std::process::id()));
        let origin = Origin {
            journal: 7,
            position: 99,
            scanned_at: 5,
        };
        let mut u = catalog();
        let mut large = current(1, DOCUMENTS, "Película Ñ.mkv");
        large.size = 9_000_000_000;
        large.allocated = 9_000_001_536;
        large.names.push((52, "other name.mkv".to_string()));
        u.apply(&[], HashMap::from([(58, large)]));
        u.index.save(&path, origin, &[3, 4]).unwrap();
        assert_eq!(snapshot::open(&path).unwrap().origin, origin);

        let (index, pending) = Index::read_from(&path).unwrap();
        assert_eq!(pending, [3, 4]);
        let mut v = Catalog::new(index, History::default());
        assert_eq!(v.index.count(), u.index.count());
        let found = v.index.search("pelicula", 1).best[0].entry_id;
        assert_eq!(v.index.path(found), "C:\\Documents\\Película Ñ.mkv");
        assert_eq!(v.index.size(found), 9_000_000_000);
        assert_eq!(v.index.allocated_size(found), 9_000_001_536);
        let e = [event(DELETED, 58, DOCUMENTS, "Película Ñ.mkv", 10)];
        v.apply(&e, HashMap::new());
        assert_eq!(v.index.search("mkv", 9).total, 0);

        let mut bytes = fs::read(&path).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 1;
        fs::write(&path, &bytes).unwrap();
        assert!(Index::read_from(&path).is_err());
        fs::write(&path, &bytes[..middle]).unwrap();
        assert!(Index::read_from(&path).is_err());
        fs::remove_file(&path).unwrap();
    }
}

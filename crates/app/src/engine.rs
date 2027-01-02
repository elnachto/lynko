use crate::folder::extension;
use crate::{inside, system};
use lynko_core::{volume, Drive, History, Index, Options};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const IDLE_AFTER: Duration = Duration::from_secs(60);
const MOST_FILES: usize = 100;
const MOST_CHILDREN: usize = 2000;
const MOST_ASKED: usize = 5000;
const MOST_TWINS: usize = 40_000;
const MOST_DOCUMENTS: usize = 60_000;
const LONGEST_ASK: u64 = 64 * 1024;
const LEAST_TWIN: u64 = 1 << 20;
const SETTLE: Duration = Duration::from_secs(120);
const INSTALLERS: [&str; 6] = ["exe", "msi", "msix", "appx", "iso", "msixbundle"];

#[derive(Debug, Serialize, Deserialize)]
pub enum Ask {
    Pulse,
    Deleted { text: String, limit: usize },
    Folder {
        path: String,
        #[serde(default)]
        if_loaded: bool,
    },
    Large,
    Modules,
    Search { text: String, limit: usize },
    Twins,
    Documents,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub path: String,
    pub folder: bool,
    pub size: u64,
    pub date: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub rows: Vec<Row>,
    pub total: u64,
    pub count: usize,
    pub newest: i64,
    pub lost: usize,
    pub missing: bool,
    pub problems: Vec<String>,
}

pub type Reader = Box<dyn Read + Send>;
pub type Writer = Box<dyn Write + Send>;
type Call = (Ask, Box<dyn FnOnce(Answer) + Send>);

pub struct Engine {
    calls: Sender<Call>,
}

impl Engine {
    pub fn start(
        owner: isize,
        quiet: bool,
        ready: impl FnOnce(Result<Answer, String>) + Send + 'static,
        lost: impl FnOnce() + Send + 'static,
    ) -> Self {
        let (calls, waiting) = channel::<Call>();
        std::thread::spawn(move || {
            let opened = system::start_engine(owner, quiet).and_then(|(reader, mut writer)| {
                let mut reader = BufReader::new(reader);
                let first = exchange(&mut reader, &mut writer, &Ask::Pulse)?;
                Ok((reader, writer, first))
            });
            match opened {
                Ok((reader, writer, first)) => {
                    ready(Ok(first));
                    talk(reader, writer, waiting);
                    lost();
                }
                Err(error) => ready(Err(error.to_string())),
            }
        });
        Self { calls }
    }

    pub fn ask(&self, ask: Ask, done: impl FnOnce(Answer) + Send + 'static) {
        let _ = self.calls.send((ask, Box::new(done)));
    }
}

fn talk(mut reader: BufReader<Reader>, mut writer: Writer, waiting: Receiver<Call>) {
    for (ask, done) in waiting {
        match exchange(&mut reader, &mut writer, &ask) {
            Ok(answer) => done(answer),
            Err(_) => break,
        }
    }
}

fn exchange(reader: &mut impl BufRead, writer: &mut impl Write, ask: &Ask) -> io::Result<Answer> {
    let mut line = serde_json::to_string(ask)?;
    line.push('\n');
    writer.write_all(line.as_bytes())?;
    writer.flush()?;
    line.clear();
    if reader.read_line(&mut line)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(serde_json::from_str(&line)?)
}

pub fn data_folder() -> Option<PathBuf> {
    if let Some(folder) = std::env::var_os("LYNKO_DATA") {
        return Some(PathBuf::from(folder));
    }
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Lynko"))
}

fn places() -> Vec<String> {
    match std::env::var("LYNKO_DRIVES") {
        Ok(list) if cfg!(not(windows)) => list.split(',').map(String::from).collect(),
        _ => volume::fixed_drives(),
    }
}

pub fn run(line: &str) -> io::Result<()> {
    let (reader, writer) = system::join_window(line)?;
    let hub = Arc::new(Hub::open(data_folder()));
    hub.look_after();
    hub.serve(BufReader::new(reader), writer)?;
    hub.rest();
    Ok(())
}

struct Hub {
    drives: Vec<Drive>,
    problems: Vec<String>,
}

impl Hub {
    fn open(data: Option<PathBuf>) -> Self {
        let options = Options {
            data: data.filter(|folder| std::fs::create_dir_all(folder).is_ok()),
            adjust: true,
            reindex: false,
        };
        let origins = places();
        let opened: Vec<io::Result<Drive>> = std::thread::scope(|scope| {
            let threads: Vec<_> = origins
                .iter()
                .map(|origin| scope.spawn(|| Drive::open(origin, &options).map(|(drive, _)| drive)))
                .collect();
            threads.into_iter().filter_map(|thread| thread.join().ok()).collect()
        });
        let mut hub = Self {
            drives: Vec::new(),
            problems: Vec::new(),
        };
        for (origin, drive) in origins.iter().zip(opened) {
            match drive {
                Ok(drive) => hub.drives.push(drive),
                Err(error) => hub.problems.push(format!("{origin} {error}")),
            }
        }
        hub
    }

    fn look_after(self: &Arc<Self>) {
        let hub = Arc::clone(self);
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            for drive in &hub.drives {
                drive.go_idle(IDLE_AFTER);
                drive.maintain(IDLE_AFTER);
            }
        });
    }

    fn rest(&self) {
        for drive in &self.drives {
            drive.go_idle(Duration::ZERO);
        }
    }

    fn serve(&self, mut reader: impl BufRead, mut writer: impl Write) -> io::Result<()> {
        while let Some(ask) = hear(&mut reader)? {
            let mut answer = reply(&self.drives, ask);
            answer.problems.extend(self.problems.iter().cloned());
            let mut text = serde_json::to_string(&answer)?;
            text.push('\n');
            if writer.write_all(text.as_bytes()).and_then(|()| writer.flush()).is_err() {
                break;
            }
        }
        Ok(())
    }
}

fn hear(reader: &mut impl BufRead) -> io::Result<Option<Ask>> {
    let mut line = String::new();
    if reader.take(LONGEST_ASK).read_line(&mut line).is_err() || !line.ends_with('\n') {
        return Ok(None);
    }
    Ok(serde_json::from_str::<Ask>(&line).ok())
}

static READER: Mutex<Option<Arc<Hub>>> = Mutex::new(None);
static READER_DATA: OnceLock<PathBuf> = OnceLock::new();

fn reader() -> Option<Arc<Hub>> {
    let mut hub = READER.lock().ok()?;
    if hub.is_none() {
        let opened = Arc::new(Hub::open(READER_DATA.get().cloned()));
        opened.look_after();
        *hub = Some(opened);
    }
    hub.clone()
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn open_reader(data: PathBuf) {
    let known = std::fs::read_dir(&data)
        .into_iter()
        .flatten()
        .flatten()
        .any(|file| file.path().extension().is_some_and(|extension| extension == "index"));
    let _ = READER_DATA.set(data);
    std::thread::spawn(move || {
        if known {
            std::thread::sleep(SETTLE);
        }
        reader();
    });
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn close_reader() {
    if let Ok(hub) = READER.lock() {
        if let Some(hub) = hub.as_ref() {
            hub.rest();
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn answer_window(from: Reader, to: Writer) {
    if let Some(hub) = reader() {
        let _ = hub.serve(BufReader::new(from), to);
    }
}

fn reply(drives: &[Drive], ask: Ask) -> Answer {
    let catalogs: Vec<_> = if matches!(ask, Ask::Folder { if_loaded: true, .. }) {
        drives.iter().filter_map(|drive| drive.opened()).collect()
    } else {
        std::thread::scope(|scope| {
            let threads: Vec<_> = drives.iter().map(|drive| scope.spawn(|| drive.acquire())).collect();
            threads.into_iter().filter_map(|thread| thread.join().ok()?.ok()).collect()
        })
    };
    let opened: Vec<_> = catalogs.iter().filter_map(|catalog| catalog.read().ok()).collect();
    let indexes: Vec<&Index> = opened.iter().map(|catalog| &catalog.index).collect();
    let histories: Vec<&History> = opened.iter().map(|catalog| &catalog.history).collect();
    match ask {
        Ask::Pulse => Answer {
            rows: Vec::new(),
            ..deleted(&histories, "", 1)
        },
        Ask::Deleted { text, limit } => deleted(&histories, &text, limit.min(MOST_ASKED)),
        Ask::Folder { path, .. } => measured(&indexes, &path),
        Ask::Large => large(&indexes),
        Ask::Modules => modules(&indexes),
        Ask::Search { text, limit } => search(&indexes, &histories, &text, limit.min(MOST_ASKED)),
        Ask::Twins => twins(&indexes),
        Ask::Documents => documents(&indexes),
    }
}

fn deleted(histories: &[&History], text: &str, limit: usize) -> Answer {
    let mut answer = Answer::default();
    for history in histories {
        let (count, found) = history.search(text, limit);
        answer.count += count;
        answer.rows.extend(found.into_iter().map(|deletion| Row {
            path: deletion.path.clone(),
            folder: deletion.folder,
            size: deletion.size.unwrap_or(0),
            date: deletion.seconds(),
        }));
    }
    answer.rows.sort_by_key(|row| std::cmp::Reverse(row.date));
    answer.rows.truncate(limit);
    answer.newest = answer.rows.first().map_or(0, |row| row.date);
    answer
}

pub fn remembered(text: &str, limit: usize) -> Answer {
    let files = data_folder()
        .and_then(|folder| std::fs::read_dir(folder).ok())
        .into_iter()
        .flatten()
        .flatten()
        .map(|file| file.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "deleted"));
    let histories: Vec<History> = files.filter_map(|path| History::load(Some(path)).ok()).collect();
    deleted(&histories.iter().collect::<Vec<_>>(), text, limit)
}

fn search(indexes: &[&Index], histories: &[&History], text: &str, limit: usize) -> Answer {
    let mut count = 0;
    let mut hits = Vec::new();
    for index in indexes {
        let found = index.search(text, limit);
        count += found.total;
        hits.extend(found.best.into_iter().map(|hit| (hit, *index)));
    }
    hits.sort_by_key(|(hit, _)| hit.rank);
    hits.truncate(limit);
    let rows = hits.into_iter().map(|(hit, index)| {
        let folder = index.is_folder(hit.entry_id);
        row(index, hit.entry_id, if folder { 0 } else { index.size(hit.entry_id) })
    });
    Answer {
        rows: rows.collect(),
        count,
        lost: histories.iter().map(|history| history.search(text, 0).0).sum(),
        ..Default::default()
    }
}

fn row(index: &Index, entry: u32, size: u64) -> Row {
    Row {
        path: index.path(entry),
        folder: index.is_folder(entry),
        size,
        date: index.date(entry),
    }
}

fn measured(indexes: &[&Index], path: &str) -> Answer {
    let found = indexes.iter().find_map(|index| {
        let own = path.get(..index.label().len())?.eq_ignore_ascii_case(index.label());
        let folder = own.then(|| index.locate(path)).flatten()?;
        index.is_folder(folder).then_some((index, folder))
    });
    let Some((index, folder)) = found else {
        return Answer {
            missing: true,
            ..Default::default()
        };
    };
    let children = index.children_by_size(folder, MOST_CHILDREN);
    Answer {
        total: index.allocated_size(folder),
        count: children.len(),
        rows: children
            .into_iter()
            .map(|(entry, size)| row(index, entry, size))
            .filter(|row| !internal(&row.path))
            .collect(),
        ..Default::default()
    }
}

fn internal(path: &str) -> bool {
    let mut parts = path.split('\\').skip(1);
    let first = parts.next().unwrap_or_default();
    first.starts_with('$') && parts.next().is_none() && !first.eq_ignore_ascii_case("$recycle.bin")
}

fn yours(path: &str) -> bool {
    let path = path.to_lowercase();
    let mut parts = path.split('\\').skip(1);
    let first = parts.next().unwrap_or_default();
    let system = ["windows", "programdata", "$recycle.bin", "system volume information", "recovery", "xboxgames"];
    let files = ["pagefile.sys", "hiberfil.sys", "swapfile.sys"];
    !first.starts_with("program files")
        && !first.starts_with("windows.old")
        && !first.starts_with('$')
        && !system.contains(&first)
        && !files.contains(&first)
        && !parts.any(|part| part == "appdata" || part.starts_with('.'))
}

fn large(indexes: &[&Index]) -> Answer {
    let mut rows: Vec<Row> = indexes
        .iter()
        .flat_map(|index| {
            index
                .largest_files(5000)
                .into_iter()
                .map(move |(entry, size)| row(index, entry, size))
                .filter(|row| yours(&row.path))
                .take(MOST_FILES)
        })
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.size));
    rows.truncate(MOST_FILES);
    sum(rows)
}

fn twins(indexes: &[&Index]) -> Answer {
    let files: Vec<_> = indexes
        .iter()
        .flat_map(|index| index.same_size(LEAST_TWIN, yours).into_iter().map(move |(entry, size)| (index, entry, size)))
        .collect();
    let mut times: HashMap<u64, usize> = HashMap::new();
    for (.., size) in &files {
        *times.entry(*size).or_default() += 1;
    }
    let mut found: Vec<_> = files.into_iter().filter(|(.., size)| times[size] > 1).collect();
    found.sort_by_key(|(.., size)| (std::cmp::Reverse(size * (times[size] as u64 - 1)), *size));
    found.truncate(MOST_TWINS);
    let rows: Vec<Row> = found.into_iter().map(|(index, entry, size)| row(index, entry, size)).collect();
    Answer {
        count: rows.len(),
        rows,
        ..Default::default()
    }
}

fn documents(indexes: &[&Index]) -> Answer {
    let mut rows: Vec<(bool, Row)> = Vec::new();
    for (endings, code) in [(&inside::DOCUMENTS[..], false), (&inside::CODE[..], true)] {
        for index in indexes {
            let found = index.files_ending(endings, |path| yours(path) && !made_by_tools(path));
            rows.extend(found.into_iter().map(|entry| (code, row(index, entry, index.size(entry)))));
        }
    }
    rows.sort_by_key(|(code, row)| (*code, std::cmp::Reverse(row.date)));
    rows.truncate(MOST_DOCUMENTS);
    Answer {
        count: rows.len(),
        rows: rows.into_iter().map(|(_, row)| row).collect(),
        ..Default::default()
    }
}

pub fn made_by_tools(path: &str) -> bool {
    let folders = ["node_modules", "target", "site-packages", "__pycache__", "venv"];
    path.split(['\\', '/']).any(|part| folders.iter().any(|folder| part.eq_ignore_ascii_case(folder)))
}

fn modules(indexes: &[&Index]) -> Answer {
    let mut rows = Vec::new();
    for index in indexes {
        for entry in index.folders_named(|name| name == "node_modules" || name == "target") {
            let size = index.allocated_size(entry);
            let row = row(index, entry, size);
            let built = row.path.to_lowercase().ends_with("\\node_modules")
                || index.has_child(entry, "CACHEDIR.TAG")
                || index.has_child(entry, "maven-status");
            if size > 0 && yours(&row.path) && built {
                rows.push(row);
            }
        }
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.size));
    sum(rows)
}

fn sum(rows: Vec<Row>) -> Answer {
    Answer {
        total: rows.iter().map(|row| row.size).sum(),
        count: rows.len(),
        rows,
        ..Default::default()
    }
}

pub fn installers(downloads: &str) -> Answer {
    let found = crate::folder::list(downloads).unwrap_or_default();
    let mut rows: Vec<Row> = found
        .into_iter()
        .filter(|entry| !entry.folder && !entry.hidden && INSTALLERS.contains(&extension(&entry.name).as_str()))
        .map(|entry| Row {
            path: entry.path,
            folder: false,
            size: entry.size,
            date: entry.modified,
        })
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.size));
    sum(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_suggests_what_belongs_to_the_user() {
        for path in [
            "C:\\pagefile.sys",
            "C:\\Windows\\big.dll",
            "C:\\Program Files (x86)\\Steam\\node_modules",
            "C:\\Users\\me\\AppData\\Local\\x.bin",
            "C:\\Users\\me\\.vscode\\extensions\\a\\node_modules",
            "C:\\$Recycle.Bin\\S-1\\$R1.iso",
        ] {
            assert!(!yours(path), "{path}");
        }
        assert!(yours("C:\\Users\\me\\Videos\\trip.mp4") && yours("D:\\web\\node_modules"));
    }

    #[test]
    fn hides_what_only_the_drive_uses() {
        assert!(internal("C:\\$LogFile"));
        assert!(!internal("C:\\$Recycle.Bin") && !internal("C:\\web\\$a") && !internal("C:\\Users"));
    }

    #[test]
    fn hears_only_short_and_known_questions() {
        let heard = |text: &str| hear(&mut text.as_bytes()).unwrap();
        assert!(matches!(heard("\"Large\"\n"), Some(Ask::Large)));
        assert!(heard("").is_none() && heard("\"Large\"").is_none() && heard("\"Erase\"\n").is_none());
        assert!(heard(&format!("{}\n", "x".repeat(1 << 17))).is_none());
    }

    #[test]
    fn answers_travel_as_one_line() {
        let answer = sum(vec![Row {
            path: "C:\\a\nb".into(),
            size: 3,
            ..Default::default()
        }]);
        let text = serde_json::to_string(&answer).unwrap();
        let mut sent = Vec::new();
        let got = exchange(&mut format!("{text}\n").as_bytes(), &mut sent, &Ask::Large).unwrap();
        assert_eq!((got, sent.as_slice()), (answer, "\"Large\"\n".as_bytes()));
    }
}

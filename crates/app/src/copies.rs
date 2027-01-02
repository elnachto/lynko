use crate::archive::JobControl;
use crate::extract::ConflictChoice;
use crate::system;
use crate::work::{Change, Job};
use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const BEAT: Duration = Duration::from_millis(if cfg!(test) { 0 } else { 100 });
const LOOK_AGAIN: Duration = Duration::from_millis(700);
const PART_START: &str = "lynko-";
const PART_END: &str = ".part";
const CHUNK: usize = 1 << 20;
const DISK_FULL: [i32; 2] = [112, 39];
const IN_USE: [i32; 2] = [32, 33];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Step {
    pub done: u64,
    pub total: u64,
    pub items_done: usize,
    pub items_total: usize,
    pub current: String,
    pub counting: bool,
    pub checking: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Held {
    Waiting,
    Lost(String),
    Full,
    Free,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reason {
    Used,
    Denied,
    Link,
    Different,
    Gone,
    Other(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub from: PathBuf,
    pub to: PathBuf,
    pub reason: Reason,
}

#[derive(Debug, Default)]
pub struct Report {
    pub changes: Vec<Change>,
    pub failures: Vec<Failure>,
    pub cancelled: bool,
    pub items: usize,
    pub bytes: u64,
    pub checked: bool,
    pub missing: Option<u64>,
    pub handed: bool,
}

pub trait Teller: Sync {
    fn step(&self, step: Step);
    fn held(&self, held: Held);
    fn clash(&self, name: &str, folder: bool) -> (ConflictChoice, bool);
}

enum Kind {
    File(u64),
    Folder(Vec<Node>),
    Link,
    Unread(Reason),
}

struct Node {
    name: OsString,
    kind: Kind,
}

fn is_part(name: &str) -> bool {
    name.strip_prefix(PART_START).and_then(|rest| rest.strip_suffix(PART_END)).is_some_and(|middle| {
        middle.split_once('-').is_some_and(|(process, number)| {
            [process, number].iter().all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
    })
}

pub fn suits(paths: &[String], to: &str) -> bool {
    let target = Path::new(to);
    let real = |path: &Path| path.is_absolute() && path.file_name().is_some();
    target.is_absolute()
        && target.is_dir()
        && !paths.is_empty()
        && paths.iter().all(|path| real(Path::new(path)) && Path::new(path).parent() != Some(target))
        && !paths.iter().any(|path| same_folder(Path::new(path).parent(), target))
        && writable(target)
}

fn same_folder(one: Option<&Path>, other: &Path) -> bool {
    one.is_some_and(|one| one.to_string_lossy().eq_ignore_ascii_case(&other.to_string_lossy()))
}

fn part_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("{PART_START}{}-{}{PART_END}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

pub fn unfinished(name: &str) -> bool {
    is_part(name) && name[PART_START.len()..].split('-').next() == Some(std::process::id().to_string().as_str())
}

pub fn busy() -> bool {
    LINE.lock().is_ok_and(|line| !line.is_empty())
}

fn writable(folder: &Path) -> bool {
    let probe = folder.join(part_name());
    let made = fs::File::create_new(&probe);
    let _ = fs::remove_file(&probe);
    !made.is_err_and(|error| error.kind() == ErrorKind::PermissionDenied)
}

fn root(path: &Path) -> PathBuf {
    path.components().take_while(|part| matches!(part, Component::Prefix(_) | Component::RootDir)).collect()
}

fn reason(error: &io::Error) -> Reason {
    match error.raw_os_error() {
        Some(code) if cfg!(windows) && IN_USE.contains(&code) => Reason::Used,
        _ if error.kind() == ErrorKind::PermissionDenied => Reason::Denied,
        _ if error.kind() == ErrorKind::NotFound => Reason::Gone,
        _ => Reason::Other(error.to_string()),
    }
}

fn is_full(error: &io::Error) -> bool {
    error.kind() == ErrorKind::StorageFull
        || cfg!(windows) && error.raw_os_error().is_some_and(|code| DISK_FULL.contains(&code))
}

static LINE: Mutex<Vec<(u64, Vec<PathBuf>)>> = Mutex::new(Vec::new());

struct Turn(u64);

impl Turn {
    fn join(id: u64, drives: Vec<PathBuf>) -> Self {
        if let Ok(mut line) = LINE.lock() {
            line.push((id, drives));
        }
        Self(id)
    }

    fn ready(&self) -> bool {
        let Ok(line) = LINE.lock() else { return true };
        let Some(place) = line.iter().position(|(id, _)| *id == self.0) else { return true };
        line[..place].iter().all(|(_, before)| !before.iter().any(|drive| line[place].1.contains(drive)))
    }

    fn wait(&self, control: &JobControl, teller: &impl Teller) {
        if self.ready() {
            return;
        }
        teller.held(Held::Waiting);
        while !self.ready() && !control.is_hurried() && !control.is_cancelled() {
            std::thread::sleep(Duration::from_millis(150));
        }
        teller.held(Held::Free);
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        if let Ok(mut line) = LINE.lock() {
            line.retain(|(id, _)| *id != self.0);
        }
    }
}

struct Work<'a, T: Teller> {
    control: &'a JobControl,
    teller: &'a T,
    step: Step,
    told: Instant,
    remembered: Option<ConflictChoice>,
    made: Vec<(PathBuf, PathBuf)>,
    links: bool,
    report: Report,
}

impl<T: Teller> Work<'_, T> {
    fn tell(&mut self, force: bool) {
        if force || self.told.elapsed() >= BEAT {
            self.told = Instant::now();
            self.teller.step(self.step.clone());
        }
    }

    fn stopped(&mut self) -> bool {
        if self.control.wait_if_paused() {
            self.report.cancelled = true;
        }
        self.report.cancelled
    }

    fn fail(&mut self, from: &Path, to: &Path, reason: Reason) {
        self.report.failures.push(Failure {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
            reason,
        });
    }

    fn count(&mut self, path: &Path, name: OsString) -> Node {
        let kind = match fs::symlink_metadata(path) {
            Err(error) => Kind::Unread(reason(&error)),
            Ok(data) if data.is_symlink() => {
                self.links = true;
                Kind::Link
            }
            Ok(data) if data.is_dir() => match fs::read_dir(path) {
                Err(error) => Kind::Unread(reason(&error)),
                Ok(items) => {
                    let mut nodes = Vec::new();
                    for item in items.flatten() {
                        if self.stopped() {
                            break;
                        }
                        nodes.push(self.count(&item.path(), item.file_name()));
                    }
                    Kind::Folder(nodes)
                }
            },
            Ok(data) => {
                self.step.total += data.len();
                Kind::File(data.len())
            }
        };
        self.step.items_total += 1;
        self.tell(false);
        Node { name, kind }
    }

    fn decide(&mut self, name: &str, folder: bool) -> ConflictChoice {
        if let Some(choice) = self.remembered {
            return choice;
        }
        let (choice, all) = self.teller.clash(name, folder);
        if choice == ConflictChoice::Cancel {
            self.report.cancelled = true;
        } else if all {
            self.remembered = Some(choice);
        }
        choice
    }

    fn pass(&mut self, node: &Node) {
        self.step.items_done += 1;
        match &node.kind {
            Kind::File(size) => self.step.done += size,
            Kind::Folder(nodes) => nodes.iter().for_each(|node| self.pass(node)),
            _ => {}
        }
    }

    fn place(&mut self, node: &Node, from: &Path, folder: &Path, top: bool) -> Option<PathBuf> {
        if self.stopped() {
            return None;
        }
        let name = node.name.to_string_lossy().into_owned();
        let target = folder.join(&node.name);
        match &node.kind {
            Kind::Link => {
                self.fail(from, &target, Reason::Link);
                self.pass(node);
                None
            }
            Kind::Unread(reason) => {
                self.fail(from, &target, reason.clone());
                self.pass(node);
                None
            }
            Kind::Folder(nodes) => {
                let there = fs::symlink_metadata(&target).ok();
                let joins = there.as_ref().is_some_and(fs::Metadata::is_dir);
                let mut target = target;
                if there.is_some() && (top || !joins) {
                    match self.decide(&name, true) {
                        ConflictChoice::Cancel => return None,
                        ConflictChoice::Skip => {
                            self.pass(node);
                            return None;
                        }
                        ConflictChoice::KeepBoth => target = free(folder, &name, true),
                        ConflictChoice::Replace if joins => {}
                        ConflictChoice::Replace => {
                            if let Err(error) = to_bin(&target) {
                                self.fail(from, &target, reason(&error));
                                self.pass(node);
                                return None;
                            }
                        }
                    }
                }
                if let Err(error) = self.insist(from, &target, |_| match fs::create_dir(&target) {
                    Err(error) if error.kind() == ErrorKind::AlreadyExists && target.is_dir() => Ok(()),
                    other => other,
                }) {
                    if let Some(error) = error {
                        self.fail(from, &target, reason(&error));
                        self.pass(node);
                    }
                    return None;
                }
                self.step.items_done += 1;
                self.tell(false);
                for child in nodes {
                    self.place(child, &from.join(&child.name), &target, false);
                    if self.report.cancelled {
                        break;
                    }
                }
                system::dress_folder(from, &target);
                Some(target)
            }
            Kind::File(size) => {
                let mut target = target;
                let mut replaces = false;
                if fs::symlink_metadata(&target).is_ok() {
                    match self.decide(&name, false) {
                        ConflictChoice::Cancel => return None,
                        ConflictChoice::Skip => {
                            self.pass(node);
                            return None;
                        }
                        ConflictChoice::KeepBoth => target = free(folder, &name, false),
                        ConflictChoice::Replace => replaces = true,
                    }
                }
                self.file(from, &target, *size, replaces).then_some(target)
            }
        }
    }

    fn insist(
        &mut self,
        from: &Path,
        to: &Path,
        mut action: impl FnMut(&mut Self) -> io::Result<()>,
    ) -> Result<(), Option<io::Error>> {
        let mut again = true;
        loop {
            if self.stopped() {
                return Err(None);
            }
            let Err(error) = action(self) else { return Ok(()) };
            if self.control.is_cancelled() {
                self.report.cancelled = true;
                return Err(None);
            }
            let lost = [from, to].into_iter().map(root).find(|root| fs::metadata(root).is_err());
            if let Some(lost) = lost {
                self.teller.held(Held::Lost(lost.to_string_lossy().into_owned()));
                while fs::metadata(&lost).is_err() && !self.control.is_cancelled() {
                    std::thread::sleep(LOOK_AGAIN);
                }
                self.teller.held(Held::Free);
            } else if is_full(&error) {
                self.control.set_paused(true);
                self.teller.held(Held::Full);
                if self.control.wait_if_paused() {
                    self.report.cancelled = true;
                    return Err(None);
                }
                self.teller.held(Held::Free);
            } else if again && reason(&error) == Reason::Used {
                again = false;
                std::thread::sleep(Duration::from_millis(300));
            } else {
                return Err(Some(error));
            }
        }
    }

    fn file(&mut self, from: &Path, target: &Path, size: u64, replaces: bool) -> bool {
        self.step.current = from.to_string_lossy().into_owned();
        self.tell(false);
        let before = self.step.done;
        let folder = target.parent().unwrap_or(target).to_path_buf();
        let copied = self.insist(from, target, |work| {
            let part = folder.join(part_name());
            let control = work.control;
            let result = system::copy_file(from, &part, &mut |done| {
                work.step.done = before + done;
                work.tell(false);
                !control.wait_if_paused()
            });
            let settled = result.and_then(|()| {
                if replaces && fs::symlink_metadata(target).is_ok() {
                    to_bin(target)?;
                }
                system::rename_new(&part.to_string_lossy(), &target.to_string_lossy())
            });
            if settled.is_err() {
                work.step.done = before;
                let _ = system::remove_part(&part);
            }
            settled
        });
        let fine = match copied {
            Ok(()) => {
                self.made.push((from.to_path_buf(), target.to_path_buf()));
                self.report.bytes += size;
                self.report.items += 1;
                true
            }
            Err(Some(error)) => {
                self.fail(from, target, reason(&error));
                false
            }
            Err(None) => return false,
        };
        self.step.done = before + size;
        self.step.items_done += 1;
        self.tell(false);
        fine
    }

    fn check(&mut self) {
        let made = std::mem::take(&mut self.made);
        self.step = Step {
            total: self.report.bytes,
            items_total: made.len(),
            checking: true,
            ..Default::default()
        };
        self.tell(true);
        for (from, to) in &made {
            if self.stopped() {
                return;
            }
            self.step.current = to.to_string_lossy().into_owned();
            let before = self.step.done;
            let size = fs::metadata(from).map_or(0, |data| data.len());
            let same = alike(from, to, &mut |done| {
                self.step.done = before + done;
                self.tell(false);
                !self.control.wait_if_paused()
            });
            match same {
                Ok(true) => {}
                _ if self.control.is_cancelled() => {
                    self.report.cancelled = true;
                    return;
                }
                Ok(false) => self.fail(from, to, Reason::Different),
                Err(error) => self.fail(from, to, reason(&error)),
            }
            self.step.done = before + size;
            self.step.items_done += 1;
        }
        self.report.checked = true;
        self.tell(true);
    }
}

fn free(folder: &Path, name: &str, is_folder: bool) -> PathBuf {
    let (stem, end) = name.split_at(crate::work::stem_length(name, is_folder));
    (2..)
        .map(|number| folder.join(format!("{stem} ({number}){end}")))
        .find(|path| fs::symlink_metadata(path).is_err())
        .unwrap_or_default()
}

fn to_bin(path: &Path) -> io::Result<()> {
    let job = Job::Delete {
        paths: vec![path.to_string_lossy().into_owned()],
        forever: false,
    };
    let outcome = system::perform(&job, 0);
    match outcome.error {
        Some(error) => Err(io::Error::other(error)),
        None if fs::symlink_metadata(path).is_ok() => Err(ErrorKind::AlreadyExists.into()),
        None => Ok(()),
    }
}

fn fill(source: &mut impl Read, room: &mut [u8]) -> io::Result<usize> {
    let mut length = 0;
    while length < room.len() {
        match source.read(&mut room[length..])? {
            0 => break,
            more => length += more,
        }
    }
    Ok(length)
}

fn alike(from: &Path, to: &Path, going: &mut dyn FnMut(u64) -> bool) -> io::Result<bool> {
    let (mut one, mut two) = (fs::File::open(from)?, system::open_fresh(to)?);
    let (mut first, mut second) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    let mut done = 0;
    loop {
        let length = fill(&mut one, &mut first)?;
        if fill(&mut two, &mut second)? != length || first[..length] != second[..length] {
            return Ok(false);
        }
        if length == 0 {
            return Ok(true);
        }
        done += length as u64;
        if !going(done) {
            return Err(ErrorKind::Interrupted.into());
        }
    }
}

fn start<'a, T: Teller>(control: &'a JobControl, teller: &'a T) -> Work<'a, T> {
    Work {
        control,
        teller,
        step: Step {
            counting: true,
            ..Default::default()
        },
        told: Instant::now(),
        remembered: None,
        made: Vec::new(),
        links: false,
        report: Report::default(),
    }
}

fn drives<'a>(paths: impl Iterator<Item = &'a Path>) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = paths.map(root).collect();
    found.sort();
    found.dedup();
    found
}

pub fn copy(id: u64, paths: &[String], to: &str, control: &JobControl, check: &AtomicBool, teller: &impl Teller) -> Report {
    let folder = Path::new(to);
    let turn = Turn::join(id, drives(paths.iter().map(Path::new).chain([folder])));
    turn.wait(control, teller);
    let mut work = start(control, teller);
    let nodes: Vec<(PathBuf, Node)> = paths
        .iter()
        .filter_map(|path| {
            let path = PathBuf::from(path);
            let name = path.file_name()?.to_os_string();
            let node = work.count(&path, name);
            Some((path, node))
        })
        .collect();
    work.step.counting = false;
    if work.links || work.stopped() {
        work.report.handed = !work.report.cancelled;
        return work.report;
    }
    if let Some(room) = system::free_space(to).filter(|room| *room < work.step.total) {
        work.report.missing = Some(work.step.total - room);
        return work.report;
    }
    work.tell(true);
    for (path, node) in &nodes {
        let placed = work.place(node, path, folder, true);
        if let Some(placed) = placed {
            work.report.changes.push(Change {
                from: path.to_string_lossy().into_owned(),
                to: placed.to_string_lossy().into_owned(),
                trace: Vec::new(),
            });
        }
        if work.report.cancelled {
            break;
        }
    }
    drop(nodes);
    if !work.report.cancelled && check.load(Ordering::Relaxed) {
        work.check();
    }
    work.report
}

pub fn again(id: u64, failures: &[Failure], control: &JobControl, check: &AtomicBool, teller: &impl Teller) -> Report {
    let turn = Turn::join(id, drives(failures.iter().flat_map(|failure| [failure.from.as_path(), failure.to.as_path()])));
    turn.wait(control, teller);
    let mut work = start(control, teller);
    let mut nodes = Vec::new();
    for failure in failures {
        if let Some(name) = failure.to.file_name() {
            nodes.push(work.count(&failure.from, name.to_os_string()));
        }
    }
    work.step.counting = false;
    work.tell(true);
    for (failure, node) in failures.iter().zip(&nodes) {
        let Some(folder) = failure.to.parent() else { continue };
        if failure.reason == Reason::Different {
            work.remembered = Some(ConflictChoice::Replace);
        }
        if let Some(placed) = work.place(node, &failure.from, folder, true) {
            work.report.changes.push(Change {
                from: failure.from.to_string_lossy().into_owned(),
                to: placed.to_string_lossy().into_owned(),
                trace: Vec::new(),
            });
        }
        work.remembered = None;
        if work.report.cancelled {
            break;
        }
    }
    if !work.report.cancelled && check.load(Ordering::Relaxed) {
        work.check();
    }
    work.report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct Quiet {
        answer: (ConflictChoice, bool),
        asked: AtomicUsize,
        steps: Mutex<Vec<Step>>,
        stop_at: Option<(u64, std::sync::Arc<JobControl>)>,
    }

    impl Quiet {
        fn new(choice: ConflictChoice, all: bool) -> Self {
            Self {
                answer: (choice, all),
                asked: AtomicUsize::new(0),
                steps: Mutex::default(),
                stop_at: None,
            }
        }
    }

    impl Teller for Quiet {
        fn step(&self, step: Step) {
            if let Some((at, control)) = &self.stop_at {
                if step.done >= *at {
                    control.cancel();
                }
            }
            self.steps.lock().unwrap().push(step);
        }
        fn held(&self, _: Held) {}
        fn clash(&self, _: &str, _: bool) -> (ConflictChoice, bool) {
            self.asked.fetch_add(1, Ordering::Relaxed);
            self.answer
        }
    }

    fn lab(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("lynko-copies-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("from/Trip/day")).unwrap();
        fs::create_dir_all(folder.join("to")).unwrap();
        fs::write(folder.join("from/Trip/a.txt"), b"alpha").unwrap();
        fs::write(folder.join("from/Trip/day/b.bin"), vec![7u8; 3 << 20]).unwrap();
        fs::write(folder.join("from/c.txt"), b"gamma").unwrap();
        folder
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(folder).unwrap().flatten().map(|item| item.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn copies_everything_and_checks_it() {
        let lab = lab("all");
        let quiet = Quiet::new(ConflictChoice::Cancel, false);
        let paths = [text(&lab.join("from/Trip")), text(&lab.join("from/c.txt"))];
        let to = text(&lab.join("to"));
        assert!(suits(&paths, &to) && !suits(&paths, &text(&lab.join("from"))) && !suits(&paths, "relative"));
        let report = copy(1, &paths, &to, &JobControl::new(), &AtomicBool::new(true), &quiet);
        assert!(report.failures.is_empty() && report.checked && !report.cancelled);
        assert_eq!((report.items, report.bytes, report.changes.len()), (3, (3 << 20) + 10, 2));
        assert_eq!(fs::read(lab.join("to/Trip/day/b.bin")).unwrap(), vec![7u8; 3 << 20]);
        assert_eq!(names(&lab.join("to/Trip")), ["a.txt", "day"]);
        let steps = quiet.steps.lock().unwrap();
        let last = steps.last().unwrap();
        assert!(last.checking && last.done == last.total && last.items_done == 3);
        fs::remove_dir_all(lab).unwrap();
    }

    #[test]
    fn never_replaces_without_an_answer() {
        let lab = lab("clash");
        fs::write(lab.join("to/c.txt"), b"mine").unwrap();
        let paths = [text(&lab.join("from/c.txt"))];
        let to = text(&lab.join("to"));
        let run = |choice| copy(2, &paths, &to, &JobControl::new(), &AtomicBool::new(false), &Quiet::new(choice, false));
        assert!(run(ConflictChoice::Cancel).cancelled);
        assert!(run(ConflictChoice::Skip).changes.is_empty());
        assert_eq!(names(&lab.join("to")), ["c.txt"]);
        let kept = run(ConflictChoice::KeepBoth);
        assert!(kept.changes[0].to.ends_with("c (2).txt"));
        assert_eq!(fs::read(lab.join("to/c.txt")).unwrap(), b"mine");
        fs::remove_dir_all(lab).unwrap();
    }

    #[test]
    fn joins_folders_and_asks_once() {
        let lab = lab("join");
        fs::create_dir_all(lab.join("to/Trip/day")).unwrap();
        fs::write(lab.join("to/Trip/own.txt"), b"own").unwrap();
        let quiet = Quiet::new(ConflictChoice::Replace, false);
        let paths = [text(&lab.join("from/Trip"))];
        let report = copy(3, &paths, &text(&lab.join("to")), &JobControl::new(), &AtomicBool::new(false), &quiet);
        assert_eq!(quiet.asked.load(Ordering::Relaxed), 1);
        assert_eq!(names(&lab.join("to/Trip")), ["a.txt", "day", "own.txt"]);
        assert_eq!(names(&lab.join("to/Trip/day")), ["b.bin"]);
        assert_eq!(report.items, 2);
        fs::remove_dir_all(lab).unwrap();
    }

    #[test]
    fn cancelling_leaves_no_halves() {
        let lab = lab("stop");
        let control = JobControl::new();
        let mut quiet = Quiet::new(ConflictChoice::Cancel, false);
        quiet.stop_at = Some((11, control.clone()));
        let paths = [text(&lab.join("from/c.txt")), text(&lab.join("from/Trip"))];
        fs::write(lab.join("from/Trip/day/b.bin"), vec![7u8; 400 << 20]).unwrap();
        let report = copy(4, &paths, &text(&lab.join("to")), &control, &AtomicBool::new(false), &quiet);
        assert!(report.cancelled || cfg!(windows) && report.items == 3);
        let mut waiting = vec![lab.join("to")];
        while let Some(folder) = waiting.pop() {
            for item in fs::read_dir(folder).unwrap().flatten() {
                let (path, size) = (item.path(), item.metadata().unwrap().len());
                assert!(!is_part(&item.file_name().to_string_lossy()), "{path:?}");
                assert!(!path.ends_with("b.bin") || size == 400 << 20, "{size}");
                if path.is_dir() {
                    waiting.push(path);
                }
            }
        }
        fs::remove_dir_all(lab).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn one_bad_file_does_not_stop_the_rest() {
        let lab = lab("bad");
        let paths = [text(&lab.join("from/Trip")), text(&lab.join("from/gone.txt"))];
        let to = text(&lab.join("to"));
        let none = AtomicBool::new(false);
        let quiet = Quiet::new(ConflictChoice::Cancel, false);
        let report = copy(5, &paths, &to, &JobControl::new(), &none, &quiet);
        assert_eq!(report.items, 2);
        let reasons: Vec<&Reason> = report.failures.iter().map(|failure| &failure.reason).collect();
        assert_eq!(reasons, [&Reason::Gone]);
        fs::write(lab.join("from/gone.txt"), b"back").unwrap();
        let retried = again(6, &report.failures, &JobControl::new(), &none, &quiet);
        assert_eq!((retried.items, retried.failures.len(), retried.changes.len()), (1, 0, 1));
        assert_eq!(fs::read(lab.join("to/gone.txt")).unwrap(), b"back");
        std::os::unix::fs::symlink("/nowhere", lab.join("from/Trip/link")).unwrap();
        fs::remove_dir_all(lab.join("to/Trip")).unwrap();
        let linked = copy(7, &paths, &to, &JobControl::new(), &none, &quiet);
        assert!(linked.handed && linked.changes.is_empty() && !lab.join("to/Trip").exists());
        fs::remove_dir_all(lab).unwrap();
    }

    #[test]
    fn waits_for_the_same_drive() {
        let drive = |name: &str| vec![PathBuf::from(name)];
        let first = Turn::join(901, drive("test-x"));
        let second = Turn::join(902, drive("test-x"));
        let other = Turn::join(903, drive("test-y"));
        assert!(first.ready() && !second.ready() && other.ready());
        drop(first);
        assert!(second.ready());
    }

    #[test]
    fn knows_its_unfinished_files() {
        assert!(unfinished(&part_name()) && !unfinished("lynko-1-2.part") && is_part("lynko-1-2.part"));
        for name in ["lynko-.part", "lynko-1.part", "lynko-a-1.part", "movie.part", "lynko-1-2.part.zip"] {
            assert!(!is_part(name), "{name}");
        }
    }

    #[test]
    fn sees_a_single_different_byte() {
        let lab = lab("alike");
        let (one, two) = (lab.join("one"), lab.join("two"));
        let mut bytes = vec![1u8; (2 << 20) + 5];
        fs::write(&one, &bytes).unwrap();
        fs::write(&two, &bytes).unwrap();
        assert!(alike(&one, &two, &mut |_| true).unwrap());
        bytes[(2 << 20) + 3] = 2;
        fs::write(&two, &bytes).unwrap();
        assert!(!alike(&one, &two, &mut |_| true).unwrap());
        fs::write(&two, &bytes[..9]).unwrap();
        assert!(!alike(&one, &two, &mut |_| true).unwrap());
        fs::remove_dir_all(lab).unwrap();
    }
}

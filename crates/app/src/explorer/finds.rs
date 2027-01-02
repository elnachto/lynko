use super::views::{entry, TWINS};
use super::{current, virtual_place, Explorer, FOUND, SEARCH, SPACE};
use crate::engine::{self, Ask, Row};
use crate::folder::{self, Entry, State};
use crate::inside::{self, Hit, Page, Quote};
use crate::layout::Group;
use crate::system;
use crate::twins;
use crate::work::Job;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const INSIDE: &str = ":inside:";
pub const MOST_QUOTES: usize = 1000;
const TYPING: Duration = Duration::from_millis(300);
const BEAT: Duration = Duration::from_millis(250);
const FRESH: Duration = Duration::from_secs(90);

static WATCHED: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Default, PartialEq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub finished: bool,
}

struct Pages {
    folder: String,
    when: Instant,
    list: Arc<Vec<Page>>,
}

#[derive(Default)]
pub struct Finds {
    sets: RefCell<Vec<Vec<Row>>>,
    places: RefCell<HashMap<String, usize>>,
    progress: Cell<Progress>,
    quotes: RefCell<HashMap<String, Quote>>,
    hits: RefCell<Vec<Entry>>,
    pages: RefCell<Option<Pages>>,
}

#[derive(Clone, Copy)]
pub struct Arrival {
    pub turn: u64,
    pub x: f32,
    pub y: f32,
    pub fresh: bool,
}

#[track_caller]
fn back(action: impl FnOnce(&std::rc::Rc<Explorer>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        current(action);
    });
}

pub fn inside_of(location: &str) -> Option<(&str, &str)> {
    location.strip_prefix(INSIDE)?.split_once('|')
}

pub fn searched(location: &str) -> Option<&str> {
    location.strip_prefix(SEARCH).or_else(|| inside_of(location).map(|(_, text)| text))
}

fn watching(turn: u64) -> bool {
    WATCHED.load(Ordering::Relaxed) == turn
}

fn grouped(entries: &[Entry], places: &HashMap<String, usize>, words: &str) -> Vec<Vec<usize>> {
    let words: Vec<String> = words.split_whitespace().map(str::to_lowercase).collect();
    let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let Some(place) = places.get(&entry.path) else { continue };
        match groups.last_mut() {
            Some((last, rows)) if last == place => rows.push(i),
            _ => groups.push((*place, vec![i])),
        }
    }
    let matches = |i: &usize| {
        let path = entries[*i].path.to_lowercase();
        words.iter().all(|word| path.contains(word.as_str()))
    };
    groups.into_iter().map(|(_, rows)| rows).filter(|rows| rows.len() > 1 && rows.iter().any(matches)).collect()
}

impl Explorer {
    pub(super) fn watch_turn(&self, turn: u64, location: &str) {
        WATCHED.store(turn, Ordering::Relaxed);
        if !self.at_twins() {
            self.finds.sets.borrow_mut().clear();
            self.finds.places.borrow_mut().clear();
        }
        if inside_of(location).is_none() {
            self.finds.quotes.borrow_mut().clear();
            self.finds.hits.borrow_mut().clear();
            self.finds.pages.borrow_mut().take();
        }
        self.finds.progress.set(Progress::default());
    }

    pub(super) fn at_twins(&self) -> bool {
        self.location().strip_prefix(FOUND) == Some(TWINS)
    }

    pub(super) fn at_free_search(&self) -> bool {
        inside_of(&self.location()).is_some_and(|(folder, _)| !folder.is_empty())
    }

    pub(super) fn query_twins(&self, at: Arrival) -> bool {
        self.ask(Ask::Twins, move |answer| {
            std::thread::spawn(move || {
                let mut ready = Vec::new();
                let mut sent = Instant::now();
                let mut all = true;
                let mut send = |sets: Vec<Vec<Row>>, done: usize, total: usize| {
                    ready.extend(sets);
                    let finished = done == total;
                    if finished || (at.fresh && sent.elapsed() > BEAT) {
                        sent = Instant::now();
                        let sets = std::mem::take(&mut ready);
                        let first = std::mem::take(&mut all);
                        let progress = Progress { done, total, finished };
                        back(move |explorer| explorer.twins_found(at, sets, first, progress));
                    }
                };
                let empty = answer.rows.is_empty();
                twins::find(answer.rows, || watching(at.turn), &mut send);
                if empty {
                    send(Vec::new(), 0, 0);
                }
            });
        })
    }

    fn twins_found(&self, at: Arrival, sets: Vec<Vec<Row>>, first: bool, progress: Progress) {
        if at.turn != self.turn.get() {
            return;
        }
        let none = sets.is_empty();
        {
            let (mut known, mut places) = (self.finds.sets.borrow_mut(), self.finds.places.borrow_mut());
            if first {
                known.clear();
                places.clear();
            }
            for set in sets {
                for row in &set {
                    places.insert(row.path.clone(), known.len());
                }
                known.push(set);
            }
        }
        self.finds.progress.set(progress);
        if first || !none {
            let entries = self.finds.sets.borrow().iter().flatten().map(|row| entry(row.clone(), State::Here)).collect();
            self.loaded(at.turn, Ok(entries), at.x, at.y, at.fresh && first);
        }
        self.show_twins();
        if progress.finished {
            let spare = twins::spare(&self.finds.sets.borrow());
            self.saved(&[(TWINS, spare)]);
        }
    }

    pub(super) fn show_twins(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let here = self.at_twins();
        window.set_twins(here);
        if !here || !self.permitted_already() {
            return;
        }
        let progress = self.finds.progress.get();
        let sets = self.finds.sets.borrow();
        let spare = folder::size(twins::spare(&sets), self.spanish);
        let marked: u64 = self.items.marked_entries().iter().map(|entry| entry.size).sum();
        window.set_twins_ready(progress.finished && !sets.is_empty());
        window.set_twins_marked(if marked > 0 { folder::size(marked, self.spanish).into() } else { Default::default() });
        window.set_twins_note(
            match (progress.finished, sets.is_empty()) {
                (false, true) => self.say("Comparing files...", "Comparando archivos..."),
                (true, true) => String::new(),
                _ => self.say(&format!("You can free up to {spare}"), &format!("Puedes liberar hasta {spare}")),
            }
            .into(),
        );
        if sets.is_empty() {
            window.set_message(if progress.finished {
                self.say("There are no repeated files", "No hay archivos repetidos").into()
            } else {
                self.say("Comparing files...", "Comparando archivos...").into()
            });
        }
        drop(sets);
        self.show_status();
    }

    pub(super) fn arrange_twins(&self, words: &str) -> (Vec<usize>, Vec<Group>) {
        let entries = self.items.entries.borrow();
        let mut order = Vec::new();
        let mut groups = Vec::new();
        for rows in grouped(&entries, &self.finds.places.borrow(), words) {
            let size = folder::size(entries[rows[0]].size, self.spanish);
            let count = rows.len();
            groups.push(Group {
                title: self.say(&format!("{count} copies, {size} each"), &format!("{count} copias, {size} cada una")),
                start: order.len(),
                count,
            });
            order.extend(rows);
        }
        (order, groups)
    }

    pub(super) fn mark_twins(&self) {
        if !self.at_twins() {
            return;
        }
        let rows: BTreeSet<usize> =
            self.groups.borrow().iter().flat_map(|group| group.start + 1..group.start + group.count).collect();
        self.mark(rows, None);
    }

    pub(super) fn delete_twins(&self, paths: Vec<String>, forever: bool) {
        let sets = self.finds.sets.borrow().clone();
        if twins::emptied(&sets, &paths) {
            return self.tell(self.say(
                "Leave at least one copy of each file",
                "Deja al menos una copia de cada archivo",
            ));
        }
        let turn = self.turn.get();
        std::thread::spawn(move || {
            let safe = twins::still_kept(&sets, &paths);
            back(move |explorer| {
                if turn != explorer.turn.get() {
                    return;
                }
                if safe {
                    return explorer.run(Job::Delete { paths, forever }, false);
                }
                explorer.tell(explorer.say(
                    "A file changed since it was compared. Review the list again",
                    "Un archivo cambió desde que se comparó. Revisa la lista otra vez",
                ));
                explorer.load(0.0, 0.0, false);
            });
        });
    }

    pub(super) fn twins_status(&self, count: usize) -> String {
        let progress = self.finds.progress.get();
        if !progress.finished {
            return if progress.total == 0 {
                String::new()
            } else {
                self.say(
                    &format!("Comparing {} of {}", progress.done, progress.total),
                    &format!("Comparando {} de {}", progress.done, progress.total),
                )
            };
        }
        self.say(&format!("{count} repeated files"), &format!("{count} archivos repetidos"))
    }

    pub(super) fn search_in(&self, whole: bool, contents: bool) {
        let Some(window) = self.window.upgrade() else { return };
        let text = window.get_filter().trim().to_string();
        let location = self.location();
        let folder = if virtual_place(&location) { self.search_origin() } else { Some(location) };
        let folder = folder.filter(|_| !whole);
        match (contents, folder) {
            (true, folder) => self.seek(format!("{INSIDE}{}|{text}", folder.unwrap_or_default())),
            (false, None) if !text.is_empty() => self.seek(format!("{SEARCH}{text}")),
            (false, Some(_)) if self.mode() == 4 => self.leave_search(text),
            _ => {}
        }
    }

    pub(super) fn quote(&self, path: &str) -> Option<Quote> {
        self.finds.quotes.borrow().get(path).cloned()
    }

    pub(super) fn query_inside(&self, folder: &str, text: &str, at: Arrival) -> bool {
        if !inside::enough(text) {
            self.finds.progress.set(Progress {
                finished: true,
                ..Default::default()
            });
            self.inside_found(at, Vec::new(), true, self.finds.progress.get());
            return true;
        }
        let known = self.finds.pages.borrow().as_ref().and_then(|pages| {
            (pages.folder == folder && pages.when.elapsed() < FRESH).then(|| Arc::clone(&pages.list))
        });
        let (folder, text) = (folder.to_string(), text.to_string());
        if let Some(pages) = known {
            std::thread::spawn(move || {
                std::thread::sleep(TYPING);
                look_inside(&folder, &text, &pages, at);
            });
            return true;
        }
        if folder.is_empty() {
            return self.ask(Ask::Documents, move |answer| {
                std::thread::spawn(move || {
                    let pages = answer.rows.into_iter().map(|row| Page {
                        path: row.path,
                        size: row.size,
                        date: row.date,
                        keep: true,
                    });
                    share_pages(&folder, &text, pages.collect(), at);
                });
            });
        }
        let low = folder.to_lowercase();
        let keep = self.drives.borrow().iter().any(|drive| !drive.removable && low.starts_with(&drive.path.to_lowercase()));
        std::thread::spawn(move || {
            std::thread::sleep(TYPING);
            let pages = inside::pages_in(&folder, keep, || watching(at.turn));
            share_pages(&folder, &text, pages, at);
        });
        true
    }

    fn inside_found(&self, at: Arrival, hits: Vec<Hit>, first: bool, progress: Progress) {
        if at.turn != self.turn.get() {
            return;
        }
        let none = hits.is_empty();
        {
            let (mut known, mut quotes) = (self.finds.hits.borrow_mut(), self.finds.quotes.borrow_mut());
            if first {
                known.clear();
                quotes.clear();
            }
            for hit in hits {
                let row = Row {
                    path: hit.page.path.clone(),
                    folder: false,
                    size: hit.page.size,
                    date: hit.page.date,
                };
                known.push(entry(row, State::Here));
                quotes.insert(hit.page.path, hit.quote);
            }
        }
        self.finds.progress.set(progress);
        self.total.set(self.finds.hits.borrow().len());
        self.lost.set(0);
        if first || !none {
            let entries = self.finds.hits.borrow().clone();
            self.loaded(at.turn, Ok(entries), at.x, at.y, at.fresh && first);
        }
        self.show_status();
        let Some(window) = self.window.upgrade() else { return };
        if self.finds.hits.borrow().is_empty() {
            let text = window.get_filter();
            window.set_message(
                if !inside::enough(&text) {
                    self.say("Type at least 3 letters", "Escribe al menos 3 letras")
                } else if progress.finished {
                    self.say("No document says that", "Ningún documento dice eso")
                } else {
                    self.say("Reading documents...", "Leyendo documentos...")
                }
                .into(),
            );
        }
    }

    pub(super) fn inside_status(&self) -> String {
        let progress = self.finds.progress.get();
        let count = self.finds.hits.borrow().len();
        let found = if count == 1 {
            self.say("1 result", "1 resultado")
        } else {
            self.say(&format!("{count} results"), &format!("{count} resultados"))
        };
        let Progress { done, total, finished } = progress;
        match (total, finished, count >= MOST_QUOTES) {
            (0, ..) => String::new(),
            (_, _, true) => self.say(&format!("First {count} results"), &format!("Los primeros {count} resultados")),
            (_, false, _) => format!(
                "{found}. {}",
                self.say(&format!("Read {done} of {total}"), &format!("Leídos {done} de {total}"))
            ),
            _ => self.say(&format!("{found} in {total} documents"), &format!("{found} en {total} documentos")),
        }
    }

    pub(super) fn show_installed(&self) {
        std::thread::spawn(|| {
            system::start_keys(false);
            let (installed, folders, ready) = (system::installed().is_some(), system::has_folders(), system::reader_ready());
            back(move |explorer| {
                if let Some(window) = explorer.window.upgrade() {
                    window.set_installed(installed);
                    window.set_takes_folders(folders);
                }
                explorer.reader.set(ready);
                let waiting = explorer.location() == SPACE || explorer.mode() != 0;
                if ready && waiting {
                    explorer.join_reader();
                }
            });
        });
    }

    pub(super) fn set_folders(&self, on: bool) {
        if let Some(window) = self.window.upgrade() {
            window.set_takes_folders(on);
        }
        std::thread::spawn(move || {
            if on {
                system::take_folders();
            } else {
                system::release_folders();
            }
            let now = system::has_folders();
            let later = now && !system::key_settles();
            back(move |explorer| {
                if let Some(window) = explorer.window.upgrade() {
                    window.set_takes_folders(now);
                }
                if later {
                    explorer.tell(explorer.say(
                        "Win+E will open Lynko after you restart the PC",
                        "Win+E abrirá Lynko cuando reinicies la PC",
                    ));
                }
                if now != on {
                    explorer.tell(explorer.say("Windows did not allow the change", "Windows no permitió el cambio"));
                }
            });
        });
    }
}

fn share_pages(folder: &str, text: &str, pages: Vec<Page>, at: Arrival) {
    let pages = Arc::new(pages);
    let shared = Pages {
        folder: folder.to_string(),
        when: Instant::now(),
        list: Arc::clone(&pages),
    };
    back(move |explorer| {
        if at.turn == explorer.turn.get() {
            *explorer.finds.pages.borrow_mut() = Some(shared);
        }
    });
    look_inside(folder, text, &pages, at);
}

fn look_inside(folder: &str, text: &str, pages: &[Page], at: Arrival) {
    if !watching(at.turn) {
        return;
    }
    let total = pages.len();
    let found = AtomicUsize::new(0);
    let mut first = true;
    let mut tell = |hits: Vec<Hit>, done: usize, finished: bool| {
        let first = std::mem::take(&mut first);
        let progress = Progress { done, total, finished };
        back(move |explorer| explorer.inside_found(at, hits, first, progress));
    };
    tell(Vec::new(), 0, total == 0);
    if total == 0 {
        return;
    }
    let shelf = engine::data_folder().map(|folder| folder.join("text"));
    inside::look(
        text,
        pages,
        shelf,
        folder.is_empty(),
        || watching(at.turn) && found.load(Ordering::Relaxed) < MOST_QUOTES,
        |hits, done| {
            found.fetch_add(hits.len(), Ordering::Relaxed);
            tell(hits, done, false);
        },
    );
    if watching(at.turn) {
        tell(Vec::new(), total, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_where_and_what_is_searched() {
        assert_eq!(inside_of(":inside:C:\\a b|la|el"), Some(("C:\\a b", "la|el")));
        assert_eq!(inside_of(":inside:|uyuni"), Some(("", "uyuni")));
        assert_eq!(searched(":search:a|b"), Some("a|b"));
        assert_eq!(searched(":inside:C:\\|x"), Some("x"));
        assert!(searched("C:\\").is_none());
    }

    #[test]
    fn groups_copies_and_hides_what_is_left_alone() {
        let here = |path: &str| {
            entry(
                Row {
                    path: path.into(),
                    size: 1,
                    ..Default::default()
                },
                State::Here,
            )
        };
        let entries = [here("C:\\a\\trip.mp4"), here("C:\\b\\trip.mp4"), here("C:\\c\\song.mp3")];
        let places = [("C:\\a\\trip.mp4", 0), ("C:\\b\\trip.mp4", 0), ("C:\\c\\song.mp3", 1)];
        let places = places.into_iter().map(|(path, set)| (path.to_string(), set)).collect();
        assert_eq!(grouped(&entries, &places, ""), [vec![0, 1]]);
        assert_eq!(grouped(&entries, &places, "B trip"), [vec![0, 1]]);
        assert!(grouped(&entries, &places, "song").is_empty());
    }
}

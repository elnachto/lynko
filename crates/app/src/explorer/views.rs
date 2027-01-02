use super::finds::{inside_of, searched, Arrival, INSIDE};
use super::{current, model, paint, virtual_place, Explorer, BY_RELEVANCE, DELETED, FOUND, GAMES, GAME_SAVES, RECENT, SEARCH, SPACE, STEP};
use crate::blocks;
use crate::engine::{self, Answer, Ask, Engine, Row};
use crate::folder::{self, Entry, State};
use crate::system;
use crate::work::{Binned, Change, Job};
use crate::{Block, Saving};
use slint::Color;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const MOST: usize = 3000;
const MOST_HITS: usize = 500;
const SHOWN_BLOCKS: usize = 14;
const LARGE: &str = "large";
const MODULES: &str = "modules";
const INSTALLERS: &str = "installers";
const BIN: &str = "bin";
pub const TWINS: &str = "twins";
const SAVINGS: [&str; 5] = [BIN, INSTALLERS, MODULES, TWINS, LARGE];

#[derive(Default)]
pub enum Permit {
    #[default]
    Missing,
    Waiting,
    Given(Engine),
}

#[derive(Clone, Default)]
pub struct Savings {
    sizes: HashMap<&'static str, u64>,
}

pub fn entry(row: Row, state: State) -> Entry {
    Entry {
        state,
        name: folder::last_name(&row.path),
        path: row.path,
        folder: row.folder,
        hidden: false,
        online: false,
        size: row.size,
        modified: row.date,
    }
}

fn key(path: &str) -> String {
    path.to_lowercase()
}

fn gather(answer: Answer, bin: Vec<Binned>, text: &str) -> (Vec<Entry>, usize) {
    let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    let kept: HashSet<String> = bin.iter().map(|binned| key(&binned.path)).collect();
    let folders: Vec<String> = bin
        .iter()
        .filter(|binned| binned.folder)
        .map(|binned| format!("{}\\", key(&binned.path)))
        .collect();
    let mut known = HashSet::new();
    let mut entries = Vec::new();
    let mut count = answer.count;
    for row in answer.rows {
        let path = key(&row.path);
        if std::fs::symlink_metadata(&row.path).is_ok() {
            count = count.saturating_sub(1);
            continue;
        }
        let recycled = kept.contains(&path) || folders.iter().any(|folder| path.starts_with(folder));
        known.insert(path);
        entries.push(entry(row, if recycled { State::Recycled } else { State::Gone }));
    }
    for binned in bin {
        let path = key(&binned.path);
        if known.contains(&path) || !words.iter().all(|word| path.contains(word.as_str())) {
            continue;
        }
        count += 1;
        let row = Row {
            path: binned.path,
            folder: binned.folder,
            size: binned.size,
            date: binned.date,
        };
        entries.push(entry(row, State::Recycled));
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.modified));
    (entries, count)
}

fn matching(bin: &[Binned], entry: &Entry) -> Option<Change> {
    let path = key(&entry.path);
    bin.iter()
        .filter(|binned| key(&binned.path) == path)
        .min_by_key(|binned| (binned.date - entry.modified).abs())
        .map(|binned| Change {
            from: binned.path.clone(),
            to: String::new(),
            trace: binned.trace.clone(),
        })
}

#[track_caller]
fn back(action: impl FnOnce(&std::rc::Rc<Explorer>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        current(action);
    });
}

impl Explorer {
    pub(super) fn view_name(&self, path: &str) -> Option<String> {
        if path == GAMES {
            return Some(self.say("Games", "Juegos"));
        }
        if let Some(id) = path.strip_prefix(GAME_SAVES) {
            let name = self
                .games
                .borrow()
                .iter()
                .find(|g| g.id == id)
                .map(|g| g.name.clone());
            let label = self.say("Saved games", "Partidas guardadas");
            return Some(match name {
                Some(n) => format!("{n} - {label}"),
                None => label,
            });
        }
        if path == RECENT {
            return Some(self.say("Recent", "Recientes"));
        }
        if path == DELETED {
            return Some(self.say("Deleted", "Borrados"));
        }
        if path == SPACE {
            return Some(self.say("Space", "Espacio"));
        }
        if let Some(text) = searched(path) {
            return Some(self.say(&format!("Search: {text}"), &format!("Buscar: {text}")));
        }
        if let Some(name) = path.strip_prefix(FOUND) {
            return Some(self.saving_name(name));
        }
        let path = path.strip_prefix(SPACE)?.strip_prefix(':')?;
        let drives = self.drives.borrow();
        let drive = drives.iter().find(|drive| drive.path == path);
        Some(drive.map_or_else(|| folder::last_name(path), |drive| drive.label.clone()))
    }

    fn saving_name(&self, name: &str) -> String {
        match name {
            BIN => self.say("Recycle Bin", "Papelera de reciclaje"),
            INSTALLERS => self.say("Installers in Downloads", "Instaladores en Descargas"),
            TWINS => self.say("Repeated files", "Archivos repetidos"),
            MODULES => self.say("Project build folders", "Carpetas node_modules y target"),
            _ => self.say("Largest files", "Archivos más grandes"),
        }
    }

    pub(super) fn view_above(&self, path: &str) -> Option<String> {
        if path == GAMES || path == RECENT || path == DELETED || path == SPACE || searched(path).is_some() {
            return Some(String::new());
        }
        if path.starts_with(GAME_SAVES) {
            return Some(GAMES.to_string());
        }
        if path.starts_with(FOUND) {
            return Some(SPACE.to_string());
        }
        let inside = path.strip_prefix(SPACE)?.strip_prefix(':')?;
        if self.drives.borrow().iter().any(|drive| drive.path == inside) {
            return Some(SPACE.to_string());
        }
        Some(folder::outer(inside).map_or_else(|| SPACE.to_string(), |outer| format!("{SPACE}:{outer}")))
    }

    pub(super) fn mode(&self) -> i32 {
        let location = self.location();
        if location == GAMES {
            5
        } else if location.starts_with(GAME_SAVES) {
            6
        } else if location == DELETED {
            1
        } else if searched(&location).is_some() {
            4
        } else if location.starts_with(FOUND) || location == RECENT {
            2
        } else if location.starts_with(SPACE) && location != SPACE {
            3
        } else {
            0
        }
    }

    pub(super) fn show_mode(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let mode = self.mode();
        window.set_mode(mode);
        let (sort, descending) = self.sorting();
        let (view, games_grouped) = {
            let settings = self.settings.borrow();
            let v = match mode {
                0 => settings.view.clamp(0, 4),
                5 => settings.games_view.clamp(0, 4),
                _ => 4,
            };
            (v, settings.games_group_launcher)
        };
        window.set_view(view);
        window.set_sort(sort);
        window.set_descending(descending);
        window.set_games_grouped(games_grouped);
        window.set_twins(self.at_twins());
        window.set_recent(self.location() == RECENT);
        window.set_contents(inside_of(&self.location()).is_some());
        window.set_whole(mode == 4 && !self.at_free_search());
        window.set_free_search(self.at_free_search());
        self.show_permit();
        if mode != 3 {
            window.set_blocks(model(Vec::new()));
        }
        if mode != 1 {
            self.pulse.stop();
        }
    }

    pub(super) fn sorting(&self) -> (i32, bool) {
        match self.mode() {
            0 => {
                let settings = self.settings.borrow();
                (settings.sort.clamp(0, 3), settings.descending)
            }
            5 => {
                let settings = self.settings.borrow();
                (settings.games_sort.clamp(0, 4), settings.games_descending)
            }
            _ => self.other_sort.get(),
        }
    }

    pub(super) fn sort_by(&self, sort: Option<i32>, descending: Option<bool>) {
        if self.naming.borrow_mut().take().is_some() {
            self.stop_naming();
        }
        let (old_sort, old_descending) = self.sorting();
        let (sort, descending) = (sort.unwrap_or(old_sort), descending.unwrap_or(old_descending));
        if (sort, descending) == (old_sort, old_descending) || self.at_twins() {
            return;
        }
        match self.mode() {
            0 => {
                {
                    let mut settings = self.settings.borrow_mut();
                    settings.sort = sort.clamp(0, 3);
                    settings.descending = descending;
                }
                self.save_soon();
            }
            5 => {
                {
                    let mut settings = self.settings.borrow_mut();
                    settings.games_sort = sort.clamp(0, 4);
                    settings.games_descending = descending;
                }
                self.save_soon();
            }
            _ => self.other_sort.set((sort, descending)),
        }
        self.show_mode();
        self.arrange_with(false, true);
    }

    fn show_permit(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let permit = match *self.permit.borrow() {
            Permit::Missing => 0,
            Permit::Waiting => 1,
            Permit::Given(_) => 2,
        };
        window.set_permit(permit);
    }

    pub(super) fn join_reader(&self) {
        if self.reader.get() && matches!(*self.permit.borrow(), Permit::Missing) {
            self.start_engine(true);
        }
    }

    pub(super) fn permitted_already(&self) -> bool {
        matches!(*self.permit.borrow(), Permit::Given(_))
    }

    pub(super) fn ask_permit(&self) {
        self.start_engine(false);
    }

    fn start_engine(&self, quiet: bool) {
        if !matches!(*self.permit.borrow(), Permit::Missing) {
            return;
        }
        *self.permit.borrow_mut() = Permit::Waiting;
        self.show_permit();
        let engine = Engine::start(
            self.owner(),
            quiet,
            move |first| back(move |explorer| explorer.permitted(first, quiet)),
            || back(|explorer| explorer.engine_lost()),
        );
        *self.starting.borrow_mut() = Some(engine);
    }

    fn permitted(&self, first: Result<Answer, String>, quiet: bool) {
        let engine = self.starting.borrow_mut().take();
        match (first, engine) {
            (Ok(first), Some(engine)) => {
                *self.permit.borrow_mut() = Permit::Given(engine);
                if !first.problems.is_empty() {
                    *self.notice.borrow_mut() = Some(first.problems.join(". "));
                }
            }
            (Err(_), _) if quiet => {
                *self.permit.borrow_mut() = Permit::Missing;
                self.reader.set(false);
                self.show_permit();
                return;
            }
            (Err(error), _) => {
                *self.permit.borrow_mut() = Permit::Missing;
                let start = self.say("Lynko could not read your drives", "Lynko no pudo leer tus discos");
                *self.notice.borrow_mut() = Some(format!("{start}. {error}"));
            }
            _ => *self.permit.borrow_mut() = Permit::Missing,
        }
        self.show_permit();
        self.shown.borrow_mut().clear();
        if self.location() == SPACE || self.mode() != 0 {
            self.load(0.0, 0.0, false);
        }
    }

    fn engine_lost(&self) {
        *self.permit.borrow_mut() = Permit::Missing;
        self.space_opened.set(false);
        self.show_permit();
    }

    pub(super) fn ask(&self, ask: Ask, done: impl FnOnce(Answer) + Send + 'static) -> bool {
        match &*self.permit.borrow() {
            Permit::Given(engine) => {
                engine.ask(ask, done);
                true
            }
            _ => false,
        }
    }

    pub(super) fn query(&self, turn: u64, x: f32, y: f32, fresh: bool) {
        let location = self.location();
        let at = Arrival { turn, x, y, fresh };
        if !self.free_view() {
            self.join_reader();
        }
        if location == DELETED {
            return self.query_deleted(turn, x, y, fresh);
        }
        if location == RECENT {
            return self.query_recent(at);
        }
        let finish = move |answer: Answer| {
            back(move |explorer| explorer.answered(turn, answer, x, y, fresh));
        };
        if location == format!("{FOUND}{INSTALLERS}") {
            let downloads = self.downloads();
            std::thread::spawn(move || finish(engine::installers(&downloads)));
            return;
        }
        if let Some((folder, text)) = inside_of(&location) {
            if !self.query_inside(folder, text, at) {
                self.answered(turn, Answer::default(), x, y, fresh);
            }
            return;
        }
        if self.at_twins() {
            if !self.query_twins(at) {
                self.answered(turn, Answer::default(), x, y, fresh);
            }
            return;
        }
        if let Some(text) = location.strip_prefix(SEARCH) {
            let ask = Ask::Search {
                text: text.to_string(),
                limit: MOST_HITS,
            };
            if !self.ask(ask, finish) {
                self.answered(turn, Answer::default(), x, y, fresh);
            }
            return;
        }
        let ask = match location.strip_prefix(FOUND) {
            Some(MODULES) => Ask::Modules,
            Some(_) => Ask::Large,
            None => Ask::Folder {
                path: location[SPACE.len() + 1..].to_string(),
                if_loaded: false,
            },
        };
        if !self.ask(ask, finish) {
            self.answered(turn, Answer::default(), x, y, fresh);
        }
    }

    fn query_deleted(&self, turn: u64, x: f32, y: f32, fresh: bool) {
        let text = self.window.upgrade().map(|window| window.get_filter().to_string()).unwrap_or_default();
        let words = text.clone();
        let finish = move |answer: Answer| {
            std::thread::spawn(move || {
                let newest = answer.newest;
                let (entries, count) = gather(answer, system::bin(), &words);
                back(move |explorer| {
                    if turn == explorer.turn.get() {
                        explorer.total.set(count);
                        explorer.newest.set(newest);
                        explorer.follow_deletions();
                    }
                    explorer.loaded(turn, Ok(entries), x, y, fresh);
                });
            });
        };
        let ask = Ask::Deleted {
            text: text.clone(),
            limit: MOST,
        };
        if !matches!(*self.permit.borrow(), Permit::Given(_)) {
            finish(engine::remembered(&text, MOST));
        } else {
            self.ask(ask, finish);
        }
    }

    pub(super) fn search_origin(&self) -> Option<String> {
        let tabs = self.tabs.borrow();
        let tab = &tabs[self.tab.get()];
        if searched(tab.location()).is_none() {
            return None;
        }
        let before = tab.past.get(tab.position.checked_sub(1)?)?;
        (!virtual_place(before)).then(|| before.clone())
    }

    pub(super) fn filtered(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let text = window.get_filter().trim().to_string();
        match self.mode() {
            1 => self.load(0.0, 0.0, false),
            4 if text.is_empty() => self.leave_search(String::new()),
            4 => match inside_of(&self.location()) {
                Some((folder, _)) => self.seek(format!("{INSIDE}{folder}|{text}")),
                None => self.search(&text),
            },
            0 if virtual_place(&self.location()) => {
                if !text.is_empty() {
                    self.search(&text);
                }
            }
            _ => self.arrange(false),
        }
    }

    pub(super) fn search_all(&self, all: bool) {
        let Some(window) = self.window.upgrade() else { return };
        let text = window.get_filter().trim().to_string();
        if all && !text.is_empty() {
            self.search(&text);
        } else if !all && self.mode() == 4 {
            self.leave_search(text);
        }
    }

    fn search(&self, text: &str) {
        self.seek(format!("{SEARCH}{text}"));
    }

    pub(super) fn seek(&self, location: String) {
        {
            let mut tabs = self.tabs.borrow_mut();
            let tab = &mut tabs[self.tab.get()];
            if tab.location() == location {
                return;
            }
            if searched(tab.location()).is_some() {
                let position = tab.position;
                tab.past[position] = location;
            } else {
                tab.past.truncate(tab.position + 1);
                tab.past.push(location);
                tab.position += 1;
                self.other_sort.set((BY_RELEVANCE, false));
            }
        }
        self.load(0.0, 0.0, false);
        if let Some(window) = self.window.upgrade() {
            window.invoke_enter(0.0, 0.0);
        }
    }

    pub(super) fn leave_search(&self, text: String) {
        {
            let mut tabs = self.tabs.borrow_mut();
            let tab = &mut tabs[self.tab.get()];
            if tab.position == 0 {
                tab.past = vec![String::new()];
            } else {
                tab.position -= 1;
                tab.past.truncate(tab.position + 1);
            }
        }
        *self.keep_filter.borrow_mut() = Some(text);
        self.load(0.0, 0.0, true);
    }

    pub(super) fn update_paths(&self, changes: &[Change]) {
        for entry in self.items.entries.borrow_mut().iter_mut() {
            if let Some(change) = changes.iter().find(|change| key(&change.from) == key(&entry.path)) {
                entry.path.clone_from(&change.to);
                entry.name = folder::last_name(&change.to);
            }
        }
    }

    fn follow_deletions(&self) {
        if !matches!(*self.permit.borrow(), Permit::Given(_)) || self.pulse.running() {
            return;
        }
        self.pulse.start(slint::TimerMode::Repeated, Duration::from_secs(2), || {
            current(|explorer| {
                if explorer.asking.get() || !explorer.focused.get() {
                    return;
                }
                explorer.asking.set(true);
                explorer.ask(Ask::Pulse, |answer| {
                    back(move |explorer| {
                        explorer.asking.set(false);
                        let stamp = (answer.count, answer.newest);
                        if explorer.stamp.replace(stamp) != stamp && explorer.mode() == 1 {
                            explorer.load(0.0, 0.0, false);
                        }
                    });
                });
            });
        });
    }

    fn answered(&self, turn: u64, answer: Answer, x: f32, y: f32, fresh: bool) {
        if turn != self.turn.get() {
            return;
        }
        let allowed = matches!(*self.permit.borrow(), Permit::Given(_)) || self.free_view();
        self.total.set(answer.count);
        self.lost.set(answer.lost);
        if self.mode() == 3 {
            self.show_blocks(&answer);
            if allowed && !answer.missing {
                self.space_opened.set(true);
            }
            let mut sizes = self.folder_sizes.borrow_mut();
            for row in &answer.rows {
                if row.folder {
                    sizes.put(&row.path, row.size, 0);
                }
            }
        }
        let missing = answer.missing;
        let entries = answer.rows.into_iter().map(|row| entry(row, State::Here)).collect();
        self.loaded(turn, Ok(entries), x, y, fresh);
        let Some(window) = self.window.upgrade() else { return };
        if !allowed {
            window.set_message(Default::default());
            window.set_status(Default::default());
        } else if missing {
            window.set_message(
                self.say(
                    "Lynko can only measure drives with the NTFS format",
                    "Lynko solo puede medir discos con formato NTFS",
                )
                .into(),
            );
        }
    }

    fn free_view(&self) -> bool {
        let location = self.location();
        location == RECENT || location == format!("{FOUND}{INSTALLERS}") || self.at_free_search()
    }

    fn downloads(&self) -> String {
        let known = self.known.iter().find(|known| known.icon == "downloads");
        known.map(|known| known.path.clone()).unwrap_or_default()
    }

    fn block(&self, i: usize, name: String, size: u64, icon: &str, [x, y, width, height]: [f32; 4]) -> Block {
        let tone = self.tone();
        let light = 0.53 + 0.03 * i.min(12) as f32;
        let ink = if light < 0.6 { Color::from_rgb_u8(255, 255, 255) } else { paint(tone.shade(0.22, 0.3)) };
        Block {
            name: name.into(),
            size: folder::size(size, self.spanish).into(),
            icon: self.icon(icon, self.slot_pixels(26.0, false)),
            tone: paint(tone.shade(light, 0.85)),
            ink,
            x,
            y,
            across: width,
            down: height,
            opens: true,
        }
    }

    fn ratio(&self, height: f32) -> f32 {
        let width = self.window.upgrade().map_or(800.0, |window| window.get_content_width());
        (width / height).clamp(0.5, 12.0)
    }

    fn show_blocks(&self, answer: &Answer) {
        let Some(window) = self.window.upgrade() else { return };
        let rows: Vec<&Row> = answer.rows.iter().filter(|row| row.size > 0).take(SHOWN_BLOCKS).collect();
        let mut sizes: Vec<u64> = rows.iter().map(|row| row.size).collect();
        let rest = answer.total.saturating_sub(sizes.iter().sum());
        if rest > 0 && answer.rows.len() > rows.len() {
            sizes.push(rest);
        }
        let places = blocks::layout(&sizes, self.ratio(240.0));
        let shown = places.into_iter().enumerate().map(|(i, place)| match rows.get(i) {
            Some(row) => {
                let icon = if row.folder { "folder" } else { "text" };
                let mut block = self.block(i, folder::last_name(&row.path), row.size, icon, place);
                let entry = entry((*row).clone(), State::Here);
                block.icon = self.file_icon(&entry, self.slot_pixels(26.0, false));
                block
            }
            None => {
                let mut block = self.block(12, self.say("Everything else", "Todo lo demás"), rest, "folder", place);
                block.opens = false;
                block
            }
        });
        window.set_blocks(model(shown.collect()));
    }

    pub(super) fn open_block(&self, i: usize) {
        if self.location() == SPACE {
            let path = self.fixed_drives().get(i).map(|(path, ..)| format!("{SPACE}:{path}"));
            if let Some(path) = path {
                self.go(&path, STEP, 0.0);
            }
            return;
        }
        let name = self.window.upgrade().and_then(|window| {
            use slint::Model;
            window.get_blocks().row_data(i).map(|block| block.name.to_string())
        });
        let entries = self.items.entries.borrow();
        let found = entries.iter().find(|entry| Some(&entry.name) == name.as_ref()).cloned();
        drop(entries);
        if let Some(entry) = found {
            self.open_entry(&entry);
        }
    }

    fn fixed_drives(&self) -> Vec<(String, String, &'static str, u64)> {
        let drives = self.drives.borrow();
        let mut found: Vec<_> = drives
            .iter()
            .filter(|drive| !drive.removable && drive.total > 0)
            .map(|drive| {
                let used = drive.total.saturating_sub(drive.free);
                (drive.path.clone(), drive.label.clone(), super::drive_icon(drive), used)
            })
            .collect();
        found.sort_by_key(|(.., used)| std::cmp::Reverse(*used));
        found
    }

    pub(super) fn show_drives(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let drives = self.fixed_drives();
        let sizes: Vec<u64> = drives.iter().map(|(.., used)| *used).collect();
        let places = blocks::layout(&sizes, self.ratio(200.0));
        let shown = places.into_iter().zip(drives).enumerate();
        window.set_blocks(model(
            shown.map(|(i, (place, (_, label, icon, used)))| self.block(i * 3, label, used, icon, place)).collect(),
        ));
    }

    pub(super) fn show_overview(&self) {
        self.join_reader();
        self.show_drives();
        self.show_savings();
        if let Some(notice) = self.notice.borrow_mut().take() {
            self.tell(notice);
        }
        if self.measuring.replace(true) {
            return;
        }
        let downloads = self.downloads();
        std::thread::spawn(move || {
            let sizes = [(BIN, system::bin_size()), (INSTALLERS, engine::installers(&downloads).total)];
            back(move |explorer| {
                explorer.measuring.set(false);
                explorer.saved(&sizes);
            });
        });
        for (ask, name) in [(Ask::Modules, MODULES), (Ask::Large, LARGE)] {
            self.ask(ask, move |answer| {
                back(move |explorer| {
                    explorer.space_opened.set(true);
                    if name == MODULES {
                        let mut sizes = explorer.folder_sizes.borrow_mut();
                        for row in &answer.rows {
                            if row.folder {
                                sizes.put(&row.path, row.size, 0);
                            }
                        }
                    }
                    explorer.saved(&[(name, answer.total)]);
                });
            });
        }
    }

    pub(super) fn saved(&self, sizes: &[(&'static str, u64)]) {
        self.savings.borrow_mut().sizes.extend(sizes.iter().copied());
        if self.location() == SPACE {
            self.show_savings();
        }
    }

    pub(super) fn show_savings(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let sizes = self.savings.borrow().sizes.clone();
        let icons = ["deleted", "application", "code", "duplicates", "video"];
        window.set_savings(model(
            SAVINGS
                .iter()
                .zip(icons)
                .map(|(name, icon)| Saving {
                    name: self.saving_name(name).into(),
                    icon: self.icon(icon, self.slot_pixels(26.0, false)),
                    size: sizes.get(name).map(|size| folder::size(*size, self.spanish)).unwrap_or_default().into(),
                    empties: *name == BIN,
                    active: *name == TWINS || sizes.get(name).is_none_or(|size| *size > 0),
                })
                .collect(),
        ));
        let total: u64 = SAVINGS.iter().filter(|name| **name != LARGE).filter_map(|name| sizes.get(name)).sum();
        let total = folder::size(total, self.spanish);
        window.set_saving_title(
            self.say(&format!("You can free up to {total}"), &format!("Puedes liberar hasta {total}")).into(),
        );
    }

    pub(super) fn review(&self, i: usize) {
        match SAVINGS.get(i) {
            Some(&BIN) => {
                let owner = self.owner();
                self.working.set(self.working.get() + 1);
                std::thread::spawn(move || {
                    system::empty_bin(owner);
                    back(|explorer| {
                        explorer.worked();
                        explorer.refresh();
                    });
                });
            }
            Some(name) => self.go(&format!("{FOUND}{name}"), STEP, 0.0),
            None => {}
        }
    }

    pub(super) fn open_entry(&self, entry: &Entry) {
        if self.mode() == 5 {
            if let Some(id) = entry.path.strip_prefix(":game:") {
                self.game_action(id, "folder");
            }
            return;
        }
        if self.mode() == 6 {
            if let Some(dir) = entry.path.strip_prefix(":save-dir:") {
                self.go(dir, STEP, 0.0);
            } else if let Some(bkp) = entry.path.strip_prefix(":save-bkp:") {
                self.go(bkp, STEP, 0.0);
            }
            return;
        }
        if self.mode() == 3 && entry.folder {
            return self.go(&format!("{SPACE}:{}", entry.path), STEP, 0.0);
        }
        if self.mode() == 4 {
            return if entry.folder {
                self.go(&entry.path, STEP, 0.0)
            } else if folder::is_shortcut(&entry.name) {
                self.follow_shortcut(entry, false)
            } else {
                system::open(&entry.path)
            };
        }
        self.locate(&entry.path);
    }

    pub(super) fn locate(&self, path: &str) {
        let Some(outer) = folder::outer(path) else { return };
        if !std::path::Path::new(&outer).is_dir() {
            return self.tell(self.say("That folder no longer exists", "Esa carpeta ya no existe"));
        }
        *self.wanted.borrow_mut() = HashSet::from([path.to_string()]);
        self.go(&outer, STEP, 0.0);
    }

    pub(super) fn restore(&self) {
        let marked = self.items.marked_entries();
        if self.mode() != 1 || marked.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            let bin = system::bin();
            let changes: Vec<Change> = marked.iter().filter_map(|entry| matching(&bin, entry)).collect();
            let inside = marked.iter().find_map(|entry| {
                let path = key(&entry.path);
                let holds = |binned: &&Binned| path.starts_with(&format!("{}\\", key(&binned.path)));
                bin.iter().find(holds).map(|binned| folder::last_name(&binned.path))
            });
            back(move |explorer| match (changes.is_empty(), inside) {
                (false, _) => explorer.run(Job::Restore(changes), false),
                (true, Some(name)) => explorer.tell(explorer.say(
                    &format!("It was deleted inside {name}. Restore that folder to get it back"),
                    &format!("Se borró dentro de {name}. Restaura esa carpeta para recuperarlo"),
                )),
                _ => explorer.tell(explorer.say(
                    "It is no longer in the Recycle Bin",
                    "Ya no está en la Papelera",
                )),
            });
        });
    }

    pub(super) fn forget(&self, changes: &[Change]) {
        let gone: HashSet<String> = changes.iter().map(|change| key(&change.from)).collect();
        self.items.entries.borrow_mut().retain(|entry| !gone.contains(&key(&entry.path)));
        self.arrange(true);
        self.reload_later(self.location());
    }

    fn reload_later(&self, location: String) {
        slint::Timer::single_shot(Duration::from_millis(1500), move || {
            current(|explorer| {
                if explorer.location() != location {
                    return;
                }
                if explorer.naming.borrow().is_some() {
                    return explorer.reload_later(location);
                }
                explorer.load(0.0, 0.0, false);
            });
        });
    }

    pub(super) fn view_status(&self, count: usize) -> Option<String> {
        if self.mode() == 0 {
            return None;
        }
        let entries = self.items.entries.borrow();
        let size: u64 = entries.iter().map(|entry| entry.size).sum();
        let size = folder::size(size, self.spanish);
        let total = self.total.get();
        let mode = self.mode();
        if mode == 5 {
            return Some(if count == 1 {
                self.say("1 game", "1 juego")
            } else {
                self.say(&format!("{count} games"), &format!("{count} juegos"))
            });
        }
        if mode == 6 {
            return Some(if count == 1 {
                self.say("1 item", "1 elemento")
            } else {
                self.say(&format!("{count} items"), &format!("{count} elementos"))
            });
        }
        if (mode == 3 || mode == 4) && !matches!(*self.permit.borrow(), Permit::Given(_)) && !self.at_free_search() {
            return Some(String::new());
        }
        if inside_of(&self.location()).is_some() {
            return Some(self.inside_status());
        }
        if self.at_twins() {
            return Some(self.twins_status(count));
        }
        if self.mode() == 4 {
            let results = match (total, total > MOST_HITS) {
                (1, _) => self.say("1 result", "1 resultado"),
                (_, true) => self.say(
                    &format!("Best {MOST_HITS} of {total} results"),
                    &format!("Los mejores {MOST_HITS} de {total} resultados"),
                ),
                _ => self.say(&format!("{total} results"), &format!("{total} resultados")),
            };
            return Some(match self.lost.get() {
                0 => results,
                lost => format!("{results}. {}", self.say(&format!("Also {lost} deleted"), &format!("También {lost} en Borrados"))),
            });
        }
        Some(match (self.mode(), total > count && total > MOST) {
            (1, true) => self.say(&format!("Latest {count} of {total}"), &format!("Los últimos {count} de {total}")),
            (1, false) if count == 1 => self.say("1 deleted item", "1 elemento borrado"),
            (1, false) => self.say(&format!("{count} deleted items"), &format!("{count} elementos borrados")),
            _ if count == 1 => self.say(&format!("1 item, {size}"), &format!("1 elemento, {size}")),
            _ => self.say(&format!("{count} items, {size}"), &format!("{count} elementos, {size}")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binned(path: &str, folder: bool, date: i64) -> Binned {
        Binned {
            path: path.into(),
            folder,
            size: 1,
            date,
            trace: vec![date as u8],
        }
    }

    #[test]
    fn joins_what_it_remembers_with_the_recycle_bin() {
        let row = |path: &str, date| Row {
            path: path.into(),
            date,
            ..Default::default()
        };
        let answer = Answer {
            rows: vec![row("C:\\a.txt", 5), row("C:\\Trip\\1.jpg", 4), row("C:\\old.txt", 3)],
            count: 3,
            ..Default::default()
        };
        let bin = vec![binned("C:\\A.txt", false, 5), binned("C:\\trip", true, 4), binned("D:\\new.txt", false, 9)];
        let (entries, count) = gather(answer, bin.clone(), "");
        let states: Vec<_> = entries.iter().map(|entry| (entry.path.as_str(), entry.state)).collect();
        assert_eq!(
            states,
            [
                ("D:\\new.txt", State::Recycled),
                ("C:\\a.txt", State::Recycled),
                ("C:\\Trip\\1.jpg", State::Recycled),
                ("C:\\trip", State::Recycled),
                ("C:\\old.txt", State::Gone),
            ]
        );
        assert_eq!(count, 5);
        assert_eq!(gather(Answer::default(), bin, "new").1, 1);
    }

    #[test]
    fn restores_the_closest_copy_in_time() {
        let bin = [binned("C:\\a.txt", false, 10), binned("C:\\a.txt", false, 90)];
        let row = Row {
            path: "c:\\A.TXT".into(),
            date: 88,
            ..Default::default()
        };
        assert_eq!(matching(&bin, &entry(row, State::Recycled)).unwrap().trace, [90]);
    }
}

use super::{clamp_window_position, current, Explorer, Tab, DELETED, GAMES, GAME_SAVES, HOME, RECENT, SPACE, STEP};
use crate::folder::{self, Entry};
use crate::settings::Settings;
use crate::system;
use slint::{ComponentHandle, Model, PhysicalPosition};
use std::time::Duration;

const MOST_AT_ONCE: usize = 15;
const MOST_TABS: usize = 100;
const SETTLE: Duration = Duration::from_millis(150);
const LOOK_AGAIN: Duration = Duration::from_millis(50);
const TABS: &str = "tabs ";
const LEAVE: &str = "leave ";
const HINT_ON: &str = "hint on";
const HINT_OFF: &str = "hint off";
const AT: &str = "--at";

#[derive(Default, Debug, PartialEq)]
pub struct Opening {
    pub location: Option<String>,
    pub at: Option<(i32, i32)>,
}

pub fn opening(words: impl Iterator<Item = String>, exists: impl Fn(&str) -> bool) -> Opening {
    let mut found = Opening::default();
    let mut words = words.peekable();
    while let Some(word) = words.next() {
        let word = unquoted(word);
        if word == AT {
            found.at = words.next().and_then(|point| {
                let (x, y) = point.split_once(',')?;
                Some((x.parse().ok()?, y.parse().ok()?))
            });
        } else if found.location.is_none() && (known_place(&word) || exists(&word)) {
            found.location = Some(word);
        }
    }
    found
}

fn unquoted(word: String) -> String {
    match word.strip_suffix('"') {
        Some(drive) if drive.ends_with(':') => format!("{drive}\\"),
        Some(path) => path.to_string(),
        None => word,
    }
}

fn hint(frame: Option<isize>, words: &str) {
    if let Some(frame) = frame {
        system::tell_frame(frame, words);
    }
}

fn pack(tabs: &[Tab]) -> String {
    let carried: Vec<(&[String], usize)> = tabs.iter().map(|tab| (tab.past.as_slice(), tab.position)).collect();
    format!("{TABS}{}", serde_json::to_string(&carried).unwrap_or_default())
}

fn unpack(words: &str) -> Option<Vec<(Vec<String>, usize)>> {
    let tabs: Vec<(Vec<String>, usize)> = serde_json::from_str(words.strip_prefix(TABS)?).ok()?;
    let fine = !tabs.is_empty() && tabs.len() <= MOST_TABS && tabs.iter().all(|(past, position)| *position < past.len());
    fine.then_some(tabs)
}

fn alike(one: Option<(i32, i32)>, other: Option<(i32, i32)>) -> bool {
    one.zip(other).is_some_and(|(one, other)| (one.0 - other.0).abs() <= 4 && (one.1 - other.1).abs() <= 4)
}

pub fn leave_message(root: &str) -> String {
    format!("{LEAVE}{root}")
}

pub fn heard(words: String) -> bool {
    let tabs = unpack(&words);
    if tabs.is_none() && words != HINT_ON && words != HINT_OFF && words != system::DRIVES_CHANGED && !words.starts_with(LEAVE) {
        return false;
    }
    if !alive() {
        return false;
    }
    let _ = slint::invoke_from_event_loop(move || {
        current(|explorer| {
            if let Some(tabs) = tabs {
                explorer.take_tabs(tabs);
            } else if words == system::DRIVES_CHANGED {
                explorer.drives_changed();
            } else if let Some(root) = words.strip_prefix(LEAVE) {
                explorer.leave_drive(root);
            } else if let Some(window) = explorer.window.upgrade() {
                window.set_joining(words == HINT_ON);
            }
        });
    });
    true
}

fn alive() -> bool {
    let alive = std::cell::Cell::new(false);
    current(|explorer| alive.set(!explorer.left.get()));
    alive.get()
}

fn known_place(path: &str) -> bool {
    path == GAMES || path == RECENT || path == DELETED || path == SPACE || path.starts_with(GAME_SAVES)
}

pub(super) fn open_window(location: String, at: Option<(i32, i32)>) {
    std::thread::spawn(move || {
        let Ok(program) = std::env::current_exe() else { return };
        let mut command = std::process::Command::new(program);
        command.arg(location);
        if let Some((x, y)) = at {
            command.arg(AT).arg(format!("{x},{y}"));
        }
        let _ = command.spawn();
    });
}

pub fn settle_window(window: &crate::AppWindow, at: Option<(i32, i32)>) {
    let Some(at) = at else { return };
    let size = window.window().size();
    let (x, y) = clamp_window_position(at, (size.width as i32, size.height as i32), &system::monitor_work_areas());
    window.window().set_position(PhysicalPosition::new(x, y));
}

impl Explorer {
    pub(super) fn new_window(&self) {
        open_window(self.location(), None);
    }

    pub(super) fn open_in_window(&self, row: usize) {
        if let Some(folder) = self.items.entry(row).and_then(|entry| self.folder_behind(&entry)) {
            open_window(folder, None);
        }
    }

    pub(super) fn tear_tab(&self, id: i32, x: f32, y: f32) {
        let Some(tab) = self.position_of(id) else { return };
        if self.tabs.borrow().len() < 2 {
            return;
        }
        let carried = pack(&self.tabs.borrow()[tab..=tab]);
        let location = self.tabs.borrow()[tab].location().to_string();
        let at = self.screen_point(x - 130.0, y - 22.0);
        std::thread::spawn(move || {
            let joined = system::frame_under_pointer().is_some_and(|frame| system::tell_frame(frame, &carried));
            if !joined {
                open_window(location, Some(at));
            }
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| {
                    if let Some(tab) = explorer.position_of(id) {
                        explorer.close_tab(tab);
                    }
                });
            });
        });
    }

    pub(super) fn window_moved(&self) {
        if !self.moving.get() && !self.left.get() {
            self.follow_drag(true);
        }
    }

    pub(super) fn scale_changed(&self) {
        if self.rescaled.replace(true) {
            return;
        }
        std::thread::spawn(|| {
            std::thread::sleep(SETTLE);
            let _ = slint::invoke_from_event_loop(|| {
                current(|explorer| {
                    if !explorer.moving.get() {
                        explorer.redraw_for_scale();
                    }
                });
            });
        });
    }

    fn redraw_for_scale(&self) {
        if self.rescaled.replace(false) {
            self.show_look();
        }
    }

    pub(super) fn follow_drag(&self, whole: bool) {
        let own = self.owner();
        if self.moving.get() || own == 0 {
            return;
        }
        self.moving.set(true);
        std::thread::spawn(move || {
            let shape = system::window_shape(own);
            let mut aimed: Option<isize> = None;
            let mut given_up = false;
            while system::pointer_held() {
                given_up |= system::escape_held();
                let aim = (!given_up && (!whole || system::holds_own_strip(own) && alike(shape, system::window_shape(own))))
                    .then(system::frame_under_pointer)
                    .flatten();
                if aim != aimed {
                    hint(aimed, HINT_OFF);
                    hint(aim, HINT_ON);
                    aimed = aim;
                }
                std::thread::sleep(LOOK_AGAIN);
            }
            hint(aimed, HINT_OFF);
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| {
                    explorer.moving.set(false);
                    explorer.redraw_for_scale();
                    if let Some(frame) = aimed.filter(|_| whole) {
                        explorer.join_window(frame);
                    }
                });
            });
        });
    }

    fn join_window(&self, frame: isize) {
        let carried = pack(&self.tabs.borrow());
        std::thread::spawn(move || {
            if system::tell_frame(frame, &carried) {
                let _ = slint::invoke_from_event_loop(|| {
                    current(|explorer| explorer.leave());
                });
            }
        });
    }

    fn take_tabs(&self, carried: Vec<(Vec<String>, usize)>) {
        for (past, position) in carried {
            let mut tab = Tab::new(self.next_id(), HOME);
            tab.position = position;
            tab.past = past;
            self.tabs.borrow_mut().push(tab);
        }
        self.tab.set(self.tabs.borrow().len() - 1);
        self.load(0.0, STEP, true);
        system::bring_to_front(self.owner());
    }

    pub(super) fn move_tab(&self, id: i32, to: i32) {
        let Some(from) = self.position_of(id) else { return };
        let count = self.tabs.borrow().len();
        let to = to.clamp(0, count as i32 - 1) as usize;
        if from == to || self.strip.row_count() != count {
            return;
        }
        let active = self.tabs.borrow()[self.tab.get()].id;
        {
            let mut tabs = self.tabs.borrow_mut();
            let tab = tabs.remove(from);
            tabs.insert(to, tab);
        }
        self.tab.set(self.position_of(active).unwrap_or(0));
        let mut infos: Vec<_> = self.strip.iter().collect();
        let info = infos.remove(from);
        infos.insert(to, info);
        for (row, mut info) in infos.into_iter().enumerate() {
            info.fresh = false;
            self.strip.set_row_data(row, info);
        }
    }

    pub(super) fn folder_behind(&self, entry: &Entry) -> Option<String> {
        if let Some(id) = entry.path.strip_prefix(":game:") {
            let games = self.games.borrow();
            return games.iter().find(|game| game.id == id && game.available).map(|game| game.install_path.clone());
        }
        let kept = entry.path.strip_prefix(":save-dir:").or_else(|| entry.path.strip_prefix(":save-bkp:"));
        if let Some(path) = kept {
            return Some(path.to_string());
        }
        entry.folder.then(|| entry.path.clone())
    }

    pub(super) fn open_all(&self, marked: Vec<Entry>) {
        if marked.len() > MOST_AT_ONCE {
            return self.tell(self.say(
                &format!("Up to {MOST_AT_ONCE} can be opened at once"),
                &format!("Se pueden abrir hasta {MOST_AT_ONCE} a la vez"),
            ));
        }
        let mut folders = Vec::new();
        for entry in &marked {
            match self.folder_behind(entry) {
                Some(path) => folders.push(path),
                None if entry.path.starts_with(':') => {}
                None if folder::is_shortcut(&entry.name) => self.follow_shortcut(entry, false),
                None => system::open(&entry.path),
            }
        }
        let mut folders = folders.into_iter();
        let Some(first) = folders.next() else { return };
        for path in folders {
            let tab = Tab::new(self.next_id(), &path);
            self.tabs.borrow_mut().push(tab);
        }
        self.go(&first, STEP, 0.0);
    }

    pub(super) fn catch_settings(&self) {
        std::thread::spawn(|| {
            let fresh = Settings::load();
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.settings_read(fresh));
            });
        });
    }

    fn settings_read(&self, mut fresh: Settings) {
        if self.unsaved.get() {
            return;
        }
        {
            let own = self.settings.borrow();
            fresh.view = own.view;
            fresh.sort = own.sort;
            fresh.descending = own.descending;
            fresh.details = own.details;
            fresh.games_view = own.games_view;
            fresh.games_sort = own.games_sort;
            fresh.games_descending = own.games_descending;
            fresh.games_group_launcher = own.games_group_launcher;
            if *own == fresh {
                return;
            }
        }
        let hidden = self.settings.borrow().hidden_files != fresh.hidden_files;
        *self.settings.borrow_mut() = fresh;
        self.show_look();
        if hidden {
            self.arrange(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_travel_with_their_history() {
        let tab = Tab { id: 4, past: vec!["".into(), "C:\\Viajes".into()], position: 1 };
        let packed = pack(&[tab]);
        assert_eq!(unpack(&packed), Some(vec![(vec!["".to_string(), "C:\\Viajes".to_string()], 1)]));
        for wrong in ["tabs []", "tabs [[[],0]]", "tabs [[[\"a\"],1]]", "tabs x", "hint on"] {
            assert!(unpack(wrong).is_none(), "{wrong}");
        }
        assert!(alike(Some((800, 600)), Some((801, 600))) && !alike(Some((800, 600)), Some((700, 600))) && !alike(None, None));
    }

    #[test]
    fn reads_what_a_new_window_should_show() {
        let read = |words: &[&str]| opening(words.iter().map(|word| word.to_string()), |path| path == "C:\\Games");
        assert_eq!(read(&["C:\\Games", "--at", "-40,120"]), Opening { location: Some("C:\\Games".into()), at: Some((-40, 120)) });
        assert_eq!(read(&[":games"]).location.as_deref(), Some(GAMES));
        assert_eq!(read(&["", "--at", "3,4"]), Opening { location: None, at: Some((3, 4)) });
        assert_eq!(read(&["C:\\Nothing", "--at", "x"]), Opening::default());
        let drive = opening(["D:\"".to_string()].into_iter(), |path| path == "D:\\");
        assert_eq!(drive.location.as_deref(), Some("D:\\"));
    }
}

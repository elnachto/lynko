use super::{clamp_window_position, current, Explorer, Tab, DELETED, GAMES, GAME_SAVES, SPACE, STEP};
use crate::folder::{self, Entry};
use crate::settings::Settings;
use crate::system;
use slint::{ComponentHandle, Model, PhysicalPosition};

const MOST_AT_ONCE: usize = 15;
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

fn known_place(path: &str) -> bool {
    path == GAMES || path == DELETED || path == SPACE || path.starts_with(GAME_SAVES)
}

fn open_window(location: String, at: Option<(i32, i32)>) {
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
        let location = self.tabs.borrow()[tab].location().to_string();
        open_window(location, Some(self.screen_point(x - 130.0, y - 22.0)));
        self.close_tab(tab);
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

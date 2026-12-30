use crate::folder::{self, Entry, Sort};
use crate::pictures::{self, Key, Pictures};
use crate::settings::{self, Settings};
use crate::system::{self, Drive, Picture};
use crate::theme::{self, Themes, Tone};
use crate::{AppWindow, DriveInfo, Fact, Item, Look, Place, Say, TabInfo, ThemeInfo, ToneInfo};
use slint::{Color, ComponentHandle, Image, Model, ModelNotify, ModelRc, ModelTracker, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

const HOME: &str = "";
const COMPUTER: &str = ":computer";
const STEP: f32 = 24.0;
const LOGO: &str = include_str!("../../../docs/logo.svg");
const SORTS: [Sort; 4] = [Sort::Name, Sort::Modified, Sort::Kind, Sort::Size];

thread_local! {
    static EXPLORER: RefCell<Option<Rc<Explorer>>> = const { RefCell::new(None) };
}

struct Known {
    name: String,
    path: String,
    icon: &'static str,
}

struct Tab {
    past: Vec<String>,
    position: usize,
}

impl Tab {
    fn new(location: &str) -> Self {
        Self {
            past: vec![location.to_string()],
            position: 0,
        }
    }

    fn location(&self) -> &str {
        &self.past[self.position]
    }
}

struct Items {
    entries: RefCell<Vec<Entry>>,
    order: RefCell<Vec<usize>>,
    notify: ModelNotify,
}

impl Items {
    fn entry(&self, row: usize) -> Option<Entry> {
        let entry = *self.order.borrow().get(row)?;
        self.entries.borrow().get(entry).cloned()
    }
}

struct Rows(Rc<Items>);

impl Model for Rows {
    type Data = Item;

    fn row_count(&self) -> usize {
        self.0.order.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<Item> {
        let entry = self.0.entry(row)?;
        current(|explorer| explorer.item(&entry))
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.0.notify
    }
}

struct Explorer {
    window: slint::Weak<AppWindow>,
    items: Rc<Items>,
    settings: RefCell<Settings>,
    themes: RefCell<Themes>,
    pictures: RefCell<Pictures>,
    kinds: RefCell<HashMap<(String, bool), String>>,
    known: Vec<Known>,
    drives: RefCell<Vec<Drive>>,
    tabs: RefCell<Vec<Tab>>,
    tab: Cell<usize>,
    turn: Cell<u64>,
    wanted: RefCell<Option<String>>,
    dark: Cell<bool>,
    unsaved: Cell<bool>,
    spanish: bool,
}

fn current<T>(action: impl FnOnce(&Rc<Explorer>) -> T) -> Option<T> {
    let explorer = EXPLORER.with(|explorer| explorer.borrow().clone())?;
    Some(action(&explorer))
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    Rc::new(VecModel::from(items)).into()
}

fn paint([r, g, b]: [u8; 3]) -> Color {
    Color::from_rgb_u8(r, g, b)
}

fn virtual_place(path: &str) -> bool {
    path == HOME || path == COMPUTER
}

fn last_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map_or_else(|| path.to_string(), |name| name.to_string_lossy().into_owned())
}

impl Explorer {
    fn say(&self, english: &str, spanish: &str) -> String {
        if self.spanish { spanish } else { english }.to_string()
    }

    fn tone(&self) -> Tone {
        theme::named_tone(&self.settings.borrow().color)
    }

    fn icon(&self, name: &str) -> Image {
        self.icon_in(name, self.tone())
    }

    fn icon_in(&self, name: &str, tone: Tone) -> Image {
        let themes = self.themes.borrow();
        let position = themes.position(&self.settings.borrow().theme);
        themes.icon(position, name, tone, self.dark.get())
    }

    fn location(&self) -> String {
        self.tabs.borrow()[self.tab.get()].location().to_string()
    }

    fn folder_icon(&self, path: &str) -> Image {
        if path == HOME {
            return self.icon("home");
        }
        if path == COMPUTER {
            return self.icon("computer");
        }
        if let Some(known) = self.known.iter().find(|known| known.path == path) {
            return self.icon(known.icon);
        }
        if let Some(drive) = self.drives.borrow().iter().find(|drive| drive.path == path) {
            return self.icon(if drive.removable { "usb" } else { "drive" });
        }
        match self.settings.borrow().folder_colors.get(path) {
            Some(color) => self.icon_in("folder", theme::named_tone(color)),
            None => self.icon("folder"),
        }
    }

    fn folder_name(&self, path: &str) -> String {
        if path == HOME {
            return self.say("Home", "Inicio");
        }
        if path == COMPUTER {
            return self.say("This PC", "Este equipo");
        }
        if let Some(known) = self.known.iter().find(|known| known.path == path) {
            return known.name.clone();
        }
        if let Some(drive) = self.drives.borrow().iter().find(|drive| drive.path == path) {
            return drive.label.clone();
        }
        last_name(path)
    }

    fn file_icon(&self, entry: &Entry, pixels: u32) -> Image {
        if entry.folder {
            return self.folder_icon(&entry.path);
        }
        let extension = folder::extension(&entry.name);
        if extension == "lynkotheme" {
            return self.icon("theme");
        }
        if self.settings.borrow().program_icons {
            if let Some(image) = self.pictures.borrow_mut().get(entry, pixels) {
                return image;
            }
        }
        self.icon(match extension.as_str() {
            "doc" | "docx" | "odt" | "rtf" => "document",
            "xls" | "xlsx" | "ods" | "csv" => "spreadsheet",
            "ppt" | "pptx" | "odp" => "presentation",
            "pdf" => "pdf",
            "zip" | "rar" | "7z" | "tar" | "gz" | "xz" => "archive",
            "mp3" | "wav" | "flac" | "ogg" | "m4a" => "audio",
            "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" => "video",
            "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "svg" | "ico" | "heic" => "image",
            "exe" | "msi" => "application",
            "rs" | "py" | "js" | "ts" | "c" | "cpp" | "h" | "cs" | "java" | "html" | "css" | "json" | "php"
            | "go" | "sql" | "sh" | "bat" | "ps1" | "toml" | "yml" | "yaml" | "xml" => "code",
            _ => "text",
        })
    }

    fn kind(&self, entry: &Entry) -> String {
        let extension = folder::extension(&entry.name);
        let key = (extension, entry.folder);
        if let Some(kind) = self.kinds.borrow().get(&key) {
            return kind.clone();
        }
        let kind = match (&key.0, entry.folder) {
            (_, true) => self.say("Folder", "Carpeta"),
            (extension, _) if extension == "lynkotheme" => self.say("Lynko theme", "Tema de Lynko"),
            (extension, _) => system::kind(extension, false).unwrap_or_else(|| match extension.as_str() {
                "" => self.say("File", "Archivo"),
                extension if self.spanish => format!("Archivo {}", extension.to_uppercase()),
                extension => format!("{} file", extension.to_uppercase()),
            }),
        };
        self.kinds.borrow_mut().insert(key, kind.clone());
        kind
    }

    fn icon_pixels(&self) -> u32 {
        let scale = self.window.upgrade().map_or(1.0, |window| window.window().scale_factor());
        let side = [128.0, 88.0, 52.0, 22.0, 22.0][self.settings.borrow().view.clamp(0, 4) as usize];
        ((side * scale).ceil() as u32).clamp(16, 256)
    }

    fn item(&self, entry: &Entry) -> Item {
        Item {
            name: entry.name.as_str().into(),
            icon: self.file_icon(entry, self.icon_pixels()),
            modified: folder::date(entry.modified, self.spanish).into(),
            kind: self.kind(entry).into(),
            size: if entry.folder {
                Default::default()
            } else {
                folder::size(entry.size, self.spanish).into()
            },
        }
    }

    fn sidebar(&self) -> Vec<String> {
        let mut paths = vec![HOME.to_string()];
        paths.extend(self.known.iter().map(|known| known.path.clone()));
        paths.push(COMPUTER.to_string());
        paths.extend(self.drives.borrow().iter().map(|drive| drive.path.clone()));
        paths
    }

    fn show_frame(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let location = self.location();
        let tabs = self.tabs.borrow();
        window.set_tabs(model(
            tabs.iter()
                .map(|tab| TabInfo {
                    name: self.folder_name(tab.location()).into(),
                    icon: self.folder_icon(tab.location()),
                })
                .collect(),
        ));
        window.set_tab(self.tab.get() as i32);
        let tab = &tabs[self.tab.get()];
        window.set_can_back(tab.position > 0);
        window.set_can_forward(tab.position + 1 < tab.past.len());
        window.set_can_up(location != HOME);
        let paths = self.sidebar();
        let first_drive = 1 + self.known.len();
        window.set_places(model(
            paths
                .iter()
                .enumerate()
                .map(|(i, path)| Place {
                    name: self.folder_name(path).into(),
                    icon: self.folder_icon(path),
                    gap: i >= first_drive,
                })
                .collect(),
        ));
        window.set_place(paths.iter().position(|path| *path == location).map_or(-1, |i| i as i32));
        window.set_location_icon(self.folder_icon(&location));
        window.set_crumbs(model(self.trail().iter().map(|path| self.folder_name(path).into()).collect()));
        window.set_at_home(virtual_place(&location));
        window.set_show_quick(location == HOME);
        window.set_quick(model(
            self.known
                .iter()
                .map(|known| Place {
                    name: known.name.as_str().into(),
                    icon: self.icon(known.icon),
                    gap: false,
                })
                .collect(),
        ));
        window.set_drives(model(
            self.drives
                .borrow()
                .iter()
                .map(|drive| DriveInfo {
                    name: drive.label.as_str().into(),
                    icon: self.icon(if drive.removable { "usb" } else { "drive" }),
                    format: drive.format.as_str().into(),
                    free: if self.spanish {
                        format!("{} libres de {}", folder::size(drive.free, true), folder::size(drive.total, true))
                    } else {
                        format!("{} free of {}", folder::size(drive.free, false), folder::size(drive.total, false))
                    }
                    .into(),
                    used: 1.0 - drive.free as f32 / drive.total.max(1) as f32,
                })
                .collect(),
        ));
        window.window().set_title_text(&self.folder_name(&location));
    }

    fn trail(&self) -> Vec<String> {
        let location = self.location();
        if location == HOME {
            return vec![location];
        }
        let mut trail = vec![location];
        while let Some(parent) = self.above(&trail[trail.len() - 1]) {
            let known = self.known.iter().any(|known| known.path == trail[trail.len() - 1]);
            if known || parent == HOME || trail.len() == 5 {
                break;
            }
            trail.push(parent);
        }
        trail.push(HOME.to_string());
        trail.reverse();
        trail
    }

    fn above(&self, path: &str) -> Option<String> {
        if path == HOME {
            return None;
        }
        if path == COMPUTER {
            return Some(HOME.to_string());
        }
        Some(folder::parent(path).unwrap_or_else(|| COMPUTER.to_string()))
    }

    fn load(&self, x: f32, y: f32, fresh: bool) {
        let Some(window) = self.window.upgrade() else { return };
        let turn = self.turn.get() + 1;
        self.turn.set(turn);
        self.pictures.borrow_mut().forget_waiting();
        if fresh {
            window.set_filter("".into());
        }
        let location = self.location();
        self.show_frame();
        if virtual_place(&location) {
            self.items.entries.borrow_mut().clear();
            self.arrange(true);
            window.set_status(self.folder_name(&location).into());
            window.invoke_enter(x, y);
            return;
        }
        std::thread::spawn(move || {
            let found = folder::list(&location);
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.loaded(turn, found, x, y, fresh));
            });
        });
    }

    fn loaded(&self, turn: u64, found: std::io::Result<Vec<Entry>>, x: f32, y: f32, fresh: bool) {
        let Some(window) = self.window.upgrade() else { return };
        if turn != self.turn.get() {
            return;
        }
        let selected = if fresh { None } else { self.selected().map(|entry| entry.path) };
        let error = found.as_ref().err().map(|error| match error.kind() {
            std::io::ErrorKind::PermissionDenied => self.say(
                "Windows does not let you open this folder",
                "Windows no te deja abrir esta carpeta",
            ),
            std::io::ErrorKind::NotFound => {
                self.say("This folder no longer exists", "Esta carpeta ya no existe")
            }
            _ => error.to_string(),
        });
        *self.items.entries.borrow_mut() = found.unwrap_or_default();
        self.arrange(true);
        if let Some(error) = error {
            window.set_message(error.into());
        }
        let wanted = self.wanted.borrow_mut().take().or(selected);
        let row = wanted.and_then(|path| {
            (0..self.items.order.borrow().len())
                .find(|row| self.items.entry(*row).is_some_and(|entry| entry.path == path))
        });
        self.choose(row.map_or(-1, |row| row as i32));
        if fresh {
            window.invoke_enter(x, y);
        }
    }

    fn arrange(&self, forget: bool) {
        let Some(window) = self.window.upgrade() else { return };
        let selected = if forget { None } else { self.selected().map(|entry| entry.path) };
        let (sort, descending) = {
            let settings = self.settings.borrow();
            (SORTS[settings.sort.clamp(0, 3) as usize], settings.descending)
        };
        let filter = window.get_filter();
        let order = folder::arrange(&self.items.entries.borrow(), &filter, sort, descending, |entry| {
            self.kind(entry)
        });
        let count = order.len();
        *self.items.order.borrow_mut() = order;
        window.set_count(count as i32);
        self.items.notify.reset();
        let message = match (count, filter.is_empty()) {
            (0, true) => self.say("This folder is empty", "Esta carpeta está vacía"),
            (0, false) => self.say("Nothing with that name", "Nada con ese nombre"),
            _ => String::new(),
        };
        window.set_message(message.into());
        let row = selected.and_then(|path| {
            (0..count).find(|row| self.items.entry(*row).is_some_and(|entry| entry.path == path))
        });
        self.choose(row.map_or(-1, |row| row as i32));
    }

    fn selected(&self) -> Option<Entry> {
        let row = self.window.upgrade()?.get_selected();
        usize::try_from(row).ok().and_then(|row| self.items.entry(row))
    }

    fn choose(&self, row: i32) {
        let Some(window) = self.window.upgrade() else { return };
        window.set_selected(row);
        self.show_facts();
    }

    fn show_facts(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let location = self.location();
        let count = self.items.order.borrow().len();
        let mut facts = Vec::new();
        let mut add = |english: &str, spanish: &str, value: String| {
            if !value.is_empty() {
                facts.push(Fact {
                    name: self.say(english, spanish).into(),
                    value: value.into(),
                });
            }
        };
        let entry = self.selected();
        let many = match (count, self.spanish) {
            (1, true) => "1 elemento".to_string(),
            (1, false) => "1 item".to_string(),
            (count, true) => format!("{count} elementos"),
            (count, false) => format!("{count} items"),
        };
        match &entry {
            Some(entry) => {
                add("Type", "Tipo", self.kind(entry));
                if !entry.folder {
                    add("Size", "Tamaño", folder::size(entry.size, self.spanish));
                    let extension = folder::extension(&entry.name);
                    let program = if extension == "lynkotheme" {
                        Some("Lynko".to_string())
                    } else {
                        system::opens_with(&extension)
                    };
                    add("Opens with", "Se abre con", program.unwrap_or_default());
                }
                add("Location", "Ubicación", location.clone());
                add("Modified", "Modificado", folder::date(entry.modified, self.spanish));
                window.set_fact_icon(self.file_icon(entry, 256));
                window.set_fact_name(entry.name.as_str().into());
            }
            None => {
                add("Content", "Contenido", many.clone());
                add("Location", "Ubicación", location.clone());
                window.set_fact_icon(self.folder_icon(&location));
                window.set_fact_name(self.folder_name(&location).into());
            }
        }
        window.set_facts(model(facts));
        window.set_folder_selected(entry.as_ref().is_some_and(|entry| entry.folder));
        let settings = self.settings.borrow();
        let folder_color = entry.and_then(|entry| settings.folder_colors.get(&entry.path).cloned());
        window.set_folder_tone(folder_color.map_or(-1, |color| {
            theme::PRESETS.iter().position(|(id, ..)| *id == color).map_or(-1, |i| i as i32)
        }));
        if !virtual_place(&location) {
            window.set_status(many.into());
        }
    }

    fn show_look(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let settings = self.settings.borrow().clone();
        let dark = match settings.appearance.as_str() {
            "light" => false,
            "dark" => true,
            _ => window.get_system_dark(),
        };
        self.dark.set(dark);
        let tone = self.tone();
        let shade = |light, share| paint(tone.shade(light, share));
        let look = window.global::<Look>();
        look.set_dark(dark);
        if dark {
            look.set_window(shade(0.235, 0.24));
            look.set_pane(shade(0.285, 0.26));
            look.set_ink(shade(0.965, 0.08));
            look.set_muted(shade(0.81, 0.26));
            look.set_line(shade(0.38, 0.34));
            look.set_hover(shade(0.325, 0.28));
            look.set_selected(shade(0.41, 0.42));
            look.set_nav(shade(0.33, 0.28));
            look.set_accent(shade(0.8, 1.0));
            look.set_menu(shade(0.325, 0.3));
        } else {
            look.set_window(shade(0.945, 0.11));
            look.set_pane(Color::from_rgb_u8(255, 255, 255));
            look.set_ink(shade(0.27, 0.28));
            look.set_muted(shade(0.47, 0.25));
            look.set_line(shade(0.9, 0.15));
            look.set_hover(shade(0.965, 0.08));
            look.set_selected(shade(0.905, 0.27));
            look.set_nav(shade(0.905, 0.17));
            look.set_accent(shade(0.49, 0.7));
            look.set_menu(Color::from_rgb_u8(255, 255, 255));
        }
        look.set_bar(shade(0.64, 0.9));
        window.window().set_dark_title(match settings.appearance.as_str() {
            "light" => Some(false),
            "dark" => Some(true),
            _ => None,
        });
        window.set_appearance(match settings.appearance.as_str() {
            "light" => 0,
            "dark" => 1,
            _ => 2,
        });
        window.set_tones(model(
            theme::PRESETS
                .iter()
                .map(|(_, english, spanish, tone)| ToneInfo {
                    name: self.say(english, spanish).into(),
                    tone: paint(tone.shade(tone.light, 1.0)),
                })
                .collect(),
        ));
        let preset = theme::PRESETS.iter().position(|(id, ..)| *id == settings.color);
        window.set_tone(preset.map_or(-1, |i| i as i32));
        window.set_hue(tone.hue);
        let themes = self.themes.borrow();
        window.set_theme(themes.position(&settings.theme) as i32);
        window.set_themes(model(
            (0..themes.list.len())
                .map(|i| ThemeInfo {
                    name: themes.list[i].name.as_str().into(),
                    icon: themes.icon(i, "folder", theme::named_tone(&themes.list[i].tone), dark),
                })
                .collect(),
        ));
        let logo = LOGO
            .replace("#0E7A57", &hex(tone.shade(tone.light - 0.22, 0.72)))
            .replace("#2CC58C", &hex(tone.shade(tone.light, 1.0)));
        window.set_logo(Image::load_from_svg_data(logo.as_bytes()).unwrap_or_default());
        window.set_program_icons(settings.program_icons);
        window.set_view(settings.view.clamp(0, 4));
        window.set_sort(settings.sort.clamp(0, 3));
        window.set_descending(settings.descending);
        window.set_details(settings.details);
        drop(themes);
        self.show_frame();
        self.items.notify.reset();
        self.show_facts();
    }

    fn save(&self) {
        if self.unsaved.replace(false) {
            self.settings.borrow().save();
        }
    }

    fn change(&self, action: impl FnOnce(&mut Settings)) {
        action(&mut self.settings.borrow_mut());
        if !self.unsaved.replace(true) {
            slint::Timer::single_shot(Duration::from_millis(500), || {
                current(|explorer| explorer.save());
            });
        }
        self.show_look();
    }

    fn go(&self, path: &str, x: f32, y: f32) {
        if self.location() == path {
            return;
        }
        {
            let mut tabs = self.tabs.borrow_mut();
            let tab = &mut tabs[self.tab.get()];
            tab.past.truncate(tab.position + 1);
            tab.past.push(path.to_string());
            tab.position += 1;
        }
        self.load(x, y, true);
    }

    fn visit(&self, row: usize) {
        let paths = self.sidebar();
        let Some(path) = paths.get(row) else { return };
        let here = self.location();
        let before = paths.iter().position(|path| *path == here);
        let down = before.is_none_or(|before| row > before);
        self.go(path, 0.0, if down { STEP } else { -STEP });
    }

    fn travel(&self, by: i32) {
        {
            let mut tabs = self.tabs.borrow_mut();
            let tab = &mut tabs[self.tab.get()];
            let target = tab.position as i32 + by;
            if target < 0 || target as usize >= tab.past.len() {
                return;
            }
            if by < 0 {
                *self.wanted.borrow_mut() = Some(tab.location().to_string());
            }
            tab.position = target as usize;
        }
        self.load(STEP * by as f32, 0.0, true);
    }

    fn up(&self) {
        let location = self.location();
        if let Some(parent) = self.above(&location) {
            *self.wanted.borrow_mut() = Some(location);
            self.go(&parent, -STEP, 0.0);
        }
    }

    fn open(&self, row: i32) {
        let Some(entry) = usize::try_from(row).ok().and_then(|row| self.items.entry(row)) else {
            return;
        };
        if entry.folder {
            self.go(&entry.path, STEP, 0.0);
        } else if folder::extension(&entry.name) == "lynkotheme" {
            self.apply_theme(&entry.path);
        } else {
            system::open(&entry.path);
        }
    }

    fn apply_theme(&self, path: &str) {
        let added = self.themes.borrow_mut().add(path);
        let Some(window) = self.window.upgrade() else { return };
        match added {
            Ok(i) => {
                self.set_theme(i);
                window.set_painting(true);
            }
            Err(error) => window.set_status(
                format!("{}: {error}", self.say("This theme could not be opened", "No se pudo abrir el tema")).into(),
            ),
        }
    }

    fn set_theme(&self, position: usize) {
        let chosen = self.themes.borrow().list.get(position).map(|theme| (theme.id.clone(), theme.tone.clone()));
        if let Some((id, tone)) = chosen {
            self.change(|settings| {
                settings.theme = id;
                settings.color = tone;
            });
        }
    }

    fn new_tab(&self, location: &str) {
        self.tabs.borrow_mut().push(Tab::new(location));
        self.tab.set(self.tabs.borrow().len() - 1);
        self.load(0.0, STEP, true);
    }

    fn pick_tab(&self, tab: usize) {
        if tab >= self.tabs.borrow().len() || tab == self.tab.get() {
            return;
        }
        let x = if tab > self.tab.get() { STEP } else { -STEP };
        self.tab.set(tab);
        self.load(x, 0.0, true);
    }

    fn close_tab(&self, tab: usize) {
        let count = self.tabs.borrow().len();
        if tab >= count {
            return;
        }
        if count == 1 {
            let _ = slint::quit_event_loop();
            return;
        }
        self.tabs.borrow_mut().remove(tab);
        let active = self.tab.get();
        if tab < active || active == count - 1 {
            self.tab.set(active - 1);
        }
        if tab == active {
            self.load(0.0, -STEP, true);
        } else {
            self.show_frame();
        }
    }

    fn show_system(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let look = window.global::<Look>();
        look.set_motion(system::animations());
        look.set_scale(system::text_scale());
    }

    fn awake(&self) {
        self.show_system();
        std::thread::spawn(|| {
            let drives = system::drives();
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| {
                    if *explorer.drives.borrow() != drives {
                        *explorer.drives.borrow_mut() = drives;
                        explorer.show_frame();
                    }
                });
            });
        });
    }

    fn refresh(&self) {
        *self.drives.borrow_mut() = system::drives();
        self.load(0.0, 0.0, false);
    }

    fn picture_ready(&self, key: Key, picture: Option<Picture>) {
        self.pictures.borrow_mut().put(key.clone(), picture);
        let pixels = self.icon_pixels();
        if key.1 == pixels {
            let rows: Vec<usize> = {
                let (order, entries) = (self.items.order.borrow(), self.items.entries.borrow());
                (0..order.len())
                    .filter(|row| !entries[order[*row]].folder && pictures::key(&entries[order[*row]], pixels).0 == key)
                    .collect()
            };
            for row in rows {
                self.items.notify.row_changed(row);
            }
        }
        if key.1 == 256 {
            if let (Some(window), Some(entry)) = (self.window.upgrade(), self.selected()) {
                window.set_fact_icon(self.file_icon(&entry, 256));
            }
        }
    }
}

fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

trait Frame {
    fn set_title_text(&self, text: &str);
    fn set_dark_title(&self, dark: Option<bool>);
}

impl Frame for slint::Window {
    fn set_title_text(&self, text: &str) {
        use slint::winit_030::WinitWindowAccessor;
        self.with_winit_window(|window| window.set_title(&format!("{text} - Lynko")));
    }

    fn set_dark_title(&self, dark: Option<bool>) {
        use slint::winit_030::{winit::window::Theme, WinitWindowAccessor};
        self.with_winit_window(|window| {
            window.set_theme(dark.map(|dark| if dark { Theme::Dark } else { Theme::Light }));
        });
    }
}

fn known(spanish: bool) -> Vec<Known> {
    [
        ("Desktop", "Escritorio", dirs::desktop_dir(), "desktop"),
        ("Downloads", "Descargas", dirs::download_dir(), "downloads"),
        ("Documents", "Documentos", dirs::document_dir(), "documents"),
        ("Pictures", "Imágenes", dirs::picture_dir(), "pictures"),
        ("Music", "Música", dirs::audio_dir(), "music"),
        ("Videos", "Videos", dirs::video_dir(), "videos"),
    ]
    .into_iter()
    .filter_map(|(english, translated, path, icon)| {
        Some(Known {
            name: if spanish { translated } else { english }.to_string(),
            path: path.filter(|path| path.is_dir())?.to_string_lossy().into_owned(),
            icon,
        })
    })
    .collect()
}

pub fn run() -> Result<(), slint::PlatformError> {
    system::prepare_thread();
    let window = AppWindow::new()?;
    let spanish = system::spanish();
    window.global::<Say>().set_spanish(spanish);
    let start = std::env::args()
        .nth(1)
        .filter(|path| std::path::Path::new(path).is_dir())
        .unwrap_or_else(|| HOME.to_string());
    let items = Rc::new(Items {
        entries: RefCell::default(),
        order: RefCell::default(),
        notify: ModelNotify::default(),
    });
    let explorer = Rc::new(Explorer {
        window: window.as_weak(),
        items: items.clone(),
        settings: RefCell::new(Settings::load()),
        themes: RefCell::new(Themes::load(settings::home().map(|folder| folder.join("themes")), spanish)),
        pictures: RefCell::new(Pictures::start(|key, picture| {
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.picture_ready(key, picture));
            });
        })),
        kinds: RefCell::default(),
        known: known(spanish),
        drives: RefCell::new(system::drives()),
        tabs: RefCell::new(vec![Tab::new(&start)]),
        tab: Cell::new(0),
        turn: Cell::new(0),
        wanted: RefCell::default(),
        dark: Cell::new(false),
        unsaved: Cell::new(false),
        spanish,
    });
    EXPLORER.with(|slot| *slot.borrow_mut() = Some(explorer.clone()));
    window.set_items(Rc::new(Rows(items)).into());
    connect(&window);
    explorer.show_system();
    window.show()?;
    watch(&window);
    explorer.show_look();
    explorer.load(0.0, STEP, true);
    let result = slint::run_event_loop();
    explorer.save();
    EXPLORER.with(|slot| slot.borrow_mut().take());
    result
}

fn watch(window: &AppWindow) {
    use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
    window.window().on_winit_window_event(|_, event| {
        if matches!(event, WindowEvent::Focused(true)) {
            let _ = slint::invoke_from_event_loop(|| {
                current(|explorer| explorer.awake());
            });
        }
        EventResult::Propagate
    });
    #[cfg(windows)]
    window.window().with_winit_window(|window| {
        use slint::winit_030::winit::platform::windows::{CornerPreference, WindowExtWindows};
        window.set_undecorated_shadow(true);
        window.set_corner_preference(CornerPreference::Round);
    });
}

fn connect(window: &AppWindow) {
    fn with(action: impl FnOnce(&Rc<Explorer>)) {
        current(action);
    }
    window.on_pick_tab(|i| with(|e| e.pick_tab(i as usize)));
    window.on_close_tab(|i| with(|e| e.close_tab(i as usize)));
    window.on_new_tab(|| with(|e| e.new_tab(HOME)));
    window.on_visit(|i| with(|e| e.visit(i as usize)));
    window.on_visit_quick(|i| with(|e| e.visit(i as usize + 1)));
    window.on_visit_drive(|i| with(|e| e.visit(i as usize + 2 + e.known.len())));
    window.on_crumb(|i| {
        with(|e| {
            if let Some(path) = e.trail().get(i as usize) {
                e.go(path, -STEP, 0.0);
            }
        })
    });
    window.on_back(|| with(|e| e.travel(-1)));
    window.on_forward(|| with(|e| e.travel(1)));
    window.on_up(|| with(|e| e.up()));
    window.on_refresh(|| with(|e| e.refresh()));
    window.on_open(|i| with(|e| e.open(i)));
    window.on_open_in_tab(|i| {
        with(|e| {
            if let Some(entry) = e.items.entry(i as usize).filter(|entry| entry.folder) {
                e.new_tab(&entry.path);
            }
        })
    });
    window.on_choose(|i| with(|e| e.choose(i)));
    window.on_filtered(|_| with(|e| e.arrange(false)));
    window.on_set_view(|i| {
        with(|e| {
            e.pictures.borrow_mut().forget_waiting();
            e.change(|settings| settings.view = i);
            if let Some(window) = e.window.upgrade() {
                window.invoke_enter(0.0, STEP);
            }
        })
    });
    window.on_set_sort(|i| {
        with(|e| {
            e.change(|settings| settings.sort = i);
            e.arrange(false);
        })
    });
    window.on_set_descending(|on| {
        with(|e| {
            e.change(|settings| settings.descending = on);
            e.arrange(false);
        })
    });
    window.on_toggle_details(|| with(|e| e.change(|settings| settings.details = !settings.details)));
    window.on_set_appearance(|i| {
        with(|e| {
            let name = ["light", "dark", "system"][i.clamp(0, 2) as usize];
            e.change(|settings| settings.appearance = name.to_string());
        })
    });
    window.on_set_tone(|i| {
        with(|e| {
            if let Some((id, ..)) = theme::PRESETS.get(i as usize) {
                e.change(|settings| settings.color = id.to_string());
            }
        })
    });
    window.on_set_hue(|hue| with(|e| e.change(|settings| settings.color = format!("hue:{hue:.0}"))));
    window.on_set_theme(|i| with(|e| e.set_theme(i as usize)));
    window.on_set_program_icons(|on| with(|e| e.change(|settings| settings.program_icons = on)));
    window.on_set_folder_tone(|i| {
        with(|e| {
            let Some(entry) = e.selected().filter(|entry| entry.folder) else { return };
            e.change(|settings| {
                match usize::try_from(i).ok().and_then(|i| theme::PRESETS.get(i)) {
                    Some((id, ..)) => settings.folder_colors.insert(entry.path, id.to_string()),
                    None => settings.folder_colors.remove(&entry.path),
                };
            });
        })
    });
    window.on_copy_path(|| {
        with(|e| {
            let path = e.selected().map_or_else(|| e.location(), |entry| entry.path);
            if let Ok(mut clipboard) = arboard::Clipboard::new() {
                let _ = clipboard.set_text(path);
            }
        })
    });
    window.on_terminal(|| {
        with(|e| {
            let folder = e.selected().filter(|entry| entry.folder).map_or_else(|| e.location(), |entry| entry.path);
            system::open_terminal(&folder);
        })
    });
    window.on_system_changed(|| with(|e| e.show_look()));
}

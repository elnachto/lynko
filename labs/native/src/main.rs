#![cfg_attr(windows, windows_subsystem = "windows")]

mod trace;

use lab_shared::{Entry, Meter, Place};
use slint::{Image, Model, ModelNotify, ModelTracker, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

slint::include_modules!();

const STEP: f32 = 24.0;

struct Icons {
    theme: HashMap<String, Image>,
    programs: RefCell<HashMap<String, Image>>,
    shell: bool,
}

impl Icons {
    fn load() -> Self {
        let theme = lab_shared::theme_icons()
            .into_iter()
            .filter_map(|(name, drawing)| {
                Some((name, Image::load_from_svg_data(drawing.as_bytes()).ok()?))
            })
            .collect();
        Self {
            theme,
            programs: RefCell::default(),
            shell: !lab_shared::flag("--no-icons"),
        }
    }

    fn named(&self, name: &str) -> Image {
        self.theme.get(name).cloned().unwrap_or_default()
    }

    fn of(&self, entry: &Entry) -> Image {
        if entry.folder {
            return self.named("folder");
        }
        let extension = lab_shared::extension(&entry.name);
        if let Some(icon) = self.programs.borrow().get(&extension) {
            return icon.clone();
        }
        let icon = match self.shell.then(|| lab_shared::program_icon(&extension)).flatten() {
            Some(picture) => Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                &picture.rgba,
                picture.width,
                picture.height,
            )),
            None => self.named("text"),
        };
        self.programs.borrow_mut().insert(extension, icon.clone());
        icon
    }
}

struct Rows {
    entries: RefCell<Vec<Entry>>,
    icons: Rc<Icons>,
    notify: ModelNotify,
}

impl Model for Rows {
    type Data = Row;

    fn row_count(&self) -> usize {
        self.entries.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<Row> {
        let entries = self.entries.borrow();
        let entry = entries.get(row)?;
        Some(Row {
            name: entry.name.as_str().into(),
            icon: self.icons.of(entry),
            modified: entry.modified.as_str().into(),
            kind: entry.kind.as_str().into(),
            size: entry.size.as_str().into(),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

struct Explorer {
    window: slint::Weak<AppWindow>,
    places: Vec<Place>,
    rows: Rc<Rows>,
    location: RefCell<String>,
    history: RefCell<Vec<String>>,
}

impl Explorer {
    fn show(&self, path: &str, x: f32, y: f32) {
        let Some(window) = self.window.upgrade() else { return };
        let (entries, status) = match lab_shared::list(path) {
            Ok(entries) => {
                let status = format!("{} items", entries.len());
                (entries, status)
            }
            Err(error) => (Vec::new(), error.to_string()),
        };
        *self.rows.entries.borrow_mut() = entries;
        self.rows.notify.reset();
        *self.location.borrow_mut() = path.to_string();
        let current = self.places.iter().position(|place| place.path == path);
        window.set_current(current.map_or(-1, |i| i as i32));
        window.set_location(path.into());
        window.set_status(status.into());
        window.set_can_back(!self.history.borrow().is_empty());
        window.set_can_up(lab_shared::parent(path).is_some());
        window.invoke_enter(x, y);
    }

    fn go(&self, path: &str, x: f32, y: f32) {
        let previous = self.location.borrow().clone();
        if previous == path {
            return;
        }
        if !previous.is_empty() {
            self.history.borrow_mut().push(previous);
        }
        self.show(path, x, y);
    }

    fn visit(&self, index: usize) {
        let Some(place) = self.places.get(index) else { return };
        let here = self.location.borrow().clone();
        let before = self.places.iter().position(|place| place.path == here);
        let down = before.is_none_or(|before| index > before);
        self.go(&place.path, 0.0, if down { STEP } else { -STEP });
    }

    fn open(&self, index: usize) {
        let Some(entry) = self.rows.entries.borrow().get(index).cloned() else { return };
        if entry.folder {
            self.go(&entry.path, STEP, 0.0);
        } else {
            lab_shared::open_file(&entry.path);
        }
    }

    fn back(&self) {
        let previous = self.history.borrow_mut().pop();
        if let Some(previous) = previous {
            self.show(&previous, -STEP, 0.0);
        }
    }

    fn up(&self) {
        let parent = lab_shared::parent(&self.location.borrow());
        if let Some(parent) = parent {
            self.go(&parent, -STEP, 0.0);
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    lab_shared::quit_with_parent();
    let renderer = if lab_shared::flag("--gpu") { "femtovg" } else { "software" };
    let mut backend = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(renderer.into());
    if lab_shared::flag("--trace") {
        backend = backend.with_winit_custom_application_handler(trace::Trace::start());
    }
    backend.select()?;
    let window = AppWindow::new()?;
    window.set_motion(lab_shared::animations_enabled());
    let icons = Rc::new(Icons::load());
    let places = lab_shared::places();
    let sides: Vec<Side> = places
        .iter()
        .map(|place| Side {
            name: place.name.as_str().into(),
            icon: icons.named(place.icon),
            drive: place.drive,
        })
        .collect();
    window.set_places(Rc::new(VecModel::from(sides)).into());
    let rows = Rc::new(Rows {
        entries: RefCell::default(),
        icons,
        notify: ModelNotify::default(),
    });
    window.set_rows(rows.clone().into());
    let explorer = Rc::new(Explorer {
        window: window.as_weak(),
        places,
        rows,
        location: RefCell::default(),
        history: RefCell::default(),
    });
    window.on_visit({
        let explorer = explorer.clone();
        move |i| explorer.visit(i as usize)
    });
    window.on_open({
        let explorer = explorer.clone();
        move |i| explorer.open(i as usize)
    });
    window.on_back({
        let explorer = explorer.clone();
        move || explorer.back()
    });
    window.on_up({
        let explorer = explorer.clone();
        move || explorer.up()
    });
    explorer.visit(0);
    let test = lab_shared::testing().then(|| Test::start(&window, explorer.clone()));
    let result = window.run();
    drop(test);
    result
}

struct Test {
    _timer: Rc<Timer>,
}

impl Test {
    fn start(window: &AppWindow, explorer: Rc<Explorer>) -> Self {
        let meter = Rc::new(RefCell::new(Meter::default()));
        let asked: Rc<Cell<Option<Instant>>> = Rc::default();
        let opened: Rc<RefCell<Vec<f64>>> = Rc::default();
        let seen = Rc::new(Cell::new(0));
        window.set_metering(true);
        window.on_frame({
            let (meter, asked, opened, seen) = (meter.clone(), asked.clone(), opened.clone(), seen.clone());
            move || {
                seen.set(seen.get() + 1);
                if seen.get() == 2 {
                    lab_shared::report("ready");
                }
                if let Some(start) = asked.take() {
                    opened.borrow_mut().push(start.elapsed().as_secs_f64() * 1000.0);
                }
                meter.borrow_mut().frame();
            }
        });
        let timer = Rc::new(Timer::default());
        let own = Rc::downgrade(&timer);
        let weak = window.as_weak();
        let tick = Cell::new(0u32);
        timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let Some(window) = weak.upgrade() else { return };
            let now = tick.get();
            tick.set(now + 1);
            match now {
                0..=59 => {
                    if now == 59 {
                        meter.borrow_mut().finish("warmup");
                    }
                }
                60..=1259 if (now - 60) % 40 == 0 => {
                    asked.set(Some(Instant::now()));
                    let turn = ((now - 60) / 40) as usize;
                    explorer.visit(turn % explorer.places.len().min(6));
                }
                1260 => {
                    meter.borrow_mut().finish("switch");
                    opened.borrow_mut().remove(0);
                    lab_shared::report(&lab_shared::summary("open", &mut opened.borrow_mut()));
                    opened.borrow_mut().clear();
                    asked.set(Some(Instant::now()));
                    explorer.go(&lab_shared::big_folder(), STEP, 0.0);
                }
                1300 => {
                    lab_shared::report(&lab_shared::summary("big", &mut opened.borrow_mut()));
                    meter.borrow_mut().finish("bigenter");
                }
                1301..=1500 => window.set_scroll(window.get_scroll() - 60.0),
                1501 => {
                    meter.borrow_mut().finish("scroll");
                    window.set_metering(false);
                    explorer.visit(0);
                }
                1560 => {
                    lab_shared::report("settled");
                    if let Some(timer) = own.upgrade() {
                        timer.stop();
                    }
                }
                _ => {}
            }
        });
        Self { _timer: timer }
    }
}

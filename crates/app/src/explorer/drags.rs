use super::{current, virtual_place, Explorer, DELETED};
use crate::folder;
use crate::system::{self, Held};
use crate::work::{self, Job};
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const NOTHING: u32 = 0;
pub const COPY: u32 = 1;
pub const MOVE: u32 = 2;
const PEEK: Duration = Duration::from_millis(700);

#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Spot {
    #[default]
    Nowhere,
    Here,
    Row(usize),
    Place(usize),
    Tab(i32),
    Crumb(usize),
    Quick(usize),
    Card(usize),
}

impl Spot {
    fn parts(self) -> (i32, i32) {
        match self {
            Spot::Nowhere => (0, -1),
            Spot::Here => (1, -1),
            Spot::Row(i) => (2, i as i32),
            Spot::Place(i) => (3, i as i32),
            Spot::Tab(id) => (4, id),
            Spot::Crumb(i) => (5, i as i32),
            Spot::Quick(i) => (6, i as i32),
            Spot::Card(i) => (7, i as i32),
        }
    }
}

#[derive(Default)]
pub struct Dragging {
    own: Option<Arc<Vec<String>>>,
    shown: Option<(Spot, u32)>,
    peeking: Option<(i32, Instant)>,
}

fn root(path: &str) -> String {
    match path.strip_prefix("\\\\") {
        Some(share) => share.split('\\').take(2).collect::<Vec<_>>().join("\\"),
        None if path.starts_with('/') => "/".to_string(),
        None => path.chars().take(2).collect(),
    }
    .to_lowercase()
}

fn decide(paths: &[String], target: &str, held: &Held) -> u32 {
    let same = |a: &str, b: &str| a.trim_end_matches(['\\', '/']).eq_ignore_ascii_case(b.trim_end_matches(['\\', '/']));
    if paths.is_empty() || target.is_empty() {
        return NOTHING;
    }
    if target == DELETED {
        return held.allowed & MOVE;
    }
    if target.starts_with(':') || work::inside_itself(paths, target) {
        return NOTHING;
    }
    let wanted = match (held.control, held.shift) {
        (true, false) => COPY,
        (false, true) => MOVE,
        _ if paths.iter().all(|path| root(path) == root(target)) => MOVE,
        _ => COPY,
    };
    let already = paths.iter().all(|path| folder::outer(path).is_some_and(|outer| same(&outer, target)));
    if wanted == MOVE && already {
        return NOTHING;
    }
    match (held.allowed & wanted, held.control || held.shift) {
        (0, false) => held.allowed & (COPY | MOVE),
        (effect, _) => effect,
    }
}

impl Explorer {
    fn spot(&self, x: f32, y: f32) -> Spot {
        let Some(window) = self.window.upgrade() else { return Spot::Nowhere };
        let over = window.get_over_index();
        match window.get_over_kind() {
            5 if over >= 0 => return Spot::Crumb(over as usize),
            6 if over >= 0 => return Spot::Quick(over as usize),
            7 if over >= 0 => return Spot::Card(over as usize),
            _ => {}
        }
        if y < 40.0 {
            let tab = (x - 54.0) / window.get_tab_wide().max(1.0);
            let row = if tab < 0.0 { None } else { self.strip.row_data(tab as usize) };
            return row.filter(|tab| !tab.closing).map_or(Spot::Nowhere, |tab| Spot::Tab(tab.id));
        }
        if window.invoke_over_side(x, y) {
            let down = y - window.get_side_top();
            let row = window.get_row_height();
            let places = window.get_places();
            let found = places.iter().enumerate().find(|(i, place)| {
                let top = *i as f32 * row + place.section as f32 * 21.0;
                (top..top + row).contains(&down)
            });
            return found.map_or(Spot::Nowhere, |(i, _)| Spot::Place(i));
        }
        if !window.invoke_over_list(x, y) {
            return Spot::Nowhere;
        }
        let row = usize::try_from(window.invoke_over_row(x, y)).ok();
        match row.filter(|row| self.items.entry(*row).is_some_and(|entry| entry.folder && self.mode() != 1)) {
            Some(row) => Spot::Row(row),
            None => Spot::Here,
        }
    }

    fn spot_path(&self, spot: Spot) -> Option<String> {
        match spot {
            Spot::Nowhere => None,
            Spot::Here => Some(self.location()),
            Spot::Row(row) => self.items.entry(row).map(|entry| entry.path),
            Spot::Place(row) => self.sidebar().get(row).cloned(),
            Spot::Tab(id) => {
                let tab = self.position_of(id)?;
                Some(self.tabs.borrow()[tab].location().to_string())
            }
            Spot::Crumb(i) => self.trail().get(i).cloned(),
            Spot::Quick(i) => self.known.get(i).map(|known| known.path.clone()),
            Spot::Card(i) => self.drives.borrow().get(i).map(|drive| drive.path.clone()),
        }
    }

    pub(super) fn start_drag(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let paths = self.marked_list();
        if self.mode() == 1 || paths.is_empty() || self.naming.borrow().is_some() {
            return;
        }
        let paths = Arc::new(paths);
        self.dragging.borrow_mut().own = Some(paths.clone());
        window.set_dragging(true);
        let allowed = if paths.iter().any(|path| work::protected(path)) { COPY } else { COPY | MOVE };
        let owner = self.owner();
        slint::Timer::single_shot(Duration::ZERO, move || {
            let begun = system::begin_drag(&paths, allowed, owner, || {
                let _ = slint::invoke_from_event_loop(|| {
                    current(|explorer| explorer.end_drag());
                });
            });
            if begun {
                current(|explorer| {
                    if let Some(window) = explorer.window.upgrade() {
                        window.window().dispatch_event(WindowEvent::PointerReleased {
                            position: LogicalPosition::new(-10.0, -10.0),
                            button: PointerEventButton::Left,
                        });
                    }
                });
            }
        });
    }

    fn end_drag(&self) {
        {
            let dragging = self.dragging.borrow();
            if dragging.own.is_none() && dragging.shown.is_none() {
                return;
            }
        }
        self.show_drop(Spot::Nowhere, NOTHING);
        *self.dragging.borrow_mut() = Dragging::default();
        if let Some(window) = self.window.upgrade() {
            window.set_dragging(false);
        }
        self.show_facts();
        if !virtual_place(&self.location()) && self.watch.borrow().is_none() {
            self.load(0.0, 0.0, false);
        }
    }

    fn show_drop(&self, spot: Spot, effect: u32) {
        if self.dragging.borrow_mut().shown.replace((spot, effect)) == Some((spot, effect)) {
            return;
        }
        let Some(window) = self.window.upgrade() else { return };
        let (kind, index) = if effect == NOTHING { (0, -1) } else { spot.parts() };
        window.set_drop_kind(kind);
        window.set_drop_index(index);
        let Some(target) = self.spot_path(spot).filter(|_| effect != NOTHING) else {
            return self.show_facts();
        };
        let name = self.folder_name(&target);
        self.tell(match (target == DELETED, effect) {
            (true, _) => self.say("Send to the Recycle Bin", "Enviar a la Papelera"),
            (_, COPY) => self.say(&format!("Copy to {name}"), &format!("Copiar a {name}")),
            _ => self.say(&format!("Move to {name}"), &format!("Mover a {name}")),
        });
    }

    fn peek(&self, spot: Spot) {
        let Spot::Tab(id) = spot else {
            self.dragging.borrow_mut().peeking = None;
            return;
        };
        let waited = {
            let mut dragging = self.dragging.borrow_mut();
            match dragging.peeking {
                Some((before, since)) if before == id => since.elapsed(),
                _ => {
                    dragging.peeking = Some((id, Instant::now()));
                    Duration::ZERO
                }
            }
        };
        if waited > PEEK {
            if let Some(tab) = self.position_of(id) {
                self.pick_tab(tab);
            }
        }
    }

    pub(super) fn drag_over(&self, paths: &[String], x: f32, y: f32, held: &Held) -> u32 {
        if let Some(window) = self.window.upgrade() {
            if window.invoke_over_list(x, y) {
                window.invoke_drag_scroll(y);
            }
        }
        let spot = self.spot(x, y);
        self.peek(spot);
        let effect = self.spot_path(spot).map_or(NOTHING, |target| decide(paths, &target, held));
        self.show_drop(spot, effect);
        effect
    }

    pub(super) fn drag_left(&self) {
        self.show_drop(Spot::Nowhere, NOTHING);
        self.dragging.borrow_mut().peeking = None;
    }

    pub(super) fn dropped(&self, paths: Vec<String>, x: f32, y: f32, held: &Held) {
        let spot = self.spot(x, y);
        let target = self.spot_path(spot);
        self.end_drag();
        let Some(target) = target else { return };
        let effect = decide(&paths, &target, held);
        if effect == NOTHING {
            if work::inside_itself(&paths, &target) && matches!(spot, Spot::Place(_) | Spot::Tab(_) | Spot::Crumb(_)) {
                self.tell(self.say(
                    "A folder cannot go inside itself",
                    "Una carpeta no puede ir dentro de sí misma",
                ));
            }
            return;
        }
        if effect == MOVE && self.guarded(&paths) {
            return;
        }
        self.run(
            match (target == DELETED, effect) {
                (true, _) => Job::Delete { paths, forever: false },
                (_, COPY) => Job::Copy { paths, to: target },
                _ => Job::Move { paths, to: target },
            },
            false,
        );
    }

    pub(super) fn drag_inside(&self, x: f32, y: f32, held: &Held) {
        let own = self.dragging.borrow().own.clone();
        if let Some(paths) = own {
            self.drag_over(&paths, x, y, held);
        }
    }

    pub(super) fn drop_inside(&self, x: f32, y: f32, held: &Held) {
        let own = self.dragging.borrow_mut().own.take();
        if let Some(paths) = own {
            self.dropped(paths.to_vec(), x, y, held);
        }
    }

    pub(super) fn accept_drags(&self) {
        let owner = self.owner();
        if owner == 0 || self.accepting.replace(true) {
            return;
        }
        system::accept_drags(owner, |visit| {
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.visited(visit));
            });
        });
    }

    fn visited(&self, visit: system::Visit) {
        let Some(window) = self.window.upgrade() else { return };
        let scale = window.window().scale_factor();
        match visit {
            system::Visit::Over { paths, x, y, held } => {
                let position = LogicalPosition::new(x as f32 / scale, y as f32 / scale);
                window.set_dragging(true);
                window.window().dispatch_event(WindowEvent::PointerMoved { position });
                system::drag_heard();
                system::answer_drag(self.drag_over(&paths, position.x, position.y, &held));
            }
            system::Visit::Drop { paths, x, y, held } => {
                self.dropped(paths.to_vec(), x as f32 / scale, y as f32 / scale, &held);
                window.window().dispatch_event(WindowEvent::PointerExited);
            }
            system::Visit::Leave => {
                self.drag_left();
                if self.dragging.borrow().own.is_none() {
                    window.set_dragging(false);
                }
                window.window().dispatch_event(WindowEvent::PointerExited);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(control: bool, shift: bool, allowed: u32) -> Held {
        Held { control, shift, allowed }
    }

    #[test]
    fn decides_like_windows_does() {
        let paths = ["C:\\Users\\me\\a.txt".to_string()];
        let free = held(false, false, COPY | MOVE);
        assert_eq!(decide(&paths, "C:\\Users\\me\\Docs", &free), MOVE);
        assert_eq!(decide(&paths, "D:\\", &free), COPY);
        assert_eq!(decide(&paths, "D:\\", &held(false, true, 3)), MOVE);
        assert_eq!(decide(&paths, "C:\\Docs", &held(true, false, 3)), COPY);
        assert_eq!(decide(&paths, "C:\\Docs", &held(false, false, COPY)), COPY);
        assert_eq!(decide(&paths, "C:\\Docs", &held(false, true, COPY)), NOTHING);
        assert_eq!(decide(&paths, DELETED, &free), MOVE);
    }

    #[test]
    fn some_places_take_nothing() {
        let paths = ["C:\\Users\\me\\Trip".to_string()];
        let free = held(false, false, COPY | MOVE);
        for target in ["", ":computer", ":space", "c:\\users\\me\\", "C:\\Users\\me\\Trip", "C:\\Users\\me\\Trip\\1"] {
            assert_eq!(decide(&paths, target, &free), NOTHING, "{target}");
        }
        assert_eq!(decide(&paths, "C:\\Users\\me", &held(true, false, 3)), COPY);
        assert_eq!(decide(&[], "D:\\", &free), NOTHING);
        assert_ne!(root("\\\\pc\\one\\a"), root("\\\\pc\\two\\a"));
    }
}

use super::{current, model, sync_child_look, to_image, window_hwnd, Explorer};
use crate::settings::WindowPos;
use crate::system::{self, Holder};
use crate::work::{name_of, Job};
use crate::{HolderRow, InUseWindow, Look, Say};
use slint::ComponentHandle;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MOST_LOOKED: usize = 2500;
const LONGEST_LOOK: Duration = Duration::from_millis(300);
const LOOK_AGAIN: Duration = Duration::from_millis(700);
const BREATH: Duration = Duration::from_millis(400);
const PATIENCE: Duration = Duration::from_secs(4);
const PLACE: &str = "in-use";
const MOST_SHOWN: usize = 6;
const MOST_HELD: usize = 50;

pub struct Found {
    held: Vec<String>,
    holders: Vec<Holder>,
    erasing: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Asked {
    At(Instant),
    Refused,
}

pub struct Holding {
    window: InUseWindow,
    job: Job,
    undoing: bool,
    found: Found,
    asked: HashMap<(u32, u64), Asked>,
    tried: bool,
    stop: Arc<AtomicBool>,
}

fn touched(job: &Job) -> Option<(Vec<&str>, bool)> {
    match job {
        Job::Delete { paths, .. } => Some((paths.iter().map(String::as_str).collect(), true)),
        Job::Move { paths, .. } => Some((paths.iter().map(String::as_str).collect(), false)),
        Job::Rename { path, .. } => Some((vec![path], false)),
        Job::RenameMany(pairs) => Some((pairs.iter().map(|(path, _)| path.as_str()).collect(), false)),
        Job::Return(changes) => Some((changes.iter().map(|change| change.to.as_str()).collect(), false)),
        _ => None,
    }
}

fn held_ones(paths: &[&str], erasing: bool) -> Vec<String> {
    let since = Instant::now();
    let mut waiting: Vec<String> = paths.iter().rev().filter(|path| system::near(path)).map(|path| path.to_string()).collect();
    let (mut seen, mut held) = (0, Vec::new());
    while let Some(path) = waiting.pop() {
        seen += 1;
        if seen > MOST_LOOKED || since.elapsed() > LONGEST_LOOK || held.len() >= MOST_HELD {
            break;
        }
        if system::held(&path, erasing) {
            held.push(path.clone());
        }
        let inside = std::fs::symlink_metadata(&path).is_ok_and(|data| data.is_dir());
        if let Some(items) = inside.then(|| std::fs::read_dir(&path).ok()).flatten() {
            waiting.extend(items.flatten().take(MOST_LOOKED).map(|item| item.path().to_string_lossy().into_owned()));
        }
    }
    held
}

pub(super) fn look_twice(job: &Job) -> Option<Found> {
    look(job)?;
    let _ = slint::invoke_from_event_loop(|| {
        current(|explorer| {
            explorer.clear_details_preview();
            explorer.close_quick_look();
        });
    });
    std::thread::sleep(BREATH);
    look(job)
}

fn look(job: &Job) -> Option<Found> {
    let (paths, erasing) = touched(job)?;
    let mut held = held_ones(&paths, erasing);
    held.retain(|path| !system::ours_alone(path));
    if held.is_empty() {
        return None;
    }
    let holders = system::holders(&held, system::spanish());
    Some(Found { held, holders, erasing })
}

fn check(held: &[String], erasing: bool, spanish: bool, stop: &Arc<AtomicBool>, asked: bool) {
    let still: Vec<String> = held.iter().filter(|path| system::held(path, erasing)).cloned().collect();
    let holders = if still.is_empty() { Vec::new() } else { system::holders(&still, spanish) };
    let stop = Arc::clone(stop);
    let _ = slint::invoke_from_event_loop(move || {
        current(|explorer| {
            if !stop.load(Ordering::Relaxed) {
                explorer.still_held(still, holders, asked);
            }
        });
    });
}

fn step(asked: Option<&Asked>) -> i32 {
    match asked {
        None => 0,
        Some(Asked::At(when)) if when.elapsed() < PATIENCE => 1,
        Some(_) => 2,
    }
}

impl Explorer {
    pub(super) fn show_holding(&self, job: Job, undoing: bool, found: Found) {
        self.worked();
        let Some(main) = self.window.upgrade() else { return };
        self.close_holding();
        let Ok(window) = InUseWindow::new() else { return };
        sync_child_look(&main, &window.global::<Look>(), &window.global::<Say>());
        window.on_close_program(|row| {
            current(|explorer| explorer.close_holder(row as usize));
        });
        window.on_cancel(|| {
            let _ = slint::invoke_from_event_loop(|| {
                current(|explorer| {
                    explorer.close_holding();
                    explorer.tell(explorer.say("Cancelled", "Cancelado"));
                });
            });
        });
        window.on_retry(|| {
            let _ = slint::invoke_from_event_loop(|| {
                current(|explorer| explorer.retry_holding());
            });
        });
        window.on_go_on(|| {
            let _ = slint::invoke_from_event_loop(|| {
                current(|explorer| explorer.resume_holding());
            });
        });
        window.window().on_close_requested(|| {
            let _ = slint::invoke_from_event_loop(|| {
                current(|explorer| explorer.close_holding());
            });
            slint::CloseRequestResponse::KeepWindowShown
        });
        let stop = Arc::new(AtomicBool::new(false));
        let (held, erasing) = (found.held.clone(), found.erasing);
        *self.holding.borrow_mut() = Some(Holding {
            window: window.clone_strong(),
            job,
            undoing,
            found,
            asked: HashMap::new(),
            tried: false,
            stop: Arc::clone(&stop),
        });
        self.show_holders();
        if window.show().is_err() {
            return self.close_holding();
        }
        let hwnd = window_hwnd(window.window());
        system::set_window_owner(hwnd, self.owner());
        self.place_child_window(hwnd, PLACE, 0);
        let spanish = self.spanish;
        std::thread::spawn(move || loop {
            std::thread::sleep(LOOK_AGAIN);
            if stop.load(Ordering::Relaxed) {
                return;
            }
            check(&held, erasing, spanish, &stop, false);
        });
    }

    fn retry_holding(&self) {
        let (held, erasing, stop) = {
            let holding = self.holding.borrow();
            let Some(holding) = holding.as_ref() else { return };
            holding.window.set_checking(true);
            (holding.found.held.clone(), holding.found.erasing, Arc::clone(&holding.stop))
        };
        let spanish = self.spanish;
        std::thread::spawn(move || {
            std::thread::sleep(BREATH);
            check(&held, erasing, spanish, &stop, true);
        });
    }

    fn still_held(&self, held: Vec<String>, holders: Vec<Holder>, asked: bool) {
        if let Some(holding) = self.holding.borrow_mut().as_mut() {
            holding.window.set_free(held.is_empty());
            holding.tried = !held.is_empty() && (asked || holding.tried);
            if asked {
                holding.window.set_checking(false);
            }
            if !held.is_empty() {
                holding.found.held = held;
            }
            holding.found.holders = holders;
        }
        self.show_holders();
    }

    fn show_holders(&self) {
        let holding = self.holding.borrow();
        let Some(holding) = holding.as_ref() else { return };
        let found = &holding.found;
        let first = found.held.first().map(|path| name_of(path)).unwrap_or_default();
        let name = match found.held.len() {
            0 | 1 => first,
            many => self.say(&format!("{first} and {} more", many - 1), &format!("{first} y {} más", many - 1)),
        };
        holding.window.set_item_name(name.into());
        holding.window.set_action(self.go_on_words(&holding.job, holding.undoing).into());
        let free = holding.window.get_free();
        let shown = &found.holders[..found.holders.len().min(MOST_SHOWN)];
        holding.window.set_note(
            match (found.holders.len(), shown.iter().any(|holder| holder.closes)) {
                _ if free => self.say(
                    "Nothing is using it now. It is still where it was",
                    "Ya nadie lo usa. Sigue donde estaba",
                ),
                (1.., true) if holding.tried => self.say("It is still open here", "Todavía está abierto aquí"),
                (0, _) => self.say(
                    "Another program has it open, and Windows does not say which",
                    "Otro programa lo tiene abierto, Windows no dice cuál",
                ),
                (1, true) => self.say("This program has it open", "Este programa lo tiene abierto"),
                (_, true) => self.say("These programs have it open", "Estos programas lo tienen abierto"),
                _ => self.say("Windows itself is using it", "Lo usa una parte de Windows"),
            }
            .into(),
        );
        let steps: Vec<i32> =
            shown.iter().map(|holder| step(holding.asked.get(&(holder.process, holder.started)))).collect();
        holding.window.set_forcing(shown.iter().zip(&steps).any(|(holder, step)| holder.closes && *step == 2));
        let pixels = self.slot_pixels(24.0, true);
        let rows = shown
            .iter()
            .zip(steps)
            .map(|(holder, step)| {
                let icon = self.holder_icon(&holder.program, pixels);
                HolderRow {
                    name: holder.name.as_str().into(),
                    drawn: icon.is_some(),
                    icon: icon.unwrap_or_default(),
                    closes: holder.closes,
                    step,
                }
            })
            .collect();
        holding.window.set_rows(model(rows));
    }

    fn close_holder(&self, row: usize) {
        {
            let mut holding = self.holding.borrow_mut();
            let Some(holding) = holding.as_mut() else { return };
            let Some(holder) = holding.found.holders.get(row).cloned() else { return };
            let who = (holder.process, holder.started);
            let forced = step(holding.asked.get(&who)) == 2;
            holding.asked.insert(who, Asked::At(Instant::now()));
            std::thread::spawn(move || {
                let heard = if forced { system::force_close(&holder) } else { system::ask_to_close(&holder) };
                if !heard {
                    let _ = slint::invoke_from_event_loop(move || {
                        current(|explorer| explorer.holder_refused(who));
                    });
                }
            });
        }
        self.show_holders();
    }

    fn holder_refused(&self, who: (u32, u64)) {
        if let Some(holding) = self.holding.borrow_mut().as_mut() {
            holding.asked.insert(who, Asked::Refused);
        }
        self.show_holders();
    }

    fn go_on_words(&self, job: &Job, undoing: bool) -> String {
        match job {
            _ if undoing => self.say("Undo", "Deshacer"),
            Job::Delete { .. } => self.say("Delete", "Borrar"),
            Job::Move { .. } => self.say("Move", "Mover"),
            Job::Rename { .. } | Job::RenameMany(_) => self.say("Rename", "Renombrar"),
            _ => self.say("Continue", "Continuar"),
        }
    }

    fn resume_holding(&self) {
        if let Some(holding) = self.take_holding() {
            self.run_by_system(holding.job, holding.undoing);
        }
    }

    pub(super) fn close_holding(&self) {
        self.take_holding();
    }

    fn take_holding(&self) -> Option<Holding> {
        let holding = self.holding.borrow_mut().take()?;
        holding.stop.store(true, Ordering::Relaxed);
        if let Some((x, y, _, _)) = system::window_rect(window_hwnd(holding.window.window())) {
            self.settings.borrow_mut().window_positions.insert(PLACE.to_string(), WindowPos { x, y });
            self.save_soon();
        }
        let _ = holding.window.hide();
        Some(holding)
    }

    fn holder_icon(&self, program: &str, pixels: u32) -> Option<slint::Image> {
        if program.is_empty() {
            return None;
        }
        let key = (program.to_string(), pixels);
        if let Some(known) = self.holder_icons.borrow().get(&key) {
            return known.clone();
        }
        self.holder_icons.borrow_mut().insert(key.clone(), None);
        std::thread::spawn(move || {
            system::prepare_thread();
            let Some(picture) = system::picture(&key.0, key.1, false) else { return };
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| {
                    explorer.holder_icons.borrow_mut().insert(key, Some(to_image(picture)));
                    explorer.show_holders();
                });
            });
        });
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_inside_folders_but_not_at_copies() {
        let lab = std::env::temp_dir().join(format!("lynko-held-{}", std::process::id()));
        std::fs::create_dir_all(lab.join("Trip/day")).unwrap();
        std::fs::write(lab.join("Trip/day/notes.txt"), b"x").unwrap();
        let folder = lab.join("Trip").to_string_lossy().into_owned();
        let delete = Job::Delete { paths: vec![folder.clone()], forever: false };
        if cfg!(not(windows)) {
            assert!(look(&delete).is_none());
            std::fs::write(lab.join("Trip/day/notes.txt.held"), "Word\n*System").unwrap();
            let found = look(&delete).unwrap();
            assert!(found.held.len() == 1 && found.held[0].ends_with("notes.txt"));
            assert_eq!(found.holders.iter().map(|holder| holder.closes).collect::<Vec<_>>(), [true, false]);
            assert!(look(&Job::Copy { paths: vec![folder], to: lab.to_string_lossy().into_owned() }).is_none());
        }
        std::fs::remove_dir_all(lab).unwrap();
    }

    #[test]
    fn offers_force_only_after_waiting() {
        assert_eq!(step(None), 0);
        assert_eq!(step(Some(&Asked::At(Instant::now()))), 1);
        assert_eq!(step(Some(&Asked::Refused)), 2);
    }
}

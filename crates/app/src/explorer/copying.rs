use super::{format_elapsed, model, window_hwnd, current, Explorer, ExtractDialogState};
use crate::archive::{JobControl, ZipProgress};
use crate::copies::{self, Failure, Held, Reason, Report, Step, Teller};
use crate::extract::ConflictChoice;
use crate::folder;
use crate::system;
use crate::work::{key, name_of, Change, Job, Outcome};
use crate::CopyProblem;
use slint::ComponentHandle;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PATIENCE: Duration = Duration::from_millis(600);
const SETTLE: Duration = Duration::from_secs(4);
const MOST_SHOWN: usize = 500;

pub struct Copying {
    paths: Vec<String>,
    to: String,
    control: Arc<JobControl>,
    check: Arc<AtomicBool>,
    step: Step,
    held: Held,
    failures: Vec<Failure>,
    checked: bool,
    items: usize,
    bytes: u64,
}

struct Voice {
    id: u64,
    control: Arc<JobControl>,
}

static ASKING: Mutex<()> = Mutex::new(());

fn back(action: impl FnOnce(&std::rc::Rc<Explorer>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        current(action);
    });
}

impl Teller for Voice {
    fn step(&self, step: Step) {
        let id = self.id;
        back(move |explorer| explorer.copy_step(id, step));
    }

    fn held(&self, held: Held) {
        let id = self.id;
        back(move |explorer| explorer.copy_held(id, held));
    }

    fn clash(&self, name: &str, folder: bool) -> (ConflictChoice, bool) {
        let _only = ASKING.lock();
        let (answer, answered) = channel();
        let (id, name) = (self.id, name.to_string());
        back(move |explorer| explorer.ask_copy(id, name, folder, answer));
        loop {
            match answered.recv_timeout(Duration::from_millis(200)) {
                Ok(choice) => {
                    back(move |explorer| explorer.copy_went_on(id));
                    return choice;
                }
                Err(RecvTimeoutError::Timeout) if !self.control.is_cancelled() => {}
                Err(_) => return (ConflictChoice::Cancel, false),
            }
        }
    }
}

impl Explorer {
    pub(super) fn copy_files(&self, paths: Vec<String>, to: String) {
        let id = self.next_job();
        let control = JobControl::new();
        let check = Arc::new(AtomicBool::new(self.settings.borrow().verify_copies));
        self.copies.borrow_mut().insert(
            id,
            Copying {
                paths: paths.clone(),
                to: to.clone(),
                control: Arc::clone(&control),
                check: Arc::clone(&check),
                step: Step {
                    counting: true,
                    ..Default::default()
                },
                held: Held::Free,
                failures: Vec::new(),
                checked: false,
                items: 0,
                bytes: 0,
            },
        );
        self.reveal_later(id);
        std::thread::spawn(move || {
            system::prepare_thread();
            let job = Job::Copy { paths, to };
            let Job::Copy { paths, to } = &job else { return };
            if !copies::suits(paths, to) {
                return back(move |explorer| explorer.hand_copy(id));
            }
            let occupied = job.occupied();
            let voice = Voice {
                id,
                control: Arc::clone(&control),
            };
            let report = copies::copy(id, paths, to, &control, &check, &voice);
            back(move |explorer| explorer.copy_ended(id, occupied, report, false));
        });
    }

    fn hand_copy(&self, id: u64) {
        self.dismiss_compress(id);
        let Some(copying) = self.copies.borrow_mut().remove(&id) else { return };
        self.run_by_system(
            Job::Copy {
                paths: copying.paths,
                to: copying.to,
            },
            false,
        );
    }

    fn reveal_later(&self, id: u64) {
        slint::Timer::single_shot(PATIENCE, move || {
            current(|explorer| explorer.reveal_copy(id));
        });
    }

    fn copy_heading(&self, paths: &[String], to: &str) -> (String, String) {
        let place = self.folder_name(to);
        let what = match paths {
            [only] => name_of(only),
            many => self.say(&format!("{} items", many.len()), &format!("{} elementos", many.len())),
        };
        let words = |what: &str, place: &str| {
            self.say(&format!("Copying {what} to {place}"), &format!("Copiando {what} a {place}"))
        };
        (words(&super::middle_elide(&what, 24), &super::middle_elide(&place, 20)), words(&what, to))
    }

    fn reveal_copy(&self, id: u64) {
        if self.compress_jobs.borrow().contains_key(&id) {
            return;
        }
        let (paths, to, control, check) = {
            let copies = self.copies.borrow();
            let Some(copying) = copies.get(&id) else { return };
            (
                copying.paths.clone(),
                copying.to.clone(),
                Arc::clone(&copying.control),
                Arc::clone(&copying.check),
            )
        };
        let headings = self.copy_heading(&paths, &to);
        if self.spawn_progress("copy", id, control, to, headings).is_none() {
            return;
        }
        if let Some(job) = self.compress_jobs.borrow().get(&id) {
            job.window.set_verify(check.load(Ordering::Relaxed));
            job.window.on_toggle_verify(move |on| {
                check.store(on, Ordering::Relaxed);
                current(|explorer| {
                    explorer.settings.borrow_mut().verify_copies = on;
                    explorer.save_soon();
                });
            });
            let control = Arc::clone(&job.control);
            job.window.on_hurry(move || control.hurry());
            job.window.on_retry(move || {
                let _ = slint::invoke_from_event_loop(move || {
                    current(|explorer| explorer.retry_copy(id));
                });
            });
        }
        let (step, held) = {
            let copies = self.copies.borrow();
            let Some(copying) = copies.get(&id) else { return };
            (copying.step.clone(), copying.held.clone())
        };
        self.copy_step(id, step);
        self.copy_held(id, held);
    }

    fn copy_step(&self, id: u64, step: Step) {
        let turned = {
            let mut copies = self.copies.borrow_mut();
            let Some(copying) = copies.get_mut(&id) else { return };
            let turned = (copying.step.checking, copying.step.counting) != (step.checking, step.counting);
            copying.step = step.clone();
            turned
        };
        if turned {
            self.copy_lap(id, step.done);
        }
        if let Some(job) = self.compress_jobs.borrow().get(&id) {
            job.window.set_checking(step.checking);
        }
        let progress = ZipProgress {
            done: step.done,
            total: step.total,
            written: 0,
            items_done: step.items_done,
            items_total: step.items_total,
            current: step.current,
            calculating: step.counting,
        };
        self.compress_progress(id, progress, self.spanish);
    }

    fn copy_lap(&self, id: u64, done: u64) {
        let mut jobs = self.compress_jobs.borrow_mut();
        let Some(job) = jobs.get_mut(&id) else { return };
        job.lap = job.elapsed();
        job.lap_done = done;
        job.samples.clear();
        job.avg_speed_ema = None;
        job.eta_ema = None;
        job.eta_samples = 0;
    }

    fn copy_held(&self, id: u64, held: Held) {
        let drive = {
            let mut copies = self.copies.borrow_mut();
            let Some(copying) = copies.get_mut(&id) else { return };
            copying.held = held.clone();
            copying.to.clone()
        };
        if held != Held::Free {
            self.reveal_copy(id);
        }
        let words = match &held {
            Held::Free => String::new(),
            Held::Waiting => self.say("Waiting for the other copy", "En cola, espera a la otra copia"),
            Held::Lost(root) => self.say(
                &format!("Waiting for {root} to come back"),
                &format!("Esperando a que vuelva {root}"),
            ),
            Held::Full => self.say("The disk is full", "El disco está lleno"),
        };
        let pause = {
            let jobs = self.compress_jobs.borrow();
            let Some(job) = jobs.get(&id) else { return };
            job.window.set_held(words.into());
            job.window.set_in_line(held == Held::Waiting);
            job.window.set_held_hurts(held == Held::Full);
            job.window.set_eta_text(Default::default());
            held == Held::Full && !job.paused
        };
        if pause {
            self.toggle_pause_compress(id);
            let free = system::free_space(&drive).map(|free| folder::size(free, self.spanish));
            if let (Some(job), Some(free)) = (self.compress_jobs.borrow().get(&id), free) {
                job.window.set_eta_text(self.say(&format!("{free} free"), &format!("{free} libres")).into());
            }
        }
        if held == Held::Free {
            self.copy_went_on(id);
        }
    }

    fn copy_went_on(&self, id: u64) {
        let done = self.copies.borrow().get(&id).map_or(0, |copying| copying.step.done);
        self.copy_lap(id, done);
    }

    fn ask_copy(&self, id: u64, name: String, folder: bool, answer: Sender<(ConflictChoice, bool)>) {
        let wanted = self.copies.borrow().get(&id).is_some_and(|copying| !copying.control.is_cancelled());
        if !wanted {
            return;
        }
        if self.extract_dialog.borrow().is_some() {
            return slint::Timer::single_shot(Duration::from_millis(300), move || {
                current(|explorer| explorer.ask_copy(id, name, folder, answer));
            });
        }
        self.reveal_copy(id);
        self.show_extract_conflict(id, name, folder, answer);
        self.copy_question.set(id);
    }

    pub(super) fn drop_copy_question(&self, id: u64) {
        let ours = matches!(*self.extract_dialog.borrow(), Some(ExtractDialogState::Conflict { .. }));
        if ours && self.copy_question.get() == id {
            self.close_extract_dialog();
        }
    }

    fn why(&self, reason: &Reason) -> String {
        match reason {
            Reason::Used => self.say("In use by another program", "Lo usa otro programa"),
            Reason::Denied => self.say("No permission", "Sin permiso"),
            Reason::Link => self.say("It is a link", "Es un enlace"),
            Reason::Different => self.say("The copy is different", "La copia salió distinta"),
            Reason::Gone => self.say("It is no longer there", "Ya no está"),
            Reason::Other(words) => super::middle_elide(words, 42),
        }
    }

    fn copy_ended(&self, id: u64, occupied: HashSet<String>, mut report: Report, again: bool) {
        if report.handed {
            return self.hand_copy(id);
        }
        let room = {
            let mut copies = self.copies.borrow_mut();
            let Some(copying) = copies.get_mut(&id) else { return };
            copying.failures = std::mem::take(&mut report.failures);
            copying.checked = report.checked;
            copying.items = if again { copying.items + report.items } else { report.items };
            copying.bytes = if again { copying.bytes + report.bytes } else { report.bytes };
            (copying.paths.clone(), copying.to.clone())
        };
        let (paths, to) = room;
        if let Some(missing) = report.missing {
            self.reveal_copy(id);
            let missing = folder::size(missing, self.spanish);
            let place = self.folder_name(&to);
            self.copy_failed(
                id,
                self.say(
                    &format!("Not enough space in {place}. {missing} more needed"),
                    &format!("No hay espacio en {place}. Faltan {missing}"),
                ),
            );
            self.copies.borrow_mut().remove(&id);
            return;
        }
        let troubled = !report.cancelled && self.copies.borrow().get(&id).is_some_and(|copying| !copying.failures.is_empty());
        if troubled {
            self.reveal_copy(id);
        }
        if report.cancelled {
            self.dismiss_compress(id);
        } else {
            self.show_copy_end(id, report.changes.first().map(|change| change.to.clone()));
        }
        if !troubled {
            self.copies.borrow_mut().remove(&id);
        }
        let changes: Vec<Change> = report
            .changes
            .into_iter()
            .filter(|change| folder::parent(&change.to).is_some_and(|parent| key(&parent) == key(&to)))
            .collect();
        let sources = if again { changes.iter().map(|change| change.from.clone()).collect() } else { paths };
        if again && changes.is_empty() {
            return self.refresh();
        }
        self.done_copying(Job::Copy { paths: sources, to }, occupied, changes, report.cancelled);
        if troubled {
            self.tell(self.say("Some files were not copied", "Algunos archivos no se copiaron"));
        }
    }

    fn done_copying(&self, job: Job, occupied: HashSet<String>, changes: Vec<Change>, stopped: bool) {
        self.working.set(self.working.get() + 1);
        self.done(
            job,
            occupied,
            Outcome {
                changes,
                stopped,
                error: None,
            },
            false,
        );
    }

    fn copy_failed(&self, id: u64, error: String) {
        let shown = {
            let mut jobs = self.compress_jobs.borrow_mut();
            jobs.get_mut(&id).is_some_and(|job| {
                job.failed = true;
                job.paused = false;
                job.calculating = false;
                job.elapsed_timer.stop();
                job.window.set_calculating(false);
                job.window.set_paused(false);
                job.window.set_cancelling(false);
                job.window.set_failed(true);
                job.window.set_error_text(error.as_str().into());
                true
            })
        };
        self.update_taskbar_progress();
        if !shown {
            self.tell(error);
        }
    }

    fn show_copy_end(&self, id: u64, target: Option<String>) {
        let (problems, items, bytes, checked) = {
            let copies = self.copies.borrow();
            let Some(copying) = copies.get(&id) else { return };
            let problems: Vec<CopyProblem> = copying
                .failures
                .iter()
                .take(MOST_SHOWN)
                .map(|failure| CopyProblem {
                    name: name_of(&failure.from.to_string_lossy()).into(),
                    reason: self.why(&failure.reason).into(),
                })
                .collect();
            (
                (copying.failures.len(), problems),
                copying.items,
                copying.bytes,
                copying.checked,
            )
        };
        let (missed, rows) = problems;
        if let Some(job) = self.compress_jobs.borrow_mut().get_mut(&id) {
            job.kept = missed > 0;
            if missed > 0 {
                job.hovered = true;
            }
        }
        if !self.finish_progress_window(id, target, 0, bytes, items) {
            return;
        }
        let jobs = self.compress_jobs.borrow();
        let Some(job) = jobs.get(&id) else { return };
        let files = self.count_files(items);
        let size = folder::size(bytes, self.spanish);
        let time = format_elapsed(job.elapsed(), self.spanish);
        let summary = match (checked, self.spanish) {
            (true, true) => format!("{files} copiados y verificados, {size}"),
            (true, false) => format!("{files} copied and verified, {size}"),
            (false, true) => format!("{files} copiados, {size}"),
            (false, false) => format!("{files} copied, {size}"),
        };
        let summary = if self.spanish && items == 1 { summary.replace("ados", "ado") } else { summary };
        job.window.set_heading(self.say("Copy finished", "Copia terminada").into());
        job.window.set_summary_text(summary.into());
        job.window.set_elapsed_text(time.into());
        job.window.set_checking(false);
        job.window.set_items_text(Default::default());
        job.window.set_speed_text(Default::default());
        job.window.set_problem(match missed {
            0 => Default::default(),
            1 => self.say("1 file was not copied", "1 archivo no se copió").into(),
            _ => self
                .say(&format!("{missed} files were not copied"), &format!("{missed} archivos no se copiaron"))
                .into(),
        });
        job.window.set_problems(model(rows));
        if missed > 0 {
            system::bring_to_front(window_hwnd(job.window.window()));
        }
    }

    fn count_files(&self, count: usize) -> String {
        match count {
            1 => self.say("1 file", "1 archivo"),
            _ => self.say(&format!("{count} files"), &format!("{count} archivos")),
        }
    }

    fn retry_copy(&self, id: u64) {
        let (failures, control, check, to) = {
            let mut copies = self.copies.borrow_mut();
            let Some(copying) = copies.get_mut(&id) else { return };
            (
                std::mem::take(&mut copying.failures),
                Arc::clone(&copying.control),
                Arc::clone(&copying.check),
                copying.to.clone(),
            )
        };
        if failures.is_empty() {
            return;
        }
        self.revive_copy(id);
        std::thread::spawn(move || {
            system::prepare_thread();
            let job = Job::Copy {
                paths: failures.iter().map(|failure| failure.from.to_string_lossy().into_owned()).collect(),
                to,
            };
            let occupied = job.occupied();
            let voice = Voice {
                id,
                control: Arc::clone(&control),
            };
            let report = copies::again(id, &failures, &control, &check, &voice);
            back(move |explorer| explorer.copy_ended(id, occupied, report, true));
        });
    }

    fn revive_copy(&self, id: u64) {
        if let Some(job) = self.compress_jobs.borrow_mut().get_mut(&id) {
            (job.finished, job.kept, job.hovered) = (false, false, false);
            (job.active_elapsed, job.lap) = (Duration::ZERO, Duration::ZERO);
            job.resumed_at = Some(std::time::Instant::now());
            job.elapsed_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
                current(|explorer| explorer.tick_compress_elapsed(id));
            });
            job.window.set_finished(false);
            job.window.set_calculating(true);
            job.window.set_problem(Default::default());
            job.window.set_problems(Default::default());
            job.window.set_summary_text(Default::default());
        }
        self.reveal_copy(id);
    }

    pub(super) fn copying_on(&self, root: &str) -> bool {
        let root = key(root);
        self.copies.borrow().values().any(|copying| {
            copying.failures.is_empty()
                && copying.paths.iter().chain([&copying.to]).any(|path| key(path).starts_with(&root))
        })
    }

    pub(super) fn leave(&self) {
        self.close_quick_look();
        self.close_compress_options();
        self.clear_details_preview();
        self.close_holding();
        let running: Vec<u64> = self
            .copies
            .borrow()
            .iter()
            .filter(|(_, copying)| copying.failures.is_empty())
            .map(|(id, _)| *id)
            .collect();
        for id in &running {
            self.reveal_copy(*id);
        }
        let shown = !self.compress_jobs.borrow().is_empty();
        if running.is_empty() && !shown {
            let _ = slint::quit_event_loop();
            return;
        }
        for job in self.compress_jobs.borrow().values() {
            system::set_window_owner(window_hwnd(job.window.window()), 0);
        }
        if let Some(window) = self.window.upgrade() {
            let _ = window.hide();
        }
        self.left.set(true);
    }

    pub(super) fn settle_copies(&self) {
        for copying in self.copies.borrow().values() {
            copying.control.cancel();
        }
        let since = std::time::Instant::now();
        while copies::busy() && since.elapsed() < SETTLE {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

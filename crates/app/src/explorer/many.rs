use super::{current, Explorer};
use crate::batch_rename::{self, BatchInput, BatchOptions, BatchPlan, CaseMode, ConflictKind, NumberPosition};
use crate::folder::{Entry, State};
use crate::work::{self, Job};
use crate::Many;
use slint::ComponentHandle;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default)]
pub struct Renaming {
    open: bool,
    inputs: Arc<Vec<BatchInput>>,
    turn: u64,
    planned: u64,
    wanted: bool,
    pairs: Vec<(String, String)>,
    names: HashMap<String, NewName>,
}

#[derive(Clone, PartialEq)]
pub struct NewName {
    pub name: String,
    pub wrong: bool,
}

fn inputs(marked: Vec<Entry>) -> Vec<BatchInput> {
    let folders: Vec<String> = marked.iter().filter(|entry| entry.folder).map(|entry| entry.path.clone()).collect();
    marked
        .into_iter()
        .filter(|entry| entry.state == State::Here)
        .filter(|entry| !folders.iter().any(|folder| *folder != entry.path && work::inside_itself(std::slice::from_ref(folder), &entry.path)))
        .map(|entry| BatchInput {
            path: entry.path,
            name: entry.name,
            folder: entry.folder,
        })
        .collect()
}

impl Explorer {
    pub(super) fn new_name(&self, path: &str) -> Option<NewName> {
        self.many.borrow().names.get(path).cloned()
    }

    pub(super) fn open_many(&self, marked: Vec<Entry>) {
        let Some(window) = self.window.upgrade() else { return };
        let fields = window.global::<Many>();
        fields.set_name(Default::default());
        fields.set_find(Default::default());
        fields.set_replace(Default::default());
        fields.set_exact(false);
        fields.set_before(Default::default());
        fields.set_after(Default::default());
        fields.set_letters(0);
        fields.set_number(0);
        fields.set_from("1".into());
        fields.set_extension(Default::default());
        self.many.borrow_mut().open = true;
        self.fill_many(marked);
        window.invoke_show_many(true);
    }

    fn fill_many(&self, marked: Vec<Entry>) {
        let inputs = inputs(marked);
        if let Some(window) = self.window.upgrade() {
            let count = inputs.len();
            let title = if count == 1 {
                self.say("Rename 1 item", "Renombrar 1 elemento")
            } else {
                self.say(&format!("Rename {count} items"), &format!("Renombrar {count} elementos"))
            };
            window.global::<Many>().set_title(title.into());
        }
        self.many.borrow_mut().inputs = Arc::new(inputs);
        self.plan_many();
    }

    pub(super) fn selection_moved(&self) {
        if !self.many.borrow().open {
            return;
        }
        let marked = self.items.marked_entries();
        if marked.is_empty() {
            return self.close_many();
        }
        let same = {
            let many = self.many.borrow();
            many.inputs.len() == marked.len() && many.inputs.iter().zip(&marked).all(|(input, entry)| input.path == entry.path)
        };
        if !same {
            self.fill_many(marked);
        }
    }

    fn many_options(&self) -> BatchOptions {
        let Some(window) = self.window.upgrade() else { return BatchOptions::default() };
        let fields = window.global::<Many>();
        BatchOptions {
            name: fields.get_name().trim().to_string(),
            find: fields.get_find().to_string(),
            replace: fields.get_replace().to_string(),
            match_case: fields.get_exact(),
            number: NumberPosition::from_index(fields.get_number()),
            start: fields.get_from().trim().parse().unwrap_or(1),
            prefix: fields.get_before().to_string(),
            suffix: fields.get_after().to_string(),
            case_mode: CaseMode::from_index(fields.get_letters()),
            extension: fields.get_extension().trim().trim_start_matches('.').to_string(),
        }
    }

    pub(super) fn plan_many(&self) {
        let options = self.many_options();
        let (turn, inputs) = {
            let mut many = self.many.borrow_mut();
            many.turn += 1;
            (many.turn, many.inputs.clone())
        };
        std::thread::spawn(move || {
            let plan = batch_rename::compute_plan(&inputs, &options);
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.many_planned(turn, plan));
            });
        });
    }

    fn many_planned(&self, turn: u64, plan: BatchPlan) {
        let Some(window) = self.window.upgrade() else { return };
        let problem = plan.items.iter().map(|item| item.conflict).find(|conflict| *conflict != ConflictKind::None);
        let ready = plan.conflict_count == 0 && plan.changed_count > 0;
        let (differs, apply) = {
            let mut many = self.many.borrow_mut();
            if !many.open || turn != many.turn {
                return;
            }
            let fresh: Vec<_> = plan.items.into_iter().filter(|item| item.changed).collect();
            let names: HashMap<String, NewName> = fresh
                .iter()
                .map(|item| {
                    let wrong = item.conflict != ConflictKind::None;
                    (item.path.clone(), NewName { name: item.proposed.clone(), wrong })
                })
                .collect();
            let differs = names != many.names;
            many.names = names;
            many.pairs = fresh.into_iter().map(|item| (item.path, item.proposed)).collect();
            many.planned = turn;
            (differs, std::mem::take(&mut many.wanted))
        };
        let fields = window.global::<Many>();
        fields.set_ready(ready);
        fields.set_wrong(problem.is_some());
        fields.set_note(problem.map(|problem| self.problem(problem)).unwrap_or_default().into());
        if differs {
            self.items.notify.reset();
        }
        if apply && ready {
            self.apply_many();
        }
    }

    fn problem(&self, conflict: ConflictKind) -> String {
        match conflict {
            ConflictKind::None => String::new(),
            ConflictKind::Empty => self.say("A name is left empty", "Hay un nombre vacío"),
            ConflictKind::InvalidChars => self.say(
                "A name cannot have \\ / : * ? \" < > |",
                "Un nombre no puede llevar \\ / : * ? \" < > |",
            ),
            ConflictKind::ReservedName => self.say("Windows keeps that name for itself", "Windows reserva ese nombre"),
            ConflictKind::TooLong => self.say("A name is too long", "Hay un nombre demasiado largo"),
            ConflictKind::DuplicateInBatch => self.say("Some names are repeated", "Hay nombres repetidos"),
            ConflictKind::ExistsOnDisk => self.say("There is already a file with that name", "Ya hay un archivo con ese nombre"),
        }
    }

    pub(super) fn apply_many(&self) {
        let pairs = {
            let mut many = self.many.borrow_mut();
            if !many.open {
                return;
            }
            if many.planned != many.turn {
                many.wanted = true;
                return;
            }
            if many.pairs.is_empty() || many.names.values().any(|name| name.wrong) {
                return;
            }
            many.open = false;
            std::mem::take(&mut many.pairs)
        };
        self.hide_many();
        self.run(Job::RenameMany(pairs), false);
    }

    pub(super) fn close_many(&self) {
        if !std::mem::take(&mut self.many.borrow_mut().open) {
            return;
        }
        self.hide_many();
        self.forget_names();
    }

    fn hide_many(&self) {
        if let Some(window) = self.window.upgrade() {
            window.invoke_show_many(false);
            window.invoke_focus_keys();
        }
    }

    pub(super) fn forget_names(&self) {
        let had = {
            let mut many = self.many.borrow_mut();
            many.turn += 1;
            many.wanted = false;
            many.pairs.clear();
            !std::mem::take(&mut many.names).is_empty()
        };
        if had {
            self.items.notify.reset();
        }
    }
}

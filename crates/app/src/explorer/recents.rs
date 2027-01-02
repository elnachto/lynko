use super::finds::Arrival;
use super::{current, frames, Explorer, HOME, RECENT};
use crate::folder::{Entry, State};
use crate::system::{self, Ejected, RecentLink};
use crate::work::{key, name_of};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const MOST: usize = 200;
const BREATH: Duration = Duration::from_millis(350);
const DRIVE_SETTLES: Duration = Duration::from_millis(600);

fn back(action: impl FnOnce(&std::rc::Rc<Explorer>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        current(action);
    });
}

fn gather(links: Vec<RecentLink>) -> (Vec<Entry>, HashMap<String, String>) {
    let (mut seen, mut entries, mut kept) = (HashSet::new(), Vec::new(), HashMap::new());
    for RecentLink { link, target, opened } in links {
        if !system::near(&target) || !seen.insert(key(&target)) {
            continue;
        }
        let Ok(data) = std::fs::metadata(&target) else { continue };
        if !data.is_file() {
            continue;
        }
        entries.push(Entry {
            state: State::Here,
            name: name_of(&target),
            path: target.clone(),
            folder: false,
            hidden: false,
            online: system::online_only(&data),
            size: data.len(),
            modified: opened,
        });
        kept.insert(target, link);
    }
    (entries, kept)
}

impl Explorer {
    pub(super) fn query_recent(&self, at: Arrival) {
        std::thread::spawn(move || {
            let (entries, links) = gather(system::recent_links(MOST));
            back(move |explorer| {
                *explorer.recent_links.borrow_mut() = links;
                explorer.loaded(at.turn, Ok(entries), at.x, at.y, at.fresh);
            });
        });
    }

    pub(super) fn forget_recent(&self) {
        if self.location() != RECENT {
            return;
        }
        let marked = self.marked_list();
        let links: Vec<String> = {
            let known = self.recent_links.borrow();
            marked.iter().filter_map(|path| known.get(path)).filter(|link| !link.is_empty()).cloned().collect()
        };
        std::thread::spawn(move || {
            for link in links {
                let _ = std::fs::remove_file(link);
            }
            back(|explorer| {
                if explorer.location() == RECENT {
                    explorer.load(0.0, 0.0, false);
                }
            });
        });
    }

    pub(super) fn ejectable(&self, path: &str) -> bool {
        self.drives.borrow().iter().any(|drive| drive.removable && drive.path == path)
    }

    pub(super) fn eject_place(&self, row: usize) {
        if let Some(path) = self.sidebar().get(row) {
            self.eject(path);
        }
    }

    pub(super) fn eject_drive(&self, row: usize) {
        let path = self.drives.borrow().get(row).map(|drive| drive.path.clone());
        if let Some(path) = path {
            self.eject(&path);
        }
    }

    fn eject(&self, root: &str) {
        if !self.ejectable(root) {
            return;
        }
        let name = self.folder_name(root);
        if self.copying_on(root) {
            return self.tell(self.say(
                &format!("{name} is still being copied to or from"),
                &format!("Hay una copia en marcha con {name}"),
            ));
        }
        self.tell(self.say(&format!("Ejecting {name}..."), &format!("Expulsando {name}...")));
        self.leave_drive(root);
        let root = root.to_string();
        std::thread::spawn(move || {
            system::tell_frames(&frames::leave_message(&root));
            std::thread::sleep(BREATH);
            let outcome = system::eject(&root);
            back(move |explorer| explorer.ejected(&name, outcome));
        });
    }

    fn ejected(&self, name: &str, outcome: Ejected) {
        self.read_drives();
        self.tell(match outcome {
            Ejected::Done => self.say(&format!("You can unplug {name} now"), &format!("Ya puedes sacar {name}")),
            Ejected::Busy => self.say(
                &format!("A program is using {name}. Close what is open from it and try again"),
                &format!("Algún programa está usando {name}. Cierra lo que tengas abierto de ahí y prueba otra vez"),
            ),
            Ejected::Failed => {
                self.say(&format!("{name} could not be ejected"), &format!("No se pudo expulsar {name}"))
            }
        });
    }

    pub(super) fn leave_drive(&self, root: &str) {
        let root = key(root);
        let inside = |path: &str| key(path).starts_with(&root);
        let here = inside(&self.location());
        for tab in self.tabs.borrow_mut().iter_mut() {
            if inside(tab.location()) {
                tab.past.truncate(tab.position + 1);
                tab.past.push(HOME.to_string());
                tab.position += 1;
            }
        }
        self.close_quick_look();
        self.clear_details_preview();
        if here {
            self.load(0.0, 0.0, true);
        } else {
            self.show_frame();
        }
    }

    pub(super) fn drives_changed(&self) {
        slint::Timer::single_shot(DRIVE_SETTLES, || {
            current(|explorer| explorer.read_drives());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_each_file_once_and_only_if_it_is_there() {
        let lab = std::env::temp_dir().join(format!("lynko-recent-{}", std::process::id()));
        std::fs::create_dir_all(lab.join("folder")).unwrap();
        std::fs::write(lab.join("a.txt"), b"hello").unwrap();
        let link = |name: &str, opened| RecentLink {
            link: format!("{name}-{opened}"),
            target: lab.join(name).to_string_lossy().into_owned(),
            opened,
        };
        if cfg!(not(windows)) {
            let (entries, links) = gather(vec![link("a.txt", 9), link("a.txt", 3), link("gone.txt", 8), link("folder", 7)]);
            assert_eq!((entries.len(), entries[0].modified, entries[0].size), (1, 9, 5));
            assert_eq!(links[&entries[0].path], "a.txt-9");
        }
        std::fs::remove_dir_all(lab).unwrap();
    }
}

use crate::system;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Sender};

#[derive(Clone, Default)]
pub struct Name {
    pub kind: Option<String>,
    pub program: Option<String>,
}

pub struct Names {
    kept: HashMap<String, Name>,
    waiting: HashSet<String>,
    asks: Sender<String>,
}

impl Names {
    pub fn start(done: impl Fn(Vec<(String, Name)>) + Send + 'static) -> Self {
        let (asks, asked) = channel::<String>();
        std::thread::spawn(move || {
            system::prepare_thread();
            while let Ok(first) = asked.recv() {
                let found = std::iter::once(first)
                    .chain(asked.try_iter())
                    .map(|extension| {
                        let name = Name {
                            kind: system::kind(&extension),
                            program: system::opens_with(&extension),
                        };
                        (extension, name)
                    })
                    .collect();
                done(found);
            }
        });
        Self {
            kept: HashMap::new(),
            waiting: HashSet::new(),
            asks,
        }
    }

    pub fn get(&mut self, extension: &str) -> Name {
        if let Some(name) = self.kept.get(extension) {
            return name.clone();
        }
        if self.waiting.insert(extension.to_string()) {
            let _ = self.asks.send(extension.to_string());
        }
        Name::default()
    }

    pub fn put(&mut self, found: Vec<(String, Name)>) {
        self.kept.extend(found);
    }
}

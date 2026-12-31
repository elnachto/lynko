use crate::catalog::{Catalog, Files, Opening, Options, Watcher, MAX_LAG};
use crate::journal::Journal;
use crate::snapshot;
use std::io;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

struct Opened {
    catalog: Arc<RwLock<Catalog>>,
    watcher: Option<Watcher>,
}

struct Inner {
    opened: Option<Opened>,
    last_used: Instant,
    checked_at: Instant,
}

pub struct Drive {
    origin: String,
    options: Options,
    inner: Mutex<Inner>,
}

impl Drive {
    pub fn open(origin: &str, options: &Options) -> io::Result<(Drive, Opening)> {
        let mut opening = Catalog::open(origin, options)?;
        let drive = Drive {
            origin: origin.to_string(),
            options: Options {
                reindex: false,
                adjust: false,
                ..options.clone()
            },
            inner: Mutex::new(Inner {
                opened: Some(Opened {
                    catalog: Arc::clone(&opening.catalog),
                    watcher: opening.watcher.take(),
                }),
                last_used: Instant::now(),
                checked_at: Instant::now(),
            }),
        };
        Ok((drive, opening))
    }

    fn wake(&self, inner: &mut Inner) -> io::Result<Arc<RwLock<Catalog>>> {
        if let Some(opened) = &inner.opened {
            return Ok(Arc::clone(&opened.catalog));
        }
        let opening = Catalog::open(&self.origin, &self.options)?;
        inner.opened = Some(Opened {
            catalog: Arc::clone(&opening.catalog),
            watcher: opening.watcher,
        });
        Ok(opening.catalog)
    }

    pub fn acquire(&self) -> io::Result<Arc<RwLock<Catalog>>> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("the drive lock is poisoned"))?;
        inner.last_used = Instant::now();
        self.wake(&mut inner)
    }

    pub fn opened(&self) -> Option<Arc<RwLock<Catalog>>> {
        let inner = self.inner.lock().ok()?;
        inner.opened.as_ref().map(|opened| Arc::clone(&opened.catalog))
    }

    pub fn go_idle(&self, after: Duration) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let allowed = inner
            .opened
            .as_ref()
            .is_some_and(|a| a.watcher.is_some() && Arc::strong_count(&a.catalog) <= 2);
        if allowed && self.options.data.is_some() && inner.last_used.elapsed() >= after {
            inner.opened = None;
            inner.checked_at = Instant::now();
        }
    }

    pub fn maintain(&self, interval: Duration) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        if inner.opened.is_some() || inner.checked_at.elapsed() < interval {
            return;
        }
        inner.checked_at = Instant::now();
        let Some(files) = Files::of(&self.origin, self.options.data.as_deref()) else {
            return;
        };
        let lagging = match (
            snapshot::open(&files.index),
            Journal::open(&self.origin, false),
        ) {
            (Ok(reading), Ok(journal)) => journal.position - reading.origin.position > MAX_LAG / 2,
            _ => false,
        };
        if lagging && self.wake(&mut inner).is_ok() {
            inner.opened = None;
        }
    }

    pub fn is_idle(&self) -> bool {
        self.inner.lock().is_ok_and(|i| i.opened.is_none())
    }
}

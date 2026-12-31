use crate::{settings, system};
use std::io::Write;
use std::panic::Location;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(3);
const PATIENCE: Duration = Duration::from_secs(6);
const MOST: u64 = 256 * 1024;

static PLACE: AtomicPtr<Location<'static>> = AtomicPtr::new(std::ptr::null_mut());
static INSIDE: AtomicBool = AtomicBool::new(false);
static PONGS: AtomicU64 = AtomicU64::new(0);
static FOCUSED: Mutex<bool> = Mutex::new(false);
static CHANGED: Condvar = Condvar::new();

pub fn enter(place: &'static Location<'static>) -> bool {
    PLACE.store(std::ptr::from_ref(place).cast_mut(), Ordering::Relaxed);
    INSIDE.swap(true, Ordering::Relaxed)
}

pub fn leave(outer: bool) {
    INSIDE.store(outer, Ordering::Relaxed);
}

pub fn focus(on: bool) {
    if let Ok(mut focused) = FOCUSED.lock() {
        *focused = on;
        CHANGED.notify_all();
    }
}

fn file(name: &str) -> Option<PathBuf> {
    let folder = settings::home()?;
    std::fs::create_dir_all(&folder).ok()?;
    Some(folder.join(name))
}

fn note(text: &str) {
    let Some(path) = file("lynko.log") else { return };
    let long = std::fs::metadata(&path).is_ok_and(|data| data.len() > MOST);
    let opened = std::fs::OpenOptions::new()
        .create(true)
        .append(!long)
        .write(true)
        .truncate(long)
        .open(path);
    if let Ok(mut log) = opened {
        let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |time| time.as_secs() as i64);
        let _ = writeln!(log, "{} {} {text}", crate::folder::date(now, false), env!("CARGO_PKG_VERSION"));
    }
}

fn place() -> String {
    let place = PLACE.load(Ordering::Relaxed);
    let inside = INSIDE.load(Ordering::Relaxed);
    let name = unsafe { place.as_ref() }.map_or_else(|| "start".to_string(), |place| format!("{}:{}", place.file(), place.line()));
    format!("{} {name}", if inside { "inside" } else { "after" })
}

fn wait_for_focus() {
    let Ok(mut focused) = FOCUSED.lock() else { return };
    while !*focused {
        match CHANGED.wait(focused) {
            Ok(next) => focused = next,
            Err(_) => return,
        }
    }
}

pub fn start() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        note(&format!("stopped: {info} ({})", place()));
        before(info);
    }));
    std::thread::spawn(|| loop {
        wait_for_focus();
        let expected = PONGS.load(Ordering::Relaxed) + 1;
        let asked = Instant::now();
        let sent = slint::invoke_from_event_loop(|| {
            PONGS.fetch_add(1, Ordering::Relaxed);
        });
        if sent.is_err() {
            return;
        }
        std::thread::sleep(EVERY);
        let mut told = false;
        while PONGS.load(Ordering::Relaxed) < expected {
            if !told && asked.elapsed() > PATIENCE {
                told = true;
                note(&format!("not answering, {}", place()));
                if let Some(path) = file("lynko-stuck.dmp") {
                    system::photograph(&path);
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if told {
            note(&format!("answered again after {} s", asked.elapsed().as_secs()));
        }
    });
}

use crate::folder::Entry;
use crate::system::{self, Picture};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

const LIMIT: usize = 32 * 1024 * 1024;
const OWN_ICON: [&str; 5] = ["exe", "lnk", "ico", "url", "scr"];
const THUMBNAIL: [&str; 16] = [
    "jpg", "jpeg", "png", "gif", "bmp", "webp", "heic", "avif", "tif", "tiff", "mp4", "mkv", "mov",
    "avi", "webm", "wmv",
];

pub type Key = (String, u32);

struct Job {
    key: Key,
    path: String,
    thumbnail: bool,
}

#[derive(Default)]
struct Queue {
    jobs: Mutex<VecDeque<Job>>,
    ready: Condvar,
}

pub struct Pictures {
    kept: HashMap<Key, Option<slint::Image>>,
    ages: VecDeque<(Key, usize)>,
    bytes: usize,
    waiting: HashSet<Key>,
    queue: Arc<Queue>,
}

pub fn key(entry: &Entry, size: u32) -> (Key, bool) {
    let extension = crate::folder::extension(&entry.name);
    let picture = THUMBNAIL.contains(&extension.as_str()) && size > 32 && !entry.online;
    let own = OWN_ICON.contains(&extension.as_str());
    if picture || own {
        ((format!("{}|{}|{}", entry.path, entry.size, entry.modified), size), picture)
    } else {
        ((format!("*{extension}"), size), false)
    }
}

impl Pictures {
    pub fn start(done: impl Fn(Key, Option<Picture>) + Send + 'static) -> Self {
        let queue = Arc::new(Queue::default());
        let work = queue.clone();
        std::thread::spawn(move || {
            system::prepare_thread();
            loop {
                let mut jobs = work.jobs.lock().unwrap();
                let job = loop {
                    match jobs.pop_front() {
                        Some(job) => break job,
                        None => jobs = work.ready.wait(jobs).unwrap(),
                    }
                };
                drop(jobs);
                let picture = system::picture(&job.path, job.key.1, job.thumbnail);
                done(job.key, picture);
            }
        });
        Self {
            kept: HashMap::new(),
            ages: VecDeque::new(),
            bytes: 0,
            waiting: HashSet::new(),
            queue,
        }
    }

    pub fn get(&mut self, entry: &Entry, size: u32) -> Option<slint::Image> {
        let (key, thumbnail) = key(entry, size);
        if let Some(image) = self.kept.get(&key) {
            return image.clone();
        }
        if self.waiting.insert(key.clone()) {
            self.queue.jobs.lock().unwrap().push_back(Job {
                key,
                path: entry.path.clone(),
                thumbnail,
            });
            self.queue.ready.notify_one();
        }
        None
    }

    pub fn plain(&mut self, extension: &str, size: u32) -> Option<slint::Image> {
        if !OWN_ICON.contains(&extension) {
            if let Some(Some(image)) = self.kept.get(&(format!("*{extension}"), size)) {
                return Some(image.clone());
            }
        }
        let key = (format!("?{extension}"), size);
        if let Some(image) = self.kept.get(&key) {
            return image.clone();
        }
        if self.waiting.insert(key.clone()) {
            self.queue.jobs.lock().unwrap().push_back(Job {
                key,
                path: format!("C:\\lynko-name.{extension}"),
                thumbnail: false,
            });
            self.queue.ready.notify_one();
        }
        None
    }

    pub fn put(&mut self, key: Key, picture: Option<Picture>) {
        self.waiting.remove(&key);
        let size = picture.as_ref().map_or(64, |picture| picture.rgba.len());
        let image = picture.map(|picture| {
            slint::Image::from_rgba8_premultiplied(slint::SharedPixelBuffer::clone_from_slice(
                &picture.rgba,
                picture.width,
                picture.height,
            ))
        });
        if self.kept.insert(key.clone(), image).is_none() {
            self.bytes += size;
            self.ages.push_back((key, size));
        }
        while self.bytes > LIMIT {
            let Some((old, size)) = self.ages.pop_front() else { break };
            self.kept.remove(&old);
            self.bytes -= size;
        }
    }

    pub fn forget_waiting(&mut self) {
        let mut jobs = self.queue.jobs.lock().unwrap();
        for job in jobs.drain(..) {
            self.waiting.remove(&job.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::State;

    fn sample_entry(name: &str, size: u64, modified: i64) -> Entry {
        Entry {
            state: State::Here,
            name: name.to_string(),
            path: format!("C:\\demo\\{name}"),
            folder: false,
            hidden: false,
            online: false,
            size,
            modified,
        }
    }

    #[test]
    fn cache_key_tracks_path_size_modified_and_pixel_size() {
        let a = sample_entry("photo.png", 1000, 10);
        let b = sample_entry("photo.png", 2000, 10);
        let c = sample_entry("photo.png", 1000, 20);
        assert_ne!(key(&a, 64).0, key(&b, 64).0);
        assert_ne!(key(&a, 64).0, key(&c, 64).0);
        assert_ne!(key(&a, 64).0, key(&a, 128).0);
        let z1 = sample_entry("one.zip", 100, 1);
        let z2 = sample_entry("two.zip", 999, 9);
        assert_eq!(key(&z1, 22).0, key(&z2, 22).0);
        assert_ne!(key(&z1, 22).0, key(&z1, 33).0);
    }
}

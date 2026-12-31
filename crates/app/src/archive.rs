use crate::folder::extension;
use crate::system;
use crate::work::{free_zip_name, join, name_of};
use crc32fast::Hasher;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;
const FLAG_UTF8: u16 = 1 << 11;
const VERSION_DEFAULT: u16 = 20;
const VERSION_ZIP64: u16 = 45;
const ZIP64_TAG: u16 = 0x0001;
const MAX_U32: u64 = 0xFFFF_FFFF;
const MAX_U16: usize = 0xFFFF;
const STREAM_ZIP64_THRESHOLD: u64 = 0xE000_0000;
const SAMPLE_SIZE: usize = 64 * 1024;
const STREAM_CHUNK: usize = 256 * 1024;
const PARALLEL_LIMIT: u64 = 2 * 1024 * 1024;
const BUDGET_BYTES: usize = 48 * 1024 * 1024;
const COMPRESSION_LEVEL: u32 = 5;

const STORED_EXTENSIONS: [&str; 43] = [
    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "avif", "jxl",
    "mp4", "mkv", "mov", "avi", "webm", "m4v", "wmv", "3gp",
    "mp3", "aac", "m4a", "ogg", "opus", "flac", "wma",
    "zip", "7z", "rar", "gz", "tgz", "bz2", "xz", "zst", "lz4", "br",
    "cab", "apk", "jar", "whl", "epub", "docx", "xlsx", "pptx", "odt",
];

#[derive(Clone, Debug)]
pub struct ZipProgress {
    pub done: u64,
    pub total: u64,
    pub current: String,
}

#[derive(Clone, Debug, Default)]
pub struct ZipOutcome {
    pub path: Option<String>,
    pub skipped: Vec<String>,
    pub cancelled: bool,
    pub error: Option<String>,
}

struct PlanItem {
    disk: PathBuf,
    entry: String,
    folder: bool,
    size: u64,
    modified: i64,
    precompressed: bool,
}

struct CentralEntry {
    name: Vec<u8>,
    method: u16,
    mod_time: u16,
    mod_date: u16,
    crc: u32,
    compressed: u64,
    uncompressed: u64,
    local_offset: u64,
    external_attr: u32,
}

struct PreparedFile {
    method: u16,
    crc: u32,
    uncompressed: u64,
    data: Vec<u8>,
}

struct Budget {
    state: Mutex<(usize, bool)>,
    changed: Condvar,
    limit: usize,
}

impl Budget {
    fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new((0, false)),
            changed: Condvar::new(),
            limit,
        }
    }

    fn acquire(&self, bytes: usize, cancel: &AtomicBool) -> bool {
        let Ok(mut guard) = self.state.lock() else { return false };
        while !cancel.load(Ordering::Relaxed) && !guard.1 && guard.0 > 0 && guard.0 + bytes > self.limit {
            match self.changed.wait_timeout(guard, Duration::from_millis(50)) {
                Ok((next, _)) => guard = next,
                Err(_) => return false,
            }
        }
        if cancel.load(Ordering::Relaxed) || guard.1 {
            return false;
        }
        guard.0 += bytes;
        true
    }

    fn release(&self, bytes: usize) {
        if let Ok(mut guard) = self.state.lock() {
            guard.0 = guard.0.saturating_sub(bytes);
            self.changed.notify_all();
        }
    }

    fn abort(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.1 = true;
            self.changed.notify_all();
        }
    }
}

struct WorkQueue {
    jobs: Mutex<(VecDeque<(usize, usize)>, bool)>,
    ready: Condvar,
}

impl WorkQueue {
    fn new() -> Self {
        Self {
            jobs: Mutex::new((VecDeque::new(), false)),
            ready: Condvar::new(),
        }
    }

    fn push(&self, item: (usize, usize)) {
        if let Ok(mut guard) = self.jobs.lock() {
            guard.0.push_back(item);
            self.ready.notify_one();
        }
    }

    fn pop(&self) -> Option<(usize, usize)> {
        let Ok(mut guard) = self.jobs.lock() else { return None };
        loop {
            if let Some(item) = guard.0.pop_front() {
                return Some(item);
            }
            if guard.1 {
                return None;
            }
            match self.ready.wait(guard) {
                Ok(next) => guard = next,
                Err(_) => return None,
            }
        }
    }

    fn close(&self) {
        if let Ok(mut guard) = self.jobs.lock() {
            guard.1 = true;
            self.ready.notify_all();
        }
    }
}

pub fn is_precompressed_extension(name: &str) -> bool {
    let ext = extension(name);
    STORED_EXTENSIONS.contains(&ext.as_str()) || matches!(ext.as_str(), "ods" | "odp")
}

pub fn should_deflate_sample(sample: &[u8]) -> Option<Vec<u8>> {
    if sample.is_empty() {
        return None;
    }
    let mut encoder = DeflateEncoder::new(Vec::with_capacity(sample.len()), Compression::new(COMPRESSION_LEVEL));
    if encoder.write_all(sample).is_err() {
        return None;
    }
    let compressed = encoder.finish().ok()?;
    let saves_five_percent = compressed.len().saturating_mul(100) <= sample.len().saturating_mul(95);
    (saves_five_percent && compressed.len() < sample.len()).then_some(compressed)
}

fn dos_timestamp(seconds: i64) -> (u16, u16) {
    let local = system::local_time(seconds);
    let days = local.div_euclid(86400);
    let rest = local.rem_euclid(86400);
    let shifted = days + 719468;
    let era = shifted.div_euclid(146097);
    let of_era = shifted.rem_euclid(146097);
    let year_era = (of_era - of_era / 1460 + of_era / 36524 - of_era / 146096) / 365;
    let of_year = of_era - (365 * year_era + year_era / 4 - year_era / 100);
    let part = (5 * of_year + 2) / 153;
    let day = (of_year - (153 * part + 2) / 5 + 1).clamp(1, 31) as u16;
    let month = (if part < 10 { part + 3 } else { part - 9 }).clamp(1, 12) as u16;
    let year = (year_era + era * 400 + i64::from(month <= 2)).clamp(1980, 2107) as u16;
    let hour = (rest / 3600).clamp(0, 23) as u16;
    let minute = ((rest % 3600) / 60).clamp(0, 59) as u16;
    let second = ((rest % 60) / 2).clamp(0, 29) as u16;
    let time = (hour << 11) | (minute << 5) | second;
    let date = ((year - 1980) << 9) | (month << 5) | day;
    (time, date)
}

fn modified_seconds(data: &std::fs::Metadata) -> i64 {
    data.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_secs() as i64)
}

fn unique_top_name(used: &mut HashSet<String>, base: &str, folder: bool) -> String {
    if used.insert(base.to_lowercase()) {
        return base.to_string();
    }
    let end = crate::work::stem_length(base, folder);
    let (stem, suffix) = (&base[..end], &base[end..]);
    for number in 2.. {
        let candidate = format!("{stem} ({number}){suffix}");
        if used.insert(candidate.to_lowercase()) {
            return candidate;
        }
    }
    base.to_string()
}

fn collect_plan(paths: &[String], cancel: &AtomicBool) -> (Vec<PlanItem>, Vec<String>, u64) {
    let mut plan = Vec::new();
    let mut skipped = Vec::new();
    let mut total = 0u64;
    let mut top_names = HashSet::new();
    for raw in paths {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let disk = PathBuf::from(raw);
        let Ok(meta) = std::fs::symlink_metadata(&disk) else {
            skipped.push(name_of(raw));
            continue;
        };
        let is_dir = meta.is_dir();
        let top = unique_top_name(&mut top_names, &name_of(raw), is_dir);
        if is_dir {
            walk_folder(&disk, &top, &mut plan, &mut skipped, &mut total, cancel);
        } else if meta.is_file() {
            let size = meta.len();
            total = total.saturating_add(size);
            plan.push(PlanItem {
                disk,
                entry: top.clone(),
                folder: false,
                size,
                modified: modified_seconds(&meta),
                precompressed: is_precompressed_extension(&top),
            });
        }
    }
    (plan, skipped, total)
}

fn walk_folder(
    root: &Path,
    prefix: &str,
    plan: &mut Vec<PlanItem>,
    skipped: &mut Vec<String>,
    total: &mut u64,
    cancel: &AtomicBool,
) {
    let mut stack = vec![(root.to_path_buf(), prefix.to_string())];
    while let Some((dir, rel)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            skipped.push(rel);
            continue;
        };
        let dir_entry = format!("{rel}/");
        plan.push(PlanItem {
            disk: dir.clone(),
            entry: dir_entry,
            folder: true,
            size: 0,
            modified: modified_seconds(&meta),
            precompressed: true,
        });
        let Ok(read) = std::fs::read_dir(&dir) else {
            skipped.push(rel);
            continue;
        };
        let mut children: Vec<_> = read.flatten().collect();
        children.sort_by_key(|child| child.file_name());
        let mut subdirs = Vec::new();
        for child in children {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let child_name = child.file_name().to_string_lossy().into_owned();
            let child_rel = format!("{rel}/{child_name}");
            let child_path = child.path();
            let Ok(child_meta) = std::fs::symlink_metadata(&child_path) else {
                skipped.push(child_rel);
                continue;
            };
            if child_meta.file_type().is_symlink() {
                continue;
            }
            if child_meta.is_dir() {
                subdirs.push((child_path, child_rel));
            } else if child_meta.is_file() {
                let size = child_meta.len();
                *total = total.saturating_add(size);
                plan.push(PlanItem {
                    disk: child_path,
                    entry: child_rel,
                    folder: false,
                    size,
                    modified: modified_seconds(&child_meta),
                    precompressed: is_precompressed_extension(&child_name),
                });
            }
        }
        for subdir in subdirs.into_iter().rev() {
            stack.push(subdir);
        }
    }
}

fn prepare_small(item: &PlanItem, cancel: &AtomicBool, done: &AtomicU64) -> io::Result<Option<PreparedFile>> {
    let mut file = File::open(&item.disk)?;
    let mut sample = vec![0u8; (item.size as usize).min(SAMPLE_SIZE)];
    let mut filled = 0;
    while filled < sample.len() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let read = file.read(&mut sample[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
        done.fetch_add(read as u64, Ordering::Relaxed);
    }
    sample.truncate(filled);
    if sample.is_empty() {
        return Ok(Some(PreparedFile {
            method: METHOD_STORED,
            crc: 0,
            uncompressed: 0,
            data: Vec::new(),
        }));
    }
    let mut hasher = Hasher::new();
    hasher.update(&sample);
    let mut uncompressed = sample.len() as u64;
    let first_deflated = should_deflate_sample(&sample);
    let mut probe = [0u8; 65536];
    let first_extra = file.read(&mut probe)?;
    if first_extra == 0 {
        return Ok(Some(match first_deflated {
            Some(data) => PreparedFile {
                method: METHOD_DEFLATE,
                crc: hasher.finalize(),
                uncompressed,
                data,
            },
            None => PreparedFile {
                method: METHOD_STORED,
                crc: hasher.finalize(),
                uncompressed,
                data: sample,
            },
        }));
    }
    done.fetch_add(first_extra as u64, Ordering::Relaxed);
    hasher.update(&probe[..first_extra]);
    uncompressed += first_extra as u64;
    if first_deflated.is_some() {
        let mut encoder = DeflateEncoder::new(Vec::with_capacity(item.size as usize), Compression::new(COMPRESSION_LEVEL));
        encoder.write_all(&sample)?;
        encoder.write_all(&probe[..first_extra])?;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let read = file.read(&mut probe)?;
            if read == 0 {
                break;
            }
            done.fetch_add(read as u64, Ordering::Relaxed);
            hasher.update(&probe[..read]);
            uncompressed += read as u64;
            encoder.write_all(&probe[..read])?;
        }
        let data = encoder.finish()?;
        Ok(Some(PreparedFile {
            method: METHOD_DEFLATE,
            crc: hasher.finalize(),
            uncompressed,
            data,
        }))
    } else {
        let mut data = Vec::with_capacity((item.size as usize).max(sample.len() + first_extra));
        data.extend_from_slice(&sample);
        data.extend_from_slice(&probe[..first_extra]);
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let read = file.read(&mut probe)?;
            if read == 0 {
                break;
            }
            done.fetch_add(read as u64, Ordering::Relaxed);
            hasher.update(&probe[..read]);
            uncompressed += read as u64;
            data.extend_from_slice(&probe[..read]);
        }
        Ok(Some(PreparedFile {
            method: METHOD_STORED,
            crc: hasher.finalize(),
            uncompressed,
            data,
        }))
    }
}

struct ZipWriter {
    out: BufWriter<File>,
    pos: u64,
    entries: Vec<CentralEntry>,
}

impl ZipWriter {
    fn new(file: File) -> Self {
        Self {
            out: BufWriter::with_capacity(256 * 1024, file),
            pos: 0,
            entries: Vec::new(),
        }
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.pos += bytes.len() as u64;
        Ok(())
    }

    fn write_local_header(
        &mut self,
        name: &[u8],
        method: u16,
        mod_time: u16,
        mod_date: u16,
        crc: u32,
        compressed: u64,
        uncompressed: u64,
        zip64_sizes: bool,
    ) -> io::Result<u64> {
        let offset = self.pos;
        let version = if zip64_sizes { VERSION_ZIP64 } else { VERSION_DEFAULT };
        let comp32 = if zip64_sizes { MAX_U32 as u32 } else { compressed as u32 };
        let uncomp32 = if zip64_sizes { MAX_U32 as u32 } else { uncompressed as u32 };
        let extra_len: u16 = if zip64_sizes { 20 } else { 0 };
        let mut header = [0u8; 30];
        header[0..4].copy_from_slice(&0x0403_4b50u32.to_le_bytes());
        header[4..6].copy_from_slice(&version.to_le_bytes());
        header[6..8].copy_from_slice(&FLAG_UTF8.to_le_bytes());
        header[8..10].copy_from_slice(&method.to_le_bytes());
        header[10..12].copy_from_slice(&mod_time.to_le_bytes());
        header[12..14].copy_from_slice(&mod_date.to_le_bytes());
        header[14..18].copy_from_slice(&crc.to_le_bytes());
        header[18..22].copy_from_slice(&comp32.to_le_bytes());
        header[22..26].copy_from_slice(&uncomp32.to_le_bytes());
        header[26..28].copy_from_slice(&(name.len() as u16).to_le_bytes());
        header[28..30].copy_from_slice(&extra_len.to_le_bytes());
        self.write_bytes(&header)?;
        self.write_bytes(name)?;
        if zip64_sizes {
            let mut extra = [0u8; 20];
            extra[0..2].copy_from_slice(&ZIP64_TAG.to_le_bytes());
            extra[2..4].copy_from_slice(&16u16.to_le_bytes());
            extra[4..12].copy_from_slice(&uncompressed.to_le_bytes());
            extra[12..20].copy_from_slice(&compressed.to_le_bytes());
            self.write_bytes(&extra)?;
        }
        Ok(offset)
    }

    fn write_folder(&mut self, item: &PlanItem) -> io::Result<()> {
        let name = item.entry.as_bytes().to_vec();
        let (mod_time, mod_date) = dos_timestamp(item.modified);
        let local_offset = self.write_local_header(&name, METHOD_STORED, mod_time, mod_date, 0, 0, 0, false)?;
        self.entries.push(CentralEntry {
            name,
            method: METHOD_STORED,
            mod_time,
            mod_date,
            crc: 0,
            compressed: 0,
            uncompressed: 0,
            local_offset,
            external_attr: 0x10,
        });
        Ok(())
    }

    fn write_prepared(&mut self, item: &PlanItem, prepared: PreparedFile) -> io::Result<()> {
        let name = item.entry.as_bytes().to_vec();
        let (mod_time, mod_date) = dos_timestamp(item.modified);
        let compressed = prepared.data.len() as u64;
        let zip64 = prepared.uncompressed >= MAX_U32 || compressed >= MAX_U32;
        let local_offset = self.write_local_header(
            &name,
            prepared.method,
            mod_time,
            mod_date,
            prepared.crc,
            compressed,
            prepared.uncompressed,
            zip64,
        )?;
        self.write_bytes(&prepared.data)?;
        self.entries.push(CentralEntry {
            name,
            method: prepared.method,
            mod_time,
            mod_date,
            crc: prepared.crc,
            compressed,
            uncompressed: prepared.uncompressed,
            local_offset,
            external_attr: 0x20,
        });
        Ok(())
    }

    fn stream_file(
        &mut self,
        item: &PlanItem,
        cancel: &AtomicBool,
        done: &AtomicU64,
        tick: &mut impl FnMut(&str),
    ) -> io::Result<Option<bool>> {
        let mut file = match File::open(&item.disk) {
            Ok(file) => file,
            Err(error) if is_source_read_error(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let name = item.entry.as_bytes().to_vec();
        let (mod_time, mod_date) = dos_timestamp(item.modified);
        let mut sample = Vec::new();
        let method = if item.precompressed || item.size == 0 {
            METHOD_STORED
        } else {
            sample.resize((item.size as usize).min(SAMPLE_SIZE), 0);
            let mut filled = 0;
            while filled < sample.len() {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(Some(false));
                }
                match file.read(&mut sample[filled..]) {
                    Ok(0) => break,
                    Ok(read) => {
                        filled += read;
                        done.fetch_add(read as u64, Ordering::Relaxed);
                        tick(&item.entry);
                    }
                    Err(error) if is_source_read_error(&error) => return Ok(None),
                    Err(error) => return Err(error),
                }
            }
            sample.truncate(filled);
            if should_deflate_sample(&sample).is_some() {
                METHOD_DEFLATE
            } else {
                METHOD_STORED
            }
        };
        let before = self.pos;
        let zip64 = item.size >= STREAM_ZIP64_THRESHOLD;
        let local_offset = self.write_local_header(&name, method, mod_time, mod_date, 0, 0, 0, zip64)?;
        let data_start = self.pos;
        let mut hasher = Hasher::new();
        let mut uncompressed = 0u64;
        let mut chunk = vec![0u8; STREAM_CHUNK];
        let mut skipped_mid = false;
        if method == METHOD_STORED {
            if !sample.is_empty() {
                hasher.update(&sample);
                uncompressed += sample.len() as u64;
                self.write_bytes(&sample)?;
            }
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(Some(false));
                }
                match file.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        done.fetch_add(read as u64, Ordering::Relaxed);
                        tick(&item.entry);
                        hasher.update(&chunk[..read]);
                        uncompressed += read as u64;
                        self.write_bytes(&chunk[..read])?;
                    }
                    Err(error) if is_source_read_error(&error) => {
                        skipped_mid = true;
                        break;
                    }
                    Err(error) => return Err(error),
                }
            }
        } else {
            let mut encoder = DeflateEncoder::new(&mut self.out, Compression::new(COMPRESSION_LEVEL));
            if !sample.is_empty() {
                hasher.update(&sample);
                uncompressed += sample.len() as u64;
                encoder.write_all(&sample)?;
            }
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(Some(false));
                }
                match file.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        done.fetch_add(read as u64, Ordering::Relaxed);
                        tick(&item.entry);
                        hasher.update(&chunk[..read]);
                        uncompressed += read as u64;
                        encoder.write_all(&chunk[..read])?;
                    }
                    Err(error) if is_source_read_error(&error) => {
                        skipped_mid = true;
                        break;
                    }
                    Err(error) => return Err(error),
                }
            }
            if !skipped_mid {
                encoder.finish()?;
                self.out.flush()?;
                self.pos = self.out.stream_position()?;
            }
        }
        if skipped_mid {
            self.out.flush()?;
            let _ = self.out.get_ref().set_len(before);
            self.out.seek(SeekFrom::Start(before))?;
            self.pos = before;
            return Ok(None);
        }
        let end_pos = self.pos;
        let compressed = end_pos.saturating_sub(data_start);
        if !zip64 && (compressed >= MAX_U32 || uncompressed >= MAX_U32) {
            return Err(io::Error::other("file grew past 4 GB while streaming"));
        }
        let crc = hasher.finalize();
        self.out.flush()?;
        let comp32 = if zip64 { MAX_U32 as u32 } else { compressed as u32 };
        let uncomp32 = if zip64 { MAX_U32 as u32 } else { uncompressed as u32 };
        self.out.seek(SeekFrom::Start(local_offset + 14))?;
        self.out.write_all(&crc.to_le_bytes())?;
        self.out.write_all(&comp32.to_le_bytes())?;
        self.out.write_all(&uncomp32.to_le_bytes())?;
        if zip64 {
            self.out.seek(SeekFrom::Start(local_offset + 30 + name.len() as u64 + 4))?;
            self.out.write_all(&uncompressed.to_le_bytes())?;
            self.out.write_all(&compressed.to_le_bytes())?;
        }
        self.out.seek(SeekFrom::Start(end_pos))?;
        self.entries.push(CentralEntry {
            name,
            method,
            mod_time,
            mod_date,
            crc,
            compressed,
            uncompressed,
            local_offset,
            external_attr: 0x20,
        });
        Ok(Some(true))
    }

    fn finish(mut self) -> io::Result<()> {
        let entries = std::mem::take(&mut self.entries);
        let cd_offset = self.pos;
        for entry in &entries {
            let need_uncomp = entry.uncompressed >= MAX_U32;
            let need_comp = entry.compressed >= MAX_U32;
            let need_offset = entry.local_offset >= MAX_U32;
            let zip64 = need_uncomp || need_comp || need_offset;
            let mut extra = Vec::new();
            if zip64 {
                let mut payload = Vec::new();
                if need_uncomp {
                    payload.extend_from_slice(&entry.uncompressed.to_le_bytes());
                }
                if need_comp {
                    payload.extend_from_slice(&entry.compressed.to_le_bytes());
                }
                if need_offset {
                    payload.extend_from_slice(&entry.local_offset.to_le_bytes());
                }
                extra.extend_from_slice(&ZIP64_TAG.to_le_bytes());
                extra.extend_from_slice(&(payload.len() as u16).to_le_bytes());
                extra.extend_from_slice(&payload);
            }
            let version = if zip64 { VERSION_ZIP64 } else { VERSION_DEFAULT };
            let comp32 = if need_comp { MAX_U32 as u32 } else { entry.compressed as u32 };
            let uncomp32 = if need_uncomp { MAX_U32 as u32 } else { entry.uncompressed as u32 };
            let offset32 = if need_offset { MAX_U32 as u32 } else { entry.local_offset as u32 };
            let mut header = [0u8; 46];
            header[0..4].copy_from_slice(&0x0201_4b50u32.to_le_bytes());
            header[4..6].copy_from_slice(&version.to_le_bytes());
            header[6..8].copy_from_slice(&version.to_le_bytes());
            header[8..10].copy_from_slice(&FLAG_UTF8.to_le_bytes());
            header[10..12].copy_from_slice(&entry.method.to_le_bytes());
            header[12..14].copy_from_slice(&entry.mod_time.to_le_bytes());
            header[14..16].copy_from_slice(&entry.mod_date.to_le_bytes());
            header[16..20].copy_from_slice(&entry.crc.to_le_bytes());
            header[20..24].copy_from_slice(&comp32.to_le_bytes());
            header[24..28].copy_from_slice(&uncomp32.to_le_bytes());
            header[28..30].copy_from_slice(&(entry.name.len() as u16).to_le_bytes());
            header[30..32].copy_from_slice(&(extra.len() as u16).to_le_bytes());
            header[38..42].copy_from_slice(&entry.external_attr.to_le_bytes());
            header[42..46].copy_from_slice(&offset32.to_le_bytes());
            self.write_bytes(&header)?;
            self.write_bytes(&entry.name)?;
            if !extra.is_empty() {
                self.write_bytes(&extra)?;
            }
        }
        let cd_size = self.pos - cd_offset;
        let count = entries.len();
        let need_zip64_eocd = count >= MAX_U16 || cd_size >= MAX_U32 || cd_offset >= MAX_U32;
        if need_zip64_eocd {
            let eocd64_offset = self.pos;
            let mut eocd64 = [0u8; 56];
            eocd64[0..4].copy_from_slice(&0x0606_4b50u32.to_le_bytes());
            eocd64[4..12].copy_from_slice(&44u64.to_le_bytes());
            eocd64[12..14].copy_from_slice(&VERSION_ZIP64.to_le_bytes());
            eocd64[14..16].copy_from_slice(&VERSION_ZIP64.to_le_bytes());
            eocd64[24..32].copy_from_slice(&(count as u64).to_le_bytes());
            eocd64[32..40].copy_from_slice(&(count as u64).to_le_bytes());
            eocd64[40..48].copy_from_slice(&cd_size.to_le_bytes());
            eocd64[48..56].copy_from_slice(&cd_offset.to_le_bytes());
            self.write_bytes(&eocd64)?;
            let mut locator = [0u8; 20];
            locator[0..4].copy_from_slice(&0x0706_4b50u32.to_le_bytes());
            locator[8..16].copy_from_slice(&eocd64_offset.to_le_bytes());
            locator[16..20].copy_from_slice(&1u32.to_le_bytes());
            self.write_bytes(&locator)?;
        }
        let count16 = count.min(MAX_U16) as u16;
        let size32 = cd_size.min(MAX_U32) as u32;
        let offset32 = cd_offset.min(MAX_U32) as u32;
        let mut eocd = [0u8; 22];
        eocd[0..4].copy_from_slice(&0x0605_4b50u32.to_le_bytes());
        eocd[8..10].copy_from_slice(&count16.to_le_bytes());
        eocd[10..12].copy_from_slice(&count16.to_le_bytes());
        eocd[12..16].copy_from_slice(&size32.to_le_bytes());
        eocd[16..20].copy_from_slice(&offset32.to_le_bytes());
        self.write_bytes(&eocd)?;
        self.out.flush()
    }
}

static TEMP_TURN: AtomicU64 = AtomicU64::new(0);

fn create_temp(folder: &str) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    for _ in 0..64 {
        let turn = TEMP_TURN.fetch_add(1, Ordering::Relaxed);
        let path = Path::new(folder).join(format!(".lynko-zip-{pid}-{turn}.tmp"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => {
                system::set_hidden(&path, true);
                return Ok((path, file));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not create temporary file"))
}

fn is_parallel_candidate(item: &PlanItem) -> bool {
    !item.folder && !item.precompressed && item.size > 0 && item.size <= PARALLEL_LIMIT
}

fn worker_count() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .saturating_sub(1)
        .max(1)
}

pub fn compress(
    paths: &[String],
    folder: &str,
    stem: &str,
    cancel: Arc<AtomicBool>,
    progress: impl Fn(ZipProgress) + Send + Sync,
) -> ZipOutcome {
    let (plan, mut skipped, total) = collect_plan(paths, &cancel);
    if cancel.load(Ordering::Relaxed) {
        return ZipOutcome {
            cancelled: true,
            ..Default::default()
        };
    }
    if plan.is_empty() {
        return ZipOutcome {
            skipped,
            error: Some("no readable items to compress".to_string()),
            ..Default::default()
        };
    }
    let (temp_path, file) = match create_temp(folder) {
        Ok(made) => made,
        Err(error) => {
            return ZipOutcome {
                skipped,
                error: Some(error.to_string()),
                ..Default::default()
            };
        }
    };
    let done = Arc::new(AtomicU64::new(0));
    let last_report = Mutex::new(Instant::now() - Duration::from_secs(1));
    let report = |name: &str, force: bool| {
        if let Ok(mut last) = last_report.lock() {
            if force || last.elapsed() >= Duration::from_millis(60) {
                *last = Instant::now();
                progress(ZipProgress {
                    done: done.load(Ordering::Relaxed).min(total),
                    total,
                    current: name.to_string(),
                });
            }
        }
    };
    report("", true);

    let write_result = write_archive(&plan, file, &cancel, &done, &mut skipped, &report);

    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&temp_path);
        return ZipOutcome {
            cancelled: true,
            ..Default::default()
        };
    }
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return ZipOutcome {
            skipped,
            error: Some(error.to_string()),
            ..Default::default()
        };
    }
    system::set_hidden(&temp_path, false);
    for _ in 0..16 {
        let final_name = free_zip_name(folder, stem);
        let final_path = join(folder, &final_name);
        if std::fs::symlink_metadata(&final_path).is_ok() {
            continue;
        }
        match std::fs::rename(&temp_path, &final_path) {
            Ok(()) => {
                report(&final_name, true);
                return ZipOutcome {
                    path: Some(final_path),
                    skipped,
                    cancelled: false,
                    error: None,
                };
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                let _ = std::fs::remove_file(&temp_path);
                return ZipOutcome {
                    skipped,
                    error: Some(error.to_string()),
                    ..Default::default()
                };
            }
        }
    }
    let _ = std::fs::remove_file(&temp_path);
    ZipOutcome {
        skipped,
        error: Some("could not pick a free archive name".to_string()),
        ..Default::default()
    }
}

fn write_archive(
    plan: &[PlanItem],
    file: File,
    cancel: &AtomicBool,
    done: &AtomicU64,
    skipped: &mut Vec<String>,
    report: &(impl Fn(&str, bool) + Sync),
) -> io::Result<()> {
    let mut writer = ZipWriter::new(file);
    let budget = Arc::new(Budget::new(BUDGET_BYTES));
    let queue = Arc::new(WorkQueue::new());
    let (tx, rx) = mpsc::channel::<(usize, usize, io::Result<Option<PreparedFile>>)>();
    let workers = worker_count();
    let parallel_any = plan.iter().any(is_parallel_candidate);
    let write_outcome: io::Result<()> = std::thread::scope(|scope| {
        if parallel_any {
            let queue_disp = Arc::clone(&queue);
            let budget_disp = Arc::clone(&budget);
            scope.spawn(move || {
                for (index, item) in plan.iter().enumerate() {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    if !is_parallel_candidate(item) {
                        continue;
                    }
                    let cost = (item.size as usize).max(32 * 1024).saturating_mul(2);
                    if !budget_disp.acquire(cost, cancel) {
                        break;
                    }
                    queue_disp.push((index, cost));
                }
                queue_disp.close();
            });
            for _ in 0..workers {
                let queue_w = Arc::clone(&queue);
                let tx_w: Sender<_> = tx.clone();
                scope.spawn(move || {
                    while let Some((index, cost)) = queue_w.pop() {
                        if cancel.load(Ordering::Relaxed) {
                            let _ = tx_w.send((index, cost, Ok(None)));
                            continue;
                        }
                        let item = &plan[index];
                        report(&item.entry, false);
                        let prepared = prepare_small(item, cancel, done);
                        let _ = tx_w.send((index, cost, prepared));
                    }
                });
            }
        }
        drop(tx);
        let mut ready: BTreeMap<usize, (usize, io::Result<Option<PreparedFile>>)> = BTreeMap::new();
        for (index, item) in plan.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                budget.abort();
                break;
            }
            if item.folder {
                writer.write_folder(item)?;
                continue;
            }
            if is_parallel_candidate(item) {
                let (cost, prepared) = loop {
                    if let Some(found) = ready.remove(&index) {
                        break found;
                    }
                    if cancel.load(Ordering::Relaxed) {
                        budget.abort();
                        return Ok(());
                    }
                    match rx.recv_timeout(Duration::from_millis(50)) {
                        Ok((done_idx, done_cost, done_res)) => {
                            if done_idx == index {
                                break (done_cost, done_res);
                            }
                            ready.insert(done_idx, (done_cost, done_res));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                    }
                };
                match prepared {
                    Ok(Some(prepared)) => {
                        let written = writer.write_prepared(item, prepared);
                        budget.release(cost);
                        written?;
                    }
                    Ok(None) => {
                        budget.release(cost);
                        budget.abort();
                        return Ok(());
                    }
                    Err(_) => {
                        budget.release(cost);
                        skipped.push(item.entry.clone());
                    }
                }
            } else {
                let mut tick = |name: &str| report(name, false);
                match writer.stream_file(item, cancel, done, &mut tick) {
                    Ok(Some(true)) => {}
                    Ok(Some(false)) => {
                        budget.abort();
                        return Ok(());
                    }
                    Ok(None) => {
                        skipped.push(item.entry.clone());
                    }
                    Err(error) => {
                        budget.abort();
                        return Err(error);
                    }
                }
            }
        }
        budget.abort();
        Ok(())
    });
    write_outcome?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    writer.finish()
}

fn is_source_read_error(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound)
        || error.raw_os_error().is_some_and(|code| code == 5 || code == 32 || code == 33)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lynko-arch-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn picks_stored_or_deflate_correctly() {
        for name in ["photo.jpg", "clip.MP4", "song.mp3", "doc.docx", "pack.zip", "img.webp", "raw.7z"] {
            assert!(is_precompressed_extension(name), "{name}");
        }
        for name in ["main.rs", "notes.txt", "data.json", "readme.md", "doc.pdf"] {
            assert!(!is_precompressed_extension(name), "{name}");
        }
        let repeated = vec![b'a'; 8192];
        assert!(should_deflate_sample(&repeated).is_some());
        let mut x = 0x1234_5678_9abc_def0u64;
        let random: Vec<u8> = (0..8192)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        assert!(should_deflate_sample(&random).is_none());
    }

    #[test]
    fn writes_standard_zip_with_empty_folders_utf8_and_stored_choice() {
        let dir = temp_dir("basic");
        let empty = dir.join("EmptyFolder");
        let nested = dir.join("Proyecto");
        let _ = std::fs::create_dir_all(&empty);
        let _ = std::fs::create_dir_all(nested.join("vacía"));
        let _ = std::fs::write(nested.join("notas_año.txt"), "hello world ".repeat(400));
        let _ = std::fs::write(nested.join("foto.jpg"), vec![0xFFu8; 4096]);
        let sources = vec![
            empty.to_string_lossy().into_owned(),
            nested.to_string_lossy().into_owned(),
        ];
        let cancel = Arc::new(AtomicBool::new(false));
        let out = compress(&sources, &dir.to_string_lossy(), "pack", cancel, |_| {});
        assert!(!out.cancelled);
        assert!(out.error.is_none(), "{:?}", out.error);
        assert!(out.skipped.is_empty());
        let zip_path = out.path.as_deref().unwrap_or("");
        assert!(zip_path.ends_with("pack.zip"));
        let bytes = std::fs::read(zip_path).unwrap_or_default();
        assert!(bytes.starts_with(b"PK\x03\x04"));
        assert!(bytes.windows(4).any(|w| w == b"PK\x05\x06"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("EmptyFolder/"));
        assert!(text.contains("Proyecto/vacía/"));
        assert!(text.contains("Proyecto/notas_año.txt"));
        assert!(text.contains("Proyecto/foto.jpg"));
        let second = compress(&sources, &dir.to_string_lossy(), "pack", Arc::new(AtomicBool::new(false)), |_| {});
        assert!(second.path.as_deref().unwrap_or("").ends_with("pack (2).zip"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_removes_only_temp_and_leaves_existing_files_untouched() {
        let dir = temp_dir("cancel");
        let keep = dir.join("keep.zip");
        let src = dir.join("big.txt");
        let _ = std::fs::write(&keep, b"original");
        let _ = std::fs::write(&src, "abc ".repeat(5000));
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancel);
        let out = compress(
            &[src.to_string_lossy().into_owned()],
            &dir.to_string_lossy(),
            "keep",
            cancel,
            move |_| {
                stop.store(true, Ordering::Relaxed);
            },
        );
        assert!(out.cancelled);
        assert!(out.path.is_none());
        assert_eq!(std::fs::read(&keep).unwrap_or_default(), b"original");
        let temps: Vec<_> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".lynko-zip-"))
            .collect();
        assert!(temps.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

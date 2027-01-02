use crate::folder::extension;
use crate::system;
use crate::work::{free_archive_name, join, name_of};
use crc32fast::Hasher;
use flate2::write::{DeflateEncoder, GzEncoder};
use flate2::Compression;
use sevenz_rust2::encoder_options::Lzma2Options;
use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, NtTime, SourceReader};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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
const SOLID_BLOCK_BYTES: u64 = 16 * 1024 * 1024;
const SOLID_BLOCK_FILES: usize = 2048;
const TAR_OCTAL_MAX_SIZE: u64 = 0o777_7777_7777;
const EPOCH_GAP_SECS: i64 = 11_644_473_600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    SevenZ,
    Tar,
    TarGz,
}

impl ArchiveFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::SevenZ => "7z",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
        }
    }

    pub fn id(self) -> &'static str {
        self.extension()
    }

    pub fn from_id(id: &str) -> Self {
        match id.trim().to_ascii_lowercase().as_str() {
            "7z" => Self::SevenZ,
            "tar" => Self::Tar,
            "tar.gz" | "tgz" => Self::TarGz,
            _ => Self::Zip,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::Zip => 0,
            Self::SevenZ => 1,
            Self::Tar => 2,
            Self::TarGz => 3,
        }
    }

    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::SevenZ,
            2 => Self::Tar,
            3 => Self::TarGz,
            _ => Self::Zip,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressLevel {
    Fast,
    Normal,
    Maximum,
}

impl CompressLevel {
    pub fn id(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Normal => "normal",
            Self::Maximum => "maximum",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id.trim().to_ascii_lowercase().as_str() {
            "fast" => Self::Fast,
            "maximum" => Self::Maximum,
            _ => Self::Normal,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::Fast => 0,
            Self::Normal => 1,
            Self::Maximum => 2,
        }
    }

    pub fn from_index(index: i32) -> Self {
        match index {
            0 => Self::Fast,
            2 => Self::Maximum,
            _ => Self::Normal,
        }
    }

    fn deflate_level(self) -> u32 {
        match self {
            Self::Fast => 5,
            Self::Normal => 6,
            Self::Maximum => 9,
        }
    }

    fn gzip_level(self) -> u32 {
        match self {
            Self::Fast => 1,
            Self::Normal => 6,
            Self::Maximum => 9,
        }
    }
}

const STORED_EXTENSIONS: [&str; 43] = [
    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "avif", "jxl",
    "mp4", "mkv", "mov", "avi", "webm", "m4v", "wmv", "3gp",
    "mp3", "aac", "m4a", "ogg", "opus", "flac", "wma",
    "zip", "7z", "rar", "gz", "tgz", "bz2", "xz", "zst", "lz4", "br",
    "cab", "apk", "jar", "whl", "epub", "docx", "xlsx", "pptx", "odt",
];

pub struct JobControl {
    cancelled: Arc<AtomicBool>,
    hurried: AtomicBool,
    paused: Mutex<bool>,
    changed: Condvar,
}

impl JobControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            hurried: AtomicBool::new(false),
            paused: Mutex::new(false),
            changed: Condvar::new(),
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Ok(mut guard) = self.paused.lock() {
            *guard = false;
        }
        self.changed.notify_all();
    }

    pub fn set_paused(&self, paused: bool) {
        if self.cancelled.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut guard) = self.paused.lock() {
            *guard = paused;
        }
        self.changed.notify_all();
    }

    pub fn hurry(&self) {
        self.hurried.store(true, Ordering::Release);
    }

    pub fn is_hurried(&self) -> bool {
        self.hurried.load(Ordering::Acquire)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }

    pub fn wait_if_paused(&self) -> bool {
        if self.cancelled.load(Ordering::Acquire) {
            return true;
        }
        if let Ok(mut guard) = self.paused.lock() {
            while *guard && !self.cancelled.load(Ordering::Acquire) {
                guard = match self.changed.wait(guard) {
                    Ok(next) => next,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
        }
        self.cancelled.load(Ordering::Acquire)
    }
}

struct CountingFile {
    inner: File,
    written: Arc<AtomicU64>,
    pos: u64,
}

impl CountingFile {
    fn new(inner: File, written: Arc<AtomicU64>) -> Self {
        Self {
            inner,
            written,
            pos: 0,
        }
    }

    fn set_len(&self, size: u64) -> io::Result<()> {
        self.inner.set_len(size)
    }
}

impl Write for CountingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.pos = self.pos.saturating_add(n as u64);
        self.written.fetch_max(self.pos, Ordering::Relaxed);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Seek for CountingFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next = self.inner.seek(pos)?;
        self.pos = next;
        Ok(next)
    }
}

#[derive(Clone, Debug)]
pub struct ZipProgress {
    pub done: u64,
    pub total: u64,
    pub written: u64,
    pub items_done: usize,
    pub items_total: usize,
    pub current: String,
    pub calculating: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ZipOutcome {
    pub path: Option<String>,
    pub skipped: Vec<String>,
    pub source_bytes: u64,
    pub output_bytes: u64,
    pub items_done: usize,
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

    fn acquire(&self, bytes: usize, control: &JobControl) -> bool {
        if control.wait_if_paused() {
            return false;
        }
        let Ok(mut guard) = self.state.lock() else { return false };
        while !control.is_cancelled() && !guard.1 && guard.0 > 0 && guard.0 + bytes > self.limit {
            match self.changed.wait_timeout(guard, Duration::from_millis(50)) {
                Ok((next, _)) => guard = next,
                Err(_) => return false,
            }
        }
        if control.is_cancelled() || guard.1 {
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

fn should_deflate_sample_level(sample: &[u8], level: u32) -> Option<Vec<u8>> {
    if sample.is_empty() {
        return None;
    }
    let mut encoder = DeflateEncoder::new(Vec::with_capacity(sample.len()), Compression::new(level));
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

fn collect_plan(paths: &[String], control: &JobControl) -> (Vec<PlanItem>, Vec<String>, u64) {
    let mut plan = Vec::new();
    let mut skipped = Vec::new();
    let mut total = 0u64;
    let mut top_names = HashSet::new();
    for raw in paths {
        if control.wait_if_paused() {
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
            walk_folder(&disk, &top, &mut plan, &mut skipped, &mut total, control);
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
    control: &JobControl,
) {
    let mut stack = vec![(root.to_path_buf(), prefix.to_string())];
    while let Some((dir, rel)) = stack.pop() {
        if control.wait_if_paused() {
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
            if control.wait_if_paused() {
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

fn prepare_small(
    item: &PlanItem,
    level: CompressLevel,
    control: &JobControl,
    done: &AtomicU64,
) -> io::Result<Option<PreparedFile>> {
    let deflate_level = level.deflate_level();
    let mut file = File::open(&item.disk)?;
    if level == CompressLevel::Maximum {
        let mut hasher = Hasher::new();
        let mut uncompressed = 0u64;
        let mut encoder = DeflateEncoder::new(Vec::with_capacity(item.size as usize), Compression::new(deflate_level));
        let mut probe = [0u8; 65536];
        loop {
            if control.wait_if_paused() {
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
        if uncompressed == 0 {
            return Ok(Some(PreparedFile {
                method: METHOD_STORED,
                crc: 0,
                uncompressed: 0,
                data: Vec::new(),
            }));
        }
        let data = encoder.finish()?;
        return Ok(Some(PreparedFile {
            method: METHOD_DEFLATE,
            crc: hasher.finalize(),
            uncompressed,
            data,
        }));
    }
    let mut sample = vec![0u8; (item.size as usize).min(SAMPLE_SIZE)];
    let mut filled = 0;
    while filled < sample.len() {
        if control.wait_if_paused() {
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
    let first_deflated = should_deflate_sample_level(&sample, deflate_level);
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
        let mut encoder = DeflateEncoder::new(Vec::with_capacity(item.size as usize), Compression::new(deflate_level));
        encoder.write_all(&sample)?;
        encoder.write_all(&probe[..first_extra])?;
        loop {
            if control.wait_if_paused() {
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
            if control.wait_if_paused() {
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
    out: BufWriter<CountingFile>,
    pos: u64,
    entries: Vec<CentralEntry>,
}

impl ZipWriter {
    fn new(file: CountingFile) -> Self {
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
        level: CompressLevel,
        control: &JobControl,
        done: &AtomicU64,
        tick: &mut impl FnMut(&str),
    ) -> io::Result<Option<bool>> {
        let deflate_level = level.deflate_level();
        let mut file = match File::open(&item.disk) {
            Ok(file) => file,
            Err(error) if is_source_read_error(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let name = item.entry.as_bytes().to_vec();
        let (mod_time, mod_date) = dos_timestamp(item.modified);
        let mut sample = Vec::new();
        let method = if item.size == 0 || (level == CompressLevel::Fast && item.precompressed) {
            METHOD_STORED
        } else if level == CompressLevel::Maximum {
            METHOD_DEFLATE
        } else {
            sample.resize((item.size as usize).min(SAMPLE_SIZE), 0);
            let mut filled = 0;
            while filled < sample.len() {
                if control.wait_if_paused() {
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
            if should_deflate_sample_level(&sample, deflate_level).is_some() {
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
                if control.wait_if_paused() {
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
            let mut encoder = DeflateEncoder::new(&mut self.out, Compression::new(deflate_level));
            if !sample.is_empty() {
                hasher.update(&sample);
                uncompressed += sample.len() as u64;
                encoder.write_all(&sample)?;
            }
            loop {
                if control.wait_if_paused() {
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
        let path = Path::new(folder).join(format!(".lynko-arch-{pid}-{turn}.tmp"));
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

fn is_parallel_candidate(item: &PlanItem, level: CompressLevel) -> bool {
    !item.folder
        && (level != CompressLevel::Fast || !item.precompressed)
        && item.size > 0
        && item.size <= PARALLEL_LIMIT
}

fn worker_count() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .saturating_sub(1)
        .max(1)
}

pub fn compress_with(
    paths: &[String],
    folder: &str,
    stem: &str,
    format: ArchiveFormat,
    level: CompressLevel,
    control: Arc<JobControl>,
    progress: impl Fn(ZipProgress) + Send + Sync,
) -> ZipOutcome {
    compress_with_ram(
        paths,
        folder,
        stem,
        format,
        level,
        crate::system::available_memory_bytes(),
        control,
        progress,
    )
}

fn compress_with_ram(
    paths: &[String],
    folder: &str,
    stem: &str,
    format: ArchiveFormat,
    level: CompressLevel,
    available_ram: Option<u64>,
    control: Arc<JobControl>,
    progress: impl Fn(ZipProgress) + Send + Sync,
) -> ZipOutcome {
    progress(ZipProgress {
        done: 0,
        total: 0,
        written: 0,
        items_done: 0,
        items_total: 0,
        current: String::new(),
        calculating: true,
    });
    let (plan, mut skipped, total) = collect_plan(paths, &control);
    if control.is_cancelled() {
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
    let items_total = plan.iter().filter(|item| !item.folder).count();
    let done = Arc::new(AtomicU64::new(0));
    let written = Arc::new(AtomicU64::new(0));
    let items_done = Arc::new(AtomicUsize::new(0));
    let counting = CountingFile::new(file, Arc::clone(&written));
    let last_report = Mutex::new(Instant::now() - Duration::from_secs(1));
    let report = |name: &str, force: bool| {
        if let Ok(mut last) = last_report.lock() {
            if force || last.elapsed() >= Duration::from_millis(100) {
                *last = Instant::now();
                progress(ZipProgress {
                    done: done.load(Ordering::Relaxed).min(total),
                    total,
                    written: written.load(Ordering::Relaxed),
                    items_done: items_done.load(Ordering::Relaxed).min(items_total),
                    items_total,
                    current: name.to_string(),
                    calculating: false,
                });
            }
        }
    };
    report("", true);

    let write_result = match format {
        ArchiveFormat::Zip => write_zip(&plan, counting, level, &control, &done, &items_done, &mut skipped, &report),
        ArchiveFormat::SevenZ => write_7z(
            &plan,
            counting,
            level,
            available_ram,
            &control,
            &done,
            &items_done,
            &mut skipped,
            &report,
        ),
        ArchiveFormat::Tar => write_tar(&plan, counting, None, &control, &done, &items_done, &mut skipped, &report),
        ArchiveFormat::TarGz => {
            write_tar(&plan, counting, Some(level.gzip_level()), &control, &done, &items_done, &mut skipped, &report)
        }
    };

    if control.is_cancelled() {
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
    let output_bytes = std::fs::metadata(&temp_path).map_or_else(|_| written.load(Ordering::Relaxed), |m| m.len());
    system::set_hidden(&temp_path, false);
    for _ in 0..16 {
        let final_name = free_archive_name(folder, stem, format.extension());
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
                    source_bytes: total,
                    output_bytes,
                    items_done: items_done.load(Ordering::Relaxed),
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

fn write_zip(
    plan: &[PlanItem],
    file: CountingFile,
    level: CompressLevel,
    control: &JobControl,
    done: &AtomicU64,
    items_done: &AtomicUsize,
    skipped: &mut Vec<String>,
    report: &(impl Fn(&str, bool) + Sync),
) -> io::Result<()> {
    let mut writer = ZipWriter::new(file);
    let budget = Arc::new(Budget::new(BUDGET_BYTES));
    let queue = Arc::new(WorkQueue::new());
    let (tx, rx) = mpsc::channel::<(usize, usize, io::Result<Option<PreparedFile>>)>();
    let workers = worker_count();
    let parallel_any = plan.iter().any(|item| is_parallel_candidate(item, level));
    let write_outcome: io::Result<()> = std::thread::scope(|scope| {
        if parallel_any {
            let queue_disp = Arc::clone(&queue);
            let budget_disp = Arc::clone(&budget);
            scope.spawn(move || {
                for (index, item) in plan.iter().enumerate() {
                    if control.wait_if_paused() {
                        break;
                    }
                    if !is_parallel_candidate(item, level) {
                        continue;
                    }
                    let cost = (item.size as usize).max(32 * 1024).saturating_mul(2);
                    if !budget_disp.acquire(cost, control) {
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
                        if control.wait_if_paused() {
                            let _ = tx_w.send((index, cost, Ok(None)));
                            continue;
                        }
                        let item = &plan[index];
                        report(&item.entry, false);
                        let prepared = prepare_small(item, level, control, done);
                        let _ = tx_w.send((index, cost, prepared));
                    }
                });
            }
        }
        drop(tx);
        let mut ready: BTreeMap<usize, (usize, io::Result<Option<PreparedFile>>)> = BTreeMap::new();
        for (index, item) in plan.iter().enumerate() {
            if control.wait_if_paused() {
                budget.abort();
                break;
            }
            if item.folder {
                writer.write_folder(item)?;
                continue;
            }
            if is_parallel_candidate(item, level) {
                let (cost, prepared) = loop {
                    if let Some(found) = ready.remove(&index) {
                        break found;
                    }
                    if control.wait_if_paused() {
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
                        items_done.fetch_add(1, Ordering::Relaxed);
                        report(&item.entry, false);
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
                match writer.stream_file(item, level, control, done, &mut tick) {
                    Ok(Some(true)) => {
                        items_done.fetch_add(1, Ordering::Relaxed);
                        report(&item.entry, false);
                    }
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
    if control.is_cancelled() {
        return Ok(());
    }
    writer.finish()
}

fn nt_time_from_unix(seconds: i64) -> NtTime {
    let ticks = seconds.saturating_add(EPOCH_GAP_SECS).max(0) as u64;
    NtTime::new(ticks.saturating_mul(10_000_000))
}

fn sevenz_entry(item: &PlanItem) -> ArchiveEntry {
    let name = item.entry.trim_end_matches('/');
    let mut entry = if item.folder {
        ArchiveEntry::new_directory(name)
    } else {
        ArchiveEntry::new_file(name)
    };
    if item.modified > 0 {
        entry.last_modified_date = nt_time_from_unix(item.modified);
        entry.has_last_modified_date = true;
    }
    entry.has_windows_attributes = true;
    entry.windows_attributes = if item.folder { 0x10 } else { 0x20 };
    entry
}

const DICT_STEPS: [u64; 4] = [
    40 * 1024 * 1024,
    32 * 1024 * 1024,
    16 * 1024 * 1024,
    8 * 1024 * 1024,
];
const MIN_LZMA2_DICT: u64 = 4096;
const RAM_BUDGET_CAP: u64 = 512 * 1024 * 1024;
const LZMA2_OVERHEAD: u64 = 32 * 1024 * 1024;
const LZMA2_DICT_MULTIPLIER: u64 = 12;

fn max_lzma2_dict(total_bytes: u64, available_ram: Option<u64>) -> u32 {
    let budget = available_ram
        .map(|avail| (avail / 4).min(RAM_BUDGET_CAP))
        .unwrap_or(224 * 1024 * 1024);
    let mut chosen = 8 * 1024 * 1024;
    for &step in &DICT_STEPS {
        let est_peak = step
            .saturating_mul(LZMA2_DICT_MULTIPLIER)
            .saturating_add(LZMA2_OVERHEAD);
        if est_peak <= budget {
            chosen = step;
            break;
        }
    }
    if total_bytes == 0 {
        return MIN_LZMA2_DICT as u32;
    }
    chosen.min(total_bytes.max(MIN_LZMA2_DICT)) as u32
}

fn lzma2_methods(
    level: CompressLevel,
    solid_bytes: u64,
    available_ram: Option<u64>,
    cancel: &Arc<AtomicBool>,
) -> Vec<EncoderConfiguration> {
    let workers = worker_count();
    let mut opts = match level {
        CompressLevel::Fast => {
            let threads = workers.min(4).max(1) as u32;
            let mut o = Lzma2Options::from_level_mt(1, threads, 2 * 1024 * 1024);
            o.set_dictionary_size(1 << 20);
            o
        }
        CompressLevel::Normal => {
            let threads = workers.min(3).max(1) as u32;
            let mut o = Lzma2Options::from_level_mt(4, threads, 4 * 1024 * 1024);
            o.set_dictionary_size(1 << 21);
            o
        }
        CompressLevel::Maximum => {
            let mut o = Lzma2Options::from_level(9);
            o.set_dictionary_size(max_lzma2_dict(solid_bytes, available_ram));
            o.set_nice_len(273);
            o
        }
    };
    opts.set_cancellation(Arc::clone(cancel));
    vec![opts.into()]
}

fn sample_is_compressible(file: &mut File, size: u64, deflate_level: u32) -> io::Result<bool> {
    let want = (size as usize).min(SAMPLE_SIZE);
    let mut sample = vec![0u8; want];
    let mut filled = 0;
    while filled < want {
        let read = file.read(&mut sample[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    sample.truncate(filled);
    Ok(should_deflate_sample_level(&sample, deflate_level).is_some())
}

struct LazyProgressReader<'a> {
    disk: PathBuf,
    entry: String,
    file: Option<File>,
    finished: bool,
    done: &'a AtomicU64,
    items_done: &'a AtomicUsize,
    control: &'a JobControl,
    report: &'a (dyn Fn(&str, bool) + Sync),
}

impl<'a> LazyProgressReader<'a> {
    fn new(
        item: &PlanItem,
        done: &'a AtomicU64,
        items_done: &'a AtomicUsize,
        control: &'a JobControl,
        report: &'a (dyn Fn(&str, bool) + Sync),
    ) -> Self {
        Self {
            disk: item.disk.clone(),
            entry: item.entry.clone(),
            file: None,
            finished: false,
            done,
            items_done,
            control,
            report,
        }
    }
}

impl Read for LazyProgressReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.control.wait_if_paused() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        if self.finished {
            return Ok(0);
        }
        if self.file.is_none() {
            (self.report)(&self.entry, false);
            self.file = Some(File::open(&self.disk)?);
        }
        let Some(file) = self.file.as_mut() else { return Ok(0) };
        let read = file.read(buf)?;
        if read == 0 {
            self.file = None;
            self.finished = true;
            self.items_done.fetch_add(1, Ordering::Relaxed);
            (self.report)(&self.entry, false);
        } else {
            self.done.fetch_add(read as u64, Ordering::Relaxed);
            (self.report)(&self.entry, false);
        }
        Ok(read)
    }
}

fn write_7z(
    plan: &[PlanItem],
    file: CountingFile,
    level: CompressLevel,
    available_ram: Option<u64>,
    control: &JobControl,
    done: &AtomicU64,
    items_done: &AtomicUsize,
    skipped: &mut Vec<String>,
    report: &(impl Fn(&str, bool) + Sync),
) -> io::Result<()> {
    let cancel_flag = control.cancel_flag();
    let mut writer = ArchiveWriter::new(BufWriter::with_capacity(STREAM_CHUNK, file))
        .map_err(|err| io::Error::other(err.to_string()))?;
    if level == CompressLevel::Maximum {
        let mut solid_items: Vec<&PlanItem> = Vec::new();
        let mut solid_total: u64 = 0;
        for item in plan {
            if control.wait_if_paused() {
                return Ok(());
            }
            if item.folder {
                writer
                    .push_archive_entry(sevenz_entry(item), None::<io::Empty>)
                    .map_err(|err| io::Error::other(err.to_string()))?;
                continue;
            }
            match File::open(&item.disk) {
                Ok(_) => {}
                Err(error) if is_source_read_error(&error) => {
                    skipped.push(item.entry.clone());
                    continue;
                }
                Err(error) => return Err(error),
            }
            if item.size == 0 {
                let mut empty = sevenz_entry(item);
                empty.has_stream = false;
                writer
                    .push_archive_entry(empty, None::<io::Empty>)
                    .map_err(|err| io::Error::other(err.to_string()))?;
                items_done.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            solid_total = solid_total.saturating_add(item.size);
            solid_items.push(item);
        }
        if !solid_items.is_empty() && !control.is_cancelled() {
            solid_items.sort_by(|a, b| {
                extension(&a.entry)
                    .cmp(&extension(&b.entry))
                    .then_with(|| a.entry.cmp(&b.entry))
            });
            let solid_entries: Vec<ArchiveEntry> = solid_items.iter().map(|item| sevenz_entry(item)).collect();
            let solid_readers: Vec<SourceReader<LazyProgressReader<'_>>> = solid_items
                .iter()
                .map(|item| SourceReader::new(LazyProgressReader::new(item, done, items_done, control, report)))
                .collect();
            writer.set_content_methods(lzma2_methods(level, solid_total, available_ram, &cancel_flag));
            if let Err(err) = writer.push_archive_entries(solid_entries, solid_readers) {
                if control.is_cancelled() {
                    return Ok(());
                }
                return Err(io::Error::other(err.to_string()));
            }
        }
        if control.is_cancelled() {
            return Ok(());
        }
        let mut out = writer.finish()?;
        return out.flush();
    }

    let copy_cfg = vec![EncoderConfiguration::new(EncoderMethod::COPY)];
    let mut solid_entries: Vec<ArchiveEntry> = Vec::new();
    let mut solid_readers: Vec<SourceReader<LazyProgressReader<'_>>> = Vec::new();
    let mut solid_bytes: u64 = 0;

    let flush_solid = |writer: &mut ArchiveWriter<BufWriter<CountingFile>>,
                       entries: &mut Vec<ArchiveEntry>,
                       readers: &mut Vec<SourceReader<LazyProgressReader<'_>>>,
                       bytes: &mut u64|
     -> io::Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        writer.set_content_methods(lzma2_methods(level, *bytes, available_ram, &cancel_flag));
        let batch_entries = std::mem::take(entries);
        let batch_readers = std::mem::take(readers);
        *bytes = 0;
        writer
            .push_archive_entries(batch_entries, batch_readers)
            .map_err(|err| io::Error::other(err.to_string()))?;
        Ok(())
    };

    for item in plan {
        if control.wait_if_paused() {
            return Ok(());
        }
        if item.folder {
            flush_solid(&mut writer, &mut solid_entries, &mut solid_readers, &mut solid_bytes)?;
            writer
                .push_archive_entry(sevenz_entry(item), None::<io::Empty>)
                .map_err(|err| io::Error::other(err.to_string()))?;
            continue;
        }
        let mut opened = match File::open(&item.disk) {
            Ok(file) => file,
            Err(error) if is_source_read_error(&error) => {
                skipped.push(item.entry.clone());
                continue;
            }
            Err(error) => return Err(error),
        };
        if item.size == 0 {
            flush_solid(&mut writer, &mut solid_entries, &mut solid_readers, &mut solid_bytes)?;
            let mut empty = sevenz_entry(item);
            empty.has_stream = false;
            writer
                .push_archive_entry(empty, None::<io::Empty>)
                .map_err(|err| io::Error::other(err.to_string()))?;
            items_done.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let store_uncompressed = match level {
            CompressLevel::Fast => item.precompressed,
            CompressLevel::Normal => match sample_is_compressible(&mut opened, item.size, level.deflate_level()) {
                Ok(compressible) => !compressible,
                Err(error) if is_source_read_error(&error) => {
                    skipped.push(item.entry.clone());
                    continue;
                }
                Err(error) => return Err(error),
            },
            CompressLevel::Maximum => false,
        };
        drop(opened);
        if store_uncompressed {
            flush_solid(&mut writer, &mut solid_entries, &mut solid_readers, &mut solid_bytes)?;
            writer.set_content_methods(copy_cfg.clone());
            let reader = LazyProgressReader::new(item, done, items_done, control, report);
            if let Err(err) = writer.push_archive_entry(sevenz_entry(item), Some(reader)) {
                if control.is_cancelled() {
                    return Ok(());
                }
                return Err(io::Error::other(err.to_string()));
            }
            continue;
        }
        if item.size > SOLID_BLOCK_BYTES {
            flush_solid(&mut writer, &mut solid_entries, &mut solid_readers, &mut solid_bytes)?;
            writer.set_content_methods(lzma2_methods(level, item.size, available_ram, &cancel_flag));
            let reader = LazyProgressReader::new(item, done, items_done, control, report);
            if let Err(err) = writer.push_archive_entry(sevenz_entry(item), Some(reader)) {
                if control.is_cancelled() {
                    return Ok(());
                }
                return Err(io::Error::other(err.to_string()));
            }
            continue;
        }
        solid_entries.push(sevenz_entry(item));
        solid_readers.push(SourceReader::new(LazyProgressReader::new(item, done, items_done, control, report)));
        solid_bytes = solid_bytes.saturating_add(item.size);
        if solid_bytes >= SOLID_BLOCK_BYTES || solid_entries.len() >= SOLID_BLOCK_FILES {
            if let Err(err) = flush_solid(&mut writer, &mut solid_entries, &mut solid_readers, &mut solid_bytes) {
                if control.is_cancelled() {
                    return Ok(());
                }
                return Err(err);
            }
        }
    }
    if control.is_cancelled() {
        return Ok(());
    }
    if let Err(err) = flush_solid(&mut writer, &mut solid_entries, &mut solid_readers, &mut solid_bytes) {
        if control.is_cancelled() {
            return Ok(());
        }
        return Err(err);
    }
    let mut out = writer.finish()?;
    out.flush()
}

fn push_pax_record(buf: &mut Vec<u8>, key: &str, value: &str) {
    let body = format!(" {key}={value}\n");
    let mut len = body.len() + 1;
    loop {
        let total = len.to_string().len() + body.len();
        if total == len {
            buf.extend_from_slice(len.to_string().as_bytes());
            buf.extend_from_slice(body.as_bytes());
            break;
        }
        len = total;
    }
}

fn write_octal(slot: &mut [u8], value: u64) {
    let digits = slot.len().saturating_sub(1);
    let mut n = value;
    for i in (0..digits).rev() {
        slot[i] = b'0' + (n & 7) as u8;
        n >>= 3;
    }
    if let Some(last) = slot.last_mut() {
        *last = 0;
    }
}

fn write_ustar_header(
    out: &mut impl Write,
    name: &str,
    size: u64,
    modified: i64,
    typeflag: u8,
    mode: u64,
) -> io::Result<()> {
    let mut header = [0u8; 512];
    let bytes = name.as_bytes();
    let copy_len = bytes.len().min(100);
    header[..copy_len].copy_from_slice(&bytes[..copy_len]);
    write_octal(&mut header[100..108], mode);
    write_octal(&mut header[108..116], 0);
    write_octal(&mut header[116..124], 0);
    write_octal(&mut header[124..136], size.min(TAR_OCTAL_MAX_SIZE));
    write_octal(&mut header[136..148], modified.max(0) as u64);
    header[148..156].fill(b' ');
    header[156] = typeflag;
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u32 = header.iter().map(|b| u32::from(*b)).sum();
    write_octal(&mut header[148..155], u64::from(sum));
    header[155] = b' ';
    out.write_all(&header)
}

fn write_tar_pad(out: &mut impl Write, written: u64) -> io::Result<()> {
    let rem = (written % 512) as usize;
    if rem != 0 {
        let zeros = [0u8; 512];
        out.write_all(&zeros[..512 - rem])?;
    }
    Ok(())
}

fn write_tar_entries(
    out: &mut impl Write,
    plan: &[PlanItem],
    control: &JobControl,
    done: &AtomicU64,
    items_done: &AtomicUsize,
    skipped: &mut Vec<String>,
    report: &(impl Fn(&str, bool) + Sync),
) -> io::Result<()> {
    let mut chunk = vec![0u8; STREAM_CHUNK];
    for item in plan {
        if control.wait_if_paused() {
            return Ok(());
        }
        if item.folder {
            let need_pax = !item.entry.is_ascii() || item.entry.len() > 100;
            if need_pax {
                let mut pax = Vec::new();
                push_pax_record(&mut pax, "path", &item.entry);
                write_ustar_header(out, "PaxHeader", pax.len() as u64, item.modified, b'x', 0o644)?;
                out.write_all(&pax)?;
                write_tar_pad(out, pax.len() as u64)?;
            }
            let fallback: String = item
                .entry
                .chars()
                .map(|c| if c.is_ascii() { c } else { '_' })
                .take(99)
                .collect();
            let ustar_name = if need_pax { fallback.as_str() } else { item.entry.as_str() };
            write_ustar_header(out, ustar_name, 0, item.modified, b'5', 0o755)?;
            continue;
        }
        let mut file = match File::open(&item.disk) {
            Ok(file) => file,
            Err(error) if is_source_read_error(&error) => {
                skipped.push(item.entry.clone());
                continue;
            }
            Err(error) => return Err(error),
        };
        let size = file.metadata().map_or(item.size, |m| m.len());
        let need_path_pax = !item.entry.is_ascii() || item.entry.len() > 100;
        let need_size_pax = size > TAR_OCTAL_MAX_SIZE;
        if need_path_pax || need_size_pax {
            let mut pax = Vec::new();
            if need_path_pax {
                push_pax_record(&mut pax, "path", &item.entry);
            }
            if need_size_pax {
                push_pax_record(&mut pax, "size", &size.to_string());
            }
            write_ustar_header(out, "PaxHeader", pax.len() as u64, item.modified, b'x', 0o644)?;
            out.write_all(&pax)?;
            write_tar_pad(out, pax.len() as u64)?;
        }
        let fallback: String = item
            .entry
            .chars()
            .map(|c| if c.is_ascii() { c } else { '_' })
            .take(99)
            .collect();
        let ustar_name = if need_path_pax { fallback.as_str() } else { item.entry.as_str() };
        write_ustar_header(out, ustar_name, size, item.modified, b'0', 0o644)?;
        report(&item.entry, false);
        let mut remaining = size;
        while remaining > 0 {
            if control.wait_if_paused() {
                return Ok(());
            }
            let want = (remaining as usize).min(chunk.len());
            match file.read(&mut chunk[..want]) {
                Ok(0) => {
                    chunk[..want].fill(0);
                    out.write_all(&chunk[..want])?;
                    remaining -= want as u64;
                }
                Ok(read) => {
                    out.write_all(&chunk[..read])?;
                    remaining -= read as u64;
                    done.fetch_add(read as u64, Ordering::Relaxed);
                    report(&item.entry, false);
                }
                Err(error) if is_source_read_error(&error) => {
                    skipped.push(item.entry.clone());
                    let zeros = [0u8; 4096];
                    while remaining > 0 {
                        let pad = (remaining as usize).min(zeros.len());
                        out.write_all(&zeros[..pad])?;
                        remaining -= pad as u64;
                    }
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        write_tar_pad(out, size)?;
        items_done.fetch_add(1, Ordering::Relaxed);
        report(&item.entry, false);
    }
    out.write_all(&[0u8; 1024])
}

fn write_tar(
    plan: &[PlanItem],
    file: CountingFile,
    gzip_level: Option<u32>,
    control: &JobControl,
    done: &AtomicU64,
    items_done: &AtomicUsize,
    skipped: &mut Vec<String>,
    report: &(impl Fn(&str, bool) + Sync),
) -> io::Result<()> {
    let buffered = BufWriter::with_capacity(STREAM_CHUNK, file);
    if let Some(level) = gzip_level {
        let mut gz = GzEncoder::new(buffered, Compression::new(level));
        write_tar_entries(&mut gz, plan, control, done, items_done, skipped, report)?;
        if control.is_cancelled() {
            return Ok(());
        }
        let mut out = gz.finish()?;
        out.flush()
    } else {
        let mut out = buffered;
        write_tar_entries(&mut out, plan, control, done, items_done, skipped, report)?;
        if control.is_cancelled() {
            return Ok(());
        }
        out.flush()
    }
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
        assert!(should_deflate_sample_level(&repeated, CompressLevel::Fast.deflate_level()).is_some());
        let mut x = 0x1234_5678_9abc_def0u64;
        let random: Vec<u8> = (0..8192)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        assert!(should_deflate_sample_level(&random, CompressLevel::Fast.deflate_level()).is_none());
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
        let control = JobControl::new();
        let out = compress_with(&sources, &dir.to_string_lossy(), "pack", ArchiveFormat::Zip, CompressLevel::Fast, control, |_| {});
        assert!(!out.cancelled);
        assert!(out.error.is_none(), "{:?}", out.error);
        assert!(out.skipped.is_empty());
        assert!(out.output_bytes > 0);
        assert_eq!(out.items_done, 2);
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
        let second = compress_with(&sources, &dir.to_string_lossy(), "pack", ArchiveFormat::Zip, CompressLevel::Fast, JobControl::new(), |_| {});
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
        let control = JobControl::new();
        let stop = Arc::clone(&control);
        let out = compress_with(
            &[src.to_string_lossy().into_owned()],
            &dir.to_string_lossy(),
            "keep",
            ArchiveFormat::Zip,
            CompressLevel::Fast,
            control,
            move |_| {
                stop.cancel();
            },
        );
        assert!(out.cancelled);
        assert!(out.path.is_none());
        assert_eq!(std::fs::read(&keep).unwrap_or_default(), b"original");
        let temps: Vec<_> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".lynko-arch-"))
            .collect();
        assert!(temps.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pause_resume_and_cancel_while_paused_work_cleanly() {
        let dir = temp_dir("pause");
        let src = dir.join("payload.txt");
        let _ = std::fs::write(&src, "lynko pause test line\n".repeat(40000));
        let sources = vec![src.to_string_lossy().into_owned()];

        let control = JobControl::new();
        control.set_paused(true);
        let resume = Arc::clone(&control);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            resume.set_paused(false);
        });
        let out = compress_with(&sources, &dir.to_string_lossy(), "resumed", ArchiveFormat::Zip, CompressLevel::Fast, control, |_| {});
        let _ = handle.join();
        assert!(!out.cancelled && out.error.is_none());
        assert!(out.path.as_deref().is_some_and(|p| Path::new(p).is_file()));

        let control2 = JobControl::new();
        control2.set_paused(true);
        let cancel = Arc::clone(&control2);
        let handle2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            cancel.cancel();
        });
        let out2 = compress_with(&sources, &dir.to_string_lossy(), "cancelled", ArchiveFormat::Zip, CompressLevel::Fast, control2, |_| {});
        let _ = handle2.join();
        assert!(out2.cancelled && out2.path.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_7z_tar_and_targz_with_utf8_and_empty_folders() {
        let dir = temp_dir("formats");
        let empty = dir.join("Vacía");
        let nested = dir.join("Proyecto");
        let long_dir = nested.join("carpeta_con_un_nombre_muy_largo_para_forzar_cabecera_pax_en_tar_ustar_1234567890_1234567890");
        let _ = std::fs::create_dir_all(&empty);
        let _ = std::fs::create_dir_all(&long_dir);
        let _ = std::fs::write(long_dir.join("notas_año.txt"), "hello world ".repeat(400));
        let _ = std::fs::write(nested.join("foto.jpg"), vec![0xABu8; 4096]);
        let sources = vec![
            empty.to_string_lossy().into_owned(),
            nested.to_string_lossy().into_owned(),
        ];

        let out_7z = compress_with(
            &sources,
            &dir.to_string_lossy(),
            "pack",
            ArchiveFormat::SevenZ,
            CompressLevel::Fast,
            JobControl::new(),
            |_| {},
        );
        assert!(out_7z.error.is_none(), "{:?}", out_7z.error);
        let p7z = out_7z.path.as_deref().unwrap_or("");
        assert!(p7z.ends_with("pack.7z"));
        let b7z = std::fs::read(p7z).unwrap_or_default();
        assert!(b7z.starts_with(b"7z\xBC\xAF\x27\x1C"));

        let out_tar = compress_with(
            &sources,
            &dir.to_string_lossy(),
            "pack",
            ArchiveFormat::Tar,
            CompressLevel::Normal,
            JobControl::new(),
            |_| {},
        );
        assert!(out_tar.error.is_none(), "{:?}", out_tar.error);
        let ptar = out_tar.path.as_deref().unwrap_or("");
        assert!(ptar.ends_with("pack.tar"));
        let btar = std::fs::read(ptar).unwrap_or_default();
        assert_eq!(btar.len() % 512, 0);
        let tar_text = String::from_utf8_lossy(&btar);
        assert!(tar_text.contains("Vacía/"));
        assert!(tar_text.contains("notas_año.txt"));

        let out_tgz = compress_with(
            &sources,
            &dir.to_string_lossy(),
            "pack",
            ArchiveFormat::TarGz,
            CompressLevel::Normal,
            JobControl::new(),
            |_| {},
        );
        assert!(out_tgz.error.is_none(), "{:?}", out_tgz.error);
        let ptgz = out_tgz.path.as_deref().unwrap_or("");
        assert!(ptgz.ends_with("pack.tar.gz"));
        let btgz = std::fs::read(ptgz).unwrap_or_default();
        assert!(btgz.starts_with(&[0x1F, 0x8B]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn zip_methods(bytes: &[u8]) -> Vec<(String, u16)> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos + 30 <= bytes.len() && &bytes[pos..pos + 4] == b"PK\x03\x04" {
            let method = u16::from_le_bytes([bytes[pos + 8], bytes[pos + 9]]);
            let comp = u32::from_le_bytes([bytes[pos + 18], bytes[pos + 19], bytes[pos + 20], bytes[pos + 21]]) as usize;
            let name_len = u16::from_le_bytes([bytes[pos + 26], bytes[pos + 27]]) as usize;
            let extra_len = u16::from_le_bytes([bytes[pos + 28], bytes[pos + 29]]) as usize;
            let name_start = pos + 30;
            let name_end = name_start + name_len;
            if name_end + extra_len + comp > bytes.len() {
                break;
            }
            let name = String::from_utf8_lossy(&bytes[name_start..name_end]).into_owned();
            out.push((name, method));
            pos = name_end + extra_len + comp;
        }
        out
    }

    #[test]
    fn compression_levels_follow_fast_normal_maximum_rules() {
        let dir = temp_dir("levels");
        let compressible_jpg = dir.join("fake_photo.jpg");
        let random_bin = dir.join("noise.bin");
        let _ = std::fs::write(&compressible_jpg, vec![0x42u8; 49152]);
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let random: Vec<u8> = (0..16384)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        let _ = std::fs::write(&random_bin, &random);
        let sources = vec![
            compressible_jpg.to_string_lossy().into_owned(),
            random_bin.to_string_lossy().into_owned(),
        ];

        let fast = compress_with(&sources, &dir.to_string_lossy(), "fast", ArchiveFormat::Zip, CompressLevel::Fast, JobControl::new(), |_| {});
        assert!(fast.error.is_none(), "{:?}", fast.error);
        let fast_methods = zip_methods(&std::fs::read(fast.path.as_deref().unwrap_or("")).unwrap_or_default());
        assert_eq!(fast_methods, vec![("fake_photo.jpg".to_string(), METHOD_STORED), ("noise.bin".to_string(), METHOD_STORED)]);

        let normal = compress_with(&sources, &dir.to_string_lossy(), "normal", ArchiveFormat::Zip, CompressLevel::Normal, JobControl::new(), |_| {});
        assert!(normal.error.is_none(), "{:?}", normal.error);
        let normal_methods = zip_methods(&std::fs::read(normal.path.as_deref().unwrap_or("")).unwrap_or_default());
        assert_eq!(normal_methods, vec![("fake_photo.jpg".to_string(), METHOD_DEFLATE), ("noise.bin".to_string(), METHOD_STORED)]);

        let maximum = compress_with(&sources, &dir.to_string_lossy(), "max", ArchiveFormat::Zip, CompressLevel::Maximum, JobControl::new(), |_| {});
        assert!(maximum.error.is_none(), "{:?}", maximum.error);
        let max_methods = zip_methods(&std::fs::read(maximum.path.as_deref().unwrap_or("")).unwrap_or_default());
        assert_eq!(max_methods, vec![("fake_photo.jpg".to_string(), METHOD_DEFLATE), ("noise.bin".to_string(), METHOD_DEFLATE)]);

        let sz_fast = compress_with(&sources, &dir.to_string_lossy(), "sz_fast", ArchiveFormat::SevenZ, CompressLevel::Fast, JobControl::new(), |_| {});
        let sz_normal = compress_with(&sources, &dir.to_string_lossy(), "sz_norm", ArchiveFormat::SevenZ, CompressLevel::Normal, JobControl::new(), |_| {});
        let sz_max = compress_with(&sources, &dir.to_string_lossy(), "sz_max", ArchiveFormat::SevenZ, CompressLevel::Maximum, JobControl::new(), |_| {});
        assert!(sz_fast.error.is_none() && sz_normal.error.is_none() && sz_max.error.is_none());
        let len_fast = std::fs::metadata(sz_fast.path.as_deref().unwrap_or("")).map_or(0, |m| m.len());
        let len_normal = std::fs::metadata(sz_normal.path.as_deref().unwrap_or("")).map_or(0, |m| m.len());
        let len_max = std::fs::metadata(sz_max.path.as_deref().unwrap_or("")).map_or(0, |m| m.len());
        assert!(len_normal < len_fast / 2, "normal={len_normal} fast={len_fast}");
        assert!(len_max < len_fast / 2, "max={len_max} fast={len_fast}");
        let gib = 1024 * 1024 * 1024u64;
        let mib = 1024 * 1024u64;
        assert_eq!(max_lzma2_dict(200 * mib, Some(8 * gib)), (40 * mib) as u32);
        assert_eq!(max_lzma2_dict(200 * mib, Some(1800 * mib)), (32 * mib) as u32);
        assert_eq!(max_lzma2_dict(200 * mib, Some(1024 * mib)), (16 * mib) as u32);
        assert_eq!(max_lzma2_dict(200 * mib, Some(400 * mib)), (8 * mib) as u32);
        assert_eq!(max_lzma2_dict(200 * mib, None), (16 * mib) as u32);
        assert_eq!(max_lzma2_dict(10 * mib, Some(8 * gib)), (10 * mib) as u32);
        assert_eq!(max_lzma2_dict(2 * mib, Some(8 * gib)), (2 * mib) as u32);
        assert!(crate::system::available_memory_bytes().unwrap_or(0) > 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

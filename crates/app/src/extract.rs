use crate::archive::{ArchiveFormat, JobControl};
use crate::folder::extension;
use crate::system;
use crate::work::{free_name, join, name_of, stem_length};
use crc32fast::Hasher;
use flate2::read::{DeflateDecoder, GzDecoder};
use sevenz_rust2::{ArchiveReader, Error as SevenZError, Password};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MAX_EXTRACT_BYTES: u64 = 50 * 1024 * 1024 * 1024;
pub const MAX_EXTRACT_ENTRIES: usize = 500_000;
pub const BOMB_MIN_BYTES: u64 = 100 * 1024 * 1024;
pub const BOMB_MAX_RATIO: u64 = 100;
const DISK_MARGIN_BYTES: u64 = 64 * 1024 * 1024;
const STREAM_CHUNK: usize = 256 * 1024;
const WORKER_CHUNK: usize = 64 * 1024;
const EPOCH_GAP_SECS: i64 = 11_644_473_600;
const SEVENZ_MEM_LIMIT_KB: usize = 512 * 1024;

const DOCUMENT_ZIP_EXTENSIONS: [&str; 11] = [
    "docx", "xlsx", "pptx", "docm", "xlsm", "pptm", "odt", "ods", "odp", "epub", "onepkg",
];

const RESERVED_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtractMode {
    Here,
    Subfolder,
    IntoChosen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    Replace,
    KeepBoth,
    Skip,
    Cancel,
}

#[derive(Clone, Debug)]
pub struct ExtractProgress {
    pub done: u64,
    pub total: u64,
    pub written: u64,
    pub items: usize,
    pub items_done: usize,
    pub items_total: usize,
    pub archive_name: String,
    pub current: String,
    pub calculating: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ExtractOutcome {
    pub created: Vec<String>,
    pub touched: Vec<String>,
    pub skipped: Vec<String>,
    pub renamed: Vec<String>,
    pub written_bytes: u64,
    pub items_done: usize,
    pub cancelled: bool,
    pub error: Option<String>,
}

pub fn detect_archive(path: &Path) -> Option<ArchiveFormat> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || system::online_only(&meta) || meta.len() < 4 {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut head = [0u8; 512];
    let read = read_full_or_eof(&mut file, &mut head).ok()?;
    if read >= 6 && &head[..6] == b"7z\xBC\xAF\x27\x1C" {
        return Some(ArchiveFormat::SevenZ);
    }
    if read >= 4
        && (&head[..4] == b"PK\x03\x04"
            || &head[..4] == b"PK\x05\x06"
            || &head[..4] == b"PK\x07\x08")
    {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = extension(&name);
        if DOCUMENT_ZIP_EXTENSIONS.contains(&ext.as_str()) {
            return None;
        }
        return Some(ArchiveFormat::Zip);
    }
    if read >= 3 && head[0] == 0x1F && head[1] == 0x8B && head[2] == 0x08 {
        if file.seek(SeekFrom::Start(0)).is_ok() {
            let mut gz = GzDecoder::new(file);
            let mut tar_head = [0u8; 512];
            if let Ok(got) = read_full_or_eof(&mut gz, &mut tar_head) {
                if got == 512 && is_tar_header(&tar_head) {
                    return Some(ArchiveFormat::TarGz);
                }
                if got == 512 && tar_head.iter().all(|&b| b == 0) {
                    let lower = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
                    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
                        return Some(ArchiveFormat::TarGz);
                    }
                }
            }
        }
        return None;
    }
    if read == 512 && is_tar_header(&head) {
        return Some(ArchiveFormat::Tar);
    }
    None
}

#[derive(Clone, Debug)]
pub struct ArchivePreviewEntry {
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
}

#[derive(Clone, Debug)]
pub struct ArchivePreview {
    pub entries: Vec<ArchivePreviewEntry>,
    pub total_entries: usize,
    pub total_bytes: u64,
    pub truncated: bool,
}

pub fn list_archive_entries(path: &Path, limit: usize) -> Option<ArchivePreview> {
    let format = detect_archive(path)?;
    match format {
        ArchiveFormat::Zip => list_zip_preview(path, limit),
        ArchiveFormat::SevenZ => list_7z_preview(path, limit),
        ArchiveFormat::Tar => list_tar_preview(path, false, limit),
        ArchiveFormat::TarGz => list_tar_preview(path, true, limit),
    }
}

fn list_zip_preview(path: &Path, limit: usize) -> Option<ArchivePreview> {
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let (cd_offset, cd_size, _) = locate_zip_cd(&mut file, file_len).ok()?;
    if cd_size > 64 * 1024 * 1024 {
        return None;
    }
    file.seek(SeekFrom::Start(cd_offset)).ok()?;
    let mut cd = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd).ok()?;
    let mut pos = 0usize;
    let mut entries = Vec::new();
    let mut total_entries = 0usize;
    let mut total_bytes = 0u64;
    let mut truncated = false;
    while pos + 46 <= cd.len() {
        if &cd[pos..pos + 4] != b"PK\x01\x02" {
            break;
        }
        let version_made = read_u16_le(&cd, pos + 4).unwrap_or(0);
        let flags = read_u16_le(&cd, pos + 8).unwrap_or(0);
        let mut compressed = u64::from(read_u32_le(&cd, pos + 20).unwrap_or(0));
        let mut uncompressed = u64::from(read_u32_le(&cd, pos + 24).unwrap_or(0));
        let name_len = read_u16_le(&cd, pos + 28).unwrap_or(0) as usize;
        let extra_len = read_u16_le(&cd, pos + 30).unwrap_or(0) as usize;
        let comment_len = read_u16_le(&cd, pos + 32).unwrap_or(0) as usize;
        let external_attr = read_u32_le(&cd, pos + 38).unwrap_or(0);
        let mut local_offset = u64::from(read_u32_le(&cd, pos + 42).unwrap_or(0));
        let header_end = pos + 46 + name_len + extra_len + comment_len;
        if header_end > cd.len() {
            break;
        }
        let name_bytes = &cd[pos + 46..pos + 46 + name_len];
        let extra_bytes = &cd[pos + 46 + name_len..pos + 46 + name_len + extra_len];
        pos = header_end;
        let raw_name = if (flags & (1 << 11)) != 0 {
            String::from_utf8_lossy(name_bytes).into_owned()
        } else {
            system::decode_oem_bytes(name_bytes)
        };
        let mut extra_mtime = None;
        parse_zip_extra(extra_bytes, &mut uncompressed, &mut compressed, &mut local_offset, &mut extra_mtime);
        let unix_mode = if (version_made >> 8) == 3 {
            (external_attr >> 16) & 0o170000
        } else {
            0
        };
        let is_dir = raw_name.ends_with('/') || raw_name.ends_with('\\') || unix_mode == 0o040000;
        total_entries += 1;
        if !is_dir {
            total_bytes = total_bytes.saturating_add(uncompressed);
        }
        if entries.len() < limit {
            entries.push(ArchivePreviewEntry {
                name: raw_name.trim_end_matches(['/', '\\']).to_string(),
                size: uncompressed,
                is_dir,
            });
        } else {
            truncated = true;
        }
    }
    Some(ArchivePreview {
        entries,
        total_entries,
        total_bytes,
        truncated,
    })
}

pub fn read_members(path: &Path, wanted: impl Fn(&str) -> bool, mut each: impl FnMut(&str, &mut dyn Read)) -> Option<()> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let (start, size, _) = locate_zip_cd(&mut file, length).ok()?;
    if size > 16 * 1024 * 1024 {
        return None;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut list = vec![0u8; size as usize];
    file.read_exact(&mut list).ok()?;
    let mut members = Vec::new();
    let mut rest = list.as_slice();
    while rest.len() >= 46 && rest.starts_with(b"PK\x01\x02") {
        let flags = read_u16_le(rest, 8)?;
        let method = read_u16_le(rest, 10)?;
        let mut compressed = u64::from(read_u32_le(rest, 20)?);
        let mut uncompressed = u64::from(read_u32_le(rest, 24)?);
        let mut offset = u64::from(read_u32_le(rest, 42)?);
        let name = 46 + usize::from(read_u16_le(rest, 28)?);
        let extra = name + usize::from(read_u16_le(rest, 30)?);
        let end = extra + usize::from(read_u16_le(rest, 32)?);
        let label = String::from_utf8_lossy(rest.get(46..name)?).into_owned();
        parse_zip_extra(rest.get(name..extra)?, &mut uncompressed, &mut compressed, &mut offset, &mut None);
        rest = rest.get(end..)?;
        if flags & 1 == 0 && wanted(&label) {
            members.push((label, method, compressed, offset));
        }
    }
    members.sort();
    for (label, method, compressed, offset) in members {
        let Ok(data) = zip_data_offset(&mut file, offset) else { continue };
        if file.seek(SeekFrom::Start(data)).is_err() {
            continue;
        }
        let packed = (&mut file).take(compressed);
        match method {
            0 => each(&label, &mut BufReader::new(packed)),
            8 => each(&label, &mut DeflateDecoder::new(BufReader::new(packed))),
            _ => {}
        }
    }
    Some(())
}

fn list_7z_preview(path: &Path, limit: usize) -> Option<ArchivePreview> {
    let file = File::open(path).ok()?;
    let reader = ArchiveReader::new_with_memory_limit(file, Password::empty(), SEVENZ_MEM_LIMIT_KB).ok()?;
    let files = &reader.archive().files;
    let mut entries = Vec::with_capacity(files.len().min(limit));
    let mut total_bytes = 0u64;
    for entry in files {
        if !entry.is_directory() {
            total_bytes = total_bytes.saturating_add(entry.size);
        }
        if entries.len() < limit {
            entries.push(ArchivePreviewEntry {
                name: entry.name.trim_end_matches(['/', '\\']).to_string(),
                size: entry.size,
                is_dir: entry.is_directory(),
            });
        }
    }
    Some(ArchivePreview {
        truncated: files.len() > limit,
        total_entries: files.len(),
        total_bytes,
        entries,
    })
}

fn list_tar_preview(path: &Path, gzip: bool, limit: usize) -> Option<ArchivePreview> {
    let file = File::open(path).ok()?;
    let mut reader: Box<dyn Read> = if gzip {
        Box::new(GzDecoder::new(BufReader::new(file)))
    } else {
        Box::new(BufReader::new(file))
    };
    let mut entries = Vec::new();
    let mut total_entries = 0usize;
    let mut total_bytes = 0u64;
    let mut truncated = false;
    let mut pax_path: Option<String> = None;
    let mut pax_size: Option<u64> = None;
    let mut gnu_long: Option<String> = None;
    let mut hdr = [0u8; 512];
    let mut scratch = vec![0u8; 65536];
    let mut stream_read = 0u64;
    let max_stream_scan = if gzip { 16 * 1024 * 1024 } else { 256 * 1024 * 1024 };
    loop {
        let n = read_full_or_eof(&mut reader, &mut hdr).ok()?;
        if n < 512 || hdr.iter().all(|&b| b == 0) {
            break;
        }
        stream_read += 512;
        let size = pax_size.take().or_else(|| parse_tar_octal(&hdr[124..136])).unwrap_or(0);
        let typeflag = hdr[156];
        let mut name = parse_tar_cstr(&hdr[0..100]);
        let prefix = parse_tar_cstr(&hdr[345..500]);
        if !prefix.is_empty() {
            name = format!("{prefix}/{name}");
        }
        if let Some(long) = gnu_long.take() {
            name = long;
        }
        if let Some(pax) = pax_path.take() {
            name = pax;
        }
        let pad = (512 - (size % 512)) % 512;
        let skip_len = size.saturating_add(pad);
        if typeflag == b'x' || typeflag == b'L' {
            if size > 0 && size <= 65536 {
                let mut data = vec![0u8; size as usize];
                if reader.read_exact(&mut data).is_ok() {
                    if typeflag == b'x' {
                        let mut dummy_mtime = None;
                        parse_pax_records(&data, &mut pax_path, &mut pax_size, &mut dummy_mtime);
                    } else {
                        gnu_long = Some(String::from_utf8_lossy(&data).trim_end_matches('\0').to_string());
                    }
                    if pad > 0 {
                        let mut pad_buf = [0u8; 512];
                        let _ = reader.read_exact(&mut pad_buf[..pad as usize]);
                    }
                    stream_read += skip_len;
                    continue;
                }
            }
            break;
        }
        let is_dir = typeflag == b'5' || name.ends_with('/');
        total_entries += 1;
        if !is_dir {
            total_bytes = total_bytes.saturating_add(size);
        }
        if entries.len() < limit {
            entries.push(ArchivePreviewEntry {
                name: name.trim_end_matches(['/', '\\']).to_string(),
                size,
                is_dir,
            });
        } else {
            truncated = true;
            if gzip {
                break;
            }
        }
        if stream_read.saturating_add(skip_len) > max_stream_scan {
            truncated = true;
            break;
        }
        let mut rem = skip_len;
        while rem > 0 {
            let chunk = (rem as usize).min(scratch.len());
            if reader.read_exact(&mut scratch[..chunk]).is_err() {
                break;
            }
            rem -= chunk as u64;
        }
        stream_read += skip_len;
    }
    Some(ArchivePreview {
        entries,
        total_entries,
        total_bytes,
        truncated,
    })
}

fn read_full_or_eof(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

fn is_tar_header(buf: &[u8; 512]) -> bool {
    if buf[0] == 0 {
        return false;
    }
    let Some(stored) = parse_tar_octal(&buf[148..156]) else { return false };
    let mut unsigned_sum: u64 = 0;
    let mut signed_sum: i64 = 0;
    for (i, &byte) in buf.iter().enumerate() {
        let b = if (148..156).contains(&i) { b' ' } else { byte };
        unsigned_sum += u64::from(b);
        signed_sum += i64::from(b as i8);
    }
    let checksum_ok = stored == unsigned_sum || (signed_sum >= 0 && stored == signed_sum as u64);
    if !checksum_ok {
        return false;
    }
    if &buf[257..262] == b"ustar" {
        return true;
    }
    matches!(buf[156], 0 | b'0'..=b'7' | b'x' | b'g' | b'L' | b'K')
}

pub fn archive_stem(name: &str) -> String {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    let raw = if lower.ends_with(".tar.gz") && trimmed.len() > 7 {
        &trimmed[..trimmed.len() - 7]
    } else if lower.ends_with(".tgz") && trimmed.len() > 4 {
        &trimmed[..trimmed.len() - 4]
    } else if lower.ends_with(".zip") && trimmed.len() > 4 {
        &trimmed[..trimmed.len() - 4]
    } else if lower.ends_with(".tar") && trimmed.len() > 4 {
        &trimmed[..trimmed.len() - 4]
    } else if lower.ends_with(".7z") && trimmed.len() > 3 {
        &trimmed[..trimmed.len() - 3]
    } else {
        trimmed
    };
    let (clean, _) = sanitize_component(raw);
    if clean.is_empty() {
        "Extracted".to_string()
    } else {
        clean
    }
}

fn is_reserved_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or_default().trim().to_ascii_lowercase();
    RESERVED_NAMES.contains(&stem.as_str())
}

fn sanitize_component(raw: &str) -> (String, bool) {
    let mut renamed = false;
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '*' | '?' | '"' | '<' | '>' | '|') {
            out.push('_');
            renamed = true;
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim_end_matches(['.', ' ']);
    if trimmed.len() != out.len() {
        renamed = true;
    }
    let mut clean = if trimmed.is_empty() {
        if !out.is_empty() {
            renamed = true;
            "_".to_string()
        } else {
            String::new()
        }
    } else {
        trimmed.to_string()
    };
    if !clean.is_empty() && is_reserved_name(&clean) {
        clean = format!("_{clean}");
        renamed = true;
    }
    (clean, renamed)
}

pub fn sanitize_entry_path(raw: &str) -> Result<(Vec<String>, bool), &'static str> {
    if raw.contains('\0') {
        return Err("null byte");
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err("absolute path");
    }
    if raw.contains(':') {
        return Err("drive letter or stream");
    }
    let mut parts = Vec::new();
    let mut any_renamed = false;
    for seg in raw.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err("path traversal");
        }
        if seg.chars().any(char::is_control) {
            return Err("control character");
        }
        let (clean, renamed) = sanitize_component(seg);
        if clean.is_empty() || clean == "." || clean == ".." {
            return Err("invalid name");
        }
        if renamed {
            any_renamed = true;
        }
        parts.push(clean);
    }
    Ok((parts, any_renamed))
}

fn join_safe_path(stage_root: &Path, parts: &[String]) -> io::Result<PathBuf> {
    let mut current = stage_root.to_path_buf();
    for part in parts {
        current.push(part);
    }
    if !current.starts_with(stage_root) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "path escapes destination"));
    }
    Ok(current)
}

fn ensure_safe_dir(stage_root: &Path, parts: &[String], verified: &mut HashSet<PathBuf>) -> io::Result<PathBuf> {
    let mut current = stage_root.to_path_buf();
    for part in parts {
        current.push(part);
        if !current.starts_with(stage_root) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "path escapes destination"));
        }
        if verified.contains(&current) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if system::is_reparse_point(&meta) {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "reparse point blocked"));
                }
            }
            Err(_) => {
                fs::create_dir(&current)?;
            }
        }
        verified.insert(current.clone());
    }
    Ok(current)
}

struct RatioGuard<'a> {
    archive_name: &'a str,
    ask: &'a (dyn Fn(&str, u64, u64) -> bool + Sync),
    decision: Mutex<Option<bool>>,
}

impl<'a> RatioGuard<'a> {
    fn new(archive_name: &'a str, ask: &'a (dyn Fn(&str, u64, u64) -> bool + Sync)) -> Self {
        Self {
            archive_name,
            ask,
            decision: Mutex::new(None),
        }
    }

    fn check(&self, expanded: u64, archive_size: u64) -> Result<(), ExtractErr> {
        if expanded > MAX_EXTRACT_BYTES {
            return Err(ExtractErr::Message(
                "Archive exceeds the 50 GB safety limit (possible zip bomb)".to_string(),
            ));
        }
        if expanded > BOMB_MIN_BYTES
            && archive_size > 0
            && expanded > archive_size.saturating_mul(BOMB_MAX_RATIO)
        {
            let Ok(mut slot) = self.decision.lock() else {
                return Err(ExtractErr::Cancelled);
            };
            let allowed = match *slot {
                Some(prev) => prev,
                None => {
                    let ans = (self.ask)(self.archive_name, expanded, archive_size);
                    *slot = Some(ans);
                    ans
                }
            };
            if !allowed {
                return Err(ExtractErr::Cancelled);
            }
        }
        Ok(())
    }
}

fn check_disk_space(dest: &str, needed: u64) -> Result<(), String> {
    if let Some(free) = system::free_space(dest) {
        if needed.saturating_add(DISK_MARGIN_BYTES) > free {
            return Err("Not enough free disk space to extract this archive".to_string());
        }
    }
    Ok(())
}

static STAGE_TURN: AtomicU64 = AtomicU64::new(0);

fn create_stage_dir(dest: &str) -> io::Result<PathBuf> {
    let pid = std::process::id();
    for _ in 0..64 {
        let turn = STAGE_TURN.fetch_add(1, Ordering::Relaxed);
        let path = Path::new(dest).join(format!(".lynko-ext-{pid}-{turn}"));
        match fs::create_dir(&path) {
            Ok(()) => {
                system::set_hidden(&path, true);
                return Ok(path);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not create staging folder"))
}

fn worker_count() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .saturating_sub(1)
        .max(1)
}

fn unix_to_system_time(seconds: i64) -> Option<SystemTime> {
    if seconds <= 0 {
        return None;
    }
    Some(UNIX_EPOCH + Duration::from_secs(seconds as u64))
}

fn set_file_mtime(file: &File, seconds: i64) {
    if let Some(time) = unix_to_system_time(seconds) {
        let _ = file.set_modified(time);
    }
}

fn restore_dir_times(dirs: &mut [(PathBuf, i64)]) {
    dirs.sort_by(|a, b| b.0.components().count().cmp(&a.0.components().count()));
    for (path, secs) in dirs.iter() {
        if *secs > 0 {
            system::set_modified_time(path, *secs);
        }
    }
}

fn free_file_or_dir_name(folder: &str, name: &str, is_dir: bool) -> String {
    if is_dir {
        return free_name(folder, name);
    }
    let taken = |candidate: &str| fs::symlink_metadata(Path::new(folder).join(candidate)).is_ok();
    if !taken(name) {
        return name.to_string();
    }
    let end = stem_length(name, false);
    let (stem, suffix) = (&name[..end], &name[end..]);
    (2..)
        .map(|number| format!("{stem} ({number}){suffix}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| name.to_string())
}

struct ConflictState<'a> {
    ask: &'a (dyn Fn(&str, bool) -> (ConflictChoice, bool) + Sync),
    remembered: Option<ConflictChoice>,
    cancelled: bool,
}

impl<'a> ConflictState<'a> {
    fn decide(&mut self, name: &str, is_dir: bool) -> ConflictChoice {
        if let Some(choice) = self.remembered {
            return choice;
        }
        let (choice, apply_all) = (self.ask)(name, is_dir);
        if choice == ConflictChoice::Cancel {
            self.cancelled = true;
        } else if apply_all {
            self.remembered = Some(choice);
        }
        choice
    }
}

fn move_entry_into(
    src: &Path,
    dest_dir: &str,
    name: &str,
    conflicts: &mut ConflictState<'_>,
    created: &mut Vec<String>,
    touched: &mut Vec<String>,
    control: &JobControl,
) -> io::Result<()> {
    if control.wait_if_paused() || conflicts.cancelled {
        return Ok(());
    }
    let meta = fs::symlink_metadata(src)?;
    let is_dir = meta.is_dir();
    let target_str = join(dest_dir, name);
    let target = PathBuf::from(&target_str);
    if fs::symlink_metadata(&target).is_err() {
        fs::rename(src, &target)?;
        created.push(target_str.clone());
        touched.push(target_str);
        return Ok(());
    }
    let choice = conflicts.decide(name, is_dir);
    match choice {
        ConflictChoice::Cancel => {
            conflicts.cancelled = true;
            Ok(())
        }
        ConflictChoice::Skip => Ok(()),
        ConflictChoice::KeepBoth => {
            let alt = free_file_or_dir_name(dest_dir, name, is_dir);
            let alt_str = join(dest_dir, &alt);
            fs::rename(src, &alt_str)?;
            created.push(alt_str.clone());
            touched.push(alt_str);
            Ok(())
        }
        ConflictChoice::Replace => {
            let target_is_dir = fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir());
            if is_dir && target_is_dir {
                touched.push(target_str.clone());
                let mut children: Vec<_> = fs::read_dir(src)?.flatten().collect();
                children.sort_by_key(|c| c.file_name());
                for child in children {
                    if control.wait_if_paused() || conflicts.cancelled {
                        return Ok(());
                    }
                    let child_name = child.file_name().to_string_lossy().into_owned();
                    move_entry_into(
                        &child.path(),
                        &target_str,
                        &child_name,
                        conflicts,
                        created,
                        touched,
                        control,
                    )?;
                }
                let _ = fs::remove_dir(src);
                Ok(())
            } else {
                send_to_bin(&target_str)?;
                fs::rename(src, &target)?;
                touched.push(target_str);
                Ok(())
            }
        }
    }
}

fn send_to_bin(path: &str) -> io::Result<()> {
    let job = crate::work::Job::Delete {
        paths: vec![path.to_string()],
        forever: false,
    };
    match system::perform(&job, 0).error {
        Some(error) => Err(io::Error::other(error)),
        None if fs::symlink_metadata(path).is_ok() => Err(io::ErrorKind::AlreadyExists.into()),
        None => Ok(()),
    }
}

fn finalize_stage(
    stage_dir: &Path,
    dest: &str,
    stem: &str,
    mode: ExtractMode,
    conflicts: &mut ConflictState<'_>,
    created: &mut Vec<String>,
    touched: &mut Vec<String>,
    control: &JobControl,
    had_skipped: bool,
) -> io::Result<()> {
    let mut top: Vec<_> = fs::read_dir(stage_dir)?.flatten().collect();
    top.sort_by_key(|e| e.file_name());
    if top.is_empty() {
        if had_skipped {
            let _ = fs::remove_dir_all(stage_dir);
            return Ok(());
        }
        let folder_name = free_name(dest, stem);
        let final_str = join(dest, &folder_name);
        system::set_hidden(stage_dir, false);
        fs::rename(stage_dir, &final_str)?;
        created.push(final_str.clone());
        touched.push(final_str);
        return Ok(());
    }
    let wrap_in_folder = match mode {
        ExtractMode::Subfolder => true,
        ExtractMode::Here => top.len() > 1,
        ExtractMode::IntoChosen => false,
    };
    if wrap_in_folder {
        let folder_name = free_name(dest, stem);
        let final_str = join(dest, &folder_name);
        system::set_hidden(stage_dir, false);
        fs::rename(stage_dir, &final_str)?;
        created.push(final_str.clone());
        touched.push(final_str);
        return Ok(());
    }
    for entry in top {
        if control.wait_if_paused() || conflicts.cancelled {
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        move_entry_into(
            &entry.path(),
            dest,
            &name,
            conflicts,
            created,
            touched,
            control,
        )?;
    }
    let _ = fs::remove_dir_all(stage_dir);
    Ok(())
}

pub fn extract_archives(
    archives: &[String],
    dest: &str,
    mode: ExtractMode,
    control: Arc<JobControl>,
    progress: impl Fn(ExtractProgress) + Send + Sync,
    ask_conflict: impl Fn(&str, bool) -> (ConflictChoice, bool) + Send + Sync,
    ask_password: impl Fn(&str, bool) -> Option<String> + Send + Sync,
    ask_ratio: impl Fn(&str, u64, u64) -> bool + Send + Sync,
) -> ExtractOutcome {
    let mut outcome = ExtractOutcome::default();
    if archives.is_empty() {
        outcome.error = Some("No archives selected".to_string());
        return outcome;
    }
    let effective_mode = if archives.len() > 1 {
        ExtractMode::Subfolder
    } else {
        mode
    };
    let mut conflicts = ConflictState {
        ask: &ask_conflict,
        remembered: None,
        cancelled: false,
    };
    for raw_path in archives {
        if control.wait_if_paused() || conflicts.cancelled {
            outcome.cancelled = true;
            break;
        }
        let path = Path::new(raw_path);
        let archive_name = name_of(raw_path);
        let stem = archive_stem(&archive_name);
        let Some(format) = detect_archive(path) else {
            outcome.error = Some(format!("Unsupported or unreadable archive: {archive_name}"));
            return outcome;
        };
        progress(ExtractProgress {
            done: 0,
            total: 0,
            written: 0,
            items: 0,
            items_done: 0,
            items_total: 0,
            archive_name: archive_name.clone(),
            current: String::new(),
            calculating: true,
        });
        let stage_dir = match create_stage_dir(dest) {
            Ok(dir) => dir,
            Err(err) => {
                outcome.error = Some(err.to_string());
                return outcome;
            }
        };
        let mut skipped = Vec::new();
        let mut renamed = Vec::new();
        let ratio = RatioGuard::new(&archive_name, &ask_ratio);
        let res = match format {
            ArchiveFormat::Zip => extract_zip(
                path,
                &archive_name,
                &stage_dir,
                dest,
                &control,
                &progress,
                &ask_password,
                &ratio,
                &mut skipped,
                &mut renamed,
            ),
            ArchiveFormat::SevenZ => extract_7z(
                path,
                &archive_name,
                &stage_dir,
                dest,
                &control,
                &progress,
                &ratio,
                &mut skipped,
                &mut renamed,
            ),
            ArchiveFormat::Tar => extract_tar(
                path,
                &archive_name,
                false,
                &stage_dir,
                dest,
                &control,
                &progress,
                &ratio,
                &mut skipped,
                &mut renamed,
            ),
            ArchiveFormat::TarGz => extract_tar(
                path,
                &archive_name,
                true,
                &stage_dir,
                dest,
                &control,
                &progress,
                &ratio,
                &mut skipped,
                &mut renamed,
            ),
        };
        if control.is_cancelled() {
            let _ = fs::remove_dir_all(&stage_dir);
            outcome.cancelled = true;
            return outcome;
        }
        match res {
            Ok((written, files_done)) => {
                outcome.written_bytes = outcome.written_bytes.saturating_add(written);
                outcome.items_done = outcome.items_done.saturating_add(files_done);
                let had_skipped = !skipped.is_empty();
                outcome.skipped.extend(skipped);
                outcome.renamed.extend(renamed);
                if let Err(err) = finalize_stage(
                    &stage_dir,
                    dest,
                    &stem,
                    effective_mode,
                    &mut conflicts,
                    &mut outcome.created,
                    &mut outcome.touched,
                    &control,
                    had_skipped,
                ) {
                    let _ = fs::remove_dir_all(&stage_dir);
                    outcome.error = Some(err.to_string());
                    return outcome;
                }
                if conflicts.cancelled || control.is_cancelled() {
                    let _ = fs::remove_dir_all(&stage_dir);
                    outcome.cancelled = true;
                    return outcome;
                }
            }
            Err(ExtractErr::Cancelled) => {
                let _ = fs::remove_dir_all(&stage_dir);
                outcome.cancelled = true;
                return outcome;
            }
            Err(ExtractErr::Message(msg)) => {
                let _ = fs::remove_dir_all(&stage_dir);
                outcome.error = Some(msg);
                return outcome;
            }
        }
    }
    outcome
}

enum ExtractErr {
    Cancelled,
    Message(String),
}

impl From<io::Error> for ExtractErr {
    fn from(err: io::Error) -> Self {
        Self::Message(err.to_string())
    }
}

fn crc32_table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for i in 0..256 {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            table[i] = c;
        }
        table
    })
}

#[derive(Clone)]
struct ZipCrypto {
    keys: [u32; 3],
}

impl ZipCrypto {
    fn new(password: &[u8]) -> Self {
        let mut state = Self {
            keys: [0x1234_5678, 0x2345_6789, 0x3456_7890],
        };
        for &b in password {
            state.update(b);
        }
        state
    }

    fn update(&mut self, byte: u8) {
        let table = crc32_table();
        self.keys[0] = (self.keys[0] >> 8) ^ table[((self.keys[0] ^ u32::from(byte)) & 0xFF) as usize];
        self.keys[1] = self.keys[1]
            .wrapping_add(self.keys[0] & 0xFF)
            .wrapping_mul(134_775_813)
            .wrapping_add(1);
        let top = (self.keys[1] >> 24) as u8;
        self.keys[2] = (self.keys[2] >> 8) ^ table[((self.keys[2] ^ u32::from(top)) & 0xFF) as usize];
    }

    fn keystream_byte(&self) -> u8 {
        let temp = (self.keys[2] & 0xFFFF) | 2;
        ((temp.wrapping_mul(temp ^ 1)) >> 8) as u8
    }

    fn decrypt_byte(&mut self, cipher: u8) -> u8 {
        let plain = cipher ^ self.keystream_byte();
        self.update(plain);
        plain
    }

    fn decrypt_slice(&mut self, buf: &mut [u8]) {
        for byte in buf.iter_mut() {
            *byte = self.decrypt_byte(*byte);
        }
    }
}

struct ZipCryptoReader<R> {
    inner: R,
    crypto: ZipCrypto,
}

impl<R: Read> Read for ZipCryptoReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.crypto.decrypt_slice(&mut buf[..n]);
        Ok(n)
    }
}

struct ZipEntry {
    raw_name: String,
    parts: Vec<String>,
    is_dir: bool,
    method: u16,
    flags: u16,
    crc: u32,
    compressed: u64,
    uncompressed: u64,
    local_offset: u64,
    mod_time: u16,
    mtime_utc: i64,
    encrypted: bool,
}

fn dos_to_unix_utc(dos_time: u16, dos_date: u16) -> i64 {
    if dos_date == 0 {
        return 0;
    }
    let year = i64::from((dos_date >> 9) & 0x7F) + 1980;
    let month = i64::from((dos_date >> 5) & 0x0F).clamp(1, 12);
    let day = i64::from(dos_date & 0x1F).clamp(1, 31);
    let hour = i64::from((dos_time >> 11) & 0x1F).clamp(0, 23);
    let minute = i64::from((dos_time >> 5) & 0x3F).clamp(0, 59);
    let second = i64::from((dos_time & 0x1F) * 2).clamp(0, 59);
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let local_secs = days * 86_400 + hour * 3600 + minute * 60 + second;
    system::local_to_utc(local_secs)
}

fn read_u16_le(slice: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(slice.get(at..at + 2)?.try_into().ok()?))
}

fn read_u32_le(slice: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(slice.get(at..at + 4)?.try_into().ok()?))
}

fn read_u64_le(slice: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(slice.get(at..at + 8)?.try_into().ok()?))
}

fn locate_zip_cd(file: &mut File, file_len: u64) -> Result<(u64, u64, u64), ExtractErr> {
    if file_len < 22 {
        return Err(ExtractErr::Message("Corrupt or truncated ZIP archive".to_string()));
    }
    let tail_len = file_len.min(65_557) as usize;
    let tail_start = file_len - tail_len as u64;
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)?;
    let mut eocd_pos = None;
    for i in (0..=tail.len().saturating_sub(22)).rev() {
        if &tail[i..i + 4] == b"PK\x05\x06" {
            let comment_len = read_u16_le(&tail, i + 20).unwrap_or(0) as usize;
            if i + 22 + comment_len == tail.len() {
                eocd_pos = Some(i);
                break;
            }
        }
    }
    let Some(pos) = eocd_pos else {
        return Err(ExtractErr::Message("Could not find ZIP directory".to_string()));
    };
    let eocd_abs = tail_start + pos as u64;
    let mut entries = u64::from(read_u16_le(&tail, pos + 10).unwrap_or(0));
    let mut cd_size = u64::from(read_u32_le(&tail, pos + 12).unwrap_or(0));
    let mut cd_offset = u64::from(read_u32_le(&tail, pos + 16).unwrap_or(0));

    if eocd_abs >= 20 {
        let mut loc = [0u8; 20];
        file.seek(SeekFrom::Start(eocd_abs - 20))?;
        if file.read_exact(&mut loc).is_ok() && &loc[..4] == b"PK\x07\x06" {
            if let Some(eocd64_off) = read_u64_le(&loc, 8) {
                if eocd64_off + 56 <= file_len {
                    let mut eocd64 = [0u8; 56];
                    file.seek(SeekFrom::Start(eocd64_off))?;
                    if file.read_exact(&mut eocd64).is_ok() && &eocd64[..4] == b"PK\x06\x06" {
                        entries = read_u64_le(&eocd64, 32).unwrap_or(entries);
                        cd_size = read_u64_le(&eocd64, 40).unwrap_or(cd_size);
                        cd_offset = read_u64_le(&eocd64, 48).unwrap_or(cd_offset);
                    }
                }
            }
        }
    }
    if cd_offset > file_len || cd_offset.saturating_add(cd_size) > file_len {
        return Err(ExtractErr::Message("Invalid ZIP central directory bounds".to_string()));
    }
    if entries > MAX_EXTRACT_ENTRIES as u64 {
        return Err(ExtractErr::Message(format!(
            "Archive has too many entries (limit {MAX_EXTRACT_ENTRIES})"
        )));
    }
    Ok((cd_offset, cd_size, entries))
}

fn parse_zip_extra(
    extra: &[u8],
    uncompressed: &mut u64,
    compressed: &mut u64,
    local_offset: &mut u64,
    mtime_utc: &mut Option<i64>,
) {
    let mut pos = 0usize;
    while pos + 4 <= extra.len() {
        let tag = read_u16_le(extra, pos).unwrap_or(0);
        let size = read_u16_le(extra, pos + 2).unwrap_or(0) as usize;
        pos += 4;
        if pos + size > extra.len() {
            break;
        }
        let body = &extra[pos..pos + size];
        pos += size;
        if tag == 0x0001 {
            let mut cursor = 0usize;
            if *uncompressed == 0xFFFF_FFFF && cursor + 8 <= body.len() {
                if let Some(v) = read_u64_le(body, cursor) {
                    *uncompressed = v;
                }
                cursor += 8;
            }
            if *compressed == 0xFFFF_FFFF && cursor + 8 <= body.len() {
                if let Some(v) = read_u64_le(body, cursor) {
                    *compressed = v;
                }
                cursor += 8;
            }
            if *local_offset == 0xFFFF_FFFF && cursor + 8 <= body.len() {
                if let Some(v) = read_u64_le(body, cursor) {
                    *local_offset = v;
                }
            }
        } else if tag == 0x5455 && body.len() >= 5 && (body[0] & 1) != 0 {
            if let Some(v) = read_u32_le(body, 1) {
                *mtime_utc = Some(i64::from(v as i32));
            }
        } else if tag == 0x000A && body.len() >= 16 {
            let mut cursor = 4usize;
            while cursor + 4 <= body.len() {
                let sub_tag = read_u16_le(body, cursor).unwrap_or(0);
                let sub_len = read_u16_le(body, cursor + 2).unwrap_or(0) as usize;
                cursor += 4;
                if cursor + sub_len > body.len() {
                    break;
                }
                if sub_tag == 0x0001 && sub_len >= 8 {
                    if let Some(ticks) = read_u64_le(body, cursor) {
                        let secs = (ticks / 10_000_000) as i64 - EPOCH_GAP_SECS;
                        if secs > 0 {
                            *mtime_utc = Some(secs);
                        }
                    }
                }
                cursor += sub_len;
            }
        }
    }
}

fn verify_zip_password(
    file: &mut File,
    entry: &ZipEntry,
    password: &str,
) -> Result<bool, ExtractErr> {
    if entry.compressed < 12 {
        return Ok(false);
    }
    let data_offset = zip_data_offset(file, entry.local_offset)?;
    file.seek(SeekFrom::Start(data_offset))?;
    let mut header = [0u8; 12];
    file.read_exact(&mut header)?;
    let mut crypto = ZipCrypto::new(password.as_bytes());
    crypto.decrypt_slice(&mut header);
    let expected = if (entry.flags & (1 << 3)) != 0 {
        (entry.mod_time >> 8) as u8
    } else {
        (entry.crc >> 24) as u8
    };
    if header[11] != expected {
        return Ok(false);
    }
    if entry.uncompressed <= 2 * 1024 * 1024 {
        let payload = entry.compressed - 12;
        let limited = file.take(payload);
        let decrypted = ZipCryptoReader { inner: limited, crypto };
        let mut hasher = Hasher::new();
        let mut buf = [0u8; 16384];
        let mut total = 0u64;
        let ok = if entry.method == 0 {
            let mut r = decrypted;
            loop {
                match r.read(&mut buf) {
                    Ok(0) => break true,
                    Ok(n) => {
                        total = total.saturating_add(n as u64);
                        if total > entry.uncompressed.saturating_add(64) {
                            break false;
                        }
                        hasher.update(&buf[..n]);
                    }
                    Err(_) => break false,
                }
            }
        } else if entry.method == 8 {
            let mut r = DeflateDecoder::new(decrypted);
            loop {
                match r.read(&mut buf) {
                    Ok(0) => break true,
                    Ok(n) => {
                        total = total.saturating_add(n as u64);
                        if total > entry.uncompressed.saturating_add(64) {
                            break false;
                        }
                        hasher.update(&buf[..n]);
                    }
                    Err(_) => break false,
                }
            }
        } else {
            return Err(ExtractErr::Message(format!(
                "Unsupported ZIP compression method ({})",
                entry.method
            )));
        };
        if !ok || total != entry.uncompressed || hasher.finalize() != entry.crc {
            return Ok(false);
        }
    }
    Ok(true)
}

fn zip_data_offset(file: &mut File, local_offset: u64) -> io::Result<u64> {
    file.seek(SeekFrom::Start(local_offset))?;
    let mut local = [0u8; 30];
    file.read_exact(&mut local)?;
    if &local[..4] != b"PK\x03\x04" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid ZIP local header"));
    }
    let name_len = read_u16_le(&local, 26).unwrap_or(0) as u64;
    let extra_len = read_u16_le(&local, 28).unwrap_or(0) as u64;
    Ok(local_offset + 30 + name_len + extra_len)
}

fn extract_zip_entry(
    file: &mut File,
    entry: &ZipEntry,
    stage_root: &Path,
    archive_size: u64,
    password: Option<&str>,
    control: &JobControl,
    ratio: &RatioGuard<'_>,
    done: &AtomicU64,
    written_total: &AtomicU64,
    on_tick: &(impl Fn(&str) + Sync),
    chunk_buf: &mut [u8],
) -> Result<(), ExtractErr> {
    let target = join_safe_path(stage_root, &entry.parts)?;
    if entry.is_dir {
        fs::create_dir_all(&target)?;
        return Ok(());
    }
    let data_offset = zip_data_offset(file, entry.local_offset)?;
    file.seek(SeekFrom::Start(data_offset))?;
    let mut out_file = OpenOptions::new().write(true).create(true).truncate(true).open(&target)?;
    let mut hasher = Hasher::new();
    let mut file_bytes = 0u64;

    if entry.encrypted {
        let Some(pw) = password else {
            return Err(ExtractErr::Message("This ZIP archive is password-protected".to_string()));
        };
        if entry.compressed < 12 {
            return Err(ExtractErr::Message("Corrupt encrypted ZIP entry".to_string()));
        }
        let mut enc_header = [0u8; 12];
        file.read_exact(&mut enc_header)?;
        let mut crypto = ZipCrypto::new(pw.as_bytes());
        crypto.decrypt_slice(&mut enc_header);
        let expected = if (entry.flags & (1 << 3)) != 0 {
            (entry.mod_time >> 8) as u8
        } else {
            (entry.crc >> 24) as u8
        };
        if enc_header[11] != expected {
            return Err(ExtractErr::Message("Incorrect password".to_string()));
        }
        let limited = file.take(entry.compressed - 12);
        let decrypted = ZipCryptoReader { inner: limited, crypto };
        match entry.method {
            0 => stream_copy_checked(
                decrypted,
                &mut out_file,
                &mut hasher,
                &mut file_bytes,
                archive_size,
                control,
                ratio,
                done,
                written_total,
                &entry.raw_name,
                on_tick,
                chunk_buf,
            )?,
            8 => stream_copy_checked(
                DeflateDecoder::new(decrypted),
                &mut out_file,
                &mut hasher,
                &mut file_bytes,
                archive_size,
                control,
                ratio,
                done,
                written_total,
                &entry.raw_name,
                on_tick,
                chunk_buf,
            )?,
            other => {
                return Err(ExtractErr::Message(format!(
                    "Unsupported ZIP compression method ({other})"
                )));
            }
        }
    } else {
        let limited = file.take(entry.compressed);
        match entry.method {
            0 => stream_copy_checked(
                limited,
                &mut out_file,
                &mut hasher,
                &mut file_bytes,
                archive_size,
                control,
                ratio,
                done,
                written_total,
                &entry.raw_name,
                on_tick,
                chunk_buf,
            )?,
            8 => stream_copy_checked(
                DeflateDecoder::new(BufReader::with_capacity(
                    (entry.compressed as usize).clamp(4096, chunk_buf.len()),
                    limited,
                )),
                &mut out_file,
                &mut hasher,
                &mut file_bytes,
                archive_size,
                control,
                ratio,
                done,
                written_total,
                &entry.raw_name,
                on_tick,
                chunk_buf,
            )?,
            other => {
                return Err(ExtractErr::Message(format!(
                    "Unsupported ZIP compression method ({other})"
                )));
            }
        }
    }

    if hasher.finalize() != entry.crc {
        let msg = if entry.encrypted {
            "Incorrect password or corrupt ZIP entry".to_string()
        } else {
            format!("Checksum mismatch in {}", entry.raw_name)
        };
        return Err(ExtractErr::Message(msg));
    }
    set_file_mtime(&out_file, entry.mtime_utc);
    Ok(())
}

fn stream_copy_checked<R: Read>(
    mut reader: R,
    writer: &mut File,
    hasher: &mut Hasher,
    file_bytes: &mut u64,
    archive_size: u64,
    control: &JobControl,
    ratio: &RatioGuard<'_>,
    done: &AtomicU64,
    written_total: &AtomicU64,
    current_name: &str,
    on_tick: &(impl Fn(&str) + Sync),
    buf: &mut [u8],
) -> Result<(), ExtractErr> {
    loop {
        if control.wait_if_paused() {
            return Err(ExtractErr::Cancelled);
        }
        let n = reader.read(buf)?;
        if n == 0 {
            break;
        }
        let total = written_total.fetch_add(n as u64, Ordering::Relaxed).saturating_add(n as u64);
        ratio.check(total, archive_size)?;
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n])?;
        *file_bytes = file_bytes.saturating_add(n as u64);
        done.fetch_add(n as u64, Ordering::Relaxed);
        on_tick(current_name);
    }
    Ok(())
}

fn extract_zip(
    path: &Path,
    archive_name: &str,
    stage_dir: &Path,
    dest: &str,
    control: &Arc<JobControl>,
    progress: &(impl Fn(ExtractProgress) + Sync),
    ask_password: &(impl Fn(&str, bool) -> Option<String> + Sync),
    ratio: &RatioGuard<'_>,
    skipped: &mut Vec<String>,
    renamed: &mut Vec<String>,
) -> Result<(u64, usize), ExtractErr> {
    let mut file = File::open(path)?;
    let archive_size = file.metadata()?.len();
    let (cd_offset, cd_size, _count) = locate_zip_cd(&mut file, archive_size)?;
    if cd_size > 128 * 1024 * 1024 {
        return Err(ExtractErr::Message("ZIP central directory is abnormally large".to_string()));
    }
    file.seek(SeekFrom::Start(cd_offset))?;
    let mut cd = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd)?;

    let mut entries = Vec::new();
    let mut dir_times: Vec<(PathBuf, i64)> = Vec::new();
    let mut pos = 0usize;
    let mut declared_total = 0u64;
    let mut any_encrypted = false;

    while pos + 46 <= cd.len() {
        if control.wait_if_paused() {
            return Err(ExtractErr::Cancelled);
        }
        if &cd[pos..pos + 4] != b"PK\x01\x02" {
            break;
        }
        let version_made = read_u16_le(&cd, pos + 4).unwrap_or(0);
        let flags = read_u16_le(&cd, pos + 8).unwrap_or(0);
        let method = read_u16_le(&cd, pos + 10).unwrap_or(0);
        let mod_time = read_u16_le(&cd, pos + 12).unwrap_or(0);
        let mod_date = read_u16_le(&cd, pos + 14).unwrap_or(0);
        let crc = read_u32_le(&cd, pos + 16).unwrap_or(0);
        let mut compressed = u64::from(read_u32_le(&cd, pos + 20).unwrap_or(0));
        let mut uncompressed = u64::from(read_u32_le(&cd, pos + 24).unwrap_or(0));
        let name_len = read_u16_le(&cd, pos + 28).unwrap_or(0) as usize;
        let extra_len = read_u16_le(&cd, pos + 30).unwrap_or(0) as usize;
        let comment_len = read_u16_le(&cd, pos + 32).unwrap_or(0) as usize;
        let external_attr = read_u32_le(&cd, pos + 38).unwrap_or(0);
        let mut local_offset = u64::from(read_u32_le(&cd, pos + 42).unwrap_or(0));
        let header_end = pos + 46 + name_len + extra_len + comment_len;
        if header_end > cd.len() {
            break;
        }
        let name_bytes = &cd[pos + 46..pos + 46 + name_len];
        let extra_bytes = &cd[pos + 46 + name_len..pos + 46 + name_len + extra_len];
        pos = header_end;

        let raw_name = if (flags & (1 << 11)) != 0 {
            String::from_utf8_lossy(name_bytes).into_owned()
        } else {
            system::decode_oem_bytes(name_bytes)
        };
        let mut extra_mtime = None;
        parse_zip_extra(extra_bytes, &mut uncompressed, &mut compressed, &mut local_offset, &mut extra_mtime);

        let unix_mode = if (version_made >> 8) == 3 {
            (external_attr >> 16) & 0o170000
        } else {
            0
        };
        if unix_mode == 0o120000 {
            skipped.push(raw_name);
            continue;
        }
        let is_dir = raw_name.ends_with('/') || raw_name.ends_with('\\') || unix_mode == 0o040000;
        let encrypted = (flags & 1) != 0;
        if encrypted && !is_dir {
            if method == 99 {
                return Err(ExtractErr::Message(
                    "This ZIP archive uses AES encryption, which is not supported".to_string(),
                ));
            }
            any_encrypted = true;
        }
        let (parts, was_renamed) = match sanitize_entry_path(&raw_name) {
            Ok((parts, was_renamed)) => (parts, was_renamed),
            Err(_) => {
                skipped.push(raw_name);
                continue;
            }
        };
        if parts.is_empty() {
            continue;
        }
        if was_renamed {
            renamed.push(parts.join("/"));
        }
        if entries.len() >= MAX_EXTRACT_ENTRIES {
            return Err(ExtractErr::Message(format!(
                "Archive has too many entries (limit {MAX_EXTRACT_ENTRIES})"
            )));
        }
        declared_total = declared_total.saturating_add(uncompressed);
        if declared_total > MAX_EXTRACT_BYTES {
            return Err(ExtractErr::Message(
                "Archive exceeds the 50 GB safety limit (possible zip bomb)".to_string(),
            ));
        }
        let mtime_utc = extra_mtime.unwrap_or_else(|| dos_to_unix_utc(mod_time, mod_date));
        entries.push(ZipEntry {
            raw_name,
            parts,
            is_dir,
            method,
            flags,
            crc,
            compressed,
            uncompressed,
            local_offset,
            mod_time,
            mtime_utc,
            encrypted: encrypted && !is_dir,
        });
    }

    if let Err(msg) = check_disk_space(dest, declared_total) {
        return Err(ExtractErr::Message(msg));
    }
    ratio.check(declared_total, archive_size)?;

    let mut password: Option<String> = None;
    if any_encrypted {
        if let Some(test_entry) = entries.iter().find(|e| e.encrypted) {
            let mut wrong = false;
            loop {
                if control.wait_if_paused() {
                    return Err(ExtractErr::Cancelled);
                }
                let Some(entered) = ask_password(archive_name, wrong) else {
                    return Err(ExtractErr::Cancelled);
                };
                if verify_zip_password(&mut file, test_entry, &entered)? {
                    password = Some(entered);
                    break;
                }
                wrong = true;
            }
        }
    }

    let mut verified_dirs: HashSet<PathBuf> = HashSet::new();
    let mut file_indices: Vec<usize> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        if control.wait_if_paused() {
            return Err(ExtractErr::Cancelled);
        }
        if entry.is_dir {
            let dir_path = ensure_safe_dir(stage_dir, &entry.parts, &mut verified_dirs)?;
            dir_times.push((dir_path, entry.mtime_utc));
        } else {
            if entry.parts.len() > 1 {
                ensure_safe_dir(stage_dir, &entry.parts[..entry.parts.len() - 1], &mut verified_dirs)?;
            }
            file_indices.push(idx);
        }
    }

    let item_count = entries.len();
    let files_total = file_indices.len();
    let items_done = AtomicUsize::new(0);
    let done = AtomicU64::new(0);
    let written_total = AtomicU64::new(0);
    let last_report = Mutex::new(Instant::now() - Duration::from_secs(1));
    let report = |current: &str, force: bool| {
        if let Ok(mut last) = last_report.lock() {
            if force || last.elapsed() >= Duration::from_millis(100) {
                *last = Instant::now();
                let written = written_total.load(Ordering::Relaxed);
                progress(ExtractProgress {
                    done: done.load(Ordering::Relaxed).min(declared_total),
                    total: declared_total,
                    written,
                    items: item_count,
                    items_done: items_done.load(Ordering::Relaxed),
                    items_total: files_total,
                    archive_name: archive_name.to_string(),
                    current: current.to_string(),
                    calculating: false,
                });
            }
        }
    };
    let on_tick = |current: &str| report(current, false);
    report("", true);

    if file_indices.len() <= 1 {
        let mut buf = vec![0u8; STREAM_CHUNK];
        for idx in file_indices {
            if control.wait_if_paused() {
                return Err(ExtractErr::Cancelled);
            }
            let entry = &entries[idx];
            report(&entry.raw_name, false);
            extract_zip_entry(
                &mut file,
                entry,
                stage_dir,
                archive_size,
                password.as_deref(),
                control,
                ratio,
                &done,
                &written_total,
                &on_tick,
                &mut buf,
            )?;
            items_done.fetch_add(1, Ordering::Relaxed);
            report(&entry.raw_name, false);
        }
    } else {
        let next = AtomicUsize::new(0);
        let first_err: Mutex<Option<ExtractErr>> = Mutex::new(None);
        let failed = AtomicBool::new(false);
        let avg_size = declared_total / file_indices.len().max(1) as u64;
        let max_workers = if avg_size < 16 * 1024 { 4 } else { 8 };
        let workers = worker_count().min(max_workers).min(file_indices.len()).max(1);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let next_ref = &next;
                let first_err_ref = &first_err;
                let failed_ref = &failed;
                let entries_ref = &entries;
                let file_indices_ref = &file_indices;
                let done_ref = &done;
                let written_ref = &written_total;
                let items_done_ref = &items_done;
                let report_ref = &report;
                let on_tick_ref = &on_tick;
                let pw_ref = password.as_deref();
                scope.spawn(move || {
                    let mut handle = match File::open(path) {
                        Ok(f) => f,
                        Err(err) => {
                            failed_ref.store(true, Ordering::Relaxed);
                            if let Ok(mut slot) = first_err_ref.lock() {
                                if slot.is_none() {
                                    *slot = Some(ExtractErr::Message(err.to_string()));
                                }
                            }
                            return;
                        }
                    };
                    let mut buf = vec![0u8; WORKER_CHUNK];
                    loop {
                        if control.wait_if_paused() || failed_ref.load(Ordering::Relaxed) {
                            break;
                        }
                        let pos = next_ref.fetch_add(1, Ordering::Relaxed);
                        let Some(&entry_idx) = file_indices_ref.get(pos) else { break };
                        let entry = &entries_ref[entry_idx];
                        report_ref(&entry.raw_name, false);
                        if let Err(err) = extract_zip_entry(
                            &mut handle,
                            entry,
                            stage_dir,
                            archive_size,
                            pw_ref,
                            control,
                            ratio,
                            done_ref,
                            written_ref,
                            on_tick_ref,
                            &mut buf,
                        ) {
                            failed_ref.store(true, Ordering::Relaxed);
                            if let Ok(mut slot) = first_err_ref.lock() {
                                if slot.is_none() {
                                    *slot = Some(err);
                                }
                            }
                            break;
                        }
                        items_done_ref.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        if let Ok(mut slot) = first_err.lock() {
            if let Some(err) = slot.take() {
                return Err(err);
            }
        };
    }

    if control.is_cancelled() {
        return Err(ExtractErr::Cancelled);
    }
    restore_dir_times(&mut dir_times);
    report("", true);
    Ok((written_total.load(Ordering::Relaxed), items_done.load(Ordering::Relaxed)))
}

fn nt_time_to_unix(ticks: u64) -> i64 {
    (ticks / 10_000_000) as i64 - EPOCH_GAP_SECS
}

fn map_7z_error(err: SevenZError) -> ExtractErr {
    match err {
        SevenZError::PasswordRequired | SevenZError::MaybeBadPassword(_) => ExtractErr::Message(
            "This 7z archive is password-protected, which is not supported".to_string(),
        ),
        SevenZError::UnsupportedCompressionMethod(method) if method.to_ascii_uppercase().contains("AES") => {
            ExtractErr::Message("This 7z archive is password-protected, which is not supported".to_string())
        }
        SevenZError::EntryLimitExceeded { max, .. } => {
            ExtractErr::Message(format!("Archive has too many entries (limit {max})"))
        }
        SevenZError::TotalSizeLimitExceeded { .. } => {
            ExtractErr::Message("Archive exceeds the 50 GB safety limit (possible zip bomb)".to_string())
        }
        SevenZError::MaxMemLimited { .. } => {
            ExtractErr::Message("Archive requires too much memory to decompress safely".to_string())
        }
        other => ExtractErr::Message(other.to_string()),
    }
}

fn extract_7z(
    path: &Path,
    archive_name: &str,
    stage_dir: &Path,
    dest: &str,
    control: &Arc<JobControl>,
    progress: &(impl Fn(ExtractProgress) + Sync),
    ratio: &RatioGuard<'_>,
    skipped: &mut Vec<String>,
    renamed: &mut Vec<String>,
) -> Result<(u64, usize), ExtractErr> {
    let file = File::open(path)?;
    let archive_size = file.metadata()?.len();
    let mut reader = ArchiveReader::new_with_memory_limit(
        file,
        Password::empty(),
        SEVENZ_MEM_LIMIT_KB,
    )
    .map_err(map_7z_error)?;

    let mut declared_total = 0u64;
    let item_count = reader.archive().files.len();
    if item_count > MAX_EXTRACT_ENTRIES {
        return Err(ExtractErr::Message(format!(
            "Archive has too many entries (limit {MAX_EXTRACT_ENTRIES})"
        )));
    }
    let mut files_total = 0usize;
    for entry in &reader.archive().files {
        if !entry.is_directory() {
            files_total += 1;
        }
        declared_total = declared_total.saturating_add(entry.size);
        if declared_total > MAX_EXTRACT_BYTES {
            return Err(ExtractErr::Message(
                "Archive exceeds the 50 GB safety limit (possible zip bomb)".to_string(),
            ));
        }
    }
    if let Err(msg) = check_disk_space(dest, declared_total) {
        return Err(ExtractErr::Message(msg));
    }
    ratio.check(declared_total, archive_size)?;

    reader.set_thread_count(worker_count().min(4) as u32);

    let done = AtomicU64::new(0);
    let written_total = AtomicU64::new(0);
    let items_done = AtomicUsize::new(0);
    let last_report = Mutex::new(Instant::now() - Duration::from_secs(1));
    let report = |current: &str, force: bool| {
        if let Ok(mut last) = last_report.lock() {
            if force || last.elapsed() >= Duration::from_millis(100) {
                *last = Instant::now();
                progress(ExtractProgress {
                    done: done.load(Ordering::Relaxed).min(declared_total),
                    total: declared_total,
                    written: written_total.load(Ordering::Relaxed),
                    items: item_count,
                    items_done: items_done.load(Ordering::Relaxed),
                    items_total: files_total,
                    archive_name: archive_name.to_string(),
                    current: current.to_string(),
                    calculating: false,
                });
            }
        }
    };
    report("", true);

    let mut dir_times: Vec<(PathBuf, i64)> = Vec::new();
    let mut verified_dirs: HashSet<PathBuf> = HashSet::new();
    let mut buf = vec![0u8; STREAM_CHUNK];
    let mut fatal: Option<ExtractErr> = None;

    let iter_res = reader.for_each_entries(|entry, stream| {
        if control.wait_if_paused() {
            fatal = Some(ExtractErr::Cancelled);
            return Ok(false);
        }
        let raw_name = entry.name();
        let is_reparse = entry.has_windows_attributes && (entry.windows_attributes & 0x0400) != 0;
        let unix_symlink = ((entry.windows_attributes >> 16) & 0o170000) == 0o120000;
        if is_reparse || unix_symlink {
            skipped.push(raw_name.to_string());
            if entry.has_stream && entry.size > 0 {
                let _ = io::copy(stream, &mut io::sink());
            }
            return Ok(true);
        }
        let (parts, was_renamed) = match sanitize_entry_path(raw_name) {
            Ok(parsed) => parsed,
            Err(_) => {
                skipped.push(raw_name.to_string());
                if entry.has_stream && entry.size > 0 {
                    let _ = io::copy(stream, &mut io::sink());
                }
                return Ok(true);
            }
        };
        if parts.is_empty() {
            if entry.has_stream && entry.size > 0 {
                let _ = io::copy(stream, &mut io::sink());
            }
            return Ok(true);
        }
        if was_renamed {
            renamed.push(parts.join("/"));
        }
        let mtime = if entry.has_last_modified_date {
            nt_time_to_unix(u64::from(entry.last_modified_date))
        } else {
            0
        };
        if entry.is_directory() {
            match ensure_safe_dir(stage_dir, &parts, &mut verified_dirs) {
                Ok(dir) => dir_times.push((dir, mtime)),
                Err(_) => {
                    skipped.push(raw_name.to_string());
                    return Ok(true);
                }
            }
            return Ok(true);
        }
        if parts.len() > 1 {
            if ensure_safe_dir(stage_dir, &parts[..parts.len() - 1], &mut verified_dirs).is_err() {
                skipped.push(raw_name.to_string());
                if entry.has_stream && entry.size > 0 {
                    let _ = io::copy(stream, &mut io::sink());
                }
                return Ok(true);
            }
        }
        let target = match join_safe_path(stage_dir, &parts) {
            Ok(t) => t,
            Err(_) => {
                skipped.push(raw_name.to_string());
                if entry.has_stream && entry.size > 0 {
                    let _ = io::copy(stream, &mut io::sink());
                }
                return Ok(true);
            }
        };
        report(raw_name, false);
        let mut out_file = match OpenOptions::new().write(true).create(true).truncate(true).open(&target) {
            Ok(f) => f,
            Err(err) => {
                fatal = Some(ExtractErr::Message(err.to_string()));
                return Ok(false);
            }
        };
        if entry.has_stream {
            loop {
                if control.wait_if_paused() {
                    fatal = Some(ExtractErr::Cancelled);
                    return Ok(false);
                }
                let n = match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(err) => {
                        fatal = Some(ExtractErr::Message(err.to_string()));
                        return Ok(false);
                    }
                };
                let total = written_total.fetch_add(n as u64, Ordering::Relaxed).saturating_add(n as u64);
                if let Err(err) = ratio.check(total, archive_size) {
                    fatal = Some(err);
                    return Ok(false);
                }
                if let Err(err) = out_file.write_all(&buf[..n]) {
                    fatal = Some(ExtractErr::Message(err.to_string()));
                    return Ok(false);
                }
                done.fetch_add(n as u64, Ordering::Relaxed);
                report(raw_name, false);
            }
        }
        set_file_mtime(&out_file, mtime);
        items_done.fetch_add(1, Ordering::Relaxed);
        report(raw_name, false);
        Ok(true)
    });

    if let Some(err) = fatal {
        return Err(err);
    }
    if let Err(err) = iter_res {
        return Err(map_7z_error(err));
    }
    if control.is_cancelled() {
        return Err(ExtractErr::Cancelled);
    }
    restore_dir_times(&mut dir_times);
    report("", true);
    Ok((written_total.load(Ordering::Relaxed), items_done.load(Ordering::Relaxed)))
}

fn parse_tar_octal(field: &[u8]) -> Option<u64> {
    if field.first().is_some_and(|&b| b & 0x80 != 0) {
        let mut value = u64::from(field[0] & 0x7F);
        for &b in &field[1..] {
            value = value.checked_shl(8)?.saturating_add(u64::from(b));
        }
        return Some(value);
    }
    let text = std::str::from_utf8(field)
        .ok()?
        .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if text.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(text, 8).ok()
}

fn parse_tar_cstr(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn parse_pax_records(data: &[u8], path_out: &mut Option<String>, size_out: &mut Option<u64>, mtime_out: &mut Option<i64>) {
    let mut pos = 0usize;
    while pos < data.len() {
        let Some(sp) = data[pos..].iter().position(|&b| b == b' ') else { break };
        let Ok(len_str) = std::str::from_utf8(&data[pos..pos + sp]) else { break };
        let Ok(rec_len) = len_str.parse::<usize>() else { break };
        if rec_len == 0 || pos + rec_len > data.len() {
            break;
        }
        let body = &data[pos + sp + 1..pos + rec_len];
        let body = body.strip_suffix(b"\n").unwrap_or(body);
        if let Some(eq) = body.iter().position(|&b| b == b'=') {
            let key = &body[..eq];
            let val = &body[eq + 1..];
            if key == b"path" {
                *path_out = Some(String::from_utf8_lossy(val).into_owned());
            } else if key == b"size" {
                if let Ok(s) = std::str::from_utf8(val) {
                    if let Ok(n) = s.parse::<u64>() {
                        *size_out = Some(n);
                    }
                }
            } else if key == b"mtime" {
                if let Ok(s) = std::str::from_utf8(val) {
                    if let Ok(n) = s.split('.').next().unwrap_or("").parse::<i64>() {
                        *mtime_out = Some(n);
                    }
                }
            }
        }
        pos += rec_len;
    }
}

struct CountingReader<'a, R> {
    inner: R,
    count: &'a AtomicU64,
}

impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

fn discard_exact(reader: &mut impl Read, mut remaining: u64, buf: &mut [u8], control: &JobControl) -> Result<(), ExtractErr> {
    while remaining > 0 {
        if control.wait_if_paused() {
            return Err(ExtractErr::Cancelled);
        }
        let want = (remaining as usize).min(buf.len());
        let n = reader.read(&mut buf[..want])?;
        if n == 0 {
            return Err(ExtractErr::Message("Unexpected end of TAR archive".to_string()));
        }
        remaining -= n as u64;
    }
    Ok(())
}

fn extract_tar(
    path: &Path,
    archive_name: &str,
    gzipped: bool,
    stage_dir: &Path,
    dest: &str,
    control: &Arc<JobControl>,
    progress: &(impl Fn(ExtractProgress) + Sync),
    ratio: &RatioGuard<'_>,
    skipped: &mut Vec<String>,
    renamed: &mut Vec<String>,
) -> Result<(u64, usize), ExtractErr> {
    let file = File::open(path)?;
    let archive_size = file.metadata()?.len();
    if let Err(msg) = check_disk_space(dest, archive_size) {
        return Err(ExtractErr::Message(msg));
    }
    let read_bytes = AtomicU64::new(0);
    let counting = CountingReader {
        inner: BufReader::with_capacity(STREAM_CHUNK, file),
        count: &read_bytes,
    };
    let mut reader: Box<dyn Read> = if gzipped {
        Box::new(GzDecoder::new(counting))
    } else {
        Box::new(counting)
    };

    let last_report = Mutex::new(Instant::now() - Duration::from_secs(1));
    let mut entry_count = 0usize;
    let mut files_done = 0usize;
    let mut written_total = 0u64;
    let mut dir_times: Vec<(PathBuf, i64)> = Vec::new();
    let mut verified_dirs: HashSet<PathBuf> = HashSet::new();
    let mut buf = vec![0u8; STREAM_CHUNK];

    let report = |current: &str, items: usize, items_done: usize, written: u64, force: bool| {
        if let Ok(mut last) = last_report.lock() {
            if force || last.elapsed() >= Duration::from_millis(100) {
                *last = Instant::now();
                progress(ExtractProgress {
                    done: read_bytes.load(Ordering::Relaxed).min(archive_size),
                    total: archive_size,
                    written,
                    items,
                    items_done,
                    items_total: 0,
                    archive_name: archive_name.to_string(),
                    current: current.to_string(),
                    calculating: false,
                });
            }
        }
    };
    report("", 0, 0, 0, true);

    let mut pax_global_path: Option<String> = None;
    let mut pax_global_size: Option<u64> = None;
    let mut pax_global_mtime: Option<i64> = None;
    let mut next_path: Option<String> = None;
    let mut next_size: Option<u64> = None;
    let mut next_mtime: Option<i64> = None;

    loop {
        if control.wait_if_paused() {
            return Err(ExtractErr::Cancelled);
        }
        let mut header = [0u8; 512];
        let got = read_full_or_eof(&mut reader, &mut header)?;
        if got == 0 || header.iter().all(|&b| b == 0) {
            break;
        }
        if got < 512 {
            return Err(ExtractErr::Message("Truncated TAR header".to_string()));
        }
        let typeflag = header[156];
        let header_size = parse_tar_octal(&header[124..136]).unwrap_or(0);
        let header_mtime = parse_tar_octal(&header[136..148]).unwrap_or(0) as i64;
        let size = next_size.take().or(pax_global_size).unwrap_or(header_size);
        let mtime = next_mtime.take().or(pax_global_mtime).unwrap_or(header_mtime);
        let pad = (512 - (size % 512)) % 512;

        if typeflag == b'x' || typeflag == b'g' {
            if size > 4 * 1024 * 1024 {
                return Err(ExtractErr::Message("PAX header is abnormally large".to_string()));
            }
            let mut pax = vec![0u8; size as usize];
            reader.read_exact(&mut pax)?;
            discard_exact(&mut reader, pad, &mut buf, control)?;
            if typeflag == b'x' {
                parse_pax_records(&pax, &mut next_path, &mut next_size, &mut next_mtime);
            } else {
                parse_pax_records(&pax, &mut pax_global_path, &mut pax_global_size, &mut pax_global_mtime);
            }
            continue;
        }
        if typeflag == b'L' {
            if size > 1024 * 1024 {
                return Err(ExtractErr::Message("GNU long name is abnormally large".to_string()));
            }
            let mut raw = vec![0u8; size as usize];
            reader.read_exact(&mut raw)?;
            discard_exact(&mut reader, pad, &mut buf, control)?;
            next_path = Some(parse_tar_cstr(&raw));
            continue;
        }
        if typeflag == b'K' {
            discard_exact(&mut reader, size.saturating_add(pad), &mut buf, control)?;
            continue;
        }

        let raw_name = next_path.take().or_else(|| pax_global_path.clone()).unwrap_or_else(|| {
            let name = parse_tar_cstr(&header[..100]);
            let prefix = if &header[257..262] == b"ustar" {
                parse_tar_cstr(&header[345..500])
            } else {
                String::new()
            };
            if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            }
        });

        let is_symlink_or_special = matches!(typeflag, b'1' | b'2' | b'3' | b'4' | b'6');
        if is_symlink_or_special {
            skipped.push(raw_name);
            discard_exact(&mut reader, size.saturating_add(pad), &mut buf, control)?;
            continue;
        }
        let is_dir = typeflag == b'5' || raw_name.ends_with('/');
        if !is_dir && typeflag != 0 && typeflag != b'0' {
            discard_exact(&mut reader, size.saturating_add(pad), &mut buf, control)?;
            continue;
        }

        let (parts, was_renamed) = match sanitize_entry_path(&raw_name) {
            Ok(parsed) => parsed,
            Err(_) => {
                skipped.push(raw_name);
                discard_exact(&mut reader, size.saturating_add(pad), &mut buf, control)?;
                continue;
            }
        };
        if parts.is_empty() {
            discard_exact(&mut reader, size.saturating_add(pad), &mut buf, control)?;
            continue;
        }
        if was_renamed {
            renamed.push(parts.join("/"));
        }
        entry_count += 1;
        if entry_count > MAX_EXTRACT_ENTRIES {
            return Err(ExtractErr::Message(format!(
                "Archive has too many entries (limit {MAX_EXTRACT_ENTRIES})"
            )));
        }

        if is_dir {
            match ensure_safe_dir(stage_dir, &parts, &mut verified_dirs) {
                Ok(dir) => dir_times.push((dir, mtime)),
                Err(_) => skipped.push(raw_name),
            }
            discard_exact(&mut reader, size.saturating_add(pad), &mut buf, control)?;
            continue;
        }
        if parts.len() > 1 {
            if ensure_safe_dir(stage_dir, &parts[..parts.len() - 1], &mut verified_dirs).is_err() {
                skipped.push(raw_name);
                discard_exact(&mut reader, size.saturating_add(pad), &mut buf, control)?;
                continue;
            }
        }
        let target = match join_safe_path(stage_dir, &parts) {
            Ok(t) => t,
            Err(_) => {
                skipped.push(raw_name);
                discard_exact(&mut reader, size.saturating_add(pad), &mut buf, control)?;
                continue;
            }
        };
        report(&raw_name, entry_count, files_done, written_total, false);
        let mut out_file = OpenOptions::new().write(true).create(true).truncate(true).open(&target)?;
        let mut remaining = size;
        while remaining > 0 {
            if control.wait_if_paused() {
                return Err(ExtractErr::Cancelled);
            }
            let want = (remaining as usize).min(buf.len());
            let n = reader.read(&mut buf[..want])?;
            if n == 0 {
                return Err(ExtractErr::Message("Unexpected end of TAR entry".to_string()));
            }
            written_total = written_total.saturating_add(n as u64);
            ratio.check(written_total, archive_size)?;
            out_file.write_all(&buf[..n])?;
            remaining -= n as u64;
            report(&raw_name, entry_count, files_done, written_total, false);
        }
        set_file_mtime(&out_file, mtime);
        files_done += 1;
        report(&raw_name, entry_count, files_done, written_total, false);
        discard_exact(&mut reader, pad, &mut buf, control)?;
    }

    if control.is_cancelled() {
        return Err(ExtractErr::Cancelled);
    }
    restore_dir_times(&mut dir_times);
    report("", entry_count, files_done, written_total, true);
    Ok((written_total, files_done))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{compress_with, CompressLevel};
    use flate2::write::DeflateEncoder;
    use flate2::Compression;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lynko-ext-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn build_raw_zip(entries: &[(&[u8], &[u8], u16, bool, Option<&str>)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name, data, flags, deflate, password) in entries {
            let local_offset = out.len() as u32;
            let mut hasher = Hasher::new();
            hasher.update(data);
            let crc = hasher.finalize();
            let method: u16 = if deflate { 8 } else { 0 };
            let mut payload = if deflate {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::new(9));
                let _ = enc.write_all(data);
                enc.finish().unwrap_or_default()
            } else {
                data.to_vec()
            };
            let mut final_flags = flags;
            if let Some(pw) = password {
                final_flags |= 1;
                let mut crypto = ZipCrypto::new(pw.as_bytes());
                let mut header = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, (crc >> 24) as u8];
                let mut enc_all = Vec::with_capacity(12 + payload.len());
                for b in header.iter_mut() {
                    let plain = *b;
                    let cipher = plain ^ crypto.keystream_byte();
                    crypto.update(plain);
                    enc_all.push(cipher);
                }
                for &plain in &payload {
                    let cipher = plain ^ crypto.keystream_byte();
                    crypto.update(plain);
                    enc_all.push(cipher);
                }
                payload = enc_all;
            }
            let comp_len = payload.len() as u32;
            let uncomp_len = data.len() as u32;
            let mut lh = [0u8; 30];
            lh[0..4].copy_from_slice(b"PK\x03\x04");
            lh[4..6].copy_from_slice(&20u16.to_le_bytes());
            lh[6..8].copy_from_slice(&final_flags.to_le_bytes());
            lh[8..10].copy_from_slice(&method.to_le_bytes());
            lh[14..18].copy_from_slice(&crc.to_le_bytes());
            lh[18..22].copy_from_slice(&comp_len.to_le_bytes());
            lh[22..26].copy_from_slice(&uncomp_len.to_le_bytes());
            lh[26..28].copy_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&lh);
            out.extend_from_slice(name);
            out.extend_from_slice(&payload);

            let mut ch = [0u8; 46];
            ch[0..4].copy_from_slice(b"PK\x01\x02");
            ch[4..6].copy_from_slice(&20u16.to_le_bytes());
            ch[6..8].copy_from_slice(&20u16.to_le_bytes());
            ch[8..10].copy_from_slice(&final_flags.to_le_bytes());
            ch[10..12].copy_from_slice(&method.to_le_bytes());
            ch[16..20].copy_from_slice(&crc.to_le_bytes());
            ch[20..24].copy_from_slice(&comp_len.to_le_bytes());
            ch[24..28].copy_from_slice(&uncomp_len.to_le_bytes());
            ch[28..30].copy_from_slice(&(name.len() as u16).to_le_bytes());
            ch[42..46].copy_from_slice(&local_offset.to_le_bytes());
            central.extend_from_slice(&ch);
            central.extend_from_slice(name);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);
        let mut eocd = [0u8; 22];
        eocd[0..4].copy_from_slice(b"PK\x05\x06");
        eocd[8..10].copy_from_slice(&(entries.len() as u16).to_le_bytes());
        eocd[10..12].copy_from_slice(&(entries.len() as u16).to_le_bytes());
        eocd[12..16].copy_from_slice(&cd_size.to_le_bytes());
        eocd[16..20].copy_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&eocd);
        out
    }

    #[test]
    fn detects_archives_by_signature_not_extension() {
        let dir = temp_dir("detect");
        let src = dir.join("sample.txt");
        let _ = fs::write(&src, "hello archive ".repeat(200));
        for (fmt, alias) in [
            (ArchiveFormat::Zip, "renamed_zip.dat"),
            (ArchiveFormat::SevenZ, "renamed_7z.bin"),
            (ArchiveFormat::Tar, "renamed_tar.raw"),
            (ArchiveFormat::TarGz, "renamed_tgz.blob"),
        ] {
            let made = compress_with(
                &[src.to_string_lossy().into_owned()],
                &dir.to_string_lossy(),
                "probe",
                fmt,
                CompressLevel::Fast,
                JobControl::new(),
                |_| {},
            );
            let archive_path = made.path.unwrap_or_default();
            let disguised = dir.join(alias);
            let _ = fs::rename(&archive_path, &disguised);
            assert_eq!(detect_archive(&disguised), Some(fmt), "{alias}");
        }
        let docx = dir.join("doc.docx");
        let _ = fs::write(&docx, build_raw_zip(&[(b"a.txt", b"hi", 1 << 11, false, None)]));
        assert_eq!(detect_archive(&docx), None);
        assert_eq!(detect_archive(&src), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitizes_paths_rejects_traversal_and_renames_reserved() {
        assert!(sanitize_entry_path("../evil.txt").is_err());
        assert!(sanitize_entry_path("a/../../evil.txt").is_err());
        assert!(sanitize_entry_path("/etc/passwd").is_err());
        assert!(sanitize_entry_path("\\Windows\\System32\\x.dll").is_err());
        assert!(sanitize_entry_path("C:\\evil.txt").is_err());
        assert!(sanitize_entry_path("C:evil.txt").is_err());
        assert!(sanitize_entry_path("file.txt:ads").is_err());

        let (parts, renamed) = sanitize_entry_path("sub/CON.txt").unwrap_or_default();
        assert_eq!(parts, vec!["sub", "_CON.txt"]);
        assert!(renamed);

        let (parts, renamed) = sanitize_entry_path("NUL").unwrap_or_default();
        assert_eq!(parts, vec!["_NUL"]);
        assert!(renamed);

        let (parts, renamed) = sanitize_entry_path("dir/año/notas.txt").unwrap_or_default();
        assert_eq!(parts, vec!["dir", "año", "notas.txt"]);
        assert!(!renamed);
    }

    #[test]
    fn extracts_zip_7z_tar_targz_and_handles_smart_here_and_conflicts() {
        let dir = temp_dir("roundtrip");
        let src = dir.join("Project");
        let _ = fs::create_dir_all(src.join("empty_sub"));
        let _ = fs::write(src.join("hello_año.txt"), "data ".repeat(1000));
        let sources = vec![src.to_string_lossy().into_owned()];

        for fmt in [ArchiveFormat::Zip, ArchiveFormat::SevenZ, ArchiveFormat::Tar, ArchiveFormat::TarGz] {
            let packed = compress_with(
                &sources,
                &dir.to_string_lossy(),
                "bundle",
                fmt,
                CompressLevel::Fast,
                JobControl::new(),
                |_| {},
            );
            let archive_path = packed.path.unwrap_or_default();
            let out_dir = dir.join(format!("out_{}", fmt.id()));
            let _ = fs::create_dir_all(&out_dir);
            let res = extract_archives(
                &[archive_path],
                &out_dir.to_string_lossy(),
                ExtractMode::Here,
                JobControl::new(),
                |_| {},
                |_, _| (ConflictChoice::KeepBoth, false),
                |_, _| None,
                |_, _, _| false,
            );
            assert!(res.error.is_none(), "{:?}: {:?}", fmt, res.error);
            assert!(res.written_bytes > 0);
            assert_eq!(res.items_done, 1);
            assert!(out_dir.join("Project").join("empty_sub").is_dir());
            assert_eq!(
                fs::read_to_string(out_dir.join("Project").join("hello_año.txt")).unwrap_or_default(),
                "data ".repeat(1000)
            );
        }

        let multi_zip = dir.join("many.zip");
        let _ = fs::write(
            &multi_zip,
            build_raw_zip(&[
                (b"one.txt", b"111", 1 << 11, false, None),
                (b"two.txt", b"222", 1 << 11, false, None),
            ]),
        );
        let here_dir = dir.join("here_many");
        let _ = fs::create_dir_all(&here_dir);
        let res = extract_archives(
            &[multi_zip.to_string_lossy().into_owned()],
            &here_dir.to_string_lossy(),
            ExtractMode::Here,
            JobControl::new(),
            |_| {},
            |_, _| (ConflictChoice::Replace, true),
            |_, _| None,
            |_, _, _| false,
        );
        assert!(res.error.is_none(), "{:?}", res.error);
        assert!(here_dir.join("many").join("one.txt").is_file());
        assert!(here_dir.join("many").join("two.txt").is_file());
        assert!(!here_dir.join("one.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocks_zip_slip_absolute_reserved_bomb_and_handles_password_zip() {
        let dir = temp_dir("safety");
        let out_dir = dir.join("out");
        let _ = fs::create_dir_all(&out_dir);

        let crafted = dir.join("crafted.zip");
        let _ = fs::write(
            &crafted,
            build_raw_zip(&[
                (b"../escape.txt", b"bad", 1 << 11, false, None),
                (b"/abs/evil.txt", b"bad", 1 << 11, false, None),
                (b"C:\\drive\\evil.txt", b"bad", 1 << 11, false, None),
                (b"CON.txt", b"safe-renamed", 1 << 11, false, None),
                (b"ok.txt", b"good", 1 << 11, false, None),
            ]),
        );
        let res = extract_archives(
            &[crafted.to_string_lossy().into_owned()],
            &out_dir.to_string_lossy(),
            ExtractMode::Subfolder,
            JobControl::new(),
            |_| {},
            |_, _| (ConflictChoice::Replace, true),
            |_, _| None,
            |_, _, _| false,
        );
        assert!(res.error.is_none(), "{:?}", res.error);
        assert_eq!(res.skipped.len(), 3);
        assert_eq!(res.renamed, vec!["_CON.txt"]);
        assert!(!dir.join("escape.txt").exists());
        assert_eq!(fs::read_to_string(out_dir.join("crafted").join("ok.txt")).unwrap_or_default(), "good");
        assert_eq!(fs::read_to_string(out_dir.join("crafted").join("_CON.txt")).unwrap_or_default(), "safe-renamed");

        let bomb = dir.join("bomb.zip");
        let zeros = vec![0u8; 110 * 1024 * 1024];
        let _ = fs::write(&bomb, build_raw_zip(&[(b"huge.bin", &zeros, 1 << 11, true, None)]));
        let bomb_out = dir.join("bomb_out");
        let _ = fs::create_dir_all(&bomb_out);
        let ratio_asked = AtomicUsize::new(0);
        let bomb_res = extract_archives(
            &[bomb.to_string_lossy().into_owned()],
            &bomb_out.to_string_lossy(),
            ExtractMode::Subfolder,
            JobControl::new(),
            |_| {},
            |_, _| (ConflictChoice::Replace, true),
            |_, _| None,
            |_, expanded, compressed| {
                ratio_asked.fetch_add(1, Ordering::Relaxed);
                assert!(expanded >= 110 * 1024 * 1024);
                assert!(compressed > 0 && expanded > compressed * BOMB_MAX_RATIO);
                false
            },
        );
        assert_eq!(ratio_asked.load(Ordering::Relaxed), 1);
        assert!(bomb_res.cancelled);
        assert!(bomb_res.error.is_none());
        assert_eq!(fs::read_dir(&bomb_out).map(|d| d.count()).unwrap_or(1), 0);

        let log_line = b"2026-12-31T20:15:00Z INFO worker=4 status=200 path=/api/v1/health latency_ms=1\r\n";
        let mut big_log = Vec::with_capacity(115 * 1024 * 1024);
        while big_log.len() < 112 * 1024 * 1024 {
            big_log.extend_from_slice(log_line);
        }
        let log_zip = dir.join("server_logs.zip");
        let _ = fs::write(&log_zip, build_raw_zip(&[(b"server.log", &big_log, 1 << 11, true, None)]));
        let log_out = dir.join("log_out");
        let _ = fs::create_dir_all(&log_out);
        let log_asked = AtomicUsize::new(0);
        let log_res = extract_archives(
            &[log_zip.to_string_lossy().into_owned()],
            &log_out.to_string_lossy(),
            ExtractMode::Subfolder,
            JobControl::new(),
            |_| {},
            |_, _| (ConflictChoice::Replace, true),
            |_, _| None,
            |_, _, _| {
                log_asked.fetch_add(1, Ordering::Relaxed);
                true
            },
        );
        assert_eq!(log_asked.load(Ordering::Relaxed), 1);
        assert!(log_res.error.is_none(), "{:?}", log_res.error);
        assert!(!log_res.cancelled);
        assert_eq!(
            fs::metadata(log_out.join("server_logs").join("server.log")).map(|m| m.len()).unwrap_or(0),
            big_log.len() as u64
        );

        let hard_called = AtomicUsize::new(0);
        let hard_ask = |_: &str, _: u64, _: u64| {
            hard_called.fetch_add(1, Ordering::Relaxed);
            true
        };
        let hard_guard = RatioGuard::new("too_big.zip", &hard_ask);
        assert!(hard_guard.check(MAX_EXTRACT_BYTES + 1, 1024).is_err());
        assert_eq!(hard_called.load(Ordering::Relaxed), 0);

        let pw_zip = dir.join("secret.zip");
        let _ = fs::write(
            &pw_zip,
            build_raw_zip(&[(b"secret.txt", b"top secret payload", 1 << 11, true, Some("lynko123"))]),
        );
        let pw_out = dir.join("pw_out");
        let _ = fs::create_dir_all(&pw_out);
        let attempts = AtomicUsize::new(0);
        let pw_res = extract_archives(
            &[pw_zip.to_string_lossy().into_owned()],
            &pw_out.to_string_lossy(),
            ExtractMode::Subfolder,
            JobControl::new(),
            |_| {},
            |_, _| (ConflictChoice::Replace, true),
            |_, wrong| {
                let n = attempts.fetch_add(1, Ordering::Relaxed);
                if n == 0 {
                    assert!(!wrong);
                    Some("wrong-pass".to_string())
                } else {
                    assert!(wrong);
                    Some("lynko123".to_string())
                }
            },
            |_, _, _| false,
        );
        assert!(pw_res.error.is_none(), "{:?}", pw_res.error);
        assert_eq!(fs::read_to_string(pw_out.join("secret").join("secret.txt")).unwrap_or_default(), "top secret payload");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pause_resume_and_cancel_while_paused_extract_cleanly() {
        let dir = temp_dir("pause");
        let payload = vec![b'x'; 256 * 1024];
        let mut raw_entries: Vec<(Vec<u8>, &[u8])> = Vec::new();
        for i in 0..24 {
            raw_entries.push((format!("f{i:02}.bin").into_bytes(), payload.as_slice()));
        }
        let specs: Vec<(&[u8], &[u8], u16, bool, Option<&str>)> = raw_entries
            .iter()
            .map(|(n, d)| (n.as_slice(), *d, 1u16 << 11, true, None))
            .collect();
        let archive = dir.join("many.zip");
        let _ = fs::write(&archive, build_raw_zip(&specs));

        let out_resume = dir.join("resume_out");
        let _ = fs::create_dir_all(&out_resume);
        let ctrl = JobControl::new();
        ctrl.set_paused(true);
        let ctrl_worker = Arc::clone(&ctrl);
        let arch_str = archive.to_string_lossy().into_owned();
        let out_str = out_resume.to_string_lossy().into_owned();
        let handle = std::thread::spawn(move || {
            extract_archives(
                &[arch_str],
                &out_str,
                ExtractMode::Subfolder,
                ctrl_worker,
                |_| {},
                |_, _| (ConflictChoice::Replace, true),
                |_, _| None,
                |_, _, _| false,
            )
        });
        std::thread::sleep(Duration::from_millis(80));
        assert!(!handle.is_finished());
        ctrl.set_paused(false);
        let res = handle.join().unwrap_or_default();
        assert!(!res.cancelled);
        assert!(res.error.is_none(), "{:?}", res.error);
        assert_eq!(res.items_done, 24);
        assert_eq!(res.written_bytes, 24 * 256 * 1024);

        let out_cancel = dir.join("cancel_out");
        let _ = fs::create_dir_all(&out_cancel);
        let ctrl2 = JobControl::new();
        ctrl2.set_paused(true);
        let ctrl2_worker = Arc::clone(&ctrl2);
        let arch_str2 = archive.to_string_lossy().into_owned();
        let out_str2 = out_cancel.to_string_lossy().into_owned();
        let handle2 = std::thread::spawn(move || {
            extract_archives(
                &[arch_str2],
                &out_str2,
                ExtractMode::Subfolder,
                ctrl2_worker,
                |_| {},
                |_, _| (ConflictChoice::Replace, true),
                |_, _| None,
                |_, _, _| false,
            )
        });
        std::thread::sleep(Duration::from_millis(80));
        ctrl2.cancel();
        let res2 = handle2.join().unwrap_or_default();
        assert!(res2.cancelled);
        assert_eq!(fs::read_dir(&out_cancel).map(|d| d.count()).unwrap_or(1), 0);

        let _ = fs::remove_dir_all(&dir);
    }
}

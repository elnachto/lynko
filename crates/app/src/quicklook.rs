use crate::extract;
use crate::folder;
use crate::system::{self, Picture};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const TEXT_MAX_BYTES: usize = 96 * 1024;
const TEXT_MAX_LINES: usize = 350;
const ARCHIVE_MAX_ENTRIES: usize = 400;
const FOLDER_MAX_ITEMS: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxLang {
    Plain,
    CStyle,
    Hash,
    Json,
    Markup,
    Sql,
}

#[derive(Clone, Debug)]
pub struct TokenSpan {
    pub text: String,
    pub tone: i32,
}

#[derive(Clone, Debug)]
pub struct HighlightLine {
    pub number: String,
    pub spans: Vec<TokenSpan>,
}

#[derive(Clone, Debug)]
pub struct QuickListItem {
    pub name: String,
    pub detail: String,
    pub is_dir: bool,
}

pub enum PreviewContent {
    Image {
        picture: Picture,
        info: String,
    },
    Text {
        lines: Vec<HighlightLine>,
        note: String,
    },
    Folder {
        count_text: String,
        items: Vec<QuickListItem>,
    },
    Archive {
        summary: String,
        items: Vec<QuickListItem>,
    },
    ShellHandler,
    Fallback {
        icon: Option<Picture>,
        kind: String,
        size: String,
        modified: String,
    },
}

pub fn is_image_extension(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "bmp" | "webp" | "gif" | "ico" | "tif" | "tiff" | "heic" | "avif" | "jfif"
    )
}

pub fn is_media_extension(ext: &str) -> bool {
    matches!(ext, "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "m4v")
}

#[derive(Clone, Copy, Debug)]
pub struct PdfDetails {
    pub aspect: f32,
    pub width_pt: f32,
    pub height_pt: f32,
    pub pages: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct QuickDetails {
    pub facts: Vec<(String, String)>,
    pub path: String,
}

fn parse_pdf_box_dims(data: &[u8]) -> Option<(f32, f32)> {
    let find_box = |needle: &[u8]| -> Option<(usize, f32, f32)> {
        let mut pos = 0usize;
        while pos + needle.len() < data.len() {
            let found = data[pos..]
                .windows(needle.len())
                .position(|w| w == needle)?;
            let idx = pos + found + needle.len();
            pos = idx;
            let mut i = idx;
            while i < data.len() && data[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= data.len() || data[i] != b'[' {
                continue;
            }
            i += 1;
            let end = data[i..data.len().min(i + 96)].iter().position(|&b| b == b']')?;
            let inside = std::str::from_utf8(&data[i..i + end]).ok()?;
            let nums: Vec<f32> = inside
                .split_whitespace()
                .filter_map(|t| t.parse::<f32>().ok())
                .collect();
            if nums.len() >= 4 {
                let w = (nums[2] - nums[0]).abs();
                let h = (nums[3] - nums[1]).abs();
                if w > 10.0 && h > 10.0 {
                    return Some((idx, w, h));
                }
            }
        }
        None
    };
    let (idx, mut w, mut h) = find_box(b"/CropBox").or_else(|| find_box(b"/MediaBox"))?;
    let start = idx.saturating_sub(256);
    let end = (idx + 256).min(data.len());
    let ctx = &data[start..end];
    if let Some(rot_pos) = ctx.windows(7).position(|w| w == b"/Rotate") {
        let after = &ctx[rot_pos + 7..];
        let trimmed = std::str::from_utf8(after).ok().unwrap_or("").trim_start();
        if let Some(tok) = trimmed.split(|c: char| !c.is_ascii_digit() && c != '-').next() {
            if let Ok(deg) = tok.parse::<i32>() {
                if (deg.rem_euclid(360)) == 90 || (deg.rem_euclid(360)) == 270 {
                    std::mem::swap(&mut w, &mut h);
                }
            }
        }
    }
    Some((w, h))
}

fn parse_pdf_pages_count(data: &[u8]) -> Option<u32> {
    let needle = b"/Count";
    let mut pos = 0usize;
    let mut best: Option<u32> = None;
    while pos + needle.len() < data.len() {
        let Some(found) = data[pos..].windows(needle.len()).position(|w| w == needle) else {
            break;
        };
        let idx = pos + found + needle.len();
        pos = idx;
        let ctx_start = idx.saturating_sub(256);
        let ctx_end = (idx + 256).min(data.len());
        let ctx = &data[ctx_start..ctx_end];
        if !ctx.windows(6).any(|w| w == b"/Pages") {
            continue;
        }
        let mut i = idx;
        while i < data.len() && data[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < data.len() && data[i].is_ascii_digit() {
            i += 1;
        }
        if i > start {
            if let Ok(n) = std::str::from_utf8(&data[start..i]).unwrap_or("").parse::<u32>() {
                if n > 0 && n <= 100_000 {
                    best = Some(best.map_or(n, |cur| cur.max(n)));
                }
            }
        }
    }
    best
}

fn inflate_pdf_stream(raw: &[u8]) -> Option<Vec<u8>> {
    use flate2::read::{DeflateDecoder, ZlibDecoder};
    const MAX_OUT: usize = 4 * 1024 * 1024;
    let mut out = Vec::new();
    let mut dec = ZlibDecoder::new(raw).take(MAX_OUT as u64);
    if dec.read_to_end(&mut out).is_ok() && !out.is_empty() {
        return Some(out);
    }
    out.clear();
    let mut raw_dec = DeflateDecoder::new(raw).take(MAX_OUT as u64);
    if raw_dec.read_to_end(&mut out).is_ok() && !out.is_empty() {
        return Some(out);
    }
    None
}

fn scan_pdf_objstm(data: &[u8], dims: &mut Option<(f32, f32)>, pages: &mut Option<u32>) {
    let needle = b"/ObjStm";
    let mut pos = 0usize;
    let mut scanned = 0usize;
    while pos + needle.len() < data.len() && scanned < 32 {
        if dims.is_some() && pages.is_some() {
            break;
        }
        let Some(found) = data[pos..].windows(needle.len()).position(|w| w == needle) else {
            break;
        };
        let idx = pos + found + needle.len();
        pos = idx;
        scanned += 1;
        let dict_end = (idx + 512).min(data.len());
        let Some(st_rel) = data[idx..dict_end].windows(6).position(|w| w == b"stream") else {
            continue;
        };
        let mut s_start = idx + st_rel + 6;
        if s_start < data.len() && data[s_start] == b'\r' {
            s_start += 1;
        }
        if s_start < data.len() && data[s_start] == b'\n' {
            s_start += 1;
        }
        let search_end = (s_start + 2 * 1024 * 1024).min(data.len());
        let Some(end_rel) = data[s_start..search_end].windows(9).position(|w| w == b"endstream") else {
            continue;
        };
        let mut s_end = s_start + end_rel;
        while s_end > s_start && (data[s_end - 1] == b'\n' || data[s_end - 1] == b'\r') {
            s_end -= 1;
        }
        pos = s_start + end_rel + 9;
        let raw = &data[s_start..s_end];
        if raw.is_empty() {
            continue;
        }
        let dict_slice = &data[idx.saturating_sub(128)..idx + st_rel];
        let is_flate = dict_slice.windows(12).any(|w| w == b"/FlateDecode");
        let inflated;
        let bytes: &[u8] = if is_flate {
            let Some(buf) = inflate_pdf_stream(raw) else { continue };
            inflated = buf;
            &inflated
        } else {
            raw
        };
        if dims.is_none() {
            *dims = parse_pdf_box_dims(bytes);
        }
        if let Some(c) = parse_pdf_pages_count(bytes) {
            *pages = Some(pages.map_or(c, |cur| cur.max(c)));
        }
    }
}

pub fn pdf_details(path: &Path) -> Option<PdfDetails> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let head_len = (len as usize).min(262_144);
    let mut buf = vec![0u8; head_len];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    if !buf.starts_with(b"%PDF-") {
        return None;
    }
    let mut dims = parse_pdf_box_dims(&buf);
    let mut pages = parse_pdf_pages_count(&buf);
    if dims.is_none() || pages.is_none() {
        scan_pdf_objstm(&buf, &mut dims, &mut pages);
    }
    if (dims.is_none() || pages.is_none()) && len > 262_144 {
        let tail_start = len.saturating_sub(262_144);
        if file.seek(SeekFrom::Start(tail_start)).is_ok() {
            let mut tail = vec![0u8; (len - tail_start) as usize];
            if let Ok(tn) = file.read(&mut tail) {
                tail.truncate(tn);
                if dims.is_none() {
                    dims = parse_pdf_box_dims(&tail);
                }
                if let Some(c) = parse_pdf_pages_count(&tail) {
                    pages = Some(pages.map_or(c, |cur| cur.max(c)));
                }
                if dims.is_none() || pages.is_none() {
                    scan_pdf_objstm(&tail, &mut dims, &mut pages);
                }
            }
        }
    }
    if (dims.is_none() || pages.is_none()) && len > 524_288 {
        let scan_cap = (len as usize).min(4 * 1024 * 1024);
        if file.seek(SeekFrom::Start(0)).is_ok() {
            let mut full = vec![0u8; scan_cap];
            if let Ok(fn_) = file.read(&mut full) {
                full.truncate(fn_);
                if dims.is_none() {
                    dims = parse_pdf_box_dims(&full);
                }
                if let Some(c) = parse_pdf_pages_count(&full) {
                    pages = Some(pages.map_or(c, |cur| cur.max(c)));
                }
                if dims.is_none() || pages.is_none() {
                    scan_pdf_objstm(&full, &mut dims, &mut pages);
                }
            }
        }
    }
    let (w, h) = dims?;
    Some(PdfDetails {
        aspect: (w / h).clamp(0.35, 3.0),
        width_pt: w,
        height_pt: h,
        pages,
    })
}

pub fn pdf_page_aspect(path: &Path) -> Option<f32> {
    pdf_details(path).map(|d| d.aspect)
}

fn format_duration(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn format_page_size(w_pt: f32, h_pt: f32) -> String {
    let w_mm = (w_pt * 25.4 / 72.0).round() as u32;
    let h_mm = (h_pt * 25.4 / 72.0).round() as u32;
    format!("{w_mm} × {h_mm} mm")
}

fn detect_text_stats(path: &Path, spanish: bool) -> Option<(u64, String)> {
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let mut first = [0u8; 4096];
    let n0 = file.read(&mut first).ok()?;
    if n0 == 0 {
        return Some((0, "UTF-8".to_string()));
    }
    let head = &first[..n0];
    let encoding = if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        "UTF-8 (BOM)".to_string()
    } else if head.starts_with(&[0xFF, 0xFE]) {
        "UTF-16 LE".to_string()
    } else if head.starts_with(&[0xFE, 0xFF]) {
        "UTF-16 BE".to_string()
    } else if head.contains(&0) {
        return None;
    } else if std::str::from_utf8(head).is_ok() {
        "UTF-8".to_string()
    } else if spanish {
        "ANSI / Latin-1".to_string()
    } else {
        "ANSI / Latin-1".to_string()
    };
    let is_utf16 = encoding.starts_with("UTF-16");
    let mut lines: u64 = 0;
    let mut last_byte = 0u8;
    let mut read_total = n0 as u64;
    if is_utf16 {
        let lo = if encoding == "UTF-16 LE" { 0 } else { 1 };
        let hi = 1 - lo;
        for chunk in head.chunks_exact(2) {
            if chunk[lo] == b'\n' && chunk[hi] == 0 {
                lines += 1;
            }
        }
    } else {
        lines += head.iter().filter(|&&b| b == b'\n').count() as u64;
        last_byte = *head.last().unwrap_or(&0);
    }
    let cap: u64 = 16 * 1024 * 1024;
    let mut chunk = [0u8; 32 * 1024];
    while read_total < cap && read_total < file_len {
        let Ok(k) = file.read(&mut chunk) else { break };
        if k == 0 {
            break;
        }
        read_total += k as u64;
        if is_utf16 {
            let lo = if encoding == "UTF-16 LE" { 0 } else { 1 };
            let hi = 1 - lo;
            for pair in chunk[..k].chunks_exact(2) {
                if pair[lo] == b'\n' && pair[hi] == 0 {
                    lines += 1;
                }
            }
        } else {
            lines += chunk[..k].iter().filter(|&&b| b == b'\n').count() as u64;
            last_byte = chunk[k - 1];
        }
    }
    if !is_utf16 && last_byte != b'\n' && read_total > 0 {
        lines += 1;
    } else if is_utf16 && lines == 0 && read_total > 2 {
        lines = 1;
    }
    Some((lines, encoding))
}

fn created_epoch(path: &Path) -> Option<i64> {
    let created = fs::metadata(path).ok()?.created().ok()?;
    let dur = created.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(dur.as_secs() as i64)
}

pub fn load_details(
    path_str: &str,
    is_dir: bool,
    size: u64,
    modified: i64,
    content: &PreviewContent,
    spanish: bool,
) -> QuickDetails {
    let path = Path::new(path_str);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let label = |en: &str, es: &str| if spanish { es.to_string() } else { en.to_string() };
    let mut facts: Vec<(String, String)> = Vec::new();
    let kind = if is_dir {
        label("Folder", "Carpeta")
    } else if !ext.is_empty() {
        system::kind(&ext).unwrap_or_else(|| ext.to_ascii_uppercase())
    } else {
        label("File", "Archivo")
    };
    facts.push((label("Type", "Tipo"), kind));
    if !is_dir {
        facts.push((label("Size", "Tamaño"), folder::size(size, spanish)));
    }
    if !is_dir {
        if ext == "pdf" {
            if let Some(pdf) = pdf_details(path) {
                if let Some(pages) = pdf.pages {
                    facts.push((label("Pages", "Páginas"), pages.to_string()));
                }
                facts.push((
                    label("Page size", "Tamaño de página"),
                    format_page_size(pdf.width_pt, pdf.height_pt),
                ));
            }
        } else if is_image_extension(&ext) {
            let meta = system::media_meta(path_str);
            let dims = match (meta.width, meta.height) {
                (Some(w), Some(h)) => Some((w, h)),
                _ => match content {
                    PreviewContent::Image { picture, .. } if picture.width > 0 && picture.height > 0 => {
                        Some((picture.width, picture.height))
                    }
                    _ => None,
                },
            };
            if let Some((w, h)) = dims {
                facts.push((label("Dimensions", "Dimensiones"), format!("{w} × {h} px")));
            }
        } else if is_media_extension(&ext) {
            let meta = system::media_meta(path_str);
            if let Some(secs) = meta.duration_secs {
                facts.push((label("Duration", "Duración"), format_duration(secs)));
            }
            if let (Some(w), Some(h)) = (meta.width, meta.height) {
                facts.push((label("Resolution", "Resolución"), format!("{w} × {h}")));
            }
        } else if matches!(content, PreviewContent::Text { .. }) {
            if let Some((lines, enc)) = detect_text_stats(path, spanish) {
                facts.push((label("Lines", "Líneas"), lines.to_string()));
                facts.push((label("Encoding", "Codificación"), enc));
            }
        }
    }
    if modified > 0 {
        facts.push((label("Modified", "Modificado"), folder::date(modified, spanish)));
    }
    if let Some(cr) = created_epoch(path) {
        if cr > 0 {
            facts.push((label("Created", "Creado"), folder::date(cr, spanish)));
        }
    }
    QuickDetails {
        facts,
        path: path_str.to_string(),
    }
}

pub fn content_aspect_hint(path: &Path, content: &PreviewContent) -> (Option<f32>, bool) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match content {
        PreviewContent::Image { picture, .. } if picture.width > 0 && picture.height > 0 => {
            (Some((picture.width as f32 / picture.height as f32).clamp(0.35, 3.0)), false)
        }
        PreviewContent::ShellHandler => {
            if ext == "pdf" {
                let aspect = pdf_page_aspect(path)
                    .or_else(|| {
                        let s = path.to_string_lossy();
                        system::preview_image(&s, 256).and_then(|pic| {
                            (pic.width > 10 && pic.height > 10)
                                .then(|| (pic.width as f32 / pic.height as f32).clamp(0.35, 3.0))
                        })
                    })
                    .or(Some(0.75));
                (aspect, true)
            } else if is_media_extension(&ext) {
                (Some(16.0 / 9.0), false)
            } else {
                (None, false)
            }
        }
        _ => (None, false),
    }
}

pub fn syntax_lang(path: &Path) -> Option<SyntaxLang> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "rs" | "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "cs" | "java" | "js" | "mjs" | "cjs"
        | "jsx" | "ts" | "tsx" | "go" | "swift" | "kt" | "dart" | "slint" | "css" | "scss" => {
            Some(SyntaxLang::CStyle)
        }
        "py" | "sh" | "bash" | "zsh" | "ps1" | "psm1" | "toml" | "yaml" | "yml" | "ini" | "cfg"
        | "conf" | "rb" | "pl" | "r" => Some(SyntaxLang::Hash),
        "json" | "jsonc" => Some(SyntaxLang::Json),
        "html" | "htm" | "xml" | "svg" | "xaml" | "csproj" | "props" | "targets" => {
            Some(SyntaxLang::Markup)
        }
        "sql" => Some(SyntaxLang::Sql),
        "txt" | "md" | "markdown" | "log" | "csv" | "tsv" | "diff" | "patch" | "env"
        | "gitignore" | "gitattributes" | "editorconfig" | "lock" | "bat" | "cmd" => {
            Some(SyntaxLang::Plain)
        }
        "" => {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if matches!(
                name.as_str(),
                "readme" | "license" | "makefile" | "dockerfile" | "cargo.lock" | "changelog"
            ) {
                Some(SyntaxLang::Plain)
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn load_preview(
    path_str: &str,
    is_dir: bool,
    size: u64,
    modified: i64,
    kind_label: &str,
    max_image_px: u32,
    fallback_icon_px: u32,
    spanish: bool,
) -> PreviewContent {
    let path = Path::new(path_str);
    if is_dir {
        return load_folder_preview(path, spanish);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if is_image_extension(&ext) {
        if let Some(picture) = system::preview_image(path_str, max_image_px) {
            let meta = system::media_meta(path_str);
            let (dw, dh) = match (meta.width, meta.height) {
                (Some(w), Some(h)) => (w, h),
                _ => (picture.width, picture.height),
            };
            let info = format!(
                "{dw} × {dh} · {}",
                folder::size(size, spanish)
            );
            return PreviewContent::Image { picture, info };
        }
    }
    if let Some(arch) = extract::list_archive_entries(path, ARCHIVE_MAX_ENTRIES) {
        let items: Vec<QuickListItem> = arch
            .entries
            .into_iter()
            .map(|e| QuickListItem {
                name: e.name,
                detail: if e.is_dir {
                    if spanish { "Carpeta".to_string() } else { "Folder".to_string() }
                } else {
                    folder::size(e.size, spanish)
                },
                is_dir: e.is_dir,
            })
            .collect();
        let total_sz = folder::size(arch.total_bytes, spanish);
        let summary = if spanish {
            if arch.truncated {
                format!(
                    "{} elementos ({total_sz} descomprimidos, mostrando los primeros {})",
                    arch.total_entries,
                    items.len()
                )
            } else {
                format!("{} elementos · {total_sz} descomprimidos", arch.total_entries)
            }
        } else if arch.truncated {
            format!(
                "{} entries ({total_sz} uncompressed, showing first {})",
                arch.total_entries,
                items.len()
            )
        } else {
            format!("{} entries · {total_sz} uncompressed", arch.total_entries)
        };
        return PreviewContent::Archive { summary, items };
    }
    if let Some(lang) = syntax_lang(path) {
        if let Some(content) = load_text_preview(path, size, lang, spanish) {
            return content;
        }
    }
    if system::preview_handler_clsid(path_str).is_some() {
        return PreviewContent::ShellHandler;
    }
    if is_media_extension(&ext) {
        if let Some(picture) = system::preview_image(path_str, max_image_px) {
            let info = format!(
                "{} · {}",
                if kind_label.is_empty() { ext.to_ascii_uppercase() } else { kind_label.to_string() },
                folder::size(size, spanish)
            );
            return PreviewContent::Image { picture, info };
        }
    }
    if size > 0 && size <= 1024 * 1024 {
        if let Some(content) = probe_utf8_text_preview(path, size, spanish) {
            return content;
        }
    }
    load_fallback(path_str, size, modified, kind_label, fallback_icon_px, spanish)
}

pub fn load_still_preview(
    path: &str,
    is_dir: bool,
    size: u64,
    modified: i64,
    kind_label: &str,
    max_image_px: u32,
    fallback_icon_px: u32,
    spanish: bool,
) -> PreviewContent {
    let content = load_preview(path, is_dir, size, modified, kind_label, max_image_px, fallback_icon_px, spanish);
    if !matches!(content, PreviewContent::ShellHandler) {
        return content;
    }
    match system::thumbnail(path, max_image_px) {
        Some(picture) => PreviewContent::Image {
            picture,
            info: folder::size(size, spanish),
        },
        None => load_fallback(path, size, modified, kind_label, fallback_icon_px, spanish),
    }
}

pub fn load_fallback(
    path_str: &str,
    size: u64,
    modified: i64,
    kind_label: &str,
    icon_px: u32,
    spanish: bool,
) -> PreviewContent {
    let ext = Path::new(path_str)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if is_media_extension(&ext) {
        if let Some(picture) = system::preview_image(path_str, 1200) {
            let info = format!(
                "{} · {}",
                if kind_label.is_empty() { ext.to_ascii_uppercase() } else { kind_label.to_string() },
                folder::size(size, spanish)
            );
            return PreviewContent::Image { picture, info };
        }
    }
    let icon = system::picture(path_str, icon_px, false);
    let kind = if !kind_label.is_empty() {
        kind_label.to_string()
    } else if !ext.is_empty() {
        system::kind(&ext).unwrap_or_else(|| ext.to_ascii_uppercase())
    } else if spanish {
        "Archivo".to_string()
    } else {
        "File".to_string()
    };
    PreviewContent::Fallback {
        icon,
        kind,
        size: folder::size(size, spanish),
        modified: folder::date(modified, spanish),
    }
}

fn load_folder_preview(path: &Path, spanish: bool) -> PreviewContent {
    let mut folders = Vec::new();
    let mut files = Vec::new();
    let mut total_folders = 0usize;
    let mut total_files = 0usize;
    if let Ok(read) = fs::read_dir(path) {
        for item in read.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            let Ok(meta) = item.metadata() else { continue };
            if meta.is_dir() {
                total_folders += 1;
                if folders.len() < FOLDER_MAX_ITEMS {
                    folders.push(QuickListItem {
                        name,
                        detail: if spanish { "Carpeta".to_string() } else { "Folder".to_string() },
                        is_dir: true,
                    });
                }
            } else {
                total_files += 1;
                if files.len() < FOLDER_MAX_ITEMS {
                    files.push(QuickListItem {
                        name,
                        detail: folder::size(meta.len(), spanish),
                        is_dir: false,
                    });
                }
            }
        }
    }
    folders.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    files.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    let mut items = folders;
    items.extend(files);
    items.truncate(FOLDER_MAX_ITEMS);
    let part = |count: usize, one: &str, many: &str| match count {
        0 => None,
        1 => Some(format!("1 {one}")),
        _ => Some(format!("{count} {many}")),
    };
    let parts = if spanish {
        [part(total_folders, "carpeta", "carpetas"), part(total_files, "archivo", "archivos")]
    } else {
        [part(total_folders, "folder", "folders"), part(total_files, "file", "files")]
    };
    let count_text = match parts.into_iter().flatten().collect::<Vec<_>>().join(", ") {
        text if text.is_empty() => if spanish { "Vacía" } else { "Empty" }.to_string(),
        text => text,
    };
    PreviewContent::Folder { count_text, items }
}

fn load_text_preview(path: &Path, file_size: u64, lang: SyntaxLang, spanish: bool) -> Option<PreviewContent> {
    let mut file = File::open(path).ok()?;
    let cap = (file_size as usize).min(TEXT_MAX_BYTES);
    let mut buf = vec![0u8; cap];
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..]).ok()?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    if buf.iter().take(4096).any(|&b| b == 0) {
        return None;
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = Vec::new();
    let mut truncated_lines = false;
    for (idx, raw_line) in text.lines().enumerate() {
        if idx >= TEXT_MAX_LINES {
            truncated_lines = true;
            break;
        }
        let clean = raw_line.replace('\t', "    ");
        let clipped: String = clean.chars().take(240).collect();
        lines.push(HighlightLine {
            number: format!("{}", idx + 1),
            spans: highlight_line(&clipped, lang),
        });
    }
    let truncated = truncated_lines || (filled as u64) < file_size;
    let note = if truncated {
        let sz = folder::size(file_size, spanish);
        if spanish {
            format!("Mostrando las primeras {} líneas de {sz}", lines.len())
        } else {
            format!("Showing first {} lines of {sz}", lines.len())
        }
    } else {
        let sz = folder::size(file_size, spanish);
        match (lines.len(), spanish) {
            (1, true) => format!("1 línea · {sz}"),
            (1, false) => format!("1 line · {sz}"),
            (count, true) => format!("{count} líneas · {sz}"),
            (count, false) => format!("{count} lines · {sz}"),
        }
    };
    Some(PreviewContent::Text { lines, note })
}

fn probe_utf8_text_preview(path: &Path, file_size: u64, spanish: bool) -> Option<PreviewContent> {
    let mut file = File::open(path).ok()?;
    let mut head = [0u8; 4096];
    let n = file.read(&mut head).ok()?;
    if n == 0 {
        return Some(PreviewContent::Text {
            lines: Vec::new(),
            note: if spanish { "Archivo vacío".to_string() } else { "Empty file".to_string() },
        });
    }
    let slice = &head[..n];
    if slice.contains(&0) {
        return None;
    }
    if std::str::from_utf8(slice).is_err() {
        return None;
    }
    load_text_preview(path, file_size, SyntaxLang::Plain, spanish)
}

fn is_keyword(word: &str, lang: SyntaxLang) -> bool {
    match lang {
        SyntaxLang::CStyle => matches!(
            word,
            "fn" | "let" | "mut" | "pub" | "struct" | "enum" | "impl" | "trait" | "match" | "if"
                | "else" | "for" | "while" | "loop" | "return" | "use" | "mod" | "const" | "static"
                | "type" | "where" | "async" | "await" | "true" | "false" | "class" | "function"
                | "var" | "export" | "import" | "from" | "component" | "property" | "callback"
                | "inherits" | "in" | "out" | "in-out" | "void" | "int" | "bool" | "string" | "float"
                | "public" | "private" | "switch" | "case" | "break" | "continue" | "new" | "null"
                | "nullptr" | "self" | "Self" | "super" | "crate" | "unsafe" | "extern"
        ),
        SyntaxLang::Hash => matches!(
            word,
            "def" | "class" | "import" | "from" | "return" | "if" | "elif" | "else" | "for"
                | "while" | "in" | "not" | "and" | "or" | "with" | "as" | "try" | "except"
                | "finally" | "True" | "False" | "None" | "true" | "false" | "function" | "param"
                | "foreach" | "then" | "fi" | "do" | "done" | "local" | "export"
        ),
        SyntaxLang::Json => matches!(word, "true" | "false" | "null"),
        SyntaxLang::Sql => matches!(
            word.to_ascii_uppercase().as_str(),
            "SELECT" | "FROM" | "WHERE" | "INSERT" | "INTO" | "VALUES" | "UPDATE" | "SET"
                | "DELETE" | "CREATE" | "TABLE" | "JOIN" | "LEFT" | "RIGHT" | "INNER" | "ON"
                | "GROUP" | "ORDER" | "BY" | "LIMIT" | "AND" | "OR" | "NOT" | "NULL" | "AS"
        ),
        SyntaxLang::Plain | SyntaxLang::Markup => false,
    }
}

pub fn highlight_line(line: &str, lang: SyntaxLang) -> Vec<TokenSpan> {
    if line.is_empty() {
        return vec![TokenSpan {
            text: " ".to_string(),
            tone: 0,
        }];
    }
    if lang == SyntaxLang::Plain {
        return vec![TokenSpan {
            text: line.to_string(),
            tone: 0,
        }];
    }
    let mut spans: Vec<TokenSpan> = Vec::new();
    let push_span = |spans: &mut Vec<TokenSpan>, text: &str, tone: i32| {
        if text.is_empty() {
            return;
        }
        if let Some(last) = spans.last_mut() {
            if last.tone == tone {
                last.text.push_str(text);
                return;
            }
        }
        spans.push(TokenSpan {
            text: text.to_string(),
            tone,
        });
    };

    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if (lang == SyntaxLang::CStyle || lang == SyntaxLang::Json)
            && b == b'/'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'/'
        {
            push_span(&mut spans, &line[i..], 2);
            break;
        }
        if lang == SyntaxLang::Hash && b == b'#' {
            push_span(&mut spans, &line[i..], 2);
            break;
        }
        if lang == SyntaxLang::Sql && b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            push_span(&mut spans, &line[i..], 2);
            break;
        }
        if b == b'"' || (b == b'\'' && lang != SyntaxLang::Markup) {
            let quote = b;
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_span(&mut spans, &line[start..i], 3);
            continue;
        }
        if lang == SyntaxLang::Markup && b == b'<' {
            let start = i;
            i += 1;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            push_span(&mut spans, &line[start..i], 1);
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
            {
                i += 1;
            }
            push_span(&mut spans, &line[start..i], 4);
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let tone = if is_keyword(word, lang) { 1 } else { 0 };
            push_span(&mut spans, word, tone);
            continue;
        }
        let ch = line[i..].chars().next().unwrap_or(' ');
        let next = i + ch.len_utf8();
        push_span(&mut spans, &line[i..next], 0);
        i = next;
    }
    if spans.is_empty() {
        spans.push(TokenSpan {
            text: " ".to_string(),
            tone: 0,
        });
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_code_and_reads_large_text_partially() {
        let spans = highlight_line("pub fn hello() -> usize { 42 } // ok", SyntaxLang::CStyle);
        assert!(spans.iter().any(|s| s.tone == 1 && s.text.contains("fn")));
        assert!(spans.iter().any(|s| s.tone == 4 && s.text == "42"));
        assert!(spans.iter().any(|s| s.tone == 2 && s.text.contains("// ok")));

        let dir = std::env::temp_dir().join(format!("lynko-ql-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        let big_txt = dir.join("big.log");
        let line = "2026-12-31 INFO sample log record line for quick look partial read\n";
        let _ = fs::write(&big_txt, line.repeat(5000));
        let sz = fs::metadata(&big_txt).map_or(0, |m| m.len());
        let res = load_preview(&big_txt.to_string_lossy(), false, sz, 0, "Text", 1200, 128, false);
        match res {
            PreviewContent::Text { lines, note } => {
                assert_eq!(lines.len(), TEXT_MAX_LINES);
                assert!(note.contains("Showing first"));
            }
            _ => panic!("expected text preview"),
        }
        let zip_src = dir.join("hello.txt");
        let _ = fs::write(&zip_src, b"hello archive quick look");
        let zip_out = crate::archive::compress_with(
            &[zip_src.to_string_lossy().into_owned()],
            &dir.to_string_lossy(),
            "ql_sample",
            crate::archive::ArchiveFormat::Zip,
            crate::archive::CompressLevel::Fast,
            crate::archive::JobControl::new(),
            |_| {},
        );
        let zip_path = zip_out.path.unwrap_or_default();
        let arch = load_preview(&zip_path, false, 100, 0, "ZIP", 1200, 96, false);
        match arch {
            PreviewContent::Archive { items, .. } => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].name, "hello.txt");
            }
            _ => panic!("expected archive preview"),
        }

        let folder_res = load_preview(&dir.to_string_lossy(), true, 0, 0, "Folder", 1200, 96, false);
        assert!(matches!(folder_res, PreviewContent::Folder { .. }));

        let land_pdf = b"%PDF-1.4\n3 0 obj << /Type /Page /MediaBox [0 0 842 595] >> endobj\n";
        let port_pdf = b"%PDF-1.4\n3 0 obj << /Type /Page /MediaBox [0 0 595 842] >> endobj\n";
        let rot_pdf = b"%PDF-1.4\n3 0 obj << /Type /Page /MediaBox [0 0 595 842] /Rotate 90 >> endobj\n";
        let land_a = parse_pdf_box_dims(land_pdf).map_or(0.0, |(w, h)| w / h);
        let port_a = parse_pdf_box_dims(port_pdf).map_or(0.0, |(w, h)| w / h);
        let rot_a = parse_pdf_box_dims(rot_pdf).map_or(0.0, |(w, h)| w / h);
        assert!((land_a - (842.0 / 595.0)).abs() < 0.01);
        assert!((port_a - (595.0 / 842.0)).abs() < 0.01);
        assert!((rot_a - (842.0 / 595.0)).abs() < 0.01);

        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        use std::io::Write;
        let inner = b"1 0 2 35 << /Type /Pages /Count 4 /Kids [2 0 R] >> << /Type /Page /MediaBox [0 0 842 595] >>";
        let _ = enc.write_all(inner);
        let compressed = enc.finish().unwrap_or_default();
        let mut objstm_pdf = b"%PDF-1.5\n6 0 obj << /Type /ObjStm /N 2 /First 10 /Filter /FlateDecode /Length ".to_vec();
        objstm_pdf.extend_from_slice(compressed.len().to_string().as_bytes());
        objstm_pdf.extend_from_slice(b" >> stream\n");
        objstm_pdf.extend_from_slice(&compressed);
        objstm_pdf.extend_from_slice(b"\nendstream endobj\n%%EOF\n");
        let objstm_path = dir.join("objstm.pdf");
        let _ = fs::write(&objstm_path, &objstm_pdf);
        let pdf_d = pdf_details(&objstm_path).expect("objstm pdf details");
        assert!((pdf_d.aspect - (842.0 / 595.0)).abs() < 0.01);
        assert_eq!(pdf_d.pages, Some(4));
        assert_eq!(format_page_size(pdf_d.width_pt, pdf_d.height_pt), "297 × 210 mm");

        let bom_txt = dir.join("bom.txt");
        let _ = fs::write(&bom_txt, b"\xEF\xBB\xBFline1\nline2\nline3");
        let (lines, enc) = detect_text_stats(&bom_txt, false).expect("bom text stats");
        assert_eq!(lines, 3);
        assert_eq!(enc, "UTF-8 (BOM)");
        assert_eq!(format_duration(3725.0), "1:02:05");
        assert_eq!(format_duration(84.0), "1:24");

        let _ = fs::remove_dir_all(&dir);
    }
}

use crate::folder::extension;
use crate::{extract, pdf, system};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use lynko_core::text::{fold, folded};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const DOCUMENTS: [&str; 19] = [
    "pdf", "docx", "docm", "doc", "xlsx", "xlsm", "xls", "pptx", "pptm", "ppt", "odt", "ods", "odp", "rtf", "epub",
    "txt", "md", "csv", "tex",
];
pub const CODE: [&str; 45] = [
    "rs", "py", "js", "mjs", "ts", "tsx", "jsx", "java", "c", "cc", "cpp", "h", "hpp", "cs", "go", "php", "rb", "kt",
    "swift", "sql", "html", "htm", "css", "scss", "json", "xml", "yml", "yaml", "toml", "ini", "cfg", "conf", "sh",
    "ps1", "bat", "cmd", "lua", "luau", "dart", "vue", "svelte", "srt", "log", "tsv", "ipynb",
];
const ASKED_TO_WINDOWS: [&str; 5] = ["pdf", "doc", "xls", "ppt", "rtf"];
const PACKED: [&str; 10] = ["docx", "docm", "xlsx", "xlsm", "pptx", "pptm", "odt", "ods", "odp", "epub"];
const MOST_TEXT: usize = 16 << 20;
const MOST_PLAIN: u64 = 8 << 20;
const MOST_DOCUMENT: u64 = 300 << 20;
const PATIENCE: u64 = 30;
const BEFORE: usize = 48;
const AFTER: usize = 220;
pub const SHORTEST: usize = 3;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub path: String,
    pub size: u64,
    pub date: i64,
    pub keep: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Quote {
    pub before: String,
    pub hit: String,
    pub after: String,
}

#[derive(Serialize, Deserialize)]
struct Start {
    text: String,
    shelf: Option<PathBuf>,
}

#[derive(Default, Serialize, Deserialize)]
struct Reply {
    quote: Option<Quote>,
    kept: Option<String>,
}

pub struct Hit {
    pub page: Page,
    pub quote: Quote,
}

pub fn readable(name: &str) -> bool {
    let kind = extension(name);
    DOCUMENTS.contains(&kind.as_str()) || CODE.contains(&kind.as_str())
}

pub fn enough(text: &str) -> bool {
    text.split_whitespace().map(|word| word.chars().count()).max().unwrap_or(0) >= SHORTEST
}

struct Query {
    whole: Vec<u8>,
    words: Vec<Vec<u8>>,
}

impl Query {
    fn new(text: &str) -> Self {
        let mut words: Vec<Vec<u8>> = text.split_whitespace().map(folded).filter(|word| !word.is_empty()).collect();
        let whole = words.join(&b' ');
        words.sort_by_key(|word| std::cmp::Reverse(word.len()));
        words.dedup();
        Self { whole, words }
    }

    fn quote(&self, text: &str) -> Option<Quote> {
        let mut plain = Vec::with_capacity(text.len());
        fold(text, &mut plain);
        let plain = String::from_utf8(plain).ok()?;
        let find = |wanted: &[u8]| std::str::from_utf8(wanted).ok().and_then(|wanted| plain.find(wanted));
        let first = find(self.words.first()?)?;
        if !self.words[1..].iter().all(|word| find(word).is_some()) {
            return None;
        }
        let (at, length) = match find(&self.whole) {
            Some(at) => (at, self.whole.len()),
            None => (first, self.words[0].len()),
        };
        Some(cut(text, at, length))
    }
}

fn cut(text: &str, at: usize, length: usize) -> Quote {
    let mut marks = [text.len(); 2];
    let mut done = 0;
    let mut room = Vec::new();
    for (place, letter) in text.char_indices() {
        if done >= at && marks[0] == text.len() {
            marks[0] = place;
        }
        if done >= at + length {
            marks[1] = place;
            break;
        }
        room.clear();
        fold(letter.encode_utf8(&mut [0; 4]), &mut room);
        done += room.len();
    }
    let [start, end] = marks;
    let from = text[..start].char_indices().rev().nth(BEFORE).map_or(0, |(place, _)| {
        text[place..start].find(' ').map_or(place, |space| place + space + 1)
    });
    let to = text[end..].char_indices().nth(AFTER).map_or(text.len(), |(place, _)| end + place);
    Quote {
        before: format!("{}{}", if from > 0 { "…" } else { "" }, &text[from..start]),
        hit: text[start..end].to_string(),
        after: text[end..to].to_string(),
    }
}

fn tidy(text: &str) -> String {
    let mut output = String::with_capacity(text.len().min(MOST_TEXT));
    let mut space = true;
    for letter in text.chars() {
        if letter.is_whitespace() || letter.is_control() {
            if !space {
                output.push(' ');
            }
            space = true;
        } else if letter != '\u{ad}' && letter != '\u{feff}' {
            output.push(letter);
            space = false;
        }
        if output.len() >= MOST_TEXT {
            break;
        }
    }
    if output.ends_with(' ') {
        output.pop();
    }
    output
}

pub fn old_letter(byte: u8) -> char {
    const ODD: [char; 32] = [
        '€', ' ', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', ' ', 'Ž', ' ', ' ', '‘', '’', '“', '”', '•',
        '–', '—', '˜', '™', 'š', '›', 'œ', ' ', 'ž', 'Ÿ',
    ];
    match byte {
        0x80..=0x9f => ODD[usize::from(byte - 0x80)],
        _ => char::from(byte),
    }
}

fn decode(bytes: &[u8]) -> Option<String> {
    let wide = |bytes: &[u8], pair: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.chunks_exact(2).map(|two| pair([two[0], two[1]])).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => return Some(wide(rest, u16::from_le_bytes)),
        [0xfe, 0xff, rest @ ..] => return Some(wide(rest, u16::from_be_bytes)),
        _ => {}
    }
    if bytes.contains(&0) {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text.to_string()),
        Err(error) if error.error_len().is_none() => {
            Some(String::from_utf8_lossy(&bytes[..error.valid_up_to()]).into_owned())
        }
        Err(_) => Some(bytes.iter().map(|byte| old_letter(*byte)).collect()),
    }
}

fn entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)
        }
    }
}

fn strip(xml: &str, page: bool, output: &mut String) {
    const JOINED: [&str; 11] = ["b", "i", "u", "em", "strong", "span", "a", "font", "sup", "sub", "mark"];
    const PARTED: [&str; 14] = [
        "p", "h", "tab", "br", "cr", "tc", "tr", "si", "s", "line-break", "table-cell", "table-row", "list-item", "row",
    ];
    const SKIPPED: [&str; 5] = ["script", "style", "instrText", "delText", "binData"];
    let mut rest = xml;
    let mut skipping: Option<&str> = None;
    while !rest.is_empty() && output.len() < MOST_TEXT {
        let open = rest.find(if skipping.is_some() { "</" } else { "<" }).unwrap_or(rest.len());
        if skipping.is_none() {
            let mut words = &rest[..open];
            while let Some(mark) = words.find('&') {
                output.push_str(&words[..mark]);
                words = &words[mark + 1..];
                let found = words.find(';').filter(|end| *end < 12).and_then(|end| Some((entity(&words[..end])?, end)));
                match found {
                    Some((letter, end)) => {
                        output.push(letter);
                        words = &words[end + 1..];
                    }
                    None => output.push('&'),
                }
            }
            output.push_str(words);
        }
        rest = &rest[open..];
        let Some(end) = rest.find('>') else { break };
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        let closing = tag.starts_with('/');
        let name = tag.trim_start_matches('/').split([' ', '/', '\n', '\r', '\t']).next().unwrap_or_default();
        let name = name.rsplit(':').next().unwrap_or_default();
        match skipping {
            Some(skipped) if closing && skipped.eq_ignore_ascii_case(name) => skipping = None,
            Some(_) => {}
            None if !closing && !tag.ends_with('/') => {
                skipping = SKIPPED.into_iter().find(|skipped| skipped.eq_ignore_ascii_case(name));
            }
            None => {}
        }
        if if page { !JOINED.contains(&name) } else { PARTED.contains(&name) } {
            output.push(' ');
        }
    }
}

fn holds_text(kind: &str, member: &str) -> bool {
    let sheet = |folder: &str| member.strip_prefix(folder).is_some_and(|name| name.ends_with(".xml"));
    match kind {
        "docx" | "docm" => sheet("word/") && !member.contains("/theme") && {
            let name = &member[5..];
            ["document", "footnotes", "endnotes", "header", "footer", "comments"].iter().any(|start| name.starts_with(start))
        },
        "xlsx" | "xlsm" => member == "xl/sharedStrings.xml" || member == "xl/workbook.xml" || sheet("xl/worksheets/sheet"),
        "pptx" | "pptm" => sheet("ppt/slides/slide") || sheet("ppt/notesSlides/notesSlide"),
        "epub" => [".xhtml", ".html", ".htm"].iter().any(|end| member.ends_with(end)),
        _ => member == "content.xml",
    }
}

fn numbers(sheet: &str) -> String {
    let mut output = String::new();
    for cell in sheet.split("<c ").skip(1) {
        let (head, body) = cell.split_once('>').unwrap_or((cell, ""));
        if head.contains("t=\"s\"") {
            continue;
        }
        let body = body.split("</c>").next().unwrap_or_default();
        for part in ["<v", "<t"] {
            let found = body.split(part).nth(1).and_then(|part| part.split_once('>'));
            if let Some((_, text)) = found {
                output.push_str(text.split('<').next().unwrap_or_default());
                output.push(' ');
            }
        }
    }
    output
}

fn unpack(path: &Path, kind: &str) -> Option<String> {
    let mut output = String::new();
    extract::read_members(
        path,
        |member| holds_text(kind, member),
        |member, reader| {
            let mut xml = Vec::new();
            let left = MOST_TEXT.saturating_sub(output.len()) as u64;
            let _ = reader.take(left.saturating_mul(8)).read_to_end(&mut xml);
            let xml = String::from_utf8_lossy(&xml);
            if member.starts_with("xl/worksheets/") {
                strip(&numbers(&xml), false, &mut output);
            } else if member == "xl/workbook.xml" {
                for sheet in xml.split("<sheet ").skip(1) {
                    let name = sheet.split("name=\"").nth(1).and_then(|name| name.split('"').next());
                    strip(name.unwrap_or_default(), false, &mut output);
                    output.push(' ');
                }
            } else {
                strip(&xml, kind == "epub", &mut output);
            }
            output.push(' ');
        },
    )?;
    Some(output)
}

pub fn text_of(path: &Path) -> Option<String> {
    let data = std::fs::metadata(path).ok()?;
    if !data.is_file() || system::online_only(&data) || data.len() > MOST_DOCUMENT {
        return None;
    }
    let kind = extension(&path.to_string_lossy());
    let kind = kind.as_str();
    let text = if PACKED.contains(&kind) {
        unpack(path, kind)?
    } else if ASKED_TO_WINDOWS.contains(&kind) {
        let windows = system::document_text(path, MOST_TEXT).filter(|text| !text.trim().is_empty());
        match windows {
            Some(text) => text,
            None if kind == "pdf" => pdf::text_of(&std::fs::read(path).ok()?, MOST_TEXT)?,
            None => return None,
        }
    } else {
        let mut bytes = Vec::new();
        File::open(path).ok()?.take(MOST_PLAIN).read_to_end(&mut bytes).ok()?;
        let text = decode(&bytes)?;
        if matches!(kind, "html" | "htm") {
            let mut output = String::new();
            strip(&text, true, &mut output);
            output
        } else {
            text
        }
    };
    Some(tidy(&text))
}

fn slow(path: &str) -> bool {
    let kind = extension(path);
    PACKED.contains(&kind.as_str()) || ASKED_TO_WINDOWS.contains(&kind.as_str())
}

fn shelf_name(path: &str) -> String {
    let mut sums = [0xcbf2_9ce4_8422_2325u64, 0x9e37_79b9_7f4a_7c15];
    for byte in path.to_lowercase().bytes() {
        sums[0] = (sums[0] ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        sums[1] = (sums[1] ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3).rotate_left(5);
    }
    format!("{:016x}{:016x}.page", sums[0], sums[1])
}

fn label(page: &Page) -> String {
    format!("{} {} {}", page.size, page.date, page.path)
}

fn take_from(shelf: &Path, page: &Page) -> Option<String> {
    let mut text = String::new();
    let packed = ZlibDecoder::new(BufReader::new(File::open(shelf).ok()?));
    packed.take(MOST_TEXT as u64 * 2).read_to_string(&mut text).ok()?;
    let (head, body) = text.split_once('\n')?;
    (head == label(page)).then(|| body.to_string())
}

fn put_on(shelf: &Path, page: &Page, text: &str) -> Option<()> {
    let fresh = shelf.with_extension(format!("{}.new", std::process::id()));
    let mut packed = ZlibEncoder::new(File::create(&fresh).ok()?, Compression::fast());
    let written = writeln!(packed, "{}", label(page)).and_then(|()| packed.write_all(text.as_bytes()));
    if written.is_err() || packed.finish().is_err() || std::fs::rename(&fresh, shelf).is_err() {
        let _ = std::fs::remove_file(fresh);
        return None;
    }
    Some(())
}

fn read_page(page: &Page, query: &Query, shelf: Option<&Path>) -> Reply {
    let shelf = shelf.filter(|_| page.keep && slow(&page.path) && !page.path.contains('\n'));
    let name = shelf.map(|_| shelf_name(&page.path));
    let place = shelf.zip(name.as_ref()).map(|(shelf, name)| shelf.join(name));
    if let Some(text) = place.as_ref().and_then(|place| take_from(place, page)) {
        return Reply {
            quote: query.quote(&text),
            kept: name,
        };
    }
    let Some(text) = text_of(Path::new(&page.path)) else { return Reply::default() };
    let kept = place.and_then(|place| put_on(&place, page, &text)).and(name);
    Reply {
        quote: query.quote(&text),
        kept,
    }
}

fn tell(output: &mut impl Write, reply: &Reply) -> bool {
    let Ok(mut line) = serde_json::to_string(reply) else { return false };
    line.push('\n');
    output.write_all(line.as_bytes()).and_then(|()| output.flush()).is_ok()
}

pub fn run() {
    system::prepare_thread();
    let clock = Instant::now();
    static BUSY: AtomicU64 = AtomicU64::new(0);
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        let since = BUSY.load(Ordering::Relaxed);
        if since > 0 && clock.elapsed().as_secs() + 1 > since + PATIENCE {
            std::process::exit(1);
        }
    });
    let mut lines = std::io::stdin().lock().lines();
    let Some(start) = lines.next().and_then(Result::ok).and_then(|line| serde_json::from_str::<Start>(&line).ok()) else {
        return;
    };
    let query = Query::new(&start.text);
    let mut output = std::io::stdout().lock();
    for line in lines.map_while(Result::ok) {
        let Ok(page) = serde_json::from_str::<Page>(&line) else { break };
        BUSY.store(clock.elapsed().as_secs() + 1, Ordering::Relaxed);
        let reply = read_page(&page, &query, start.shelf.as_deref());
        BUSY.store(0, Ordering::Relaxed);
        if !tell(&mut output, &reply) {
            break;
        }
    }
}

struct Helper {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Helper {
    fn start(first: &str) -> Option<Self> {
        let mut command = Command::new(std::env::current_exe().ok()?);
        command.arg("--read").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        system::in_background(&mut command);
        let mut child = command.spawn().ok()?;
        let (input, output) = (child.stdin.take()?, child.stdout.take()?);
        let mut helper = Self {
            child,
            input,
            output: BufReader::new(output),
        };
        helper.say(first)?;
        Some(helper)
    }

    fn say(&mut self, line: &str) -> Option<()> {
        self.input.write_all(line.as_bytes()).ok()?;
        self.input.write_all(b"\n").ok()?;
        self.input.flush().ok()
    }

    fn ask(&mut self, page: &Page) -> Option<Reply> {
        self.say(&serde_json::to_string(page).ok()?)?;
        let mut line = String::new();
        self.output.read_line(&mut line).ok().filter(|length| *length > 0)?;
        serde_json::from_str(&line).ok()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn look(
    text: &str,
    pages: &[Page],
    shelf: Option<PathBuf>,
    complete: bool,
    wanted: impl Fn() -> bool + Sync,
    mut found: impl FnMut(Vec<Hit>, usize),
) {
    let shelf = shelf.filter(|shelf| std::fs::create_dir_all(shelf).is_ok());
    let Ok(first) = serde_json::to_string(&Start {
        text: text.to_string(),
        shelf: shelf.clone(),
    }) else {
        return;
    };
    let (next, done, working) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let (hits, kept) = (Mutex::new(Vec::new()), Mutex::new(HashSet::new()));
    let cores = std::thread::available_parallelism().map_or(2, usize::from);
    let helpers = (cores / 2).clamp(1, 4).min(pages.len());
    working.store(helpers, Ordering::Release);
    std::thread::scope(|scope| {
        for _ in 0..helpers {
            scope.spawn(|| {
                let mut helper = None;
                while wanted() {
                    let Some(page) = pages.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                    if helper.is_none() {
                        helper = Helper::start(&first);
                    }
                    let Some(reader) = helper.as_mut() else { break };
                    match reader.ask(page) {
                        Some(reply) => {
                            if let (Some(name), Ok(mut kept)) = (reply.kept, kept.lock()) {
                                kept.insert(name);
                            }
                            if let (Some(quote), Ok(mut hits)) = (reply.quote, hits.lock()) {
                                hits.push(Hit {
                                    page: page.clone(),
                                    quote,
                                });
                            }
                        }
                        None => helper = None,
                    }
                    done.fetch_add(1, Ordering::Relaxed);
                }
                working.fetch_sub(1, Ordering::Release);
            });
        }
        while working.load(Ordering::Acquire) > 0 && wanted() {
            std::thread::sleep(Duration::from_millis(120));
            let fresh = hits.lock().map(|mut hits| std::mem::take(&mut *hits)).unwrap_or_default();
            found(fresh, done.load(Ordering::Relaxed));
        }
    });
    if !wanted() {
        return;
    }
    let read = done.load(Ordering::Relaxed);
    found(hits.into_inner().unwrap_or_default(), read);
    if let (true, true, Some(shelf), Ok(kept)) = (complete, read == pages.len(), shelf, kept.into_inner()) {
        clear(&shelf, &kept);
    }
}

fn clear(shelf: &Path, kept: &HashSet<String>) {
    for entry in std::fs::read_dir(shelf).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".page") && !kept.contains(&name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub fn pages_in(folder: &str, keep: bool, wanted: impl Fn() -> bool) -> Vec<Page> {
    let mut stack = vec![PathBuf::from(folder)];
    let mut pages = Vec::new();
    while let Some(folder) = stack.pop() {
        if !wanted() {
            break;
        }
        for item in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let Ok(data) = item.metadata() else { continue };
            let name = item.file_name().to_string_lossy().into_owned();
            if data.is_symlink() || system::is_reparse_point(&data) || system::hidden(&data) || name.starts_with('.') {
                continue;
            }
            if data.is_dir() {
                if !crate::engine::made_by_tools(&name) {
                    stack.push(item.path());
                }
            } else if readable(&name) && !system::online_only(&data) {
                let date = data.modified().ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
                pages.push(Page {
                    path: item.path().to_string_lossy().into_owned(),
                    size: data.len(),
                    date: date.map_or(0, |time| time.as_secs() as i64),
                    keep,
                });
            }
        }
    }
    let code = |page: &Page| CODE.contains(&extension(&page.path).as_str());
    pages.sort_by_cached_key(|page| (code(page), std::cmp::Reverse(page.date)));
    pages
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quote(text: &str, wanted: &str) -> Option<(String, String, String)> {
        let quote = Query::new(wanted).quote(text)?;
        Some((quote.before, quote.hit, quote.after))
    }

    #[test]
    fn finds_words_without_minding_accents_or_case() {
        let found = quote("El informe TÉCNICO de Uyuni", "tecnico uyuni").unwrap();
        assert_eq!(found, ("El informe ".into(), "TÉCNICO".into(), " de Uyuni".into()));
        let found = quote("uno técnico, dos informe técnico final", "Informe Técnico").unwrap();
        assert_eq!(found.1, "informe técnico");
        assert!(quote("solo uyuni", "uyuni salar").is_none());
        assert!(quote("nada", "").is_none());
    }

    #[test]
    fn quotes_around_the_words_found() {
        let text = format!("{}AGUJA{}", "paja ".repeat(200), " ñandú".repeat(200));
        let (before, hit, after) = quote(&text, "aguja").unwrap();
        assert!(before.starts_with("…paja ") && before.chars().count() <= BEFORE + 2);
        assert_eq!(hit, "AGUJA");
        assert_eq!(after.chars().count(), AFTER);
    }

    #[test]
    fn reads_every_way_of_writing_text() {
        assert_eq!(decode("ñandú".as_bytes()).unwrap(), "ñandú");
        assert_eq!(decode(b"\xf1and\xfa \x80").unwrap(), "ñandú €");
        let wide: Vec<u8> = [0xff, 0xfe].into_iter().chain("ñandú".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(decode(&wide).unwrap(), "ñandú");
        assert!(decode(b"MZ\0\x01").is_none());
        assert_eq!(decode(&"ñ".repeat(3).as_bytes()[..5]).unwrap(), "ññ");
    }

    #[test]
    fn leaves_only_what_people_read() {
        let mut output = String::new();
        strip(
            "<w:p><w:r><w:rPr><w:b/><w:sz w:val=\"2\"/></w:rPr><w:t>Hol</w:t></w:r><w:r><w:t>a &amp; adi&#243;s</w:t></w:r></w:p><w:p><w:instrText>PAGE</w:instrText>fin</w:p>",
            false,
            &mut output,
        );
        assert_eq!(tidy(&output), "Hola & adiós fin");
        let mut output = String::new();
        strip("<style>a{}</style><p>Uno<b>dos</b></p><script>x<y</script><p>R&D", true, &mut output);
        assert_eq!(tidy(&output), "Unodos R&D");
        assert_eq!(numbers("<row><c r=\"A1\" t=\"s\"><v>0</v></c><c r=\"B1\"><v>42.5</v></c></row>"), "42.5 ");
    }

    #[test]
    fn keeps_and_renews_what_it_read() {
        let shelf = std::env::temp_dir().join(format!("lynko-shelf-{}", std::process::id()));
        std::fs::create_dir_all(&shelf).unwrap();
        let mut page = Page {
            path: "C:\\tesis.docx".into(),
            size: 5,
            date: 9,
            keep: true,
        };
        let place = shelf.join(shelf_name(&page.path));
        put_on(&place, &page, "texto\nlargo").unwrap();
        assert_eq!(take_from(&place, &page).unwrap(), "texto\nlargo");
        page.date = 10;
        assert!(take_from(&place, &page).is_none());
        assert_ne!(shelf_name("C:\\a"), shelf_name("C:\\b"));
        assert_eq!(shelf_name("C:\\A"), shelf_name("c:\\a"));
        clear(&shelf, &HashSet::new());
        assert_eq!(std::fs::read_dir(&shelf).unwrap().count(), 0);
        std::fs::remove_dir(shelf).unwrap();
    }

    #[test]
    fn asks_for_enough_letters() {
        assert!(enough("de uyuni") && !enough("de la") && !enough(""));
    }
}

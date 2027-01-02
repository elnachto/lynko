use flate2::read::ZlibDecoder;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::rc::Rc;

const MOST_STREAM: u64 = 64 << 20;
const DEEPEST: usize = 24;
const MOST_CODES: u32 = 70_000;

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Empty,
    Number(f64),
    Name(String),
    Text(Vec<u8>),
    List(Vec<Value>),
    Map(HashMap<String, Value>),
    Link(u32),
    Word(Vec<u8>),
}

impl Value {
    fn number(&self) -> Option<f64> {
        match self {
            Value::Number(number) => Some(*number),
            _ => None,
        }
    }

    fn name(&self) -> Option<&str> {
        match self {
            Value::Name(name) => Some(name),
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Map(map) => map.get(key),
            _ => None,
        }
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

fn blank(byte: u8) -> bool {
    matches!(byte, 0 | 9 | 10 | 12 | 13 | 32)
}

fn closes(byte: u8) -> bool {
    blank(byte) || matches!(byte, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

fn digit(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).map(|digit| digit as u8)
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8], at: usize) -> Self {
        Self { bytes, at }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn skip(&mut self) {
        while let Some(byte) = self.peek() {
            if byte == b'%' {
                while self.peek().is_some_and(|byte| byte != b'\n' && byte != b'\r') {
                    self.at += 1;
                }
            } else if blank(byte) {
                self.at += 1;
            } else {
                break;
            }
        }
    }

    fn word(&mut self) -> &'a [u8] {
        let start = self.at;
        while self.peek().is_some_and(|byte| !closes(byte)) {
            self.at += 1;
        }
        &self.bytes[start..self.at]
    }

    fn link(&mut self) -> bool {
        let start = self.at;
        self.skip();
        let number = self.word();
        self.skip();
        let found = !number.is_empty() && number.iter().all(u8::is_ascii_digit) && self.word() == b"R";
        if !found {
            self.at = start;
        }
        found
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        self.skip();
        let byte = self.peek()?;
        if depth > DEEPEST {
            return None;
        }
        match byte {
            b'/' => {
                self.at += 1;
                let raw = self.word();
                let mut name = Vec::with_capacity(raw.len());
                let mut i = 0;
                while i < raw.len() {
                    let pair = raw.get(i + 1).and_then(|a| digit(*a)).zip(raw.get(i + 2).and_then(|b| digit(*b)));
                    match (raw[i], pair) {
                        (b'#', Some((a, b))) => {
                            name.push(a * 16 + b);
                            i += 3;
                        }
                        (byte, _) => {
                            name.push(byte);
                            i += 1;
                        }
                    }
                }
                Some(Value::Name(String::from_utf8_lossy(&name).into_owned()))
            }
            b'(' => Some(Value::Text(self.text())),
            b'<' if self.bytes.get(self.at + 1) == Some(&b'<') => {
                self.at += 2;
                let mut map = HashMap::new();
                loop {
                    self.skip();
                    match self.peek()? {
                        b'>' => {
                            self.at = (self.at + 2).min(self.bytes.len());
                            return Some(Value::Map(map));
                        }
                        b'/' => {
                            let Value::Name(key) = self.value(depth + 1)? else { return None };
                            self.skip();
                            if self.peek() == Some(b'>') {
                                continue;
                            }
                            map.insert(key, self.value(depth + 1)?);
                        }
                        _ => {
                            self.value(depth + 1)?;
                        }
                    }
                }
            }
            b'<' => {
                self.at += 1;
                let mut digits = Vec::new();
                while let Some(byte) = self.peek() {
                    self.at += 1;
                    if byte == b'>' {
                        break;
                    }
                    digits.extend(digit(byte));
                }
                if digits.len() % 2 == 1 {
                    digits.push(0);
                }
                Some(Value::Text(digits.chunks_exact(2).map(|two| two[0] * 16 + two[1]).collect()))
            }
            b'[' => {
                self.at += 1;
                let mut list = Vec::new();
                loop {
                    self.skip();
                    if self.peek()? == b']' {
                        self.at += 1;
                        return Some(Value::List(list));
                    }
                    list.push(self.value(depth + 1)?);
                }
            }
            b')' | b'>' | b']' | b'{' | b'}' => {
                self.at += 1;
                Some(Value::Empty)
            }
            _ => {
                let word = self.word();
                let number = std::str::from_utf8(word).ok().and_then(|word| word.parse::<f64>().ok());
                match number.filter(|_| !word[0].is_ascii_alphabetic()) {
                    Some(number) if number >= 0.0 && word.iter().all(u8::is_ascii_digit) && self.link() => {
                        Some(Value::Link(number as u32))
                    }
                    Some(number) => Some(Value::Number(number)),
                    None => Some(Value::Word(word.to_vec())),
                }
            }
        }
    }

    fn text(&mut self) -> Vec<u8> {
        self.at += 1;
        let mut output = Vec::new();
        let mut open = 1;
        while let Some(byte) = self.peek() {
            self.at += 1;
            match byte {
                b'(' => {
                    open += 1;
                    output.push(byte);
                }
                b')' => {
                    open -= 1;
                    if open == 0 {
                        break;
                    }
                    output.push(byte);
                }
                b'\\' => {
                    let Some(next) = self.peek() else { break };
                    self.at += 1;
                    match next {
                        b'n' | b'r' | b't' | b'b' | b'f' => output.push(b' '),
                        b'0'..=b'7' => {
                            let mut code = u32::from(next - b'0');
                            for _ in 0..2 {
                                let Some(more @ b'0'..=b'7') = self.peek() else { break };
                                code = code * 8 + u32::from(more - b'0');
                                self.at += 1;
                            }
                            output.push(code as u8);
                        }
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.at += 1;
                            }
                        }
                        b'\n' => {}
                        other => output.push(other),
                    }
                }
                _ => output.push(byte),
            }
        }
        output
    }
}

fn inflate(bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    let _ = ZlibDecoder::new(bytes).take(MOST_STREAM).read_to_end(&mut output);
    output
}

fn from_85(bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(bytes.len());
    let mut group = Vec::with_capacity(5);
    for byte in bytes.iter().copied().take_while(|byte| *byte != b'~') {
        match byte {
            b'z' if group.is_empty() => output.extend([0; 4]),
            b'!'..=b'u' => group.push(byte - b'!'),
            _ => {}
        }
        if group.len() == 5 {
            output.extend(whole_85(&group).to_be_bytes());
            group.clear();
        }
    }
    if group.len() > 1 {
        let kept = group.len() - 1;
        group.resize(5, 84);
        output.extend(&whole_85(&group).to_be_bytes()[..kept]);
    }
    output
}

fn whole_85(group: &[u8]) -> u32 {
    group.iter().fold(0u32, |sum, digit| sum.wrapping_mul(85).wrapping_add(u32::from(*digit)))
}

#[derive(Default)]
struct Font {
    known: HashMap<u32, String>,
    widths: HashMap<u32, f64>,
    usual: f64,
    wide: bool,
}

struct Document<'a> {
    bytes: &'a [u8],
    places: HashMap<u32, usize>,
    packed: HashMap<u32, Value>,
    fonts: RefCell<HashMap<u32, Rc<Font>>>,
}

fn find(bytes: &[u8], wanted: &[u8], from: usize) -> Option<usize> {
    let rest = bytes.get(from..)?;
    rest.windows(wanted.len()).position(|part| part == wanted).map(|at| from + at)
}

fn places(bytes: &[u8]) -> HashMap<u32, usize> {
    let mut found = HashMap::new();
    let number = |end: usize| {
        let start = bytes[..end].iter().rposition(|byte| !byte.is_ascii_digit()).map_or(0, |at| at + 1);
        (start < end && end - start < 10).then_some(start)
    };
    let gap = |end: usize| bytes[..end].iter().rposition(|byte| !blank(*byte)).map(|at| at + 1).filter(|at| *at < end);
    let mut at = 0;
    while let Some(next) = find(bytes, b"obj", at) {
        at = next + 3;
        let id = gap(next).and_then(number).and_then(gap).and_then(|end| Some((number(end)?, end)));
        if let Some((start, end)) = id {
            if let Some(id) = std::str::from_utf8(&bytes[start..end]).ok().and_then(|id| id.parse().ok()) {
                found.insert(id, at);
            }
        }
    }
    found
}

impl<'a> Document<'a> {
    fn open(bytes: &'a [u8]) -> Option<Self> {
        if find(&bytes[..bytes.len().min(1024)], b"%PDF", 0).is_none() {
            return None;
        }
        let mut document = Self {
            bytes,
            places: places(bytes),
            packed: HashMap::new(),
            fonts: RefCell::default(),
        };
        let mut ids: Vec<u32> = document.places.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let Some(head) = document.object(id) else { continue };
            if head.get("Encrypt").is_some() {
                return None;
            }
            if head.get("Type").and_then(Value::name) == Some("ObjStm") {
                document.unpack(id, &head);
            }
        }
        let locked = bytes.windows(8).any(|part| part == b"/Encrypt");
        (!locked).then_some(document)
    }

    fn unpack(&mut self, id: u32, head: &Value) -> Option<()> {
        let data = self.stream(id)?;
        let first = head.get("First")?.number()? as usize;
        let count = head.get("N")?.number()? as usize;
        let mut reader = Reader::new(&data, 0);
        for _ in 0..count.min(100_000) {
            let (id, at) = (reader.value(0)?.number()?, reader.value(0)?.number()?);
            if let Some(value) = Reader::new(&data, first + at as usize).value(0) {
                self.packed.insert(id as u32, value);
            }
        }
        Some(())
    }

    fn object(&self, id: u32) -> Option<Value> {
        match self.places.get(&id) {
            Some(at) => Reader::new(self.bytes, *at).value(0),
            None => self.packed.get(&id).cloned(),
        }
    }

    fn follow(&self, value: &Value) -> Option<Value> {
        let mut value = value.clone();
        for _ in 0..8 {
            match value {
                Value::Link(id) => value = self.object(id)?,
                other => return Some(other),
            }
        }
        None
    }

    fn part(&self, value: &Value, key: &str) -> Option<Value> {
        self.follow(value.get(key)?)
    }

    fn stream(&self, id: u32) -> Option<Vec<u8>> {
        let mut reader = Reader::new(self.bytes, *self.places.get(&id)?);
        let head = reader.value(0)?;
        reader.skip();
        if reader.word() != b"stream" {
            return None;
        }
        if reader.peek() == Some(b'\r') {
            reader.at += 1;
        }
        if reader.peek() == Some(b'\n') {
            reader.at += 1;
        }
        let start = reader.at;
        let told = self.part(&head, "Length").and_then(|length| length.number()).map(|length| start + length as usize);
        let right = told.filter(|end| {
            self.bytes.get(*end..(*end + 32).min(self.bytes.len())).is_some_and(|rest| find(rest, b"endstream", 0).is_some())
        });
        let end = right.or_else(|| find(self.bytes, b"endstream", start))?;
        let data = self.bytes.get(start..end)?;
        let filters = match self.part(&head, "Filter") {
            Some(Value::List(list)) => list,
            other => other.into_iter().collect(),
        };
        let mut data = data.to_vec();
        for filter in filters {
            data = match filter.name()? {
                "FlateDecode" | "Fl" => inflate(&data),
                "ASCII85Decode" | "A85" => from_85(&data),
                _ => return None,
            };
        }
        Some(data)
    }

    fn linked(&self, map: &Value, key: &str) -> Vec<u32> {
        match map.get(key) {
            Some(Value::Link(id)) => match self.object(*id) {
                Some(Value::List(list)) => list.iter().filter_map(|item| link(item)).collect(),
                _ => vec![*id],
            },
            Some(Value::List(list)) => list.iter().filter_map(|item| link(item)).collect(),
            _ => Vec::new(),
        }
    }

    fn resources(&self, page: &Value) -> Option<Value> {
        let mut page = page.clone();
        for _ in 0..DEEPEST {
            if let Some(found) = self.part(&page, "Resources") {
                return Some(found);
            }
            page = self.part(&page, "Parent")?;
        }
        None
    }

    fn font(&self, resources: &Value, name: &str) -> Option<Rc<Font>> {
        let fonts = self.part(resources, "Font")?;
        let entry = fonts.get(name)?;
        let id = link(entry);
        if let Some(known) = id.and_then(|id| self.fonts.borrow().get(&id).cloned()) {
            return Some(known);
        }
        let font = Rc::new(self.read_font(&self.follow(entry)?));
        if let Some(id) = id {
            self.fonts.borrow_mut().insert(id, Rc::clone(&font));
        }
        Some(font)
    }

    fn read_font(&self, info: &Value) -> Font {
        let mut font = Font {
            usual: 500.0,
            wide: info.get("Subtype").and_then(Value::name) == Some("Type0"),
            ..Default::default()
        };
        if !font.wide {
            font.known = (32..=255u8).map(|code| (u32::from(code), crate::inside::old_letter(code).to_string())).collect();
            font.known.extend(TYPESET.iter().map(|(code, letters)| (*code, letters.to_string())));
            if let Some(Value::List(list)) = self.part(info, "Encoding").and_then(|encoding| self.part(&encoding, "Differences")) {
                let mut code = 0;
                for item in list {
                    match item {
                        Value::Number(number) => code = number as u32,
                        Value::Name(name) => {
                            if let Some(letter) = letter(&name) {
                                font.known.insert(code, letter);
                            }
                            code += 1;
                        }
                        _ => {}
                    }
                }
            }
            let first = self.part(info, "FirstChar").and_then(|first| first.number()).unwrap_or(0.0) as u32;
            if let Some(Value::List(list)) = self.part(info, "Widths") {
                let widths = list.iter().enumerate().filter_map(|(i, width)| Some((first + i as u32, self.follow(width)?.number()?)));
                font.widths = widths.collect();
            }
        } else if let Some(Value::List(list)) = self.part(info, "DescendantFonts") {
            if let Some(below) = list.first().and_then(|below| self.follow(below)) {
                font.usual = self.part(&below, "DW").and_then(|width| width.number()).unwrap_or(1000.0);
                if let Some(Value::List(list)) = self.part(&below, "W") {
                    font.widths = widths(&list);
                }
            }
        }
        if let Some(map) = info.get("ToUnicode").and_then(link).and_then(|id| self.stream(id)) {
            read_codes(&map, &mut font);
        }
        font
    }

    fn page(&self, data: &[u8], resources: &Value, depth: usize, pen: &mut Pen) {
        let mut reader = Reader::new(data, 0);
        let mut stack: Vec<Value> = Vec::new();
        let mut font: Option<Rc<Font>> = None;
        let mut saved = Vec::new();
        let (mut frame, mut line, mut text) = (UNIT, UNIT, UNIT);
        let (mut size, mut leading, mut stretch) = (1.0, 0.0, 1.0);
        while let Some(value) = reader.value(0) {
            let Value::Word(word) = value else {
                stack.push(value);
                if stack.len() > 200 {
                    stack.remove(0);
                }
                continue;
            };
            let numbers: Vec<f64> = stack.iter().filter_map(Value::number).collect();
            let last = |back: usize| numbers.len().checked_sub(back).map_or(0.0, |at| numbers[at]);
            let six = || [last(6), last(5), last(4), last(3), last(2), last(1)];
            match word.as_slice() {
                b"q" => saved.push((frame, font.clone(), size, leading)),
                b"Q" => {
                    if let Some(before) = saved.pop() {
                        (frame, font, size, leading) = before;
                    }
                }
                b"cm" => frame = times(six(), frame),
                b"BT" => (line, text) = (UNIT, UNIT),
                b"Tf" => {
                    size = last(1);
                    let name = stack.iter().rev().find_map(Value::name);
                    font = name.and_then(|name| self.font(resources, name));
                }
                b"TL" => leading = last(1),
                b"Tz" => stretch = last(1) / 100.0,
                b"Td" | b"TD" | b"T*" => {
                    let (x, y) = if word.as_slice() == b"T*" { (0.0, -leading) } else { (last(2), last(1)) };
                    if word.as_slice() == b"TD" {
                        leading = -y;
                    }
                    line = times([1.0, 0.0, 0.0, 1.0, x, y], line);
                    text = line;
                }
                b"Tm" => {
                    line = six();
                    text = line;
                }
                b"Tj" | b"TJ" | b"'" | b"\"" => {
                    if matches!(word.as_slice(), b"'" | b"\"") {
                        line = times([1.0, 0.0, 0.0, 1.0, 0.0, -leading], line);
                        text = line;
                    }
                    let shown = match stack.pop() {
                        Some(Value::List(list)) => list,
                        Some(other) => vec![other],
                        None => Vec::new(),
                    };
                    for item in shown {
                        let moved = match item {
                            Value::Text(bytes) => match &font {
                                Some(font) => pen.write(&bytes, font, size, stretch, times(text, frame)),
                                None => 0.0,
                            },
                            Value::Number(back) => -back / 1000.0 * size * stretch,
                            _ => 0.0,
                        };
                        text = times([1.0, 0.0, 0.0, 1.0, moved, 0.0], text);
                    }
                }
                b"Do" if depth < 4 => {
                    let name = stack.last().and_then(Value::name).unwrap_or_default();
                    let id = self.part(resources, "XObject").and_then(|all| link(all.get(name)?));
                    let form = id.and_then(|id| Some((id, self.object(id)?)));
                    if let Some((id, form)) = form.filter(|(_, form)| form.get("Subtype").and_then(Value::name) == Some("Form")) {
                        if let Some(data) = self.stream(id) {
                            let own = self.part(&form, "Resources").unwrap_or_else(|| resources.clone());
                            pen.part();
                            self.page(&data, &own, depth + 1, pen);
                        }
                    }
                }
                b"BI" => match find(data, b"EI", reader.at) {
                    Some(end) => reader.at = end + 2,
                    None => break,
                },
                _ => {}
            }
            stack.clear();
            if pen.output.len() > pen.most {
                break;
            }
        }
    }
}

const TYPESET: [(u32, &str); 14] = [
    (11, "ff"), (12, "fi"), (13, "fl"), (14, "ffi"), (15, "ffl"), (16, "ı"), (18, "`"), (19, "´"), (21, "-"), (27, "ff"),
    (28, "fi"), (29, "fl"), (30, "ffi"), (31, "ffl"),
];

fn mark(letter: &str) -> Option<char> {
    match letter {
        "´" | "\u{301}" => Some('\u{301}'),
        "`" | "\u{300}" => Some('\u{300}'),
        "¨" | "\u{308}" => Some('\u{308}'),
        "ˆ" | "\u{302}" => Some('\u{302}'),
        "˜" | "\u{303}" => Some('\u{303}'),
        _ => None,
    }
}

type Matrix = [f64; 6];
const UNIT: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn times(a: Matrix, b: Matrix) -> Matrix {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

struct Pen {
    output: String,
    most: usize,
    end: Option<(f64, f64)>,
    mark: Option<char>,
}

impl Pen {
    fn put(&mut self, letter: &str) {
        if let Some(mark) = mark(letter) {
            self.mark = Some(mark);
            return;
        }
        let letter = if letter == "ı" { "i" } else { letter };
        let marked = self.mark.take().zip(letter.chars().next());
        match marked.and_then(|(mark, base)| whole(base, mark)) {
            Some(joined) => self.output.push(joined),
            None => self.output.push_str(letter),
        }
    }

    fn part(&mut self) {
        self.output.push(' ');
        self.end = None;
    }

    fn write(&mut self, bytes: &[u8], font: &Font, size: f64, stretch: f64, place: Matrix) -> f64 {
        let scale = place[0].hypot(place[1]).max(1e-6);
        let tall = (size.abs() * scale).max(1e-6);
        if let Some((x, y)) = self.end {
            let (across, up) = (place[4] - x, place[5] - y);
            let (cos, sin) = (place[0] / scale, place[1] / scale);
            let (along, aside) = (across * cos + up * sin, up * cos - across * sin);
            if aside.abs() > tall * 0.3 || along > tall * 0.17 || along < -tall {
                self.output.push(' ');
            }
        }
        let mut moved = 0.0;
        let codes: Vec<u32> = if font.wide {
            bytes.chunks_exact(2).map(|two| u32::from(two[0]) * 256 + u32::from(two[1])).collect()
        } else {
            bytes.iter().map(|byte| u32::from(*byte)).collect()
        };
        for code in codes {
            if let Some(letter) = font.known.get(&code) {
                self.put(letter);
            }
            moved += font.widths.get(&code).copied().unwrap_or(font.usual) / 1000.0 * size * stretch;
        }
        let end = times([1.0, 0.0, 0.0, 1.0, moved, 0.0], place);
        self.end = Some((end[4], end[5]));
        moved
    }
}

fn link(value: &Value) -> Option<u32> {
    match value {
        Value::Link(id) => Some(*id),
        _ => None,
    }
}

fn widths(list: &[Value]) -> HashMap<u32, f64> {
    let mut found = HashMap::new();
    let mut at = 0;
    while at + 1 < list.len() {
        let Some(first) = list[at].number().map(|first| first as u32) else { break };
        match &list[at + 1] {
            Value::List(each) => {
                found.extend(each.iter().enumerate().filter_map(|(i, width)| Some((first + i as u32, width.number()?))));
                at += 2;
            }
            Value::Number(end) => {
                let Some(width) = list.get(at + 2).and_then(Value::number) else { break };
                found.extend((first..=(*end as u32).min(first.saturating_add(MOST_CODES))).map(|code| (code, width)));
                at += 3;
            }
            _ => break,
        }
    }
    found
}

fn code(bytes: &[u8]) -> u32 {
    bytes.iter().take(4).fold(0, |code, byte| code << 8 | u32::from(*byte))
}

fn utf16(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.chunks_exact(2).map(|two| u16::from_be_bytes([two[0], two[1]])).collect();
    String::from_utf16_lossy(&units)
}

fn read_codes(map: &[u8], font: &mut Font) {
    let mut reader = Reader::new(map, 0);
    let mut stack = Vec::new();
    while let Some(value) = reader.value(0) {
        let Value::Word(word) = value else {
            stack.push(value);
            continue;
        };
        match word.as_slice() {
            b"endbfchar" => {
                for pair in stack.chunks_exact(2) {
                    if let [Value::Text(from), Value::Text(to)] = pair {
                        font.known.insert(code(from), utf16(to));
                    }
                }
            }
            b"endbfrange" => {
                for three in stack.chunks_exact(3) {
                    let [Value::Text(from), Value::Text(to), target] = three else { continue };
                    let (from, to) = (code(from), code(to).min(code(from).saturating_add(MOST_CODES)));
                    match target {
                        Value::Text(start) if start.len() >= 2 => {
                            let (head, tail) = start.split_at(start.len() - 2);
                            let base = u16::from_be_bytes([tail[0], tail[1]]);
                            for (i, code) in (from..=to).enumerate() {
                                let unit = base.wrapping_add(i as u16).to_be_bytes();
                                font.known.insert(code, utf16(&[head, &unit].concat()));
                            }
                        }
                        Value::List(list) => {
                            for (code, item) in (from..=to).zip(list) {
                                if let Value::Text(letter) = item {
                                    font.known.insert(code, utf16(letter));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        stack.clear();
    }
}

fn letter(name: &str) -> Option<String> {
    if name.chars().count() == 1 {
        return Some(name.to_string());
    }
    if let Some(code) = name.strip_prefix("uni").and_then(|hex| u32::from_str_radix(hex.get(..4)?, 16).ok()) {
        return char::from_u32(code).map(String::from);
    }
    const ACCENTS: [(&str, char); 7] = [
        ("acute", '\u{301}'), ("grave", '\u{300}'), ("dieresis", '\u{308}'), ("circumflex", '\u{302}'),
        ("tilde", '\u{303}'), ("cedilla", '\u{327}'), ("ring", '\u{30a}'),
    ];
    for (accent, mark) in ACCENTS {
        if let Some(base) = name.strip_suffix(accent).filter(|base| base.len() == 1 && base.is_ascii()) {
            return Some(whole(base.chars().next()?, mark).map_or_else(|| format!("{base}{mark}"), String::from));
        }
    }
    const NAMES: [(&str, &str); 57] = [
        ("space", " "), ("fi", "fi"), ("fl", "fl"), ("ff", "ff"), ("ffi", "ffi"), ("ffl", "ffl"), ("zero", "0"),
        ("one", "1"), ("two", "2"), ("three", "3"), ("four", "4"), ("five", "5"), ("six", "6"), ("seven", "7"),
        ("eight", "8"), ("nine", "9"), ("period", "."), ("comma", ","), ("colon", ":"), ("semicolon", ";"),
        ("hyphen", "-"), ("minus", "-"), ("endash", "–"), ("emdash", "—"), ("parenleft", "("), ("parenright", ")"),
        ("bracketleft", "["), ("bracketright", "]"), ("braceleft", "{"), ("braceright", "}"), ("slash", "/"),
        ("question", "?"), ("questiondown", "¿"), ("exclam", "!"), ("exclamdown", "¡"), ("quoteright", "’"),
        ("quoteleft", "‘"), ("quotedblleft", "“"), ("quotedblright", "”"), ("quotesingle", "'"), ("quotedbl", "\""),
        ("bullet", "•"), ("percent", "%"), ("dollar", "$"), ("ampersand", "&"), ("at", "@"), ("plus", "+"),
        ("equal", "="), ("underscore", "_"), ("numbersign", "#"), ("dotlessi", "ı"), ("germandbls", "ß"), ("acute", "´"), ("grave", "`"),
        ("dieresis", "¨"), ("circumflex", "ˆ"), ("tilde", "˜"),
    ];
    NAMES.iter().find(|(known, _)| *known == name).map(|(_, letter)| letter.to_string())
}

fn whole(base: char, mark: char) -> Option<char> {
    const MARKS: [(char, &str, &str); 6] = [
        ('\u{301}', "aeiouyAEIOUY", "áéíóúýÁÉÍÓÚÝ"),
        ('\u{300}', "aeiouAEIOU", "àèìòùÀÈÌÒÙ"),
        ('\u{308}', "aeiouAEIOU", "äëïöüÄËÏÖÜ"),
        ('\u{302}', "aeiouAEIOU", "âêîôûÂÊÎÔÛ"),
        ('\u{303}', "anoANO", "ãñõÃÑÕ"),
        ('\u{327}', "cC", "çÇ"),
    ];
    let (_, bases, joined) = MARKS.iter().find(|(known, ..)| *known == mark)?;
    joined.chars().nth(bases.chars().position(|known| known == base)?)
}

pub fn text_of(bytes: &[u8], most: usize) -> Option<String> {
    let document = Document::open(bytes)?;
    let mut ids: Vec<u32> = document.places.keys().chain(document.packed.keys()).copied().collect();
    ids.sort_unstable();
    ids.dedup();
    let mut pen = Pen {
        output: String::new(),
        most,
        end: None,
        mark: None,
    };
    for id in ids {
        let Some(page) = document.object(id) else { continue };
        if page.get("Type").and_then(Value::name) != Some("Page") {
            continue;
        }
        let resources = document.resources(&page).unwrap_or(Value::Empty);
        let mut data = Vec::new();
        for part in document.linked(&page, "Contents") {
            data.extend(document.stream(part).unwrap_or_default());
            data.push(b'\n');
        }
        pen.part();
        document.page(&data, &resources, 0, &mut pen);
        if pen.output.len() > most {
            break;
        }
    }
    Some(pen.output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_words_of_a_page() {
        let page = b"BT /F1 12 Tf 72 700 Td [(Hol) 10 (a) -300 (Uyuni)] TJ 0 -14 Td (ni\\361o \\(a\\) <b>) Tj ET";
        let mut file = b"%PDF-1.4\n1 0 obj <</Type/Page/Resources<</Font<</F1 3 0 R>>>>/Contents 2 0 R>> endobj\n".to_vec();
        file.extend(format!("2 0 obj <</Length {}>>\nstream\n", page.len()).bytes());
        file.extend_from_slice(page);
        file.extend_from_slice(b"\nendstream endobj\n3 0 obj <</Type/Font/Subtype/Type1/FirstChar 32/Widths[250]>> endobj\n");
        assert_eq!(text_of(&file, 1000).unwrap().trim(), "Hola Uyuni niño (a) <b>");
        file.extend_from_slice(b"trailer <</Encrypt 9 0 R>>");
        assert!(text_of(&file, 1000).is_none());
        let old = b"%PDF-1.4\n1 0 obj <</Type/Page/Resources<</Font<</F 3 0 R>>>>/Contents 2 0 R>> endobj 2 0 obj <<>> stream\nBT /F 9 Tf (el\\023ectrica su\\014ciente) Tj ET\nendstream endobj 3 0 obj <</Subtype/Type1>> endobj";
        assert_eq!(text_of(old, 1000).unwrap().trim(), "eléctrica suficiente");
        assert!(text_of(b"MZ", 10).is_none());
    }

    #[test]
    fn understands_how_fonts_name_letters() {
        assert_eq!(letter("ntilde").unwrap(), "ñ");
        assert_eq!(letter("uni00E1").unwrap(), "á");
        assert_eq!(letter("fi").unwrap(), "fi");
        let mut font = Font::default();
        read_codes(b"1 beginbfrange <0003> <0005> <0041> endbfrange 1 beginbfchar <0010> <00660069> endbfchar", &mut font);
        assert_eq!((font.known[&4].as_str(), font.known[&16].as_str()), ("B", "fi"));
    }

    #[test]
    fn undoes_text_made_of_85_signs() {
        assert_eq!(from_85(b"87cURDZ~>"), b"Hello");
        assert_eq!(from_85(b"z"), [0; 4]);
    }

    #[test]
    fn survives_broken_files() {
        let mut file = b"%PDF-1.4\n1 0 obj <</Type/Page/Parent 1 0 R/Contents[1 0 R 7 0 R]>> endobj ".to_vec();
        file.extend("[".repeat(5000).bytes());
        file.extend_from_slice(b" 2 0 obj <</Type/ObjStm/N 9/First 5/Length 999999>> stream\nxx");
        assert!(text_of(&file, 1000).is_some());
        for cut in 0..file.len().min(200) {
            let _ = text_of(&file[..cut], 1000);
        }
    }
}

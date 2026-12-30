pub const RENAME_OLD: u32 = 0x1000;
pub const RENAME_NEW: u32 = 0x2000;
pub const CREATED: u32 = 0x100;
pub const DELETED: u32 = 0x200;

pub const MAX_SIZE: u64 = 256 * 1024 * 1024;

const DIRECTORY: u32 = 0x10;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Adjustment {
    Enabled,
    Enlarged,
}

#[derive(Clone, Debug)]
pub struct Event {
    pub record: u32,
    pub sequence: u16,
    pub parent: u32,
    pub parent_sequence: u16,
    pub date: i64,
    pub reason: u32,
    pub folder: bool,
    pub name: String,
}

pub fn parse_records(bytes: &[u8], events: &mut Vec<Event>) {
    let mut p = 0;
    while let Some(header) = bytes.get(p..p + 60) {
        let u16_at = |i: usize| u16::from_le_bytes([header[i], header[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
        let u64_at = |i: usize| u64::from_le_bytes(header[i..i + 8].try_into().unwrap());
        let length = u32_at(0) as usize;
        if length < 60 {
            return;
        }
        let Some(record) = bytes.get(p..p + length) else {
            return;
        };
        p += length;
        if u16_at(4) != 2 {
            continue;
        }
        let start = u16_at(58) as usize;
        let Some(name) = record.get(start..start + u16_at(56) as usize) else {
            continue;
        };
        let number = |reference: u64| u32::try_from(reference & 0xFFFF_FFFF_FFFF).ok();
        let (Some(own), Some(parent)) = (number(u64_at(8)), number(u64_at(16))) else {
            continue;
        };
        events.push(Event {
            record: own,
            sequence: (u64_at(8) >> 48) as u16,
            parent,
            parent_sequence: (u64_at(16) >> 48) as u16,
            date: u64_at(32) as i64,
            reason: u32_at(40),
            folder: u32_at(52) & DIRECTORY != 0,
            name: char::decode_utf16(
                name.chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]])),
            )
            .map(|c| c.unwrap_or('\u{FFFD}'))
            .collect(),
        });
    }
}

#[cfg(windows)]
pub use live::Journal;

#[cfg(windows)]
mod live {
    use super::{parse_records, Adjustment, Event, MAX_SIZE};
    use crate::volume::{control, free_space, open};
    use std::fs::File;
    use std::io;

    const QUERY: u32 = 0x0009_00F4;
    const READ: u32 = 0x0009_00BB;
    const CREATE: u32 = 0x0009_00E7;
    const NOT_ACTIVE: i32 = 1179;
    const BLOCK: u64 = 32 * 1024 * 1024;
    const MIN_FREE: u64 = 2 * 1024 * 1024 * 1024;

    pub struct Journal {
        volume: File,
        pub id: u64,
        pub first_usn: i64,
        pub position: i64,
        pub adjustment: Option<Adjustment>,
        buffer: Vec<u64>,
    }

    fn lookup(volume: &File) -> io::Result<[u64; 10]> {
        let mut data = [0u64; 10];
        if control(volume, QUERY, &[], &mut data)? < 56 {
            return Err(io::Error::other("unexpected journal response"));
        }
        Ok(data)
    }

    impl Journal {
        pub fn open(origin: &str, adjust: bool) -> io::Result<Self> {
            let volume = open(origin)?;
            let mut state = lookup(&volume);
            let mut adjustment = None;
            let missing = match &state {
                Ok(data) if data[5] < MAX_SIZE => Some(Adjustment::Enlarged),
                Err(e) if e.raw_os_error() == Some(NOT_ACTIVE) => Some(Adjustment::Enabled),
                _ => None,
            };
            let fits = || free_space(origin).is_some_and(|free| free >= MIN_FREE);
            if adjust && missing.is_some() && fits() {
                let before = state.as_ref().map_or(0, |d| d[5]);
                let create_result = control(&volume, CREATE, &[MAX_SIZE, BLOCK], &mut []);
                match (create_result, lookup(&volume)) {
                    (Ok(_), Ok(data)) => {
                        if data[5] > before {
                            adjustment = missing;
                        }
                        state = Ok(data);
                    }
                    (Err(e), _) if state.is_err() => state = Err(e),
                    _ => {}
                }
            }
            let data = state?;
            Ok(Journal {
                volume,
                id: data[0],
                first_usn: data[1] as i64,
                position: data[2] as i64,
                adjustment,
                buffer: vec![0; 32 * 1024],
            })
        }

        pub fn read(&mut self) -> io::Result<Vec<Event>> {
            let request = [self.position as u64, 0xFFFF_FFFF, 0, 0, self.id];
            let read_count = control(&self.volume, READ, &request, &mut self.buffer)?;
            let mut events = Vec::new();
            if read_count >= 8 {
                self.position = self.buffer[0] as i64;
                let bytes: Vec<u8> = self.buffer[1..read_count.div_ceil(8)]
                    .iter()
                    .flat_map(|n| n.to_le_bytes())
                    .take(read_count - 8)
                    .collect();
                parse_records(&bytes, &mut events);
            }
            Ok(events)
        }
    }
}

#[cfg(not(windows))]
pub struct Journal {
    pub id: u64,
    pub first_usn: i64,
    pub position: i64,
    pub adjustment: Option<Adjustment>,
}

#[cfg(not(windows))]
impl Journal {
    pub fn open(_origin: &str, _adjust: bool) -> std::io::Result<Self> {
        Err(std::io::Error::other("only available on Windows"))
    }

    pub fn read(&mut self) -> std::io::Result<Vec<Event>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, reason: u32) -> Vec<u8> {
        let letters: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let length = (60 + letters.len()).next_multiple_of(8);
        let mut r = vec![0u8; length];
        r[0..4].copy_from_slice(&(length as u32).to_le_bytes());
        r[4] = 2;
        r[8..16].copy_from_slice(&((7u64 << 48) | 1234).to_le_bytes());
        r[16..24].copy_from_slice(&((3u64 << 48) | 99).to_le_bytes());
        r[32..40].copy_from_slice(&777u64.to_le_bytes());
        r[40..44].copy_from_slice(&reason.to_le_bytes());
        r[52] = 0x10;
        r[56..58].copy_from_slice(&(letters.len() as u16).to_le_bytes());
        r[58] = 60;
        r[60..60 + letters.len()].copy_from_slice(&letters);
        r
    }

    #[test]
    fn parses_consecutive_and_truncated_records() {
        let mut bytes = record("año nuevo.txt", DELETED);
        bytes.extend(record("b", CREATED));
        bytes.extend(&record("truncated", CREATED)[..30]);
        let mut events = Vec::new();
        parse_records(&bytes, &mut events);
        assert_eq!(events.len(), 2);
        let e = &events[0];
        assert_eq!((e.record, e.sequence), (1234, 7));
        assert_eq!((e.parent, e.parent_sequence), (99, 3));
        assert_eq!((e.name.as_str(), e.date), ("año nuevo.txt", 777));
        assert!(e.folder && e.reason == DELETED);
        assert_eq!(events[1].name, "b");
    }
}

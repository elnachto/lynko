use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

const MAGIC: u64 = u64::from_le_bytes(*b"LYNKO001");
const SECTIONS: usize = 14;
const HEADER: usize = 6 + SECTIONS * 2 + 1;

pub(crate) unsafe trait Pod: Copy + Send + Sync {
    const ZEROED: Self;
}

unsafe impl Pod for u8 {
    const ZEROED: u8 = 0;
}
unsafe impl Pod for u16 {
    const ZEROED: u16 = 0;
}
unsafe impl Pod for u32 {
    const ZEROED: u32 = 0;
}
unsafe impl Pod for u64 {
    const ZEROED: u64 = 0;
}
unsafe impl Pod for [u32; 2] {
    const ZEROED: [u32; 2] = [0; 2];
}
unsafe impl Pod for [u32; 4] {
    const ZEROED: [u32; 4] = [0; 4];
}

pub(crate) fn as_raw<T: Pod>(data: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, size_of_val(data)) }
}

fn as_raw_mut<T: Pod>(data: &mut [T]) -> &mut [u8] {
    let length = size_of_val(data);
    unsafe { std::slice::from_raw_parts_mut(data.as_mut_ptr() as *mut u8, length) }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Origin {
    pub journal: u64,
    pub position: i64,
    pub scanned_at: i64,
}

struct Section {
    start: u64,
    bytes: u64,
    digest: u64,
}

pub(crate) struct Reading {
    path: std::path::PathBuf,
    sections: Vec<Section>,
    pub origin: Origin,
    pub extra: u64,
}

fn error(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.to_string())
}

fn checksum(bytes: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut lanes = [1u64, 2, 3, 4];
    let mut groups = bytes.chunks_exact(32);
    for group in &mut groups {
        for (lane, word) in lanes.iter_mut().zip(group.chunks_exact(8)) {
            let value = u64::from_le_bytes(word.try_into().unwrap());
            *lane = (*lane ^ value).wrapping_mul(K).rotate_left(29);
        }
    }
    let mut digest = bytes.len() as u64;
    for lane in lanes {
        digest = (digest ^ lane).wrapping_mul(K).rotate_left(31);
    }
    for &b in groups.remainder() {
        digest = (digest ^ b as u64).wrapping_mul(K).rotate_left(31);
    }
    digest
}

pub(crate) fn write_file(
    path: &Path,
    origin: Origin,
    extra: u64,
    sections: [&[u8]; SECTIONS],
) -> io::Result<()> {
    let mut header = vec![
        MAGIC,
        origin.journal,
        origin.position as u64,
        origin.scanned_at as u64,
        extra,
        SECTIONS as u64,
    ];
    for section in sections {
        header.push(section.len() as u64);
        header.push(checksum(section));
    }
    header.push(checksum(as_raw(&header)));

    let partial_file = path.with_extension("partial");
    let outcome = (|| {
        let mut file = File::create(&partial_file)?;
        file.write_all(as_raw(&header))?;
        for section in sections {
            file.write_all(section)?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&partial_file, path)
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(&partial_file);
    }
    outcome
}

pub(crate) fn open(path: &Path) -> io::Result<Reading> {
    let mut file = File::open(path)?;
    let mut header = vec![0u64; HEADER];
    file.read_exact(as_raw_mut(&mut header))?;
    let (data, digest) = header.split_at(HEADER - 1);
    if data[0] != MAGIC || data[5] != SECTIONS as u64 || digest[0] != checksum(as_raw(data)) {
        return Err(error("invalid saved index"));
    }
    let mut start = (HEADER * 8) as u64;
    let mut sections = Vec::new();
    for pair in data[6..].chunks_exact(2) {
        sections.push(Section {
            start,
            bytes: pair[0],
            digest: pair[1],
        });
        start = start
            .checked_add(pair[0])
            .ok_or_else(|| error("invalid saved index"))?;
    }
    if file.metadata()?.len() != start {
        return Err(error("incomplete saved index"));
    }
    Ok(Reading {
        path: path.to_path_buf(),
        sections,
        origin: Origin {
            journal: data[1],
            position: data[2] as i64,
            scanned_at: data[3] as i64,
        },
        extra: data[4],
    })
}

impl Reading {
    pub fn section<T: Pod>(&self, i: usize, slack: bool) -> io::Result<Vec<T>> {
        let section = &self.sections[i];
        let bytes = section.bytes as usize;
        if !bytes.is_multiple_of(size_of::<T>()) {
            return Err(error("invalid saved index"));
        }
        let length = bytes / size_of::<T>();
        let spare = if slack { length / 64 + 1024 } else { 0 };
        let mut data = Vec::with_capacity(length + spare);
        data.resize(length, T::ZEROED);
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(section.start))?;
        file.read_exact(as_raw_mut(&mut data))?;
        if checksum(as_raw(&data)) != section.digest {
            return Err(error("corrupted saved index"));
        }
        Ok(data)
    }
}

use crate::text::{decode, encode, fold};
use rayon::prelude::*;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::mpsc::sync_channel;

const BLOCK: usize = 8 * 1024 * 1024;
const SLICE: usize = 512 * 1024;
const REFERENCE_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

const ATTR_INFORMATION: u32 = 0x10;
const ATTR_LIST: u32 = 0x20;
const ATTR_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_END: u32 = 0xFFFF_FFFF;

pub struct Link {
    pub record: u32,
    pub parent: u32,
    pub detail: u32,
    pub folded_name: usize,
}

pub struct Data {
    pub record: u32,
    pub size: u64,
    pub allocated: u64,
}

pub struct Info {
    pub record: u32,
    pub date: i64,
    pub folder: bool,
    pub sequence: u16,
}

pub struct Current {
    pub folder: bool,
    pub sequence: u16,
    pub date: i64,
    pub size: u64,
    pub allocated: u64,
    pub names: Vec<(u32, String)>,
}

#[derive(Default)]
pub struct Batch {
    pub links: Vec<Link>,
    pub data: Vec<Data>,
    pub infos: Vec<Info>,
    pub details: Vec<u8>,
    pub folds: Vec<u8>,
    pub damaged: usize,
}

impl Batch {
    pub fn add_link(&mut self, record: u32, parent: u32, name: &str) {
        self.links.push(Link {
            record,
            parent,
            detail: encode(name, &mut self.details),
            folded_name: self.folds.len(),
        });
        fold(name, &mut self.folds);
        self.folds.push(0);
    }

    fn name(&self, i: usize) -> String {
        let end = self
            .links
            .get(i + 1)
            .map_or(self.folds.len(), |e| e.folded_name);
        let link = &self.links[i];
        decode(
            &self.folds[link.folded_name..end - 1],
            &self.details,
            link.detail,
        )
    }
}

struct Run {
    start: Option<u64>,
    clusters: u64,
}

pub struct Volume<R> {
    reader: R,
    cluster: u64,
    record: usize,
    runs: Vec<Run>,
    mft_length: u64,
}

fn error(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.to_string())
}

fn u16_at(b: &[u8], p: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(p..p + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], p: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(p..p + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], p: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(p..p + 8)?.try_into().ok()?))
}

fn apply_fixups(record: &mut [u8]) -> bool {
    if record.get(..4) != Some(b"FILE") {
        return false;
    }
    let (Some(start), Some(count)) = (u16_at(record, 4), u16_at(record, 6)) else {
        return false;
    };
    let (start, count) = (start as usize, count as usize);
    if count < 2 || start + count * 2 > record.len() || (count - 1) * 512 > record.len() {
        return false;
    }
    let mark = [record[start], record[start + 1]];
    if (1..count).any(|i| record[i * 512 - 2..i * 512] != mark) {
        return false;
    }
    for i in 1..count {
        let end = i * 512 - 2;
        record[end] = record[start + i * 2];
        record[end + 1] = record[start + i * 2 + 1];
    }
    true
}

struct Attributes<'a> {
    record: &'a [u8],
    position: usize,
}

impl<'a> Attributes<'a> {
    fn of(record: &'a [u8]) -> Self {
        let position = u16_at(record, 0x14).unwrap_or(0) as usize;
        let used = u32_at(record, 0x18).unwrap_or(0) as usize;
        Attributes {
            record: &record[..used.min(record.len())],
            position,
        }
    }
}

impl<'a> Iterator for Attributes<'a> {
    type Item = (u32, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let kind = u32_at(self.record, self.position)?;
        if kind == ATTR_END {
            return None;
        }
        let length = u32_at(self.record, self.position + 4)? as usize;
        if length < 0x18 {
            return None;
        }
        let attribute = self.record.get(self.position..self.position + length)?;
        self.position += length;
        Some((kind, attribute))
    }
}

fn resident(attribute: &[u8]) -> Option<&[u8]> {
    if attribute[8] != 0 {
        return None;
    }
    let length = u32_at(attribute, 0x10)? as usize;
    let start = u16_at(attribute, 0x14)? as usize;
    attribute.get(start..start + length)
}

fn read_runs(attribute: &[u8]) -> Option<Vec<Run>> {
    let mut p = u16_at(attribute, 0x20)? as usize;
    let mut runs = Vec::new();
    let mut current = 0i64;
    loop {
        let header = *attribute.get(p)?;
        if header == 0 {
            return Some(runs);
        }
        p += 1;
        let length_bytes = (header & 0x0F) as usize;
        let offset_bytes = (header >> 4) as usize;
        if length_bytes == 0 || length_bytes > 8 || offset_bytes > 8 {
            return None;
        }
        let mut clusters = 0u64;
        for (i, b) in attribute.get(p..p + length_bytes)?.iter().enumerate() {
            clusters |= (*b as u64) << (8 * i);
        }
        p += length_bytes;
        let start = if offset_bytes == 0 {
            None
        } else {
            let chunk = attribute.get(p..p + offset_bytes)?;
            let mut offset = if chunk[offset_bytes - 1] & 0x80 != 0 {
                -1i64
            } else {
                0
            };
            for b in chunk.iter().rev() {
                offset = (offset << 8) | *b as i64;
            }
            p += offset_bytes;
            current = current.checked_add(offset)?;
            Some(u64::try_from(current).ok()?)
        };
        runs.push(Run { start, clusters });
    }
}

impl<R: Read + Seek + Send> Volume<R> {
    pub fn open(mut reader: R) -> io::Result<Self> {
        let mut boot = vec![0u8; 4096];
        reader.seek(SeekFrom::Start(0))?;
        reader.read_exact(&mut boot)?;
        if &boot[3..11] != b"NTFS    " {
            return Err(error("the drive is not NTFS"));
        }
        let sector = u16_at(&boot, 0x0B).unwrap_or(0) as u64;
        let per_cluster = match boot[0x0D] {
            n @ 0..=128 => n as u64,
            n => 1u64 << (256 - n as u32).min(31),
        };
        let cluster = sector * per_cluster;
        let code = boot[0x40] as i8;
        let record = if code < 0 {
            1usize << (-(code as i32)).min(20)
        } else {
            code as usize * cluster as usize
        };
        if !(256..=4096).contains(&sector)
            || cluster == 0
            || !record.is_power_of_two()
            || !(1024..=65536).contains(&record)
        {
            return Err(error("invalid NTFS geometry"));
        }
        let mft = u64_at(&boot, 0x30).unwrap_or(0);

        let mut volume = Volume {
            reader,
            cluster,
            record,
            runs: vec![Run {
                start: Some(mft),
                clusters: (record as u64).div_ceil(cluster),
            }],
            mft_length: 0,
        };
        volume.locate_mft()?;
        Ok(volume)
    }

    fn locate_mft(&mut self) -> io::Result<()> {
        let zero = self.read_record(0)?;
        let mut runs = Vec::new();
        let mut list = None;
        for (kind, attribute) in Attributes::of(&zero) {
            if kind == ATTR_DATA && attribute[9] == 0 && attribute[8] != 0 {
                runs = read_runs(attribute).ok_or_else(|| error("unreadable MFT runs"))?;
                self.mft_length = u64_at(attribute, 0x38).unwrap_or(0);
            }
            if kind == ATTR_LIST {
                list = Some(attribute.to_vec());
            }
        }
        if runs.is_empty() || self.mft_length == 0 {
            return Err(error("MFT not found"));
        }
        self.runs = runs;

        if let Some(attribute) = list {
            let content = self.content(&attribute)?;
            let mut p = 0;
            while let (Some(kind), Some(length), Some(reference)) = (
                u32_at(&content, p),
                u16_at(&content, p + 4),
                u64_at(&content, p + 0x10),
            ) {
                if length < 0x1A {
                    break;
                }
                let number = reference & REFERENCE_MASK;
                if kind == ATTR_DATA && content[p + 6] == 0 && number != 0 {
                    let extra = self.read_record(number)?;
                    for (kind, attribute) in Attributes::of(&extra) {
                        if kind == ATTR_DATA && attribute[9] == 0 && attribute[8] != 0 {
                            let more =
                                read_runs(attribute).ok_or_else(|| error("unreadable MFT runs"))?;
                            self.runs.extend(more);
                        }
                    }
                }
                p += length as usize;
            }
        }

        let covered: u64 = self.runs.iter().map(|t| t.clusters * self.cluster).sum();
        if covered < self.mft_length {
            return Err(error("the MFT is incomplete"));
        }
        self.mft_length -= self.mft_length % self.record as u64;
        Ok(())
    }

    fn content(&mut self, attribute: &[u8]) -> io::Result<Vec<u8>> {
        if let Some(data) = resident(attribute) {
            return Ok(data.to_vec());
        }
        let length = u64_at(attribute, 0x30).ok_or_else(|| error("unreadable attribute"))?;
        let runs = read_runs(attribute).ok_or_else(|| error("unreadable attribute"))?;
        let covered: u64 = runs.iter().map(|t| t.clusters * self.cluster).sum();
        if length > covered || covered > 64 * 1024 * 1024 {
            return Err(error("unreadable attribute"));
        }
        let mut output = vec![0u8; covered as usize];
        read_at(&mut self.reader, &runs, self.cluster, 0, &mut output)?;
        output.truncate(length as usize);
        Ok(output)
    }

    fn read_record(&mut self, number: u64) -> io::Result<Vec<u8>> {
        let mut buffer = vec![0u8; self.record];
        read_at(
            &mut self.reader,
            &self.runs,
            self.cluster,
            number * self.record as u64,
            &mut buffer,
        )?;
        if !apply_fixups(&mut buffer) {
            return Err(error("damaged MFT record"));
        }
        Ok(buffer)
    }

    pub fn records(&self) -> usize {
        (self.mft_length / self.record as u64) as usize
    }

    pub fn mft_length(&self) -> u64 {
        self.mft_length
    }

    pub fn scan(self) -> io::Result<Vec<Batch>> {
        let Volume {
            mut reader,
            cluster,
            record,
            runs,
            mft_length,
        } = self;
        let (sender, receiver) = sync_channel::<(u64, Vec<u8>)>(3);
        let (recycler, free_buffers) = sync_channel::<Vec<u8>>(8);

        std::thread::scope(|scope| {
            let reading = scope.spawn(move || -> io::Result<()> {
                let mut position = 0u64;
                while position < mft_length {
                    let length = (mft_length - position).min(BLOCK as u64) as usize;
                    let mut buffer = free_buffers.try_recv().unwrap_or_default();
                    buffer.resize(length, 0);
                    read_at(&mut reader, &runs, cluster, position, &mut buffer)?;
                    if sender.send((position, buffer)).is_err() {
                        break;
                    }
                    position += length as u64;
                }
                Ok(())
            });

            let mut batches = Vec::new();
            for (position, mut buffer) in receiver {
                let first = position / record as u64;
                let per_slice = SLICE / record;
                buffer
                    .par_chunks_mut(SLICE)
                    .enumerate()
                    .map(|(i, slice)| parse_records(slice, record, first + (i * per_slice) as u64))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .for_each(|batch| batches.push(batch));
                let _ = recycler.try_send(buffer);
            }
            reading
                .join()
                .map_err(|_| error("reading the drive failed"))??;
            Ok(batches)
        })
    }
}

impl Volume<File> {
    #[cfg(windows)]
    fn live_record(&mut self, number: u64) -> Option<Vec<u8>> {
        let mut bytes = crate::volume::live_record(&self.reader, number, self.record)?;
        apply_fixups(&mut bytes);
        (bytes.get(..4) == Some(b"FILE")).then_some(bytes)
    }

    #[cfg(not(windows))]
    fn live_record(&mut self, number: u64) -> Option<Vec<u8>> {
        self.read_record(number).ok()
    }

    pub fn lookup(&mut self, number: u32) -> Option<Current> {
        let base = self.live_record(number as u64)?;
        if base[0x16] & 1 == 0 || u64_at(&base, 0x20)? & REFERENCE_MASK != 0 {
            return None;
        }
        let mut batch = Batch::default();
        parse_record(&base, number as u64, &mut batch)?;

        let list = Attributes::of(&base)
            .find(|(kind, _)| *kind == ATTR_LIST)
            .map(|(_, attribute)| attribute.to_vec());
        if let Some(attribute) = list {
            let content = self.content(&attribute).ok()?;
            let mut extensions = BTreeSet::new();
            let mut p = 0;
            while let (Some(length), Some(reference)) =
                (u16_at(&content, p + 4), u64_at(&content, p + 0x10))
            {
                if length < 0x1A {
                    break;
                }
                extensions.insert(reference & REFERENCE_MASK);
                p += length as usize;
            }
            extensions.remove(&(number as u64));
            for ext in extensions {
                let bytes = self.live_record(ext)?;
                if u64_at(&bytes, 0x20)? & REFERENCE_MASK != number as u64 {
                    return None;
                }
                parse_record(&bytes, ext, &mut batch)?;
            }
        }

        let info = batch.infos.first()?;
        Some(Current {
            folder: info.folder,
            sequence: info.sequence,
            date: info.date,
            size: batch.data.iter().map(|d| d.size).max().unwrap_or(0),
            allocated: batch.data.iter().map(|d| d.allocated).sum(),
            names: (0..batch.links.len())
                .map(|i| (batch.links[i].parent, batch.name(i)))
                .collect(),
        })
    }
}

fn read_at<R: Read + Seek>(
    reader: &mut R,
    runs: &[Run],
    cluster: u64,
    mut position: u64,
    mut target: &mut [u8],
) -> io::Result<()> {
    let mut base = 0u64;
    for run in runs {
        if target.is_empty() {
            return Ok(());
        }
        let length = run.clusters * cluster;
        if position < base + length {
            let inside = position - base;
            let amount = (length - inside).min(target.len() as u64) as usize;
            let (now_ticks, rest) = target.split_at_mut(amount);
            match run.start {
                Some(start) => {
                    reader.seek(SeekFrom::Start(start * cluster + inside))?;
                    reader.read_exact(now_ticks)?;
                }
                None => now_ticks.fill(0),
            }
            target = rest;
            position += amount as u64;
        }
        base += length;
    }
    if target.is_empty() {
        Ok(())
    } else {
        Err(error("read out of range"))
    }
}

fn parse_records(slice: &mut [u8], record: usize, first: u64) -> Batch {
    let mut batch = Batch::default();
    for (i, bytes) in slice.chunks_exact_mut(record).enumerate() {
        if &bytes[..4] == b"BAAD" {
            batch.damaged += 1;
            continue;
        }
        if &bytes[..4] != b"FILE" || bytes[0x16] & 1 == 0 {
            continue;
        }
        if !apply_fixups(bytes) {
            batch.damaged += 1;
            continue;
        }
        if parse_record(bytes, first + i as u64, &mut batch).is_none() {
            batch.damaged += 1;
        }
    }
    batch
}

fn parse_record(bytes: &[u8], number: u64, batch: &mut Batch) -> Option<()> {
    let base = u64_at(bytes, 0x20)? & REFERENCE_MASK;
    let own = u32::try_from(if base == 0 { number } else { base }).ok()?;
    let folder = bytes[0x16] & 2 != 0;
    let mut size = 0u64;
    let mut allocated = 0u64;

    for (kind, attribute) in Attributes::of(bytes) {
        match kind {
            ATTR_INFORMATION => {
                let date = u64_at(resident(attribute)?, 8)?;
                batch.infos.push(Info {
                    record: own,
                    date: (date / 10_000_000) as i64 - 11_644_473_600,
                    folder,
                    sequence: u16_at(bytes, 0x10)?,
                });
            }
            ATTR_NAME => {
                let content = resident(attribute)?;
                if *content.get(0x41)? == 2 {
                    continue;
                }
                let letters = *content.get(0x40)? as usize;
                let raw = content.get(0x42..0x42 + letters * 2)?;
                let parent = u32::try_from(u64_at(content, 0)? & REFERENCE_MASK).ok()?;
                let name: String = char::decode_utf16(
                    raw.chunks_exact(2)
                        .map(|p| u16::from_le_bytes([p[0], p[1]])),
                )
                .map(|c| c.unwrap_or('\u{FFFD}'))
                .collect();
                batch.add_link(own, parent, &name);
            }
            ATTR_DATA => {
                let primary = attribute[9] == 0;
                if attribute[8] == 0 {
                    if primary {
                        size = u32_at(attribute, 0x10)? as u64;
                    }
                } else if u64_at(attribute, 0x10)? == 0 {
                    if primary {
                        size = u64_at(attribute, 0x30)?;
                    }
                    let sparse = u16_at(attribute, 0x0C)? & 0x80FF != 0;
                    let field = if sparse && u16_at(attribute, 0x20)? >= 0x48 {
                        0x40
                    } else {
                        0x28
                    };
                    allocated += u64_at(attribute, field)?;
                }
            }
            _ => {}
        }
    }
    if size != 0 || allocated != 0 {
        batch.data.push(Data {
            record: own,
            size,
            allocated,
        });
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_runs_with_negative_offsets_and_gaps() {
        let mut attribute = vec![0u8; 0x40];
        attribute[0x20] = 0x40;
        attribute.extend_from_slice(&[0x21, 0x18, 0x34, 0x56, 0x11, 0x05, 0xF0, 0x01, 0x07, 0x00]);
        let runs = read_runs(&attribute).unwrap();
        let seen: Vec<_> = runs.iter().map(|t| (t.start, t.clusters)).collect();
        assert_eq!(
            seen,
            vec![(Some(0x5634), 0x18), (Some(0x5624), 5), (None, 7)]
        );
    }

    #[test]
    fn rejects_broken_records() {
        let mut record = vec![0u8; 1024];
        record[..4].copy_from_slice(b"FILE");
        record[4] = 0x30;
        record[6] = 3;
        record[0x30] = 9;
        assert!(!apply_fixups(&mut record));
    }
}

//! Small files in the ffat partition, and the one flash driver they share with the saved settings.

use alloc::{string::String, vec, vec::Vec};
use core::ops::Range;

use embassy_sync::{
    blocking_mutex::raw::CriticalSectionRawMutex,
    mutex::{Mutex, MutexGuard},
};
use embedded_storage::nor_flash::{ErrorType, NorFlash, NorFlashError, NorFlashErrorKind, ReadNorFlash};
use esp_hal::{
    Blocking,
    flash::{self, Config, Flash},
    peripherals::FLASH,
    rom::crc::crc32_le,
};
use static_cell::StaticCell;

pub const NVS: Range<u32> = 0x9000..0xE000;
pub const FILES: Range<u32> = 0x6F_0000..0x7F_0000;

const SECTOR: u32 = 4096;
const WORDS: usize = 64;
const BYTES: u32 = WORDS as u32 * 4;

pub type SharedFlash = Mutex<CriticalSectionRawMutex, Flash<'static, Blocking>>;

pub fn share(flash: FLASH<'static>) -> Option<&'static SharedFlash> {
    static SHARED: StaticCell<SharedFlash> = StaticCell::new();
    let driver = Flash::new(flash, Config::default()).inspect_err(|e| log::error!("flash: no driver: {e:?}")).ok()?;
    Some(SHARED.init(Mutex::new(driver)))
}

pub fn lock(flash: &'static SharedFlash) -> MutexGuard<'static, CriticalSectionRawMutex, Flash<'static, Blocking>> {
    loop {
        if let Ok(guard) = flash.try_lock() {
            return guard;
        }
        core::hint::spin_loop();
    }
}

pub struct Part {
    flash: &'static SharedFlash,
    range: Range<u32>,
}

impl Part {
    pub fn new(flash: &'static SharedFlash, range: Range<u32>) -> Part {
        Part { flash, range }
    }

    fn check(&self, from: u32, length: u32) -> Result<(), Failed> {
        let inside = from >= self.range.start && from.checked_add(length).is_some_and(|end| end <= self.range.end);
        if inside { Ok(()) } else { Err(Failed(flash::Error::OutOfBounds)) }
    }
}

#[derive(Debug)]
pub struct Failed(flash::Error);

impl NorFlashError for Failed {
    fn kind(&self) -> NorFlashErrorKind {
        match self.0 {
            flash::Error::NotAligned => NorFlashErrorKind::NotAligned,
            flash::Error::OutOfBounds => NorFlashErrorKind::OutOfBounds,
            _ => NorFlashErrorKind::Other,
        }
    }
}

impl ErrorType for Part {
    type Error = Failed;
}

impl ReadNorFlash for Part {
    const READ_SIZE: usize = 4;

    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Failed> {
        let mut words = [0; WORDS];
        for (at, part) in (offset..).step_by(BYTES as usize).zip(bytes.chunks_mut(BYTES as usize)) {
            let words = &mut words[..part.len() / 4];
            lock(self.flash).read(at, words).map_err(Failed)?;
            for (to, word) in part.as_chunks_mut::<4>().0.iter_mut().zip(words) {
                *to = word.to_le_bytes();
            }
        }
        Ok(())
    }

    fn capacity(&self) -> usize {
        lock(self.flash).capacity()
    }
}

impl NorFlash for Part {
    const WRITE_SIZE: usize = 4;
    const ERASE_SIZE: usize = SECTOR as usize;

    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Failed> {
        self.check(offset, bytes.len() as u32)?;
        let mut words = [0; WORDS];
        for (at, part) in (offset..).step_by(BYTES as usize).zip(bytes.chunks(BYTES as usize)) {
            let words = &mut words[..part.len() / 4];
            for (word, from) in words.iter_mut().zip(part.as_chunks::<4>().0) {
                *word = u32::from_le_bytes(*from);
            }
            // SAFETY: inside this data partition, which holds no code and is never mapped.
            unsafe { lock(self.flash).write(at, words) }.map_err(Failed)?;
        }
        Ok(())
    }

    fn erase(&mut self, from: u32, to: u32) -> Result<(), Failed> {
        self.check(from, to.saturating_sub(from))?;
        for sector in (from..to).step_by(SECTOR as usize) {
            // SAFETY: inside this data partition, which holds no code and is never mapped.
            unsafe { lock(self.flash).erase(sector, sector + SECTOR) }.map_err(Failed)?;
        }
        Ok(())
    }
}

const MAGIC: &[u8; 4] = b"BFS1";
const NAME: usize = 28;
const HEAD: usize = 48;

struct Entry {
    name: String,
    sector: u32,
    len: usize,
    crc: u32,
    seq: u32,
}

impl Entry {
    fn sectors(&self) -> u32 {
        sectors(self.len)
    }

    fn head(&self) -> [u8; HEAD] {
        let mut head = [0; HEAD];
        head[..4].copy_from_slice(MAGIC);
        head[4..8].copy_from_slice(&self.seq.to_le_bytes());
        head[8..12].copy_from_slice(&(self.len as u32).to_le_bytes());
        head[12..16].copy_from_slice(&self.crc.to_le_bytes());
        head[16..][..self.name.len()].copy_from_slice(self.name.as_bytes());
        let crc = crc32_le(0, &head[..HEAD - 4]);
        head[HEAD - 4..].copy_from_slice(&crc.to_le_bytes());
        head
    }

    fn from_head(head: &[u8; HEAD], sector: u32, count: u32) -> Option<Entry> {
        let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        if !head.starts_with(MAGIC) || word(HEAD - 4) != crc32_le(0, &head[..HEAD - 4]) {
            return None;
        }
        let name = core::str::from_utf8(&head[16..16 + NAME]).ok()?.trim_end_matches('\0').into();
        let entry = Entry { name, sector, len: word(8) as usize, crc: word(12), seq: word(4) };
        (sector + entry.sectors() <= count).then_some(entry)
    }
}

fn sectors(len: usize) -> u32 {
    (HEAD + len).div_ceil(SECTOR as usize) as u32
}

pub struct Files<F> {
    flash: F,
    start: u32,
    count: u32,
    entries: Vec<Entry>,
    next: u32,
    seq: u32,
}

impl<F: NorFlash> Files<F> {
    pub fn open(flash: F, range: Range<u32>) -> Files<F> {
        let count = (range.end - range.start) / SECTOR;
        let mut files = Files { flash, start: range.start, count, entries: Vec::new(), next: 0, seq: 0 };
        for entry in files.scan() {
            if entry.seq >= files.seq {
                (files.seq, files.next) = (entry.seq, entry.sector + entry.sectors());
            }
            files.keep(entry);
        }
        files
    }

    fn scan(&mut self) -> Vec<Entry> {
        let mut found = Vec::new();
        for sector in 0..self.count {
            let mut head = [0; HEAD];
            if self.flash.read(self.at(sector), &mut head).is_ok() {
                found.extend(Entry::from_head(&head, sector, self.count));
            }
        }
        found
    }

    fn at(&self, sector: u32) -> u32 {
        self.start + sector * SECTOR
    }

    fn keep(&mut self, entry: Entry) {
        match self.entries.iter_mut().find(|e| e.name == entry.name) {
            Some(old) if old.seq > entry.seq => {}
            Some(old) => *old = entry,
            None => self.entries.push(entry),
        }
    }

    pub fn used(&self) -> (usize, usize) {
        let used: u32 = self.entries.iter().map(Entry::sectors).sum();
        ((used * SECTOR) as usize, (self.count * SECTOR) as usize)
    }

    pub fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        let entry = self.entries.iter().find(|e| e.name == name)?;
        let (at, len, crc) = (self.at(entry.sector) + HEAD as u32, entry.len, entry.crc);
        self.body(at, len, crc)
    }

    fn body(&mut self, at: u32, len: usize, crc: u32) -> Option<Vec<u8>> {
        let mut data = vec![0; len.next_multiple_of(4)];
        self.flash.read(at, &mut data).ok()?;
        data.truncate(len);
        (crc32_le(0, &data) == crc).then_some(data)
    }

    fn room(&self, need: u32) -> Option<u32> {
        let free = |from: u32| from + need <= self.count && self.entries.iter().all(|e| from + need <= e.sector || from >= e.sector + e.sectors());
        (self.next..self.count).chain(0..self.next.min(self.count)).find(|&from| free(from))
    }

    pub fn write(&mut self, name: &str, data: &[u8]) -> bool {
        if name.is_empty() || name.len() > NAME || self.read(name).as_deref() == Some(data) {
            return !name.is_empty() && name.len() <= NAME;
        }
        let need = sectors(data.len());
        let Some(sector) = self.room(need) else { return false };
        let entry = Entry { name: name.into(), sector, len: data.len(), crc: crc32_le(0, data), seq: self.seq + 1 };
        (self.next, self.seq) = (sector + need, entry.seq);
        let at = self.at(sector);
        let written = self.write_body(&entry, data).is_ok()
            && self.body(at + HEAD as u32, entry.len, entry.crc).is_some()
            && self.flash.write(at, &entry.head()).is_ok();
        if written {
            self.keep(entry);
        }
        written
    }

    fn write_body(&mut self, entry: &Entry, data: &[u8]) -> Result<(), F::Error> {
        let at = self.at(entry.sector);
        self.flash.erase(at, at + entry.sectors() * SECTOR)?;
        let (whole, tail) = data.as_chunks::<4>();
        self.flash.write(at + HEAD as u32, whole.as_flattened())?;
        if !tail.is_empty() {
            let mut last = [0xFF; 4];
            last[..tail.len()].copy_from_slice(tail);
            self.flash.write(at + (HEAD + whole.len() * 4) as u32, &last)?;
        }
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let mut copies: Vec<Entry> = self.scan().into_iter().filter(|e| e.name == name).collect();
        copies.sort_unstable_by_key(|e| e.seq);
        for copy in copies {
            let at = self.at(copy.sector);
            if self.flash.erase(at, at + SECTOR).is_err() {
                return false;
            }
        }
        self.entries.retain(|e| e.name != name);
        true
    }
}

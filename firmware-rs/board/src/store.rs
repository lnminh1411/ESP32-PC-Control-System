//! Saved settings in the ESP-IDF NVS partition, readable by both firmwares.

use alloc::{string::String, vec::Vec};

use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use esp_hal::rom::crc::crc32_le;
use esp_nvs::{Get, Key, Nvs, error::Error, platform::Crc};
use log::error;
use logic::{Saved, Value};

use crate::files::{NVS, Part, SharedFlash};

impl Crc for Part {
    fn crc32(init: u32, data: &[u8]) -> u32 {
        crc32_le(init, data)
    }
}

const PAGE: usize = 4096;
const PAGE_HEAD: usize = 32;
const FORMAT: u8 = 0xFE;
const FREEING: u32 = 0xFFFF_FFF8;
const IN_USE: [u32; 3] = [0xFFFF_FFFE, 0xFFFF_FFFC, FREEING];

pub struct Store(Option<Nvs<Part>>);

fn try_open(part: Part) -> Result<Nvs<Part>, Error> {
    Nvs::new(NVS.start as usize, NVS.len(), part)
}

fn open(part: Part) -> Option<Nvs<Part>> {
    try_open(part).inspect_err(|e| error!("saved settings: partition unusable, running on defaults: {e:?}")).ok()
}

fn why_unusable(part: &mut Part) -> Option<&'static str> {
    let mut full = true;
    for page in NVS.step_by(PAGE) {
        let mut head = [0; PAGE_HEAD];
        part.read(page, &mut head).ok()?;
        let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let in_use = IN_USE.contains(&word(0)) && word(28) == crc32_le(u32::MAX, &head[4..28]);
        if in_use && head[8] < FORMAT {
            return Some("written in a newer format");
        }
        full &= in_use && word(0) != FREEING;
    }
    full.then_some("no free page")
}

fn open_or_erase(flash: &'static SharedFlash) -> Option<Nvs<Part>> {
    let mut part = Part::new(flash, NVS);
    let why = match why_unusable(&mut part) {
        Some(why) => why,
        None => match try_open(part) {
            Err(Error::FlashFull) => "no free page",
            Err(Error::CorruptedData) => "not readable",
            Err(e) => {
                error!("saved settings: partition not opened, running on defaults: {e:?}");
                return None;
            }
            Ok(nvs) => return Some(nvs),
        },
    };
    error!("saved settings: {why}, erasing the partition and starting on defaults");
    let mut part = Part::new(flash, NVS);
    part.erase(NVS.start, NVS.end).inspect_err(|e| error!("saved settings: not erased: {e:?}")).ok()?;
    open(part)
}

impl Store {
    pub fn new(flash: Option<&'static SharedFlash>) -> Self {
        Self(flash.and_then(open_or_erase))
    }

    fn get<T>(&mut self, space: &str, key: &str) -> Option<T>
    where
        Nvs<Part>: Get<T>,
    {
        match self.0.as_mut()?.get(&Key::from_str(space), &Key::from_str(key)) {
            Ok(value) => Some(value),
            Err(Error::NamespaceNotFound | Error::KeyNotFound) => None,
            Err(e) => {
                error!("saved settings: reading {space}/{key}: {e:?}");
                None
            }
        }
    }

    fn change(&mut self, space: &str, key: &str, act: impl Fn(&mut Nvs<Part>, &Key, &Key) -> Result<(), Error>) -> bool {
        let (space_key, name) = (Key::from_str(space), Key::from_str(key));
        for _ in 0..2 {
            let Some(nvs) = &mut self.0 else { return false };
            match act(nvs, &space_key, &name) {
                Ok(()) => return true,
                Err(e) => error!("saved settings: changing {space}/{key}: {e:?}"),
            }
            self.0 = self.0.take().and_then(|nvs| open(nvs.into_inner()));
        }
        false
    }

    pub fn save(&mut self, space: &str, key: &str, value: &Value) -> bool {
        self.change(space, key, |nvs, space, key| match value {
            Value::U8(v) => nvs.set(space, key, *v),
            Value::I8(v) => nvs.set(space, key, *v),
            Value::U32(v) => nvs.set(space, key, *v),
            Value::Str(v) => nvs.set(space, key, v.as_str()),
            Value::Blob(v) => nvs.set(space, key, v.as_slice()),
        })
    }

    pub fn i32(&mut self, space: &str, key: &str) -> Option<i32> {
        self.get(space, key)
    }

    pub fn save_i32(&mut self, space: &str, key: &str, value: i32) -> bool {
        self.change(space, key, |nvs, space, key| nvs.set(space, key, value))
    }

    pub fn erase(&mut self, space: &str, key: &str) -> bool {
        self.change(space, key, |nvs, space, key| match nvs.delete(space, key) {
            Err(Error::NamespaceNotFound | Error::KeyNotFound) => Ok(()),
            result => result,
        })
    }
}

impl Saved for Store {
    fn u8(&mut self, space: &str, key: &str) -> Option<u8> {
        self.get(space, key)
    }

    fn i8(&mut self, space: &str, key: &str) -> Option<i8> {
        self.get(space, key)
    }

    fn u32(&mut self, space: &str, key: &str) -> Option<u32> {
        self.get(space, key)
    }

    fn str(&mut self, space: &str, key: &str) -> Option<String> {
        self.get(space, key)
    }

    fn blob(&mut self, space: &str, key: &str) -> Option<Vec<u8>> {
        self.get(space, key)
    }
}

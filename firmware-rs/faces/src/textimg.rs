//! Text the board fonts lack: the PC renders it once, the board keeps the 4-bit images.

use alloc::{format, string::String, vec::Vec};

use base64::{Engine, prelude::BASE64_STANDARD};
use gfx::{Canvas, Datum, Font, fonts};

const CACHED: usize = 8;
const MAX_W: usize = 1600;
const MAX_H: usize = 64;
const ASK_AGAIN_MS: u64 = 5000;
const ASK_GAP_MS: u64 = 200;
const FILE_MAGIC: &[u8] = b"TXI1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Id {
    crc: u32,
    px: u8,
    bold: u8,
}

#[derive(Clone)]
struct Image {
    id: Id,
    w: usize,
    h: usize,
    ascent: usize,
    alpha: Vec<u8>,
    used_ms: u64,
    pinned: bool,
}

impl Image {
    fn size(&self) -> usize {
        self.w.div_ceil(2) * self.h
    }

    fn valid(&self) -> bool {
        (1..=MAX_W).contains(&self.w) && (1..=MAX_H).contains(&self.h)
    }

    fn to_file(&self) -> Vec<u8> {
        let mut out = FILE_MAGIC.to_vec();
        out.extend(self.id.crc.to_le_bytes());
        out.extend([self.id.px, self.id.bold]);
        for v in [self.w, self.h, self.ascent] {
            out.extend((v as u16).to_le_bytes());
        }
        out.extend(&self.alpha);
        out
    }

    fn from_file(file: &[u8]) -> Option<Image> {
        let (head, alpha) = file.split_at_checked(16)?;
        let half = |at: usize| u16::from_le_bytes([head[at], head[at + 1]]) as usize;
        let id = Id { crc: u32::from_le_bytes([head[4], head[5], head[6], head[7]]), px: head[8], bold: head[9] };
        let mut image = Image { id, w: half(10), h: half(12), ascent: half(14), alpha: Vec::new(), used_ms: 0, pinned: true };
        if !head.starts_with(FILE_MAGIC) || !image.valid() {
            return None;
        }
        image.alpha = alpha.get(..image.size())?.to_vec();
        Some(image)
    }
}

struct Pin {
    key: &'static str,
    id: Id,
    checked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Send(String),
    Load { key: &'static str },
    Save { key: &'static str, file: Vec<u8> },
}

#[derive(Default)]
pub struct TextImages {
    cache: Vec<Image>,
    incoming: Option<Image>,
    asked: heapless::Vec<(Id, u64), 4>,
    pins: Vec<Pin>,
    actions: Vec<Action>,
}

fn font_id(font: &Font, s: &str) -> Option<Id> {
    let sizes = [(&fonts::SMALL, 12, 0), (&fonts::BODY, 16, 0), (&fonts::HEAD, 20, 1), (&fonts::BIG, 28, 1)];
    let (_, px, bold) = sizes.into_iter().find(|f| core::ptr::eq(f.0, font))?;
    Some(Id { crc: crc32fast::hash(s.as_bytes()), px, bold })
}

fn fallback(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii() { c } else { '?' }).collect()
}

impl TextImages {
    pub fn pin(&mut self, key: &'static str) {
        if !self.pins.iter().any(|p| p.key == key) {
            self.pins.push(Pin { key, id: Id::default(), checked: false });
        }
    }

    pub fn take_actions(&mut self) -> Vec<Action> {
        core::mem::take(&mut self.actions)
    }

    pub fn loaded(&mut self, key: &str, file: Option<&[u8]>) {
        let Some(pin) = self.pins.iter_mut().find(|p| p.key == key) else { return };
        pin.checked = true;
        if let Some(image) = file.and_then(Image::from_file).filter(|i| i.id == pin.id) {
            self.store(image);
        }
    }

    pub fn line(&mut self, line: &str, now_ms: u64) -> Option<String> {
        let rest = line.strip_prefix("@x ")?;
        let (verb, rest) = rest.split_once(' ').unwrap_or((rest, ""));
        match verb {
            "begin" => self.incoming = begin(rest),
            "d" => {
                let image = self.incoming.as_mut()?;
                match BASE64_STANDARD.decode(rest.trim_end()) {
                    Ok(bytes) if image.alpha.len() + bytes.len() <= image.size() => image.alpha.extend(bytes),
                    _ => return self.incoming.take().map(|image| format!("textimg: bad chunk, dropping {}", image.id.crc)),
                }
            }
            "end" => {
                let mut words = rest.split_ascii_whitespace();
                let id: Option<u32> = words.next().and_then(|w| w.parse().ok());
                let crc = words.next().and_then(|w| u32::from_str_radix(w, 16).ok())?;
                let image = self.incoming.take_if(|image| Some(image.id.crc) == id)?;
                if image.alpha.len() != image.size() || crc32fast::hash(&image.alpha) != crc {
                    return Some(format!("textimg: {} incomplete ({} of {} bytes)", image.id.crc, image.alpha.len(), image.size()));
                }
                self.finished(Image { used_ms: now_ms, ..image });
            }
            _ => {}
        }
        None
    }

    fn finished(&mut self, mut image: Image) {
        if let Some(pin) = self.pins.iter_mut().find(|p| p.id == image.id) {
            for old in &mut self.cache {
                if old.id.px == image.id.px && old.id.bold == image.id.bold && old.id != image.id {
                    old.pinned = false;
                }
            }
            pin.checked = true;
            image.pinned = true;
            self.actions.push(Action::Save { key: pin.key, file: image.to_file() });
        }
        self.store(image);
    }

    fn store(&mut self, image: Image) {
        if let Some(same) = self.cache.iter_mut().find(|i| i.id == image.id) {
            *same = image;
        } else if self.cache.len() < CACHED {
            self.cache.push(image);
        } else {
            let oldest = (0..CACHED).filter(|&i| !self.cache[i].pinned).min_by_key(|&i| self.cache[i].used_ms);
            self.cache[oldest.unwrap_or(0)] = image;
        }
    }

    fn find(&mut self, font: &Font, key: &str, s: &str, now_ms: u64) -> Option<&Image> {
        if s.is_ascii() {
            return None;
        }
        let id = font_id(font, s)?;
        let pin = self.pins.iter_mut().find(|p| p.key == key);
        let pinned = pin.is_some();
        let mut unchecked = None;
        if let Some(pin) = pin {
            if pin.id != id {
                *pin = Pin { key: pin.key, id, checked: false };
            }
            unchecked = (!pin.checked).then_some(pin.key);
        }
        if let Some(at) = self.cache.iter().position(|i| i.id == id) {
            self.cache[at].used_ms = now_ms;
            return self.cache.get(at);
        }
        if let Some(key) = unchecked {
            let load = Action::Load { key };
            if !self.actions.contains(&load) {
                self.actions.push(load);
            }
        } else {
            self.ask(id, key, pinned.then_some(s), now_ms);
        }
        None
    }

    fn ask(&mut self, id: Id, key: &str, text: Option<&str>, now_ms: u64) {
        let since = |t: u64| now_ms.saturating_sub(t);
        if self.incoming.as_ref().is_some_and(|i| i.id.crc == id.crc)
            || self.asked.iter().any(|a| since(a.1) < ASK_GAP_MS || (a.0 == id && since(a.1) < ASK_AGAIN_MS))
        {
            return;
        }
        let mut request = format!("!txt {} {} {} {key}", id.crc, id.px, id.bold);
        if let Some(text) = text {
            request.push(' ');
            BASE64_STANDARD.encode_string(text, &mut request);
        }
        request.push('\n');
        self.actions.push(Action::Send(request));
        if self.asked.is_full() {
            self.asked.remove(0);
        }
        let _ = self.asked.push((id, now_ms));
    }

    pub fn prefetch(&mut self, font: &Font, key: &str, s: &str, now_ms: u64) {
        self.find(font, key, s, now_ms);
    }

    pub fn width(&mut self, font: &Font, key: &str, s: &str, now_ms: u64) -> i32 {
        match self.find(font, key, s, now_ms) {
            Some(image) => image.w as i32,
            None => font.width(&fallback(s)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, cv: &mut Canvas, font: &Font, key: &str, s: &str, at: (i32, i32), datum: Datum, color: u16, now_ms: u64) {
        match self.find(font, key, s, now_ms) {
            Some(image) => {
                let top = datum.top(at.1, font) + font.baseline() - image.ascent as i32;
                cv.stencil(datum.left(at.0, image.w as i32), top, image.w as i32, &image.alpha, color);
            }
            None => {
                cv.text(font, &fallback(s), at.0, at.1, datum, color);
            }
        }
    }
}

fn begin(rest: &str) -> Option<Image> {
    let mut words = rest.split_ascii_whitespace();
    let mut next = || words.next()?.parse::<u32>().ok();
    let id = Id { crc: next()?, px: next()? as u8, bold: next()? as u8 };
    let (w, h, ascent) = (next()? as usize, next()? as usize, next()? as usize);
    let mut image = Image { id, w, h, ascent, alpha: Vec::new(), used_ms: 0, pinned: false };
    if !image.valid() || ascent > h {
        return None;
    }
    image.alpha.reserve_exact(image.size());
    Some(image)
}

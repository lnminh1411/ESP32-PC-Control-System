//! Cover art from the PC (`@a` lines) and the faded corners the music ring sits against.

use alloc::{format, string::String, vec::Vec};

use base64::{Engine, prelude::BASE64_STANDARD};
use gfx::Canvas;

pub const BOX_W: i32 = 224;
pub const BOX_H: i32 = 144;
const MIN_W: i32 = 72;
const MIN_H: i32 = 96;
const ASK_AGAIN_MS: u64 = 5000;

struct Incoming {
    id: u32,
    w: i32,
    h: i32,
    packed: bool,
    bytes: Vec<u8>,
}

impl Incoming {
    fn size(&self) -> usize {
        let pixels = (self.w * self.h) as usize;
        if self.packed { pixels / 2 * 3 } else { pixels * 2 }
    }
}

#[derive(Default)]
pub struct Cover {
    pixels: Vec<u16>,
    id: u32,
    w: i32,
    incoming: Option<Incoming>,
    asked: Option<(u32, u64)>,
    request: Option<String>,
}

pub fn from_444(c: u16) -> u16 {
    let (r, g, b) = (c >> 8 & 15, c >> 4 & 15, c & 15);
    (r << 12 | r >> 3 << 11 | g << 7 | g >> 2 << 5 | b << 1 | b >> 3).swap_bytes()
}

impl Cover {
    pub fn line(&mut self, line: &str) -> Option<String> {
        let rest = line.strip_prefix("@a ")?;
        let (verb, rest) = rest.split_once(' ').unwrap_or((rest, ""));
        match verb {
            "begin" => self.incoming = begin(rest),
            "d" => {
                let art = self.incoming.as_mut()?;
                match BASE64_STANDARD.decode(rest.trim_end()) {
                    Ok(bytes) if art.bytes.len() + bytes.len() <= art.size() => art.bytes.extend(bytes),
                    _ => return self.incoming.take().map(|art| format!("art: bad chunk, dropping {}", art.id)),
                }
            }
            "end" => {
                let mut words = rest.split_ascii_whitespace();
                let id: Option<u32> = words.next().and_then(|w| w.parse().ok());
                let crc = words.next().and_then(|w| u32::from_str_radix(w, 16).ok())?;
                let art = self.incoming.take_if(|art| Some(art.id) == id)?;
                let got = crc32fast::hash(&art.bytes);
                if art.bytes.len() != art.size() || got != crc {
                    return Some(format!("art: {} incomplete ({} bytes, crc {got:08x} vs {crc:08x})", art.id, art.bytes.len()));
                }
                self.show(&art);
            }
            _ => {}
        }
        None
    }

    fn show(&mut self, art: &Incoming) {
        self.pixels.clear();
        self.pixels.reserve_exact((art.w * art.h) as usize);
        if art.packed {
            for &[a, b, c] in art.bytes.as_chunks::<3>().0 {
                let two = (a as u32) << 16 | (b as u32) << 8 | c as u32;
                self.pixels.extend([from_444((two >> 12) as u16), from_444(two as u16 & 0xFFF)]);
            }
        } else {
            self.pixels.extend(art.bytes.as_chunks::<2>().0.iter().map(|&b| u16::from_be_bytes(b).swap_bytes()));
        }
        (self.id, self.w) = (art.id, art.w);
    }

    pub fn get(&mut self, id: u32, now_ms: u64) -> Option<(&[u16], i32)> {
        if id == 0 {
            return None;
        }
        if id == self.id {
            return Some((&self.pixels, self.w));
        }
        let coming = self.incoming.as_ref().is_some_and(|a| a.id == id);
        let recent = self.asked.is_some_and(|(last, at)| last == id && now_ms.saturating_sub(at) < ASK_AGAIN_MS);
        if !coming && !recent {
            self.request = Some(format!("!art {id}\n"));
            self.asked = Some((id, now_ms));
        }
        None
    }

    pub fn take_request(&mut self) -> Option<String> {
        self.request.take()
    }
}

fn begin(rest: &str) -> Option<Incoming> {
    let mut words = rest.split_ascii_whitespace();
    let mut next = || words.next()?.parse::<u32>().ok();
    let (id, w, h, format) = (next()?, next()?, next()?, next());
    let (w, h) = (i32::try_from(w).ok()?, i32::try_from(h).ok()?);
    if id == 0 || !(MIN_W..=BOX_W).contains(&w) || !(MIN_H..=BOX_H).contains(&h) || (w | h) & 1 == 1 {
        return None;
    }
    let mut art = Incoming { id, w, h, packed: format == Some(444), bytes: Vec::new() };
    art.bytes.reserve_exact(art.size());
    Some(art)
}

pub(crate) fn round_corners(cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, r: i32) {
    for j in 0..r {
        for i in 0..r {
            let far = libm::hypotf(r as f32 - (i as f32 + 0.5), r as f32 - (j as f32 + 0.5));
            let cover = r as f32 + 0.5 - far;
            if cover >= 1.0 {
                continue;
            }
            let cover = cover.max(0.0);
            for (px, py) in [(x + i, y + j), (x + w - 1 - i, y + j), (x + i, y + h - 1 - j), (x + w - 1 - i, y + h - 1 - j)] {
                let v = cv.read(px, py);
                let fade = |part: u16| (part as f32 * cover + 0.5) as u16;
                cv.pixel(px, py, fade(v >> 11) << 11 | fade(v >> 5 & 63) << 5 | fade(v & 31));
            }
        }
    }
}

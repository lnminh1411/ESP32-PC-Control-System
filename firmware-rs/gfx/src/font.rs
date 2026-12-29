//! VLW fonts from scripts/make_vlw.py, read in place from flash.

pub struct Font {
    data: &'static [u8],
    bitmaps: &'static [u32],
    pub(crate) max_ascent: i32,
    height: i32,
    space: i32,
}

pub(crate) struct Glyph {
    pub w: i32,
    pub h: i32,
    pub advance: i32,
    pub dx: i32,
    pub dy: i32,
    pub bitmap: &'static [u8],
}

const fn be32(d: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}

pub(crate) const fn glyph_count(d: &[u8]) -> usize {
    be32(d, 0) as usize
}

pub(crate) const fn bitmap_starts<const N: usize>(d: &[u8]) -> [u32; N] {
    let mut out = [0; N];
    let mut at = 24 + 28 * N as u32;
    let mut i = 0;
    while i < N {
        out[i] = at;
        let rec = 24 + 28 * i;
        at += (be32(d, rec + 4) as u16 as u32) * (be32(d, rec + 8) as u8 as u32);
        i += 1;
    }
    out
}

pub(crate) fn printable(s: &str) -> impl Iterator<Item = char> {
    s.chars().filter(|c| *c >= ' ' && !('\u{FE00}'..='\u{FE0F}').contains(c))
}

impl Font {
    pub(crate) const fn new(data: &'static [u8], bitmaps: &'static [u32]) -> Self {
        let ascent = (be32(data, 16) as i32).abs();
        let descent = (be32(data, 20) as i32).abs();
        let mut size = be32(data, 8) as i32;
        if size < ascent + descent {
            size = ascent + descent;
        }
        let (mut up, mut down) = (ascent, descent);
        let mut i = 0;
        while i < bitmaps.len() {
            let rec = 24 + 28 * i;
            let code = be32(data, rec) as u16;
            if code > 0xFF || (code > 0x20 && code < 0xA0 && code != 0x7F) {
                let h = be32(data, rec + 4) as u16 as i32;
                let dy = be32(data, rec + 16) as i16 as i32;
                if up < dy {
                    up = dy;
                }
                if down < h - dy {
                    down = h - dy;
                }
            }
            i += 1;
        }
        Font { data, bitmaps, max_ascent: up, height: up + down, space: size * 2 / 7 }
    }

    pub const fn height(&self) -> i32 {
        self.height
    }

    pub const fn baseline(&self) -> i32 {
        self.max_ascent
    }

    fn index(&self, c: char) -> Option<usize> {
        let (mut lo, mut hi) = (0, self.bitmaps.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            let code = be32(self.data, 24 + 28 * mid);
            match code.cmp(&(c as u32)) {
                core::cmp::Ordering::Equal => return Some(mid),
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
            }
        }
        None
    }

    pub(crate) fn glyph(&self, c: char) -> Option<Glyph> {
        let i = self.index(c)?;
        let rec = 24 + 28 * i;
        let (h, w) = (be32(self.data, rec + 4) as i32, be32(self.data, rec + 8) as i32);
        let at = self.bitmaps[i] as usize;
        Some(Glyph {
            w,
            h,
            advance: be32(self.data, rec + 12) as i32,
            dy: be32(self.data, rec + 16) as i16 as i32,
            dx: be32(self.data, rec + 20) as i8 as i32,
            bitmap: &self.data[at..at + (w * h) as usize],
        })
    }

    pub(crate) fn metrics(&self, c: char) -> (i32, i32, i32) {
        match self.glyph(c) {
            Some(g) => (g.w, g.advance, g.dx),
            None => (self.space, self.space, 0),
        }
    }

    pub(crate) fn space(&self) -> i32 {
        self.space
    }

    pub(crate) fn lead(&self, s: &str) -> i32 {
        printable(s).next().map_or(0, |c| (-self.metrics(c).2).max(0))
    }

    pub fn width(&self, s: &str) -> i32 {
        let (mut left, mut right) = (0, 0);
        for c in printable(s) {
            let (w, advance, dx) = self.metrics(c);
            if left == 0 && right == 0 && dx < 0 {
                left = -dx;
            }
            right = left + advance.max(w + dx);
            left += advance;
        }
        right
    }
}

macro_rules! fonts {
    ($($(#[$doc:meta])* $name:ident = $file:literal;)*) => {
        pub mod fonts {
            use super::*;
            $($(#[$doc])* pub static $name: Font = {
                static DATA: &[u8] = include_bytes!(concat!("../fonts/", $file, ".vlw"));
                const N: usize = glyph_count(include_bytes!(concat!("../fonts/", $file, ".vlw")));
                static BITMAPS: [u32; N] = bitmap_starts(include_bytes!(concat!("../fonts/", $file, ".vlw")));
                Font::new(DATA, &BITMAPS)
            };)*
        }
    };
}

fonts! {
    SMALL = "comic12";
    BODY = "comic16";
    HEAD = "comic20b";
    BIG = "comic28b";
    DIGITS = "comic56b";
    CLOCK = "comic128b";
    ICONS = "icon44";
    ICONS_SMALL = "icon18";
}

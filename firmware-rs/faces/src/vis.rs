//! The music ring around the cover: band levels over time, its colours and its pixels.

use core::ops::Range;

use alloc::{vec, vec::Vec};

use gfx::Rect;

use crate::{H, W, cover::from_444};

pub const BANDS: usize = 6;
pub const CHANNELS: usize = 2 * BANDS;
pub const FRAME_MS: u64 = 33;
const THICK: i32 = 8;
const RADIUS: i32 = 16;
const _: () = assert!(THICK % 2 == 0 && RADIUS % 2 == 0);
const BLEND: f32 = 20.0;
const TURN_MS: u64 = 120_000;
const COLORS: [[f32; 3]; BANDS] =
    [[200.0, 0.0, 0.0], [255.0, 0.0, 0.0], [0.0, 0.0, 200.0], [0.0, 0.0, 255.0], [0.0, 200.0, 0.0], [0.0, 255.0, 0.0]];

const HISTORY: usize = 8;
const AVERAGE_MS: u64 = 100;
const HOLD_MS: u64 = 100;
const FALL_MS: f32 = 500.0;
const STALE_MS: u64 = 250;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bands {
    pub length: [f32; BANDS],
    pub volume: [f32; BANDS],
}

impl Bands {
    pub fn lit(&self) -> bool {
        self.length.iter().any(|&l| l > 0.004)
    }
}

#[derive(Default)]
pub struct Levels {
    frames: heapless::Vec<(u64, [u8; CHANNELS]), HISTORY>,
    shown: [f32; CHANNELS],
    peak_ms: [u64; CHANNELS],
    last_ms: u64,
}

impl Levels {
    pub fn put(&mut self, now_ms: u64, levels: &[u8; CHANNELS]) {
        if self.frames.is_full() {
            self.frames.pop();
        }
        let _ = self.frames.insert(0, (now_ms, *levels));
    }

    pub fn read(&mut self, now_ms: u64) -> Bands {
        let elapsed = now_ms.saturating_sub(self.last_ms).min(200) as f32;
        self.last_ms = now_ms;
        let fresh = |k: usize, at: u64| now_ms.saturating_sub(at) <= if k == 0 { STALE_MS } else { AVERAGE_MS };
        let used = self.frames.iter().enumerate().take_while(|(k, f)| fresh(*k, f.0)).count();
        for b in 0..CHANNELS {
            let sum: f32 = self.frames[..used].iter().map(|f| f.1[b] as f32).sum();
            let target = if used > 0 { sum / used as f32 / 255.0 } else { 0.0 };
            let shown = &mut self.shown[b];
            if target >= *shown {
                *shown = target;
                self.peak_ms[b] = now_ms;
            } else if now_ms.saturating_sub(self.peak_ms[b]) >= HOLD_MS {
                *shown = target.max(*shown - elapsed / FALL_MS);
            }
        }
        let mut bands = Bands::default();
        bands.length.copy_from_slice(&self.shown[..BANDS]);
        bands.volume.copy_from_slice(&self.shown[BANDS..]);
        bands
    }
}

pub struct Ring {
    rect: Rect,
    colors: Vec<u16>,
    corner: Vec<(u8, bool)>,
}

pub fn to_444(swapped: u16) -> u16 {
    let c = swapped.swap_bytes();
    (c >> 12) << 8 | (c >> 7 & 15) << 4 | (c >> 1 & 15)
}

fn scaled(c: u16, a: u8) -> u16 {
    let part = |v: u16| ((v & 15) as u32 * a as u32 + 127) as u16 / 255;
    part(c >> 8) << 8 | part(c >> 4) << 4 | part(c)
}

fn added(a: u16, b: u16) -> u16 {
    let part = |shift: u16| ((a >> shift & 15) + (b >> shift & 15)).min(15) << shift;
    part(8) | part(4) | part(0)
}

impl Ring {
    pub fn new(rect: Rect) -> Option<Ring> {
        let least = 2 * RADIUS + 2;
        let fits = rect.x >= 0 && rect.y >= 0 && rect.x + rect.w <= W && rect.y + rect.h <= H;
        if rect.w < least || rect.h < least || !fits || (rect.x | rect.w) & 1 == 1 {
            return None;
        }
        let corner = (0..RADIUS * RADIUS).map(|i| {
            let (x, y) = ((i % RADIUS) as f32 + 0.5, (i / RADIUS) as f32 + 0.5);
            let far = libm::hypotf(RADIUS as f32 - x, RADIUS as f32 - y);
            let (outer, inner) = (RADIUS as f32 + 0.5 - far, far - (RADIUS - THICK) as f32 + 0.5);
            let cover = outer.min(inner).clamp(0.0, 1.0);
            ((cover * 255.0 + 0.5) as u8, far < (RADIUS - THICK / 2) as f32)
        });
        Some(Ring { rect, colors: vec![0; 2 * (rect.w + rect.h) as usize], corner: corner.collect() })
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    pub fn strips(&self) -> [Rect; 4] {
        let Rect { x, y, w, h } = self.rect;
        let (side_y, side_h) = (y + THICK, h - 2 * THICK);
        [
            Rect { x, y, w, h: THICK },
            Rect { x: x + w - RADIUS, y: side_y, w: RADIUS, h: side_h },
            Rect { x, y: y + h - THICK, w, h: THICK },
            Rect { x, y: side_y, w: RADIUS, h: side_h },
        ]
    }

    pub fn color(&mut self, bands: &Bands, now_ms: u64) {
        if !bands.lit() {
            self.colors.fill(0);
            return;
        }
        let around = self.colors.len() as f32;
        let longest = bands.length.iter().copied().fold(0.0, f32::max);
        let kept: heapless::Vec<usize, BANDS> = (0..BANDS).filter(|&b| bands.length[b] >= longest * 0.1).collect();
        let sum: f32 = kept.iter().map(|&b| bands.length[b]).sum();
        let n = kept.len();
        let mut start = [0.0; BANDS + 1];
        let mut lit = [[0.0; 3]; BANDS];
        for (i, &b) in kept.iter().enumerate() {
            start[i + 1] = start[i] + bands.length[b] / sum * around;
            lit[i] = COLORS[b].map(|v| v * (0.6 + 0.4 * bands.volume[b].clamp(0.0, 1.0)));
        }
        start[n] = around;
        let turned = (now_ms % TURN_MS) as f32 / TURN_MS as f32 * around;
        let fade = longest / 255.0 * 15.0;
        for (p, out) in self.colors.iter_mut().enumerate() {
            let mut u = p as f32 - turned;
            if u < 0.0 {
                u += around;
            }
            let i = (0..n - 1).find(|&i| u < start[i + 1]).unwrap_or(n - 1);
            let mut c = lit[i];
            let (before, after) = (u - start[i], start[i + 1] - u);
            let neighbour = match () {
                _ if n == 1 => None,
                _ if before < BLEND / 2.0 && before <= after => Some(((i + n - 1) % n, 0.5 + before / BLEND)),
                _ if after < BLEND / 2.0 => Some(((i + 1) % n, 0.5 + after / BLEND)),
                _ => None,
            };
            if let Some((j, t)) = neighbour {
                for (v, o) in c.iter_mut().zip(lit[j]) {
                    *v = *v * t + o * (1.0 - t);
                }
            }
            let [r, g, b] = c.map(|v| ((v * fade + 0.5) as u16).min(15));
            *out = r << 8 | g << 4 | b;
        }
    }

    pub fn pixel(&self, x: i32, y: i32, behind: u16) -> Option<u16> {
        let Rect { w, h, .. } = self.rect;
        let at = match () {
            _ if y < THICK => x,
            _ if y >= h - THICK => w + h + (w - 1 - x),
            _ if x < w / 2 => 2 * w + h + (h - 1 - y),
            _ => w + y,
        };
        let c = self.colors[at as usize];
        let (cx, cy) = (x.min(w - 1 - x), y.min(h - 1 - y));
        if cx < RADIUS && cy < RADIUS {
            let (cover, art) = self.corner[(cy * RADIUS + cx) as usize];
            let c = scaled(c, cover);
            return Some(if art { added(behind, c) } else { c });
        }
        (cx < THICK || cy < THICK).then_some(c)
    }

    pub fn paint_row(&self, packed: &mut [u8], y: i32, x: i32, w: i32, behind: impl Fn(i32) -> u16) {
        let g = self.rect;
        let row = y - g.y;
        let (from, to) = (x.max(g.x) - g.x, (x + w).min(g.x + g.w) - g.x);
        if row < 0 || row >= g.h || from >= to {
            return;
        }
        let shift = g.x - x;
        let mut single = |px: i32| {
            let Some(c) = self.pixel(px, row, behind(g.x + px)) else { return };
            let o = &mut packed[((px + shift) >> 1) as usize * 3..][..3];
            if (px + shift) & 1 == 0 {
                o[0] = (c >> 4) as u8;
                o[1] = o[1] & 0x0F | (c << 4) as u8;
            } else {
                o[1] = o[1] & 0xF0 | (c >> 8) as u8;
                o[2] = c as u8;
            }
        };
        let (left, right) = (RADIUS, g.w - RADIUS);
        if row < RADIUS || row >= g.h - RADIUS {
            (from..to.min(left)).for_each(&mut single);
            (from.max(right)..to).for_each(single);
        }
        let mut pairs = |cells: Range<i32>, color: &dyn Fn(i32) -> [u16; 2]| {
            let (first, last) = (cells.start.max(from), cells.end.min(to));
            if first < last {
                let out = &mut packed[((first + shift) >> 1) as usize * 3..((last + shift) >> 1) as usize * 3];
                for (px, o) in (first..).step_by(2).zip(out.as_chunks_mut::<3>().0) {
                    let [a, b] = color(px);
                    *o = [(a >> 4) as u8, (a << 4 | b >> 8) as u8, b as u8];
                }
            }
        };
        let (right_side, bottom) = (g.w, g.w + g.h);
        let at = |i: i32| self.colors[i as usize];
        if row < THICK {
            pairs(left..right, &|px| [at(px), at(px + 1)]);
        } else if row >= g.h - THICK {
            pairs(left..right, &|px| [at(bottom + g.w - 1 - px), at(bottom + g.w - 2 - px)]);
        } else if row >= RADIUS && row < g.h - RADIUS {
            pairs(0..THICK, &|_| [at(2 * g.w + g.h + (g.h - 1 - row)); 2]);
            pairs(g.w - THICK..g.w, &|_| [at(right_side + row); 2]);
        }
    }

    pub fn paint_canvas(&self, canvas: &mut [u16]) {
        let g = self.rect;
        for y in 0..g.h {
            for x in 0..g.w {
                let px = &mut canvas[((g.y + y) * W + g.x + x) as usize];
                if let Some(c) = self.pixel(x, y, to_444(*px)) {
                    *px = from_444(c);
                }
            }
        }
    }
}

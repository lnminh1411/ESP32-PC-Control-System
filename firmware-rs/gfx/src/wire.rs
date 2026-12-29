//! Finds the rows that changed and packs them to the panels' RGB444, or RGB565 for a GIF that plays alone.

use core::ops::Range;

pub const BAND: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dirty {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

pub const fn row_bytes(width: usize) -> usize {
    width / 2 * 3
}

const WIDEST: usize = 240;

#[repr(align(4))]
struct Row([u8; row_bytes(WIDEST)]);

fn band_diff(canvas: &[u16], sent: &[u8], width: usize, rows: Range<usize>) -> Option<(usize, usize)> {
    let bytes = row_bytes(width);
    let (mut lo, mut hi, mut row) = (bytes, 0, Row([0; row_bytes(WIDEST)]));
    for r in rows {
        let (new, old) = (&mut row.0[..bytes], &sent[r * bytes..][..bytes]);
        pack_row(&canvas[r * width..][..width], new);
        let (new, old) = (new.as_chunks::<12>().0, old.as_chunks::<12>().0);
        if let Some(first) = new.iter().zip(old).position(|(a, b)| a != b) {
            let last = new.iter().zip(old).rposition(|(a, b)| a != b).unwrap_or(first);
            let edge = |at: usize| new[at].iter().zip(&old[at]);
            lo = lo.min(first * 12 + edge(first).position(|(a, b)| a != b).unwrap_or(0));
            hi = hi.max(last * 12 + edge(last).rposition(|(a, b)| a != b).unwrap_or(11) + 1);
        }
    }
    (lo < hi).then(|| (lo / 3 * 2, hi.div_ceil(3) * 2))
}

pub fn dirty_areas(canvas: &[u16], sent: &[u8], width: usize, stale: &[bool], mut push: impl FnMut(Dirty)) {
    let height = canvas.len() / width;
    let mut run: Option<(usize, usize, usize)> = None;
    let mut y = 0;
    while y < height {
        let end = (y + BAND).min(height);
        let diff = if stale[y / BAND] { Some((0, width)) } else { band_diff(canvas, sent, width, y..end) };
        match (diff, &mut run) {
            (Some((a, b)), None) => run = Some((y, a, b)),
            (Some((a, b)), Some((_, lo, hi))) => (*lo, *hi) = (a.min(*lo), b.max(*hi)),
            (None, _) => {
                if let Some((top, a, b)) = run.take() {
                    push(Dirty { x: a, y: top, w: b - a, h: y - top });
                }
            }
        }
        y = end;
    }
    if let Some((top, a, b)) = run {
        push(Dirty { x: a, y: top, w: b - a, h: height - top });
    }
}

#[inline(always)]
pub fn packed_pixel(row: &[u8], x: usize) -> u16 {
    let at = x / 2 * 3;
    let [a, b, c] = [row[at], row[at + 1], row[at + 2]].map(u16::from);
    if x.is_multiple_of(2) { a << 4 | b >> 4 } else { (b & 15) << 8 | c }
}

#[inline(always)]
fn pair(a: u16, b: u16) -> u32 {
    let v = (a.swap_bytes() as u32) << 16 | b.swap_bytes() as u32;
    let v = (v >> 4 & 0x0F00_0F00) | (v >> 3 & 0x00F0_00F0) | (v >> 1 & 0x000F_000F);
    (v >> 4 & 0xFF_F000) | (v & 0xFFF)
}

fn aligned_words(out: &mut [u8]) -> &mut [[u32; 3]] {
    // SAFETY: any bytes are valid words, and `align_to_mut` only returns aligned ones.
    let (before, words, _) = unsafe { out.align_to_mut::<[u32; 3]>() };
    if before.is_empty() { words } else { &mut [] }
}

#[inline(always)]
fn join(p: [u32; 4]) -> [u32; 3] {
    [p[0] << 8 | p[1] >> 16, p[1] << 16 | p[2] >> 8, p[2] << 24 | p[3]].map(u32::to_be)
}

#[inline(always)]
fn pack_aligned<P: Copy>(src: &[P], out: &mut [u8], two: impl Fn(P, P) -> u32) {
    let words = aligned_words(out);
    let (eights, _) = src.as_chunks::<8>();
    let fast = eights.len().min(words.len());
    for (s, o) in eights.iter().zip(&mut *words) {
        *o = join([two(s[0], s[1]), two(s[2], s[3]), two(s[4], s[5]), two(s[6], s[7])]);
    }
    for (s, o) in src[fast * 8..].as_chunks::<2>().0.iter().zip(out[fast * 12..].as_chunks_mut::<3>().0) {
        o.copy_from_slice(&two(s[0], s[1]).to_be_bytes()[1..]);
    }
}

#[inline(always)]
fn pack<P: Copy>(src: &[P], out: &mut [u8], two: impl Fn(P, P) -> u32) {
    let mut row = Row([0; row_bytes(WIDEST)]);
    if out.as_ptr().addr().is_multiple_of(4) || out.len() > row.0.len() {
        return pack_aligned(src, out, two);
    }
    let packed = &mut row.0[..out.len()];
    pack_aligned(src, packed, two);
    out.copy_from_slice(packed);
}

#[inline]
pub fn pack_row(src: &[u16], out: &mut [u8]) {
    pack(src, out, pair);
}

#[inline]
pub fn pack_palette(src: &[u8], palette: &[u16; 256], out: &mut [u8]) {
    pack(src, out, |a, b| (palette[a as usize] as u32) << 12 | palette[b as usize] as u32);
}

#[inline]
pub fn put_palette(src: &[u8], palette: &[u16; 256], out: &mut [u8]) {
    // SAFETY: any bytes are valid words, and `align_to_mut` only returns aligned ones.
    let (before, words, _) = unsafe { out.align_to_mut::<u16>() };
    if before.is_empty() {
        words.iter_mut().zip(src).for_each(|(o, &i)| *o = palette[i as usize]);
    } else {
        put_row(src.iter().map(|&i| palette[i as usize]), out);
    }
}

pub fn put_row(colors: impl IntoIterator<Item = u16>, out: &mut [u8]) {
    out.as_chunks_mut::<2>().0.iter_mut().zip(colors).for_each(|(o, c)| *o = c.to_ne_bytes());
}

//! The GIF pack in flash: reading its index, decoding frames, and whose turn it is.

use alloc::vec::Vec;

use crate::{H, W, cover::from_444};

const MAX_FRAMES: usize = 768;
const MAX_GIFS: usize = 16;
const MAX_RECTS: usize = 8;
const BLOCK: usize = 8;
const SKIP: u8 = 255;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Area {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

pub struct Frame<'a> {
    pub ms: u16,
    pub whole: bool,
    pub areas: heapless::Vec<Area, MAX_RECTS>,
    packed: &'a [u8],
}

pub struct Gif {
    pub first: usize,
    pub frames: usize,
    pub palette: [u16; 256],
    pub rich: [u16; 256],
}

pub struct Pack<'a> {
    pub w: usize,
    pub h: usize,
    pub frames: Vec<Frame<'a>>,
    pub gifs: Vec<Gif>,
    pub bytes: usize,
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.rest.split_at_checked(n)?;
        self.rest = rest;
        Some(head)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn half(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn word(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
}

#[inline(always)]
fn take_old(new: &mut u8, old: u8) {
    if *new == SKIP {
        *new = old;
    }
}

#[inline(always)]
fn put_new(new: u8, old: &mut u8) {
    if new != SKIP {
        *old = new;
    }
}

const LONG_COPY: usize = 36;

#[inline(always)]
fn copy(from: &[u8], to: &mut [u8]) {
    if from.len() >= LONG_COPY {
        return to.copy_from_slice(from);
    }
    let ((fours, rest), (to_fours, to_rest)) = (from.as_chunks::<4>(), to.as_chunks_mut::<4>());
    to_fours.iter_mut().zip(fours).for_each(|(t, f)| *t = *f);
    to_rest.iter_mut().zip(rest).for_each(|(t, f)| *t = *f);
}

fn unpack_lz4(packed: &[u8], out: &mut [u8]) -> Option<()> {
    let mut input = Reader { rest: packed };
    let mut at = 0;
    let length = |input: &mut Reader, nibble: u8| {
        let mut n = nibble as usize;
        while n >= 15 {
            let more = input.byte()?;
            n += more as usize;
            if more != 255 {
                break;
            }
        }
        Some(n)
    };
    while let Some(token) = input.byte() {
        let n = length(&mut input, token >> 4)?;
        copy(input.take(n)?, out.get_mut(at..at + n)?);
        at += n;
        if input.rest.is_empty() {
            break;
        }
        let back = input.half()? as usize;
        let mut n = length(&mut input, token & 15)? + 4;
        if back == 0 || back > at || n > out.len() - at {
            return None;
        }
        let mut period = back;
        while n > 0 {
            let run = n.min(period);
            let (done, next) = out.split_at_mut(at);
            copy(&done[at - period..][..run], &mut next[..run]);
            at += run;
            n -= run;
            period += run;
        }
    }
    (at == out.len()).then_some(())
}

impl<'a> Pack<'a> {
    pub fn read(flash: &'a [u8]) -> Option<Pack<'a>> {
        let mut r = Reader { rest: flash };
        if r.take(5)? != b"GIFP\x03" {
            return None;
        }
        let count = r.byte()? as usize;
        let (w, h, total) = (r.half()? as usize, r.half()? as usize, r.half()? as usize);
        r.word()?;
        let size_ok = (1..=W as usize).contains(&w) && (1..=H as usize).contains(&h) && (w | h) % BLOCK == 0;
        if !(1..=MAX_GIFS).contains(&count) || !size_ok || !(1..=MAX_FRAMES).contains(&total) {
            return None;
        }
        let mut pack = Pack { w, h, frames: Vec::with_capacity(total), gifs: Vec::with_capacity(count), bytes: 0 };
        let mut sizes = Vec::with_capacity(count);
        for _ in 0..count {
            let (colors, frames) = (r.half()? as usize, r.half()? as usize);
            if !(1..=SKIP as usize).contains(&colors) || frames == 0 || pack.frames.len() + frames > total {
                return None;
            }
            let mut palette = [0; 256];
            for (to, from) in palette.iter_mut().zip(r.take(colors * 2)?.as_chunks::<2>().0) {
                *to = u16::from_le_bytes(*from);
            }
            pack.gifs.push(Gif { first: pack.frames.len(), frames, palette, rich: palette.map(from_444) });
            sizes.push(colors);
            for i in 0..frames {
                let frame = pack.read_frame(&mut r).filter(|f| i > 0 || f.whole)?;
                pack.frames.push(frame);
            }
        }
        pack.bytes = flash.len() - r.rest.len();
        if r.take(4) == Some(&b"P565"[..]) {
            for (gif, colors) in pack.gifs.iter_mut().zip(sizes) {
                for (to, from) in gif.rich.iter_mut().zip(r.take(colors * 2)?.as_chunks::<2>().0) {
                    *to = u16::from_le_bytes(*from).swap_bytes();
                }
            }
            pack.bytes = flash.len() - r.rest.len();
        }
        (pack.frames.len() == total).then_some(pack)
    }

    fn read_frame(&self, r: &mut Reader<'a>) -> Option<Frame<'a>> {
        let ms = r.half()?;
        let whole = r.byte()? & 1 == 1;
        let mut areas = heapless::Vec::new();
        for _ in 0..r.byte()? {
            let a = Area { x: r.half()?, y: r.half()?, w: r.half()?, h: r.half()? };
            let (x, y, w, h) = (a.x as usize, a.y as usize, a.w as usize, a.h as usize);
            if w == 0 || h == 0 || x + w > self.w || y + h > self.h || (x | w) & 1 == 1 || w * h % 8 != 0 {
                return None;
            }
            areas.push(a).ok()?;
        }
        let packed = r.word()? as usize;
        let frame = Frame { ms, whole, areas, packed: r.take(packed)? };
        (frame.pixels() <= self.w * self.h).then_some(frame)
    }

    pub fn scratch_len(&self) -> usize {
        self.w * self.h + self.shifts_len()
    }

    fn shifts_len(&self) -> usize {
        (self.w / BLOCK) * (self.h / BLOCK) * 2
    }

    pub fn apply(&self, current: &mut [u8], scratch: &mut [u8], frame: usize) -> Option<()> {
        let f = &self.frames[frame];
        if f.whole {
            return unpack_lz4(f.packed, &mut current[..self.w * self.h]);
        }
        let pixels = f.pixels();
        let scratch = &mut scratch[..pixels + self.shifts_len()];
        unpack_lz4(f.packed, scratch)?;
        let (fresh, shifts) = scratch.split_at_mut(pixels);
        let shifts = shifts.as_chunks::<2>().0;
        if !self.shifts_fit(shifts) {
            return None;
        }
        self.fill_shifted(f, current, fresh, shifts);
        let mut rows = fresh;
        for a in &f.areas {
            let (x, w) = (a.x as usize, a.w as usize);
            for y in a.y as usize..(a.y + a.h) as usize {
                let (row, rest) = rows.split_at_mut(w);
                rows = rest;
                let old = &mut current[y * self.w + x..][..w];
                let ((eights, rest), (old_eights, old_rest)) = (row.as_chunks::<8>(), old.as_chunks_mut::<8>());
                for (s, d) in eights.iter().zip(old_eights) {
                    (0..8).for_each(|i| put_new(s[i], &mut d[i]));
                }
                rest.iter().zip(old_rest).for_each(|(s, d)| put_new(*s, d));
            }
        }
        Some(())
    }

    pub fn build(&self, current: &mut [u8], scratch: &mut [u8], frame: usize) -> Option<()> {
        let first = (0..=frame).rev().find(|&f| self.frames[f].whole)?;
        (first..=frame).try_for_each(|f| self.apply(current, scratch, f))
    }

    fn shifts_fit(&self, shifts: &[[u8; 2]]) -> bool {
        let columns = self.w / BLOCK;
        let inside = |at: usize, by: u8, size: usize| (at * BLOCK).checked_add_signed(by as i8 as isize).is_some_and(|p| p + BLOCK <= size);
        shifts.iter().enumerate().all(|(i, s)| inside(i / columns, s[0], self.h) && inside(i % columns, s[1], self.w))
    }

    fn fill_shifted(&self, f: &Frame, current: &[u8], fresh: &mut [u8], shifts: &[[u8; 2]]) {
        let columns = self.w / BLOCK;
        let mut start = 0;
        for a in &f.areas {
            let (left, top, w, h) = (a.x as usize, a.y as usize, a.w as usize, a.h as usize);
            let area = &mut fresh[start..start + w * h];
            start += w * h;
            for row in top / BLOCK..(top + h).div_ceil(BLOCK) {
                let ys = (row * BLOCK).max(top)..((row + 1) * BLOCK).min(top + h);
                for column in left / BLOCK..(left + w).div_ceil(BLOCK) {
                    let [dy, dx] = shifts[row * columns + column];
                    if dy | dx == 0 {
                        continue;
                    }
                    let shift = dy as i8 as isize * self.w as isize + dx as i8 as isize;
                    let xs = (column * BLOCK).max(left)..((column + 1) * BLOCK).min(left + w);
                    for y in ys.clone() {
                        let from = (y * self.w + xs.start).wrapping_add_signed(shift);
                        let run = &mut area[(y - top) * w + xs.start - left..][..xs.len()];
                        let old = &current[from..][..xs.len()];
                        if let (Ok(run), Ok(old)) = (<&mut [u8; BLOCK]>::try_from(&mut *run), <&[u8; BLOCK]>::try_from(old)) {
                            (0..BLOCK).for_each(|i| take_old(&mut run[i], old[i]));
                        } else {
                            run.iter_mut().zip(old).for_each(|(s, q)| take_old(s, *q));
                        }
                    }
                }
            }
        }
    }

    pub fn gif_of(&self, frame: usize) -> usize {
        self.gifs.partition_point(|g| g.first <= frame).max(1) - 1
    }

    pub fn before(&self, frame: usize) -> usize {
        let gif = &self.gifs[self.gif_of(frame)];
        if frame == gif.first { gif.first + gif.frames - 1 } else { frame - 1 }
    }
}

impl Frame<'_> {
    fn pixels(&self) -> usize {
        self.areas.iter().map(|a| a.w as usize * a.h as usize).sum()
    }
}

#[derive(Default)]
pub struct Playlist {
    played: u32,
    recent: heapless::Vec<u8, MAX_GIFS>,
    turn: usize,
    turn_end_ms: u64,
}

impl Playlist {
    fn pick(&mut self, gifs: usize, random: u32) -> usize {
        let banned = self.recent.iter().take(gifs / 2).fold(self.played, |ban, &g| ban | 1 << g);
        let open: heapless::Vec<usize, MAX_GIFS> = (0..gifs).filter(|g| banned >> g & 1 == 0).collect();
        let gif = open[random as usize % open.len()];
        self.played |= 1 << gif;
        if self.played == (1 << gifs) - 1 {
            self.played = 0;
        }
        if self.recent.is_full() {
            self.recent.pop();
        }
        let _ = self.recent.insert(0, gif as u8);
        gif
    }

    fn due(&mut self, pack: &Pack, now_ms: u64, random: &mut dyn FnMut() -> u32) -> usize {
        if self.recent.is_empty() || now_ms >= self.turn_end_ms {
            self.turn = self.pick(pack.gifs.len(), random());
            self.turn_end_ms = now_ms + settings::GIF_SWITCH_S as u64 * 1000;
        }
        self.turn
    }

    pub fn next(&mut self, pack: &Pack, frame: usize, now_ms: u64, random: &mut dyn FnMut() -> u32) -> usize {
        if frame >= pack.frames.len() {
            return 0;
        }
        let gif = &pack.gifs[pack.gif_of(frame)];
        if frame + 1 < gif.first + gif.frames { frame + 1 } else { pack.gifs[self.due(pack, now_ms, random)].first }
    }

    pub fn start(&mut self, pack: &Pack, panel: usize, panels: usize, now_ms: u64, random: &mut dyn FnMut() -> u32) -> usize {
        let gif = &pack.gifs[self.due(pack, now_ms, random)];
        gif.first + panel * gif.frames / panels
    }
}

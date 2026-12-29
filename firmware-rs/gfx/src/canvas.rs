//! A panel image as byte-swapped RGB565, with the drawing calls the faces use.

use crate::{Font, font::printable};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Datum {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    MiddleCenter,
    MiddleRight,
    BaselineLeft,
    BaselineRight,
}

impl Datum {
    pub fn left(self, x: i32, width: i32) -> i32 {
        match self {
            Datum::TopLeft | Datum::MiddleLeft | Datum::BaselineLeft => x,
            Datum::TopCenter | Datum::MiddleCenter => x - (width >> 1),
            Datum::TopRight | Datum::MiddleRight | Datum::BaselineRight => x - width,
        }
    }

    pub fn top(self, y: i32, font: &Font) -> i32 {
        match self {
            Datum::TopLeft | Datum::TopCenter | Datum::TopRight => y,
            Datum::MiddleLeft | Datum::MiddleCenter | Datum::MiddleRight => y - (font.height() >> 1),
            Datum::BaselineLeft | Datum::BaselineRight => y - font.baseline(),
        }
    }
}

pub struct Canvas<'a> {
    buf: &'a mut [u16],
    w: i32,
    h: i32,
    l: i32,
    t: i32,
    r: i32,
    b: i32,
}

#[inline(always)]
fn rgb888(c: u16) -> (u32, u32, u32) {
    let (r, g, b) = ((c >> 11) as u32, (c >> 5 & 63) as u32, (c & 31) as u32);
    (r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2)
}

impl<'a> Canvas<'a> {
    pub fn new(buf: &'a mut [u16], w: usize, h: usize) -> Self {
        assert_eq!(buf.len(), w * h);
        let (w, h) = (w as i32, h as i32);
        Canvas { buf, w, h, l: 0, t: 0, r: w, b: h }
    }

    pub fn pixels(&self) -> &[u16] {
        self.buf
    }

    pub fn width(&self) -> i32 {
        self.w
    }

    pub fn height(&self) -> i32 {
        self.h
    }

    pub fn clipped(&mut self, rect: Rect, draw: impl FnOnce(&mut Self)) {
        let old = (self.l, self.t, self.r, self.b);
        self.l = self.l.max(rect.x);
        self.t = self.t.max(rect.y);
        self.r = self.r.min(rect.x + rect.w).max(self.l);
        self.b = self.b.min(rect.y + rect.h).max(self.t);
        draw(self);
        (self.l, self.t, self.r, self.b) = old;
    }

    pub fn clear(&mut self, color: u16) {
        self.fill_rect(0, 0, self.w, self.h, color);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u16) {
        let (x0, x1) = (x.max(self.l), x.saturating_add(w).min(self.r));
        let (y0, y1) = (y.max(self.t), y.saturating_add(h).min(self.b));
        if x0 >= x1 {
            return;
        }
        for row in y0..y1 {
            let at = (row * self.w) as usize;
            self.buf[at + x0 as usize..at + x1 as usize].fill(color.swap_bytes());
        }
    }

    pub fn hline(&mut self, x: i32, y: i32, w: i32, color: u16) {
        self.fill_rect(x, y, w, 1, color);
    }

    pub fn pixel(&mut self, x: i32, y: i32, color: u16) {
        self.fill_rect(x, y, 1, 1, color);
    }

    pub fn read(&self, x: i32, y: i32) -> u16 {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return 0;
        }
        self.buf[(y * self.w + x) as usize].swap_bytes()
    }

    pub fn fill_round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, color: u16) {
        if w <= 0 || h <= 0 {
            return;
        }
        let mut r = radius;
        let (y2, y1, x0) = (y + r, y + h - r - 1, x + r);
        let mut ddy = -(r << 1);
        let delta = w + ddy;
        self.fill_rect(x, y2, w, h + ddy, color);
        let (mut f, mut ddx, mut len) = (1 - r, 1, 0);
        let mut i = 0;
        while i <= r {
            len += 1;
            if f >= 0 {
                self.fill_rect(x0 - r, y2 - i, (r << 1) + delta, len, color);
                self.fill_rect(x0 - r, y1 + i - len + 1, (r << 1) + delta, len, color);
                if i == r {
                    break;
                }
                len = 0;
                self.hline(x0 - i, y1 + r, (i << 1) + delta, color);
                ddy += 2;
                f += ddy;
                self.hline(x0 - i, y2 - r, (i << 1) + delta, color);
                r -= 1;
            }
            ddx += 2;
            f += ddx;
            i += 1;
        }
    }

    pub fn fill_circle(&mut self, x: i32, y: i32, radius: i32, color: u16) {
        self.hline(x - radius, y, (radius << 1) + 1, color);
        let mut r = radius;
        let (mut f, mut ddy, mut ddx, mut i) = (1 - r, -(r << 1), 1, 0);
        while r > 0 {
            let mut len = 0;
            while f < 0 {
                ddx += 2;
                f += ddx;
                len += 1;
            }
            i += len;
            ddy += 2;
            f += ddy;
            self.fill_rect(x - r, y + i - len + 1, (r << 1) + 1, len, color);
            self.hline(x - i, y + r, (i << 1) + 1, color);
            self.hline(x - i, y - r, (i << 1) + 1, color);
            self.fill_rect(x - r, y - i, (r << 1) + 1, len, color);
            r -= 1;
            if i >= r {
                break;
            }
        }
    }

    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: u16) {
        let steep = (y1 - y0).abs() > (x1 - x0).abs();
        let (mut a0, mut b0, mut a1, mut b1) = if steep { (y0, x0, y1, x1) } else { (x0, y0, x1, y1) };
        if a0 > a1 {
            (a0, a1) = (a1, a0);
            (b0, b1) = (b1, b0);
        }
        let (dx, dy) = (a1 - a0, (b1 - b0).abs());
        let step = if b1 > b0 { 1 } else { -1 };
        let mut err = dx >> 1;
        let mut start = a0;
        for a in a0..=a1 {
            err -= dy;
            if err < 0 || a == a1 {
                let n = a + 1 - start;
                if steep {
                    self.fill_rect(b0, start, 1, n, color);
                } else {
                    self.fill_rect(start, b0, n, 1, color);
                }
                err += dx;
                start = a + 1;
                b0 += step;
            }
        }
    }

    pub fn fill_triangle(&mut self, p0: (i32, i32), p1: (i32, i32), p2: (i32, i32), color: u16) {
        let mut p = [p0, p1, p2];
        for (i, j) in [(0, 1), (1, 2), (0, 1)] {
            if p[i].1 > p[j].1 {
                p.swap(i, j);
            }
        }
        let [(x0, y0), (x1, y1), (x2, y2)] = p;
        if y0 == y2 {
            let (a, b) = (x0.min(x1).min(x2), x0.max(x1).max(x2));
            self.hline(a, y0, b - a + 1, color);
            return;
        }
        if (x1 - x0) * (y2 - y0) == (x2 - x0) * (y1 - y0) {
            self.line(x0, y0, x2, y2, color);
            return;
        }

        struct Edge {
            x: i32,
            dx: i32,
            dy: i32,
            step: i32,
            err: i32,
        }
        impl Edge {
            fn new(from: (i32, i32), to: (i32, i32), outward: i32) -> Self {
                let (dx, dy) = ((to.0 - from.0).abs(), to.1 - from.1);
                let step = if to.0 < from.0 { -1 } else { 1 };
                let err = (dx.max(dy) >> 1) + if step == outward { dx.min(dy) } else { dx };
                Edge { x: from.0, dx, dy, step, err }
            }
            fn next(&mut self, stop: Option<i32>) -> i32 {
                self.err -= self.dx;
                while self.err < 0 {
                    self.err += self.dy;
                    self.x += self.step;
                    if stop == Some(self.x) {
                        break;
                    }
                }
                self.x
            }
        }

        let bend_right = (x1 - x0) * (y2 - y0) > (x2 - x0) * (y1 - y0);
        let (left_to, right_to) = if bend_right { ((x2, y2), (x1, y1)) } else { ((x1, y1), (x2, y2)) };
        let mut left = Edge::new((x0, y0), left_to, -1);
        let mut right = Edge::new((x0, y0), right_to, 1);
        for y in y0..y1 {
            let (a, b) = (left.next(None), right.next(None));
            self.hline(a, y, b - a + 1, color);
        }
        if bend_right {
            right = Edge::new((x1, y1), (x2, y2), 1);
        } else {
            left = Edge::new((x1, y1), (x2, y2), -1);
        }
        for y in y1..=y2 {
            let (a, b) = (left.next(Some(x2)), right.next(Some(x2)));
            self.hline(a, y, b - a + 1, color);
        }
    }

    pub fn text(&mut self, font: &Font, s: &str, x: i32, y: i32, datum: Datum, color: u16) -> i32 {
        self.draw_text(font, s, (x, y), datum, (color, color))
    }

    pub fn text_on(&mut self, font: &Font, s: &str, x: i32, y: i32, datum: Datum, (color, back): (u16, u16)) -> i32 {
        self.draw_text(font, s, (x, y), datum, (color, back))
    }

    fn draw_text(&mut self, font: &Font, s: &str, (x, y): (i32, i32), datum: Datum, (color, back): (u16, u16)) -> i32 {
        let width = font.width(s);
        let x = datum.left(x, width);
        let y = datum.top(y, font);
        let mut pen = x + font.lead(s);
        let mut filled = 0;
        for c in printable(s) {
            if back != color {
                let missing = c != ' ' && font.glyph(c).is_none();
                let (w, advance, dx) = font.metrics(c);
                let (w, dx) = if c == ' ' { (0, 0) } else { (w, dx) };
                let left = if missing { pen } else { filled.max(pen + dx.min(0)) };
                filled = pen + advance.max(w + dx);
                if missing || (pen + dx + w >= self.l && pen + dx <= self.r) {
                    self.fill_rect(left, y, filled - left, font.height(), back);
                }
            }
            pen += self.glyph(font, c, pen, y, color);
        }
        width
    }

    fn outline(&mut self, x: i32, y: i32, w: i32, h: i32, color: u16) {
        self.hline(x, y, w, color);
        self.hline(x, y + h - 1, w, color);
        self.fill_rect(x, y + 1, 1, h - 2, color);
        self.fill_rect(x + w - 1, y + 1, 1, h - 2, color);
    }

    fn glyph(&mut self, font: &Font, c: char, x: i32, y: i32, color: u16) -> i32 {
        if c == ' ' {
            return font.metrics(c).1;
        }
        let Some(g) = font.glyph(c) else {
            self.outline(x + 1, y + 1, font.space() - 2, font.height() - 2, color);
            return font.space();
        };
        let (gx, gy) = (x + g.dx, y + font.max_ascent - g.dy);
        let (c0, c1) = ((self.l - gx).max(0), (self.r - gx).min(g.w));
        let (r0, r1) = ((self.t - gy).max(0), (self.b - gy).min(g.h));
        if c0 >= c1 {
            return g.advance;
        }
        let solid = color.swap_bytes();
        let (fr, fg, fb) = rgb888(color);
        for r in r0..r1 {
            let cover = &g.bitmap[(r * g.w + c0) as usize..(r * g.w + c1) as usize];
            let at = ((gy + r) * self.w + gx + c0) as usize;
            for (px, &a) in self.buf[at..at + cover.len()].iter_mut().zip(cover) {
                match a {
                    0 => {}
                    255 => *px = solid,
                    a => {
                        let p = a as u32 + 1;
                        let (br, bg, bb) = rgb888(px.swap_bytes());
                        let mix = |f: u32, b: u32| (f * p + b * (257 - p)) >> 8;
                        let v = (mix(fr, br) >> 3) << 11 | (mix(fg, bg) >> 2) << 5 | mix(fb, bb) >> 3;
                        *px = (v as u16).swap_bytes();
                    }
                }
            }
        }
        g.advance
    }

    pub fn image(&mut self, x: i32, y: i32, w: i32, src: &[u16]) {
        if w <= 0 {
            return;
        }
        let (c0, c1) = ((self.l - x).max(0), (self.r - x).min(w));
        if c0 >= c1 {
            return;
        }
        for (r, row) in src.chunks_exact(w as usize).enumerate() {
            let dy = y + r as i32;
            if dy < self.t || dy >= self.b {
                continue;
            }
            let at = (dy * self.w + x + c0) as usize;
            self.buf[at..at + (c1 - c0) as usize].copy_from_slice(&row[c0 as usize..c1 as usize]);
        }
    }

    pub fn image_zoomed(&mut self, x: i32, y: i32, zoom: f32, w: i32, src: &[u16]) {
        const ONE: i32 = 1 << 16;
        let h = src.len() as i32 / w;
        let (left, top) = (x as f32 + 0.5 - 0.5 * zoom, y as f32 + 0.5 - 0.5 * zoom);
        let from = (top * ONE as f32) as i32 + ONE / 2;
        let tall = (zoom * (h << 16) as f32) as i32;
        let (y0, y1) = (self.t.max((from - 1) >> 16), self.b.min((from + tall + 1) >> 16));
        let scale = ONE as f32 / (zoom * zoom);
        let step = libm::roundf(scale * zoom) as i32;
        let u = libm::roundf(scale * -(left * zoom)) as i32 + (step >> 1);
        let v = libm::roundf(scale * -(zoom * top)) as i32;
        let x0 = self.l.max((u + 1 - step) / -step);
        let x1 = self.r.min((u + 1 - (w << 16) - step) / -step);
        if x0 >= x1 || !(0..w).contains(&((u + x0 * step) >> 16)) {
            return;
        }
        for row in y0..y1 {
            let sy = (v + ((step * (2 * row - 1)) >> 1) + step) >> 16;
            if !(0..h).contains(&sy) {
                continue;
            }
            let line = &src[(sy * w) as usize..][..w as usize];
            let at = (row * self.w) as usize;
            for (i, px) in self.buf[at + x0 as usize..at + x1 as usize].iter_mut().enumerate() {
                *px = line[((u + (x0 + i as i32) * step) >> 16) as usize];
            }
        }
    }

    pub fn stencil(&mut self, x: i32, y: i32, w: i32, alpha4: &[u8], color: u16) {
        let (cr, cg, cb) = rgb888(color);
        for (j, row) in alpha4.chunks_exact((w as usize).div_ceil(2)).enumerate() {
            let py = y + j as i32;
            if py < self.t || py >= self.b {
                continue;
            }
            for i in (self.l - x).max(0)..(self.r - x).min(w) {
                let pair = row[i as usize / 2];
                let a = if i & 1 == 1 { pair & 15 } else { pair >> 4 } as i32;
                if a == 0 {
                    continue;
                }
                let px = &mut self.buf[(py * self.w + x + i) as usize];
                let back = px.swap_bytes();
                let mix = |fore: u32, back: u16| back as i32 + (fore as i32 - back as i32) * a / 15;
                let (r, g, b) = (mix(cr, back >> 11 << 3), mix(cg, (back >> 5 & 63) << 2), mix(cb, (back & 31) << 3));
                *px = (((r & 0xF8) << 8 | (g & 0xFC) << 3 | b >> 3) as u16).swap_bytes();
            }
        }
    }
}

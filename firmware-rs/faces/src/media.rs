//! Screen 2 while the PC is on: what plays, the VPN and the network.

use alloc::{format, string::String};

use gfx::{Canvas, Datum::*, Rect, fonts::*};

use crate::{
    Scene, Stats, Warn,
    cover::{BOX_H, Cover, round_corners},
    palette as c,
    parts::{bar, card},
    textimg::TextImages,
    warnings,
    weather,
};

const HISTORY: usize = 56;
const ROOM: i32 = 224;
const SAVE_GAP_MS: u64 = 60_000;

#[derive(Default)]
struct Marquee {
    title: String,
    start_ms: u64,
    moving: bool,
}

impl Marquee {
    fn draw(&mut self, cv: &mut Canvas, images: &mut TextImages, title: &str, y: i32, now_ms: u64) {
        let key = "media.title";
        let width = images.width(&HEAD, key, title, now_ms);
        self.moving = width > ROOM;
        if !self.moving {
            images.draw(cv, &HEAD, key, title, (120, y), TopCenter, c::TEXT, now_ms);
            return;
        }
        if self.title != title {
            self.title = title.into();
            self.start_ms = now_ms;
        }
        let travel = (width - ROOM) as f32;
        let (speed, pause) = (settings::SCREEN_MARQUEE_PX_S, settings::SCREEN_MARQUEE_PAUSE_S);
        let leg = travel / speed;
        let t = libm::fmodf(now_ms.saturating_sub(self.start_ms) as f32 / 1000.0, 2.0 * (leg + pause));
        let offset = match t {
            _ if t < pause => 0.0,
            _ if t < pause + leg => (t - pause) * speed,
            _ if t < 2.0 * pause + leg => travel,
            _ => travel - (t - 2.0 * pause - leg) * speed,
        };
        cv.clipped(Rect { x: 8, y, w: ROOM, h: HEAD.height() }, |cv| {
            images.draw(cv, &HEAD, key, title, (8 - libm::roundf(offset) as i32, y), TopLeft, c::TEXT, now_ms);
        });
    }
}

#[derive(Default)]
struct Position {
    seq: u32,
    seconds: i32,
    at_ms: u64,
}

impl Position {
    fn seconds(&mut self, st: &impl Stats, seq: u32, length: i32, now_ms: u64) -> i32 {
        let mut now = st.num("media.pos_s") as i32;
        if seq != self.seq {
            *self = Position { seq, seconds: now, at_ms: now_ms };
        } else if st.num("media.playing") == 1.0 && length > 0 {
            now = (self.seconds + (now_ms.saturating_sub(self.at_ms) / 1000) as i32).min(length);
        }
        now.max(0)
    }
}

struct Network {
    down: [f32; HISTORY],
    seq: u32,
}

impl Default for Network {
    fn default() -> Self {
        Network { down: [0.0; HISTORY], seq: 0 }
    }
}

impl Network {
    fn draw(&mut self, cv: &mut Canvas, st: &impl Stats, seq: u32) {
        if seq != self.seq {
            self.seq = seq;
            self.down.rotate_left(1);
            self.down[HISTORY - 1] = st.num("net_down").max(0.0) as f32;
        }
        let most = self.down.iter().copied().fold(0.0, f32::max);
        if most < 1.0 {
            cv.line(12, 308, 232, 308, c::CPU);
            return;
        }
        let y = |v: f32| 308 - libm::roundf(v / most * 18.0) as i32;
        for (i, pair) in self.down.windows(2).enumerate() {
            let x = 12 + 4 * i as i32;
            cv.line(x, y(pair[0]), x + 4, y(pair[1]), c::CPU);
        }
    }
}

#[derive(Default)]
struct Vpn {
    home: String,
    unsaved: bool,
    saved_ms: Option<u64>,
}

impl Vpn {
    fn draw(&mut self, cv: &mut Canvas, st: &impl Stats, x: i32, y: i32) {
        let (kind, stack, place) = (st.text("pc.vpn"), st.text("pc.vpn_stack"), st.text("pc.exit_loc"));
        let place = if place.len() == 2 { place } else { "" };
        if kind == "none" && !place.is_empty() && place != self.home {
            self.home = place.into();
            self.unsaved = true;
        }
        let (value, color) = match kind {
            "" => ("--".into(), c::DIM),
            "none" => ("Off".into(), c::DIM),
            _ => {
                let name = if matches!(stack, "" | "none") { kind } else { stack };
                let at_home = !place.is_empty() && place == self.home;
                (crate::parts::clip(name, 23).to_ascii_uppercase(), if at_home { c::WARN } else { c::GOOD })
            }
        };
        let label = cv.text(&SMALL, "VPN", x, y, TopLeft, c::DIM);
        cv.text(&SMALL, place, x + label + 8, y, TopLeft, c::TEXT);
        cv.text(&HEAD, &value, x, y + 16, TopLeft, color);
    }
}

#[derive(Default)]
pub struct Media {
    marquee: Marquee,
    position: Position,
    network: Network,
    vpn: Vpn,
}

fn rate(bytes: f64) -> String {
    if bytes.is_nan() {
        return "--".into();
    }
    let (value, unit) = if bytes >= 1048576.0 { (bytes / 1048576.0, "MB/s") } else { (bytes / 1024.0, "KB/s") };
    if value >= 100.0 { format!("{value:.0} {unit}") } else { format!("{value:.1} {unit}") }
}

fn source_icon(source: &str) -> (&'static str, u16) {
    let is = |a: &str, b: &str| source.contains(a) || source.contains(b);
    match () {
        _ if is("Spotify", "spotify") => ("\u{F1BC}", c::GOOD),
        _ if is("Chrome", "chrome") => ("\u{E743}", c::WARN),
        _ if is("Firefox", "firefox") => ("\u{E745}", c::CLAUDE),
        _ if is("Edge", "edge") => ("\u{F282}", c::CPU),
        _ => ("\u{F001}", c::DIM),
    }
}

fn or_dashes(text: &str) -> &str {
    if text.is_empty() { "--" } else { text }
}

fn draw_cover(cv: &mut Canvas, cover: &mut Cover, id: u32, top: i32, size: i32, now_ms: u64) -> Option<Rect> {
    let Some((pixels, w)) = cover.get(id, now_ms) else {
        cv.fill_round_rect(120 - size / 2, top, size, size, 6, c::CARD);
        cv.text(&ICONS_SMALL, "\u{F001}", 120, top + size / 2, MiddleCenter, c::DIM);
        return None;
    };
    let h = pixels.len() as i32 / w;
    let (dw, dh) = ((w * size / BOX_H) & !1, h * size / BOX_H);
    let (x, y) = ((120 - dw / 2) & !1, top + (size - dh) / 2);
    if size == BOX_H {
        cv.image(x, y, w, pixels);
    } else {
        cv.clipped(Rect { x, y, w: dw, h: dh }, |cv| cv.image_zoomed(x, y, size as f32 / BOX_H as f32, w, pixels));
    }
    round_corners(cv, x, y, dw, dh, 8);
    Some(Rect { x: x - 8, y: y - 8, w: dw + 16, h: dh + 16 })
}

impl Media {
    pub fn moving(&self) -> bool {
        self.marquee.moving
    }

    pub fn set_vpn_home(&mut self, home: &str) {
        self.vpn.home = home.into();
    }

    pub fn vpn_home_to_save(&mut self, now_ms: u64) -> Option<&str> {
        if !self.vpn.unsaved || self.vpn.saved_ms.is_some_and(|at| now_ms.saturating_sub(at) < SAVE_GAP_MS) {
            return None;
        }
        self.vpn.unsaved = false;
        self.vpn.saved_ms = Some(now_ms);
        Some(&self.vpn.home)
    }

    pub fn draw<S: Stats>(&mut self, cv: &mut Canvas, images: &mut TextImages, cover: &mut Cover, s: &Scene<S>) -> Option<Rect> {
        cv.clear(c::BG);
        let st = s.stats;
        let warning = if !s.warnings.is_empty() {
            warnings::draw(cv, 4, s.warnings, s.warn_average_ms)
        } else if weather::warned(s.rain, s.cyclone, s.clock) {
            weather::draw_warning(cv, 4, s.rain, s.cyclone, s.clock);
            44
        } else {
            0
        };
        let top = if warning > 0 { warning + 10 } else { 0 };

        self.marquee.moving = false;
        let mut ring = None;
        if st.num("media.ok") == 1.0 && !st.text("media.title").is_empty() {
            let size = if warning > 0 { 148 - warning } else { BOX_H };
            ring = draw_cover(cv, cover, st.num("media.art_id") as u32, 8 + top, size, s.now_ms);
            self.draw_track(cv, images, s, 16 + top + size);
        } else {
            let y = if top > 0 { top + 10 } else { 32 };
            cv.fill_circle(108, y + 64, 14, c::FAINT);
            cv.fill_circle(140, y + 56, 14, c::FAINT);
            cv.fill_rect(118, y + 8, 4, 58, c::FAINT);
            cv.fill_rect(150, y, 4, 58, c::FAINT);
            cv.fill_rect(118, y, 36, 8, c::FAINT);
            cv.text(&BODY, "Nothing playing", 120, y + 100, TopCenter, c::DIM);
        }

        card(cv, 4, 240, 232, 76, Warn::None);
        self.vpn.draw(cv, st, 12, 246);
        cv.fill_triangle((220, 251), (228, 251), (224, 257), c::CPU);
        cv.text(&SMALL, &rate(st.num("net_down")), 214, 246, TopRight, c::TEXT);
        cv.fill_triangle((220, 277), (228, 277), (224, 271), c::RAM);
        cv.text(&SMALL, &rate(st.num("net_up")), 214, 266, TopRight, c::TEXT);
        self.network.draw(cv, st, s.seq);
        ring
    }

    fn draw_track<S: Stats>(&mut self, cv: &mut Canvas, images: &mut TextImages, s: &Scene<S>, y: i32) {
        let (st, now) = (s.stats, s.now_ms);
        self.marquee.draw(cv, images, st.text("media.title"), y, now);
        images.draw(cv, &BODY, "media.artist", or_dashes(st.text("media.artist")), (120, y + 26), TopCenter, c::DIM, now);

        let source = st.text("media.source");
        let (icon, color) = source_icon(source);
        let line = y + 59;
        cv.text(&ICONS_SMALL, icon, 8, line, BaselineLeft, color);
        images.draw(cv, &SMALL, "media.source", or_dashes(source), (28, line), BaselineLeft, color, now);

        let length = st.num("media.len_s") as i32;
        let at = self.position.seconds(st, s.seq, length, now);
        let time = format!("{}:{:02} / {}:{:02}", at / 60, at % 60, length / 60, length % 60);
        let width = cv.text(&SMALL, &time, 232, line, BaselineRight, c::DIM);
        let state = if st.num("media.playing") == 1.0 { "\u{F04B}" } else { "\u{F04C}" };
        cv.text(&ICONS_SMALL, state, 228 - width, line, BaselineRight, c::DIM);
        let done = if length > 0 { at as f64 / length as f64 } else { 0.0 };
        bar(cv, 8, y + 66, 224, 4, done, c::TEXT);
    }
}

//! Pieces the faces share.

use core::fmt::Write;

use gfx::{Canvas, Datum::*, Font, fonts::*};
use heapless::String;

use crate::{Warn, palette as c};

pub type Text = String<48>;

pub fn or_dashes(value: f64, write: impl FnOnce(&mut Text, f64) -> core::fmt::Result) -> Text {
    let mut s = Text::new();
    if value.is_nan() {
        let _ = s.push_str("--");
    } else {
        let _ = write(&mut s, value);
    }
    s
}

pub fn card(cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, warn: Warn) {
    let color = match warn {
        Warn::None => c::CARD,
        Warn::High => c::CARD_WARN,
        Warn::Critical => c::CARD_BAD,
    };
    cv.fill_round_rect(x, y, w, h, 6, color);
}

pub fn temp_color(temp: f64, warn: Warn) -> u16 {
    match warn {
        _ if temp.is_nan() => c::DIM,
        Warn::None => c::GOOD,
        Warn::High => c::WARN,
        Warn::Critical => c::BAD,
    }
}

pub fn severity(v: f64, warn: f64, bad: f64) -> u16 {
    match v {
        v if v.is_nan() => c::DIM,
        v if v >= bad => c::BAD,
        v if v >= warn => c::WARN,
        _ => c::GOOD,
    }
}

pub fn bar(cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, frac: f64, color: u16) {
    cv.fill_round_rect(x, y, w, h, h >> 1, c::TRACK);
    let fill = libm::roundf(w as f32 * (frac as f32).clamp(0.0, 1.0)) as i32;
    if fill > 1 {
        cv.fill_round_rect(x, y, fill.clamp(h.min(w), w), h, h >> 1, color);
    }
}

pub fn uptime(seconds: f64) -> Text {
    or_dashes(if seconds < 0.0 { f64::NAN } else { seconds }, |s, v| {
        let v = v as u32;
        let (d, h, m, sec) = (v / 86400, v / 3600 % 24, v / 60 % 60, v % 60);
        match d {
            100.. => write!(s, "{d}d {h:02}:{m:02}"),
            1.. => write!(s, "{d}d {h:02}:{m:02}:{sec:02}"),
            0 => write!(s, "{h:02}:{m:02}:{sec:02}"),
        }
    })
}

pub fn chip(cv: &mut Canvas, x: i32, y: i32, label: &str, back: u16, fore: u16, right: bool) {
    let w = SMALL.width(label) + 12;
    let x = if right { x - w } else { x };
    cv.fill_round_rect(x, y, w, 18, 9, back);
    cv.text(&SMALL, label, x + 6, y + 1, TopLeft, fore);
}

pub fn clip(s: &str, bytes: usize) -> &str {
    &s[..s.floor_char_boundary(bytes)]
}

pub fn fit<'a>(font: &Font, width: i32, options: &[&'a str]) -> &'a str {
    let last = options[options.len() - 1];
    options.iter().find(|s| font.width(s) <= width).unwrap_or(&last)
}

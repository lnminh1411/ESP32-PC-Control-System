//! The plain text views: PC status, board system figures and the list of PC metrics.

use alloc::{format, string::String};

use gfx::{Canvas, Datum::*, Font, fonts::*};

use crate::{Going, H, PANELS, Stats, View, W, parts::clip, printf};

const BG: u16 = 0x0000;
const TEXT: u16 = 0xFFFF;
const DIM: u16 = 0x8410;
const GOOD: u16 = 0x07E0;
const WARN: u16 = 0xFD20;
const BAD: u16 = 0xF800;
const ACCENT: u16 = 0x5D1F;
const EMPTY: u16 = 0x2104;

fn field(cv: &mut Canvas, y: i32, font: &Font, color: u16, text: &str) {
    cv.fill_rect(0, y, W, font.height(), BG);
    cv.text(font, clip(text, 63), 8, y, TopLeft, color);
}

fn title(cv: &mut Canvas, text: &str) {
    field(cv, 6, &HEAD, ACCENT, text);
    cv.hline(8, 32, W - 16, DIM);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Power {
    #[default]
    Unknown,
    On,
    Off,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Status<'a> {
    pub uptime_s: u64,
    pub power: Power,
    pub going: Going,
    pub going_label: &'a str,
    pub going_by: &'a str,
    pub going_left_ms: u32,
    pub going_age_ms: u32,
    pub guard_ms: u32,
    pub last_down: &'a str,
    pub last_down_at: &'a str,
    pub door: u8,
    pub resetting: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StatusKey(Power, Going, u32, u32, u8, bool);

impl Status<'_> {
    pub(crate) fn key(&self) -> StatusKey {
        let going_s = match self.going {
            _ if self.going_left_ms > 0 => self.going_left_ms.div_ceil(1000),
            Going::None => 0,
            _ => self.going_age_ms / 1000,
        };
        StatusKey(self.power, self.going, self.guard_ms.div_ceil(1000), going_s, self.door, self.resetting)
    }

    fn detail(&self) -> String {
        if self.going != Going::None {
            let left = self.going.comes_back();
            let s = if left { self.going_left_ms.div_ceil(1000) } else { self.going_age_ms / 1000 };
            let by = if self.going_by.is_empty() { String::new() } else { format!("by {}  ", self.going_by) };
            return format!("{by}{:02}:{:02}{}", s / 60, s % 60, if left { " left" } else { "" });
        }
        if self.guard_ms > 0 {
            return format!("boot guard: {}s left", self.guard_ms / 1000);
        }
        match (self.last_down, self.last_down_at) {
            ("" | "-" | "unknown", _) => String::new(),
            (down, "" | "-") => format!("last down: {down}"),
            (down, at) => format!("last down: {down} {at}"),
        }
    }
}

pub fn draw_status(cv: &mut Canvas, s: &Status, last_action: &str, action_age_s: Option<u64>) {
    title(cv, "PC STATUS");
    let (state, color) = match s.power {
        _ if s.going != Going::None => (s.going_label, WARN),
        Power::On => ("ON", GOOD),
        Power::Off => ("ASLEEP", WARN),
        Power::Unknown => ("NO HOST", DIM),
    };
    field(cv, 38, &BIG, color, state);
    field(cv, 74, &SMALL, DIM, &s.detail());
    let up = s.uptime_s;
    field(cv, 96, &SMALL, DIM, "UPTIME");
    field(cv, 112, &BIG, TEXT, &format!("{:02}:{:02}:{:02}", up / 3600, up / 60 % 60, up % 60));
    field(cv, 152, &SMALL, DIM, "LAST ACTION");
    field(cv, 168, &BODY, TEXT, last_action);
    field(cv, 190, &SMALL, DIM, &action_age_s.map_or(String::new(), |age| format!("{age}s ago")));
    field(cv, 212, &SMALL, DIM, "DOOR REMOTE");
    let door = if s.door > 0 { format!("B{} PRESSED", s.door) } else { "idle".into() };
    field(cv, 228, &BODY, if s.door > 0 { WARN } else { GOOD }, &door);
    field(cv, 256, &SMALL, DIM, "MOTHERBOARD RST");
    let (reset, color) = if s.resetting { ("PULSING", BAD) } else { ("idle", GOOD) };
    field(cv, 272, &BODY, color, reset);
}

#[derive(Clone, Copy, Debug)]
pub struct System {
    pub bus_percent: f32,
    pub views: [View; PANELS],
    pub fps: [f32; PANELS],
    pub kbps: [f32; PANELS],
    pub free_psram: usize,
    pub free_heap: usize,
    pub chip_temp: f32,
}

pub fn draw_system(cv: &mut Canvas, s: &System) {
    title(cv, "SYSTEM");
    let high = s.bus_percent > 85.0;
    field(cv, 38, &SMALL, DIM, &format!("SPI BUS ({} MHz, RGB444)", settings::SPI_HZ / 1_000_000));
    field(cv, 54, &BODY, if high { WARN } else { TEXT }, &format!("{:.0}% busy", s.bus_percent));
    let width = W - 16;
    let fill = ((s.bus_percent / 100.0).clamp(0.0, 1.0) * width as f32) as i32;
    cv.fill_rect(8, 78, fill, 8, if high { WARN } else { GOOD });
    cv.fill_rect(8 + fill, 78, width - fill, 8, EMPTY);
    for i in 0..PANELS {
        let y = 92 + 36 * i as i32;
        field(cv, y, &SMALL, DIM, &format!("PANEL {}  {}", i + 1, s.views[i].name()));
        field(cv, y + 16, &BODY, TEXT, &format!("{:4.1} fps {:4.0} KB/s", s.fps[i], s.kbps[i]));
    }
    field(cv, 204, &SMALL, DIM, "MEMORY");
    field(cv, 220, &BODY, TEXT, &format!("PSRAM {:4} K", s.free_psram / 1024));
    field(cv, 240, &BODY, TEXT, &format!("heap  {:4} K", s.free_heap / 1024));
    field(cv, 264, &SMALL, DIM, "CHIP");
    field(cv, 280, &BODY, TEXT, &format!("{:.1}\u{b0}C", s.chip_temp));
}

pub trait Listing: Stats {
    fn numbers(&self) -> usize;
    fn number_at(&self, i: usize) -> (&str, f64);
    fn texts(&self) -> usize;
    fn text_at(&self, i: usize) -> (&str, &str);
    fn fresh(&self) -> bool;
}

fn number(v: f64) -> String {
    match v {
        _ if v.is_nan() => "--".into(),
        _ if v == libm::floor(v) && v.abs() <= 9007199254740992.0 => format!("{v:.0}"),
        _ => printf::float("%.6g", v),
    }
}

pub fn draw_metrics(cv: &mut Canvas, st: &impl Listing, part: usize, parts: usize, now_ms: u64) {
    cv.clear(BG);
    cv.text(&BODY, &format!("PC METRICS {}/{parts}", part + 1), 8, 4, TopLeft, ACCENT);
    let (state, color) = if st.fresh() { ("live", GOOD) } else { ("no data", WARN) };
    cv.text(&BODY, state, W - 8, 4, TopRight, color);
    cv.hline(8, 26, W - 16, DIM);

    let total = st.numbers() + st.texts();
    if total == 0 {
        cv.text(&SMALL, "no metrics", 8, 30, TopLeft, DIM);
        return;
    }
    let first = part * (total / parts) + part.min(total % parts);
    let count = total / parts + (part < total % parts) as usize;
    let height = SMALL.height();
    let rows = ((H - 30) / height) as usize;
    let page = (now_ms / settings::VIEW_METRICS_PAGE_MS as u64) as usize % count.div_ceil(rows).max(1);
    for (row, i) in (first..first + count).skip(page * rows).take(rows).enumerate() {
        let y = 30 + height * row as i32;
        let (key, value) = match i.checked_sub(st.numbers()) {
            None => {
                let (key, v) = st.number_at(i);
                (key, number(v))
            }
            Some(i) => {
                let (key, text) = st.text_at(i);
                let letter = SMALL.width("M");
                let room = (W - 16) / letter - key.len().min(20) as i32 - 1;
                (key, clip(text, room.max(0) as usize).into())
            }
        };
        cv.text(&SMALL, clip(key, 20), 8, y, TopLeft, DIM);
        cv.text_on(&SMALL, &value, W - 8, y, TopRight, (TEXT, BG));
    }
}

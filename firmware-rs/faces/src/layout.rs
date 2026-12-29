//! The dash view: pages of widgets from a JSON file, redrawn where a value changed.

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

use gfx::{Canvas, Datum::*, Font, Rect, fonts::*};
use serde_json::{Map, Value};

use crate::{H, Stats, W, parts::clip, printf};

pub const DEFAULT: &str = include_str!("layout.json");
pub const MAX_BYTES: usize = 16384;
const MAX_PAGES: usize = 6;
const MAX_WIDGETS: usize = 32;
const MAX_DEPTH: i32 = 8;
const EMPTY_BAR: u16 = 0x2104;
const FULL_BAR: u16 = 0x3DC6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy)]
struct Limits {
    warn: Option<f64>,
    bad: Option<f64>,
    warn_color: u16,
    bad_color: u16,
}

impl Limits {
    fn color(&self, v: f64, normal: u16) -> u16 {
        let falling = matches!((self.warn, self.bad), (Some(warn), Some(bad)) if bad < warn);
        let over = |limit: Option<f64>| limit.is_some_and(|l| if falling { v <= l } else { v >= l });
        match () {
            _ if over(self.bad) => self.bad_color,
            _ if over(self.warn) => self.warn_color,
            _ => normal,
        }
    }
}

struct Spark {
    samples: Vec<f32>,
    most: usize,
    seq: Option<u32>,
}

enum Kind {
    Label { text: String },
    Value { format: Option<String>, unit: String },
    Text,
    Bar { min: f64, max: f64 },
    Spark { min: f32, max: f32, history: Spark },
    Line,
}

struct Widget {
    kind: Kind,
    font: &'static Font,
    align: Align,
    area: Rect,
    color: u16,
    back: Option<u16>,
    limits: Limits,
    scale: f64,
    key: String,
    drawn: Option<(String, u16)>,
}

struct Page {
    back: u16,
    widgets: Vec<Widget>,
    drawn: bool,
}

pub struct Layout {
    pages: Vec<Page>,
}

fn color(v: Option<&Value>, otherwise: u16) -> u16 {
    let hex = v.and_then(Value::as_str).map(|s| s.strip_prefix('#').unwrap_or(s));
    let rgb = hex.filter(|s| s.len() == 6 && !s.starts_with('+')).and_then(|s| u32::from_str_radix(s, 16).ok());
    rgb.map_or(otherwise, |c| ((c >> 8 & 0xF800) | (c >> 5 & 0x07E0) | (c >> 3 & 0x1F)) as u16)
}

fn too_deep(json: &str) -> bool {
    let (mut depth, mut quoted, mut escaped) = (0, false, false);
    json.bytes().any(|b| {
        match b {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'[' | b'{' if !quoted => depth += 1,
            b']' | b'}' if !quoted => depth -= 1,
            _ => {}
        }
        depth > MAX_DEPTH
    })
}

impl Layout {
    pub fn parse(json: &str) -> Result<(Layout, Vec<String>), &'static str> {
        if json.is_empty() {
            return Err("empty JSON");
        }
        if json.len() > MAX_BYTES {
            return Err("JSON too large (>16KB)");
        }
        if too_deep(json) {
            return Err("JSON nested too deep");
        }
        let root: Value = serde_json::from_str(json).map_err(|_| "JSON parse failed")?;
        let pages = root.get("pages").and_then(Value::as_array).filter(|p| !p.is_empty()).ok_or("no 'pages' array")?;
        let mut notes = Vec::new();
        if pages.len() > MAX_PAGES {
            notes.push(format!("ignoring pages beyond limit of {MAX_PAGES} (found {})", pages.len()));
        }
        let pages = pages.iter().take(MAX_PAGES).enumerate().map(|(p, page)| Page::read(p, page, &mut notes)).collect();
        Ok((Layout { pages }, notes))
    }

    pub fn pages(&self) -> usize {
        self.pages.len()
    }

    pub fn widgets(&self, page: usize) -> usize {
        self.pages.get(page).map_or(0, |p| p.widgets.len())
    }

    pub fn draw(&mut self, page: usize, cv: &mut Canvas, st: &impl Stats, seq: u32, full: bool) {
        let Some(p) = self.pages.get_mut(page) else {
            cv.clear(0x0000);
            cv.text(&BODY, &format!("no page {}", page + 1), W / 2, H / 2, MiddleCenter, 0xFFFF);
            return;
        };
        let full = full || !p.drawn;
        if full {
            cv.clear(p.back);
            p.drawn = true;
        }
        for w in &mut p.widgets {
            w.draw(cv, st, p.back, seq, full);
        }
    }
}

impl Page {
    fn read(index: usize, page: &Value, notes: &mut Vec<String>) -> Page {
        let mut widgets = Vec::new();
        for (i, w) in page.get("widgets").and_then(Value::as_array).into_iter().flatten().enumerate() {
            if widgets.len() == MAX_WIDGETS {
                notes.push(format!("page {index} reached {MAX_WIDGETS} widget limit, skipping remaining"));
                break;
            }
            match w.as_object().ok_or("is not an object").and_then(Widget::read) {
                Ok(w) => widgets.push(w),
                Err(why) => notes.push(format!("page {index} widget {i} {why}")),
            }
        }
        Page { back: color(page.get("bg"), 0x0000), widgets, drawn: false }
    }
}

impl Widget {
    fn read(w: &Map<String, Value>) -> Result<Widget, &'static str> {
        let text = |key: &str| w.get(key).and_then(Value::as_str);
        let number = |key: &str| w.get(key).and_then(Value::as_f64);
        let whole = |key: &str| number(key).map(|v| v as i32 as i16 as i32);
        let name = text("type").ok_or("missing 'type'")?;
        let (x, y) = whole("x").zip(whole("y")).ok_or("missing numeric 'x' or 'y'")?;
        let mut area = Rect { x, y, w: whole("w").unwrap_or(0), h: whole("h").unwrap_or(0) };
        if text("fmt").is_some_and(|f| f.len() >= 24 || !printf::valid(f)) {
            return Err("bad 'fmt' (one %f/%e/%g only)");
        }
        let key: String = clip(text("key").unwrap_or(""), 23).into();
        let mut main = color(w.get("color"), 0xFFFF);
        let mut back = text("bg").map(|_| color(w.get("bg"), 0x0000));
        let (min, max) = (number("min").unwrap_or(0.0), number("max").unwrap_or(100.0));
        let kind = match name {
            "label" => Kind::Label { text: clip(text("text").ok_or("label missing 'text'")?, 43).into() },
            "line" => {
                area.w = if area.w > 0 { area.w } else { W - x };
                area.h = area.h.max(1);
                Kind::Line
            }
            "value" | "text" | "bar" | "spark" if key.is_empty() => return Err("missing 'key'"),
            "bar" | "spark" if area.w <= 0 || area.h <= 0 => return Err("has invalid dimensions"),
            "value" => Kind::Value { format: text("fmt").map(Into::into), unit: clip(text("unit").unwrap_or(""), 11).into() },
            "text" => Kind::Text,
            "bar" => {
                back = back.or(Some(EMPTY_BAR));
                if !w.contains_key("color") {
                    main = FULL_BAR;
                }
                Kind::Bar { min, max }
            }
            "spark" => {
                let most = number("samples").map_or(60, |v| v as i32).clamp(2, 240) as usize;
                let history = Spark { samples: Vec::with_capacity(most), most, seq: None };
                Kind::Spark { min: min as f32, max: max as f32, history }
            }
            _ => return Err("unknown type"),
        };
        Ok(Widget {
            kind,
            font: match text("font") {
                Some("body") => &BODY,
                Some("head") => &HEAD,
                Some("big") => &BIG,
                _ => &SMALL,
            },
            align: match text("align").filter(|_| name == "value" || name == "label" && area.w > 0) {
                Some("right") => Align::Right,
                Some("center") => Align::Center,
                _ => Align::Left,
            },
            area,
            color: main,
            back,
            limits: Limits {
                warn: number("warn"),
                bad: number("bad"),
                warn_color: color(w.get("warn_color"), 0xFD20),
                bad_color: color(w.get("bad_color"), 0xF800),
            },
            scale: number("scale").filter(|s| *s != 0.0).unwrap_or(1.0),
            key,
            drawn: None,
        })
    }

    fn line(&self, cv: &mut Canvas, text: &str, width: i32, color: u16, back: u16) {
        let Rect { x, y, .. } = self.area;
        let (x, datum) = match self.align {
            Align::Right => (x + width, TopRight),
            Align::Center => (x + width / 2, TopCenter),
            Align::Left => (x, TopLeft),
        };
        cv.text_on(self.font, text, x, y, datum, (color, back));
    }

    fn draw(&mut self, cv: &mut Canvas, st: &impl Stats, page_back: u16, seq: u32, full: bool) {
        let Rect { x, y, w, h } = self.area;
        let width = if w > 0 { w } else { W - x };
        let value = st.num(&self.key) * self.scale;
        let now = match &mut self.kind {
            Kind::Label { text } => {
                if full {
                    let text = core::mem::take(text);
                    self.line(cv, &text, w, self.color, page_back);
                    self.kind = Kind::Label { text };
                }
                return;
            }
            Kind::Line => {
                if full {
                    cv.fill_rect(x, y, w, h, self.color);
                }
                return;
            }
            Kind::Spark { min, max, history } => {
                if history.add(value as f32, seq) || full {
                    cv.fill_rect(x, y, w, h, self.back.unwrap_or(page_back));
                    history.draw(cv, self.area, *min, *max, self.color);
                }
                return;
            }
            Kind::Value { .. } if value.is_nan() => ("--".into(), self.color),
            Kind::Value { format, unit } => {
                let mut text = match format {
                    Some(f) => printf::float(f, value),
                    None if value == libm::floor(value) && value.abs() <= 9007199254740992.0 => format!("{value:.0}"),
                    None => format!("{value:.1}"),
                };
                text.push_str(unit);
                (clip(&text, 63).into(), self.limits.color(value, self.color))
            }
            Kind::Text => {
                let mut text = clip(st.text(&self.key), 63);
                while self.font.width(text) > width {
                    text = clip(text, text.len() - 1);
                }
                (text.into(), self.color)
            }
            Kind::Bar { min, max } => {
                let top = if max <= min { *min + 1.0 } else { *max };
                let part = ((value - *min) / (top - *min)).clamp(0.0, 1.0);
                (((libm::round(part * w as f64)) as i32).to_string(), self.limits.color(value, self.color))
            }
        };
        if !full && self.drawn.as_ref() == Some(&now) {
            return;
        }
        if let Kind::Bar { .. } = self.kind {
            cv.fill_rect(x, y, w, h, self.back.unwrap_or(EMPTY_BAR));
            cv.fill_rect(x, y, now.0.parse().unwrap_or(0), h, now.1);
        } else {
            cv.fill_rect(x, y, width, self.font.height(), page_back);
            self.line(cv, &now.0, width, now.1, page_back);
        }
        self.drawn = Some(now);
    }
}

impl Spark {
    fn add(&mut self, value: f32, seq: u32) -> bool {
        if self.seq == Some(seq) {
            return false;
        }
        self.seq = Some(seq);
        if self.samples.len() == self.most {
            self.samples.remove(0);
        }
        self.samples.push(value);
        true
    }

    fn draw(&self, cv: &mut Canvas, area: Rect, min: f32, max: f32, color: u16) {
        let max = if max <= min { min + 1.0 } else { max };
        let mut last = None;
        for (i, &value) in self.samples.iter().enumerate() {
            if value.is_nan() {
                last = None;
                continue;
            }
            let part = ((value.max(min).min(max) - min) / (max - min)).max(0.0);
            let x = area.x + libm::round(i as f64 * (area.w - 1) as f64 / (self.most - 1) as f64) as i32;
            let y = area.y + area.h - 1 - libm::round((part * (area.h - 1) as f32) as f64) as i32;
            match last {
                Some((x0, y0)) => cv.line(x0, y0, x, y, color),
                None if self.samples.len() == 1 => cv.pixel(x, y, color),
                None => {}
            }
            last = Some((x, y));
        }
    }
}

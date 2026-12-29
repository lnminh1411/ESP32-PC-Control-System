//! Which face each automatic view shows, and drawing it.

use alloc::format;

use gfx::{Canvas, Datum::*, Rect, fonts::*};

use crate::{
    Clock, Cyclone, H, PcWarn, Rain, Stats, View, W, Weather, ai, clock, cover::Cover, media::Media, palette as c, pc,
    textimg::TextImages, weather,
};

pub const BAND: core::ops::Range<i32> = 248..304;
const _: () = assert!(BAND.end <= H);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Face {
    Pc = 1,
    Gif,
    GifRestart,
    GifUpdate,
    Media,
    Weather,
    Usage,
    LocalAi,
    Clock,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Going {
    #[default]
    None,
    Restart,
    Shutdown,
    UpdateRestart,
    UpdateShutdown,
    Sleep,
    Hibernate,
}

impl Going {
    pub fn comes_back(self) -> bool {
        matches!(self, Going::Restart | Going::UpdateRestart | Going::UpdateShutdown)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Presence {
    pub pc_on: bool,
    pub going: Going,
    pub night: bool,
    pub afk: bool,
    pub ai_busy: bool,
}

impl Face {
    pub fn from_byte(byte: u8) -> Option<Face> {
        use Face::*;
        [Pc, Gif, GifRestart, GifUpdate, Media, Weather, Usage, LocalAi, Clock].into_iter().find(|f| *f as u8 == byte)
    }

    pub fn of(view: View, p: Presence) -> Option<Face> {
        let on = p.pc_on && !p.going.comes_back() && !p.night && !p.afk;
        match view {
            View::Pc if on => Some(Face::Pc),
            View::Pc => Some(match p.going {
                Going::Restart => Face::GifRestart,
                Going::UpdateRestart | Going::UpdateShutdown => Face::GifUpdate,
                _ => Face::Gif,
            }),
            View::Media => Some(if on { Face::Media } else { Face::Weather }),
            View::Ai if on => Some(if p.ai_busy { Face::LocalAi } else { Face::Usage }),
            View::Ai => Some(Face::Clock),
            _ => None,
        }
    }

    pub fn is_gif(self) -> bool {
        matches!(self, Face::Gif | Face::GifRestart | Face::GifUpdate)
    }

    pub fn has_band(self) -> bool {
        matches!(self, Face::GifRestart | Face::GifUpdate)
    }
}

pub struct Scene<'a, S: Stats> {
    pub now_ms: u64,
    pub stats: &'a S,
    pub seq: u32,
    pub clock: Option<Clock>,
    pub presence: Presence,
    pub going_age_ms: u32,
    pub warnings: &'a [PcWarn<'a>],
    pub warn_average_ms: u32,
    pub levels: pc::Warnings,
    pub weather: Option<&'a Weather<'a>>,
    pub rain: &'a Rain<'a>,
    pub cyclone: &'a Cyclone<'a>,
}

#[derive(Default)]
struct Smoothed(Option<(u64, f64)>);

impl Smoothed {
    fn add(&mut self, value: f64, now_ms: u64) -> f64 {
        if value.is_nan() {
            return value;
        }
        let shown = match self.0 {
            Some((at, shown)) if now_ms.saturating_sub(at) <= 10_000 => {
                shown + (value - shown) * (1.0 - libm::exp(-(now_ms.saturating_sub(at) as f64) / 2000.0))
            }
            _ => value,
        };
        self.0 = Some((now_ms, shown));
        shown
    }
}

pub struct Faces {
    pub images: TextImages,
    pub cover: Cover,
    pub media: Media,
    config: pc::Config,
    gpu_load: [Smoothed; 2],
}

impl Faces {
    pub fn new(config: pc::Config) -> Faces {
        let mut images = TextImages::default();
        images.pin("wx.place");
        Faces { images, cover: Cover::default(), media: Media::default(), config, gpu_load: Default::default() }
    }

    pub fn draw<S: Stats>(&mut self, face: Face, cv: &mut Canvas, s: &Scene<S>) -> Option<Rect> {
        if let Some(w) = s.weather.filter(|w| !w.place.is_empty()) {
            self.images.prefetch(&BODY, "wx.place", w.place, s.now_ms);
        }
        let p = s.presence;
        match face {
            Face::Pc => {
                let mut load = |i: usize, key| self.gpu_load[i].add(s.stats.num(key), s.now_ms);
                let load = [load(0, "gpu1_load"), load(1, "gpu2_load")];
                pc::draw(cv, s.stats, &self.config, s.levels, load);
            }
            Face::Gif => {}
            Face::GifRestart => draw_band(cv, "PC is Restarting", None),
            Face::GifUpdate => draw_band(cv, "PC is Updating", Some(s.going_age_ms / 60_000)),
            Face::Media => return self.media.draw(cv, &mut self.images, &mut self.cover, s),
            Face::Weather => {
                let outlook = weather::Outlook { weather: s.weather, rain: s.rain, cyclone: s.cyclone, clock: s.clock, now_ms: s.now_ms };
                weather::draw(cv, &mut self.images, &outlook);
            }
            Face::Usage => ai::draw_usage(cv, s.stats, s.clock),
            Face::LocalAi => ai::draw_working(cv, s.stats, s.now_ms),
            Face::Clock => clock::draw(cv, s.clock, p.going, p.pc_on, p.night, p.afk),
        }
        None
    }

    pub fn period_ms(&self, face: Face) -> Option<u64> {
        match face {
            Face::Media => Some(if self.media.moving() { 40 } else { 1000 }),
            Face::Weather => Some(5000),
            Face::LocalAi => Some(250),
            Face::Clock => Some(1000),
            _ => None,
        }
    }
}

pub fn ai_busy(st: &impl Stats) -> bool {
    ai::busy(st)
}

fn draw_band(cv: &mut Canvas, title: &str, minutes: Option<u32>) {
    let y = BAND.start;
    cv.fill_rect(0, y, W, BAND.end - y, c::GIF_KEY);
    cv.fill_round_rect(12, y, 216, 56, 8, c::WARN);
    cv.fill_round_rect(15, y + 3, 210, 50, 6, c::BG);
    cv.text(&ICONS_SMALL, "\u{F071}", 40, y + 28, MiddleCenter, c::WARN);
    cv.text(&BODY, title, 60, y + if minutes.is_some() { 9 } else { 18 }, TopLeft, c::WARN);
    if let Some(minutes) = minutes {
        cv.text(&SMALL, &format!("installing, {minutes} min"), 60, y + 31, TopLeft, c::DIM);
    }
}

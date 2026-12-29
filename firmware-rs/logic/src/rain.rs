//! What a rain warning holds, and its words.

use alloc::{format, string::String};

use settings::*;

use crate::{Clock, time::duration};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    #[default]
    None,
    Drizzle,
    LightRain,
    HeavyShower,
    Storm,
    Typhoon,
    SuperTyphoon,
}

impl Tier {
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "Rain",
            Self::Drizzle => "Drizzle",
            Self::LightRain => "Light Rain",
            Self::HeavyShower => "Heavy Shower",
            Self::Storm => "Storm",
            Self::Typhoon => "Typhoon",
            Self::SuperTyphoon => "Super Typhoon",
        }
    }

    pub(crate) fn from_byte(byte: u8) -> Self {
        use Tier::*;
        [None, Drizzle, LightRain, HeavyShower, Storm, Typhoon, SuperTyphoon].get(usize::from(byte)).copied().unwrap_or_default()
    }

    pub(crate) fn of_rain(mmh: f32) -> Self {
        if mmh >= WEATHER_HEAVY_SHOWER_MMH {
            Self::HeavyShower
        } else if mmh >= WEATHER_LIGHT_RAIN_MMH {
            Self::LightRain
        } else {
            Self::Drizzle
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EndSource {
    #[default]
    None,
    Nowcast,
    OpenWeather,
    Upwind,
    Hourly,
    Range,
    Tomorrow,
}

impl EndSource {
    pub(crate) const COUNT: usize = 7;

    pub fn name(self) -> &'static str {
        END_NAMES[self as usize]
    }
}

pub(crate) const END_NAMES: [&str; EndSource::COUNT] = ["--", "nowcast", "OpenWeather", "upwind", "hourly", "range", "Tomorrow"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RainKind {
    #[default]
    Steady,
    Shower,
    Thunder,
}

impl RainKind {
    pub fn usual_minutes(self) -> Option<(u32, u32)> {
        match self {
            Self::Steady => None,
            Self::Shower => Some((WEATHER_SHOWER_MIN as u32, WEATHER_SHOWER_MAX as u32)),
            Self::Thunder => Some((WEATHER_TSTORM_MIN as u32, WEATHER_TSTORM_MAX as u32)),
        }
    }
}

pub mod source {
    //! Bits of `RainAlert::seen_by` and `RainAlert::dry_by`.

    pub const OPEN_METEO: u8 = 1;
    pub const OPEN_WEATHER: u8 = 2;
    pub const RADAR: u8 = 4;
    pub const TOMORROW: u8 = 8;
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RainAlert {
    pub active: bool,
    pub raining: bool,
    pub watch: bool,
    pub eta_min: u32,
    pub start: u32,
    pub end: u32,
    pub end_source: EndSource,
    pub end_unknown: bool,
    pub mmh: f32,
    pub from: &'static str,
    pub dry_km: u32,
    pub tier: Tier,
    pub kind: RainKind,
    pub seen_by: u8,
    pub dry_by: u8,
}

fn models(mask: u8) -> usize {
    usize::from(mask & (source::OPEN_METEO | source::OPEN_WEATHER)) | if mask & source::TOMORROW != 0 { 4 } else { 0 }
}

fn minutes_until(unix: u32, clock: &Clock) -> u32 {
    unix.saturating_sub(clock.unix).div_ceil(60)
}

impl RainAlert {
    pub(crate) fn warns(&self) -> bool {
        self.active || self.raining
    }

    pub(crate) fn any(&self) -> bool {
        self.warns() || self.watch
    }

    pub fn minutes_to_start(&self, clock: &Clock) -> Option<u32> {
        match self {
            Self { raining: true, .. } => Some(0),
            Self { active: false, .. } => None,
            Self { start, .. } if *start > 0 && clock.is_set() => Some(minutes_until(*start, clock)),
            _ => Some(self.eta_min),
        }
    }

    pub fn minutes_left(&self, clock: &Clock) -> Option<u32> {
        (self.end > 0 && clock.is_set()).then(|| minutes_until(self.end, clock))
    }

    pub fn seen_by_short(&self) -> &'static str {
        const MODELS: [&str; 8] = ["--", "Open-Meteo", "OpenWeather", "OM+OWM", "Tomorrow", "OM+TIO", "OWM+TIO", "all"];
        const RADAR: [&str; 8] = ["radar", "radar+OM", "radar+OWM", "radar+2", "radar+TIO", "radar+2", "radar+2", "radar+all"];
        (if self.seen_by & source::RADAR != 0 { RADAR } else { MODELS })[models(self.seen_by)]
    }

    pub fn seen_by_line(&self) -> String {
        const LONG: [&str; 8] = [
            "--",
            "Open-Meteo",
            "OpenWeather",
            "Open-Meteo and OpenWeather",
            "Tomorrow.io",
            "Open-Meteo and Tomorrow.io",
            "OpenWeather and Tomorrow.io",
            "Open-Meteo, OpenWeather and Tomorrow.io",
        ];
        let (seen, dry) = (models(self.seen_by), models(self.dry_by));
        if self.seen_by & source::RADAR != 0 {
            match seen {
                0 => "On the radar now (the forecasts missed it)".into(),
                _ => format!("On the radar now, and in {}", LONG[seen]),
            }
        } else if seen != 0 && dry != 0 {
            format!("Seen by {}{} ({}: dry)", LONG[seen], if seen.is_power_of_two() { " only" } else { "" }, LONG[dry])
        } else {
            format!("Seen by {}", LONG[seen])
        }
    }

    pub(crate) fn length_line(&self, clock: &Clock) -> String {
        let source = self.end_source.name();
        if self.start == 0 {
            return "Length unknown (no clock yet)".into();
        }
        if self.end > 0 {
            let until = clock.text(self.end);
            return if self.raining {
                format!("Until ~{until} (~{} left, {source})", duration(self.minutes_left(clock).unwrap_or(0).into()))
            } else {
                format!("Lasts ~{} (until ~{until}, {source})", duration(i64::from(self.end.saturating_sub(self.start) / 60)))
            };
        }
        let Some((low, high)) = self.kind.usual_minutes() else {
            return "Steady rain, no end in the 12 h forecast".into();
        };
        let what = if self.kind == RainKind::Thunder { "Thunderstorm" } else { "Shower" };
        let (early, late) = (self.start + low * 60, self.start + high * 60);
        if late <= clock.unix {
            format!("{what} lasting longer than the usual {low}-{high} min; no end in sight")
        } else {
            format!("{what}, usually {low}-{high} min (until ~{}-{})", clock.text(early.max(clock.unix)), clock.text(late))
        }
    }
}

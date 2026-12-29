//! The weather face, and the rain and typhoon box it shares with the media face.

use alloc::{format, string::String};

use gfx::{Canvas, Datum::*, fonts::*};

use crate::{Clock, palette as c, parts::{clip, fit}, textimg::TextImages};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Icon {
    #[default]
    Clear,
    Partly,
    Cloudy,
    Fog,
    Drizzle,
    Rain,
    Showers,
    Snow,
    Storm,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Day<'a> {
    pub name: &'a str,
    pub icon: Icon,
    pub tmax: i32,
    pub tmin: i32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Weather<'a> {
    pub place: &'a str,
    pub updated: &'a str,
    pub temp: f32,
    pub tmax: i32,
    pub tmin: i32,
    pub icon: Icon,
    pub is_day: bool,
    pub wind_kmh: f32,
    pub wind_from_deg: u16,
    pub aqi: Option<i32>,
    pub days: [Day<'a>; 3],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Rain<'a> {
    pub active: bool,
    pub raining: bool,
    pub watch: bool,
    pub eta_min: i32,
    pub left_min: Option<i32>,
    pub start_unix: i64,
    pub end_unix: i64,
    pub mmh: f32,
    pub from: &'a str,
    pub dry_km: u16,
    pub tier: &'a str,
    pub source: &'a str,
    pub usual_min: Option<(i32, i32)>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Cyclone<'a> {
    pub tracked: bool,
    pub active: bool,
    pub super_typhoon: bool,
    pub tropical_storm: bool,
    pub name: &'a str,
    pub arrive_unix: i64,
    pub dist_km: u16,
    pub closest_km: u16,
    pub wind_kmh: u16,
}

impl Cyclone<'_> {
    fn soon(&self, clock: Option<Clock>) -> bool {
        let left = clock.map_or(i64::MAX, |c| self.arrive_unix - c.unix);
        self.tracked && !self.active && self.arrive_unix != 0 && left <= settings::WEATHER_TYPHOON_NEAR_S as i64
    }
}

fn icon(icon: Icon, day: bool) -> &'static str {
    match icon {
        Icon::Clear => if day { "\u{E30D}" } else { "\u{E32B}" },
        Icon::Partly => if day { "\u{E302}" } else { "\u{E37E}" },
        Icon::Cloudy => "\u{E312}",
        Icon::Fog => "\u{E313}",
        Icon::Drizzle => "\u{E31B}",
        Icon::Rain => if day { "\u{E318}" } else { "\u{E325}" },
        Icon::Showers => "\u{E319}",
        Icon::Snow => "\u{E31A}",
        Icon::Storm => "\u{E31D}",
    }
}

fn minutes(min: i64) -> String {
    match min {
        ..60 => format!("{min} min"),
        _ if min % 60 == 0 || min >= 600 => format!("{} h", (min + 30) / 60),
        _ => format!("{} h {} min", min / 60, min % 60),
    }
}

pub fn warned(rain: &Rain, cyclone: &Cyclone, clock: Option<Clock>) -> bool {
    cyclone.active || cyclone.soon(clock) || rain.active
}

pub fn draw_warning(cv: &mut Canvas, y: i32, rain: &Rain, cy: &Cyclone, clock: Option<Clock>) {
    let typhoon = cy.active || cy.soon(clock);
    let color = if typhoon || rain.eta_min <= settings::WEATHER_RAIN_URGENT_MIN { c::BAD } else { c::WARN };
    cv.fill_round_rect(8, y, 224, 44, 6, color);
    cv.fill_round_rect(10, y + 2, 220, 40, 5, c::BG);

    let kind = match () {
        _ if cy.super_typhoon => "SUPER TYPHOON",
        _ if cy.tropical_storm => "TROPICAL STORM",
        _ => "TYPHOON",
    };
    let name = clip(cy.name, 19);
    let mmh = rain.mmh;
    let (titles, details) = if cy.active {
        let centre = format!("centre ~{} km, {} km/h", cy.dist_km, cy.wind_kmh);
        (
            [format!("{kind} {name} ACTIVE"), format!("{kind} {name}"), format!("{kind} ACTIVE")],
            [format!("active, {centre}"), centre.clone(), centre],
        )
    } else if typhoon {
        let left = clock.map_or(0, |c| (cy.arrive_unix - c.unix).max(0));
        let time = minutes(left / 60);
        let closest = format!("closest ~{} km", cy.closest_km);
        let arrival = match clock.map(|c| c.at(cy.arrive_unix)) {
            Some(at) => format!("arrives ~{:02}:{:02}, {closest}", at.hour, at.minute),
            None => format!("{closest}, {} km/h", cy.wind_kmh),
        };
        (
            [format!("{kind} {name} IN ~{time}"), format!("{kind} {name} ~{time}"), format!("{kind} ~{time}")],
            [arrival, closest.clone(), closest],
        )
    } else {
        let (tier, eta) = (rain.tier.to_ascii_uppercase(), rain.eta_min);
        let titles = [format!("{tier} IN ~{eta} MIN"), format!("{tier} ~{eta} MIN"), format!("RAIN ~{eta} MIN")];
        let source = rain.source;
        if rain.start_unix != 0 && rain.end_unix != 0 {
            let short = format!("lasts ~{}, {mmh:.1} mm/h", minutes((rain.end_unix - rain.start_unix) / 60));
            let from = if rain.from.is_empty() { String::new() } else { format!(" from {}", rain.from) };
            (titles, [format!("{short}{from}, {source}"), format!("{short}, {source}"), short])
        } else {
            let from = if rain.from.is_empty() { "?" } else { rain.from };
            (titles, [format!("{mmh:.1} mm/h, from {from}, {source}"), format!("{mmh:.1} mm/h, {source}"), format!("{mmh:.1} mm/h")])
        }
    };
    cv.text(&BODY, fit(&BODY, 206, &[&titles[0], &titles[1], &titles[2]]), 18, y + 6, TopLeft, color);
    cv.text(&SMALL, fit(&SMALL, 206, &[&details[0], &details[1], &details[2]]), 18, y + 25, TopLeft, c::DIM);
}

pub struct Outlook<'a> {
    pub weather: Option<&'a Weather<'a>>,
    pub rain: &'a Rain<'a>,
    pub cyclone: &'a Cyclone<'a>,
    pub clock: Option<Clock>,
    pub now_ms: u64,
}

pub fn draw(cv: &mut Canvas, images: &mut TextImages, o: &Outlook) {
    cv.clear(c::WX_BG);
    let Some(w) = o.weather else {
        cv.text(&BODY, "No weather yet", 120, 140, TopCenter, c::DIM);
        cv.text(&SMALL, "needs Wi-Fi", 120, 165, TopCenter, c::DIM);
        return;
    };

    let place = if w.place.is_empty() { settings::WEATHER_HOME_NAME } else { w.place };
    images.draw(cv, &BODY, "wx.place", place, (120, 6), TopCenter, c::TEXT, o.now_ms);
    let updated = if w.updated.is_empty() { "--" } else { clip(w.updated, 16) };
    cv.text(&SMALL, &format!("updated {updated}"), 120, 26, TopCenter, c::WX_DIM);
    cv.text(&ICONS, icon(w.icon, w.is_day), 120, 40, TopCenter, c::WX_CLOUD);
    cv.text(&DIGITS, &format!("{:.0}\u{b0}", w.temp), 120, 86, TopCenter, c::TEXT);
    cv.text(&BODY, &format!("{}\u{b0} / {}\u{b0}", w.tmax, w.tmin), 120, 152, TopCenter, c::WX_MID);

    draw_wind(cv, w);
    if let Some(aqi) = w.aqi {
        draw_aqi(cv, aqi);
    }
    if warned(o.rain, o.cyclone, o.clock) {
        draw_warning(cv, 204, o.rain, o.cyclone, o.clock);
    } else {
        cv.fill_round_rect(8, 204, 224, 44, 6, c::WX_BOX);
        let (first, second) = rain_lines(o.rain, o.clock);
        cv.text(&SMALL, &first, 18, 210, TopLeft, c::WX_MID);
        cv.text(&SMALL, &second, 18, 227, TopLeft, c::WX_DIM);
    }

    for (i, day) in w.days.iter().enumerate() {
        let y = 256 + 21 * i as i32;
        cv.text(&SMALL, day.name, 16, y + 11, BaselineLeft, c::TEXT);
        cv.text(&ICONS_SMALL, icon(day.icon, true), 96, y + 11, BaselineLeft, c::WX_CLOUD);
        cv.text(&SMALL, &format!("{}\u{b0}/{}\u{b0}", day.tmax, day.tmin), 224, y + 11, BaselineRight, c::TEXT);
        if i < 2 {
            cv.hline(16, y + 19, 208, c::WX_LINE);
        }
    }
}

fn draw_wind(cv: &mut Canvas, w: &Weather) {
    const NAMES: [&str; 16] = ["N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW", "NW", "NNW"];
    let towards = (w.wind_from_deg as f32 + 180.0 - 90.0) * (core::f64::consts::PI / 180.0) as f32;
    let tip = |radius: f32, turn: f32| {
        let x = 20.0 + radius * libm::cosf(towards + turn);
        let y = 186.0 + radius * libm::sinf(towards + turn);
        (libm::roundf(x) as i32, libm::roundf(y) as i32)
    };
    cv.fill_triangle(tip(8.0, 0.0), tip(6.0, 2.4), tip(6.0, -2.4), c::TEXT);
    let name = NAMES[((w.wind_from_deg as f32 + 11.25) / 22.5) as usize % 16];
    cv.text(&SMALL, &format!("{:.0} km/h {name}", w.wind_kmh), 32, 180, TopLeft, c::TEXT);
}

fn draw_aqi(cv: &mut Canvas, aqi: i32) {
    let (level, color) = match aqi {
        _ if aqi > settings::WEATHER_AQI_DANGEROUS => ("Dangerous", c::PURPLE),
        _ if aqi > settings::WEATHER_AQI_HIGH => ("High", c::BAD),
        _ if aqi > settings::WEATHER_AQI_MODERATE => ("Moderate", c::WARN),
        _ => ("Low", c::GOOD),
    };
    let text = format!("AQI {aqi} {level}");
    let width = (SMALL.width(&text) + 16).max(82);
    cv.fill_round_rect(232 - width, 177, width, 20, 10, color);
    cv.text(&SMALL, &text, 232 - width + width / 2, 180, TopCenter, c::BG);
}

fn rain_lines(rain: &Rain, clock: Option<Clock>) -> (String, String) {
    let at = |unix: i64| clock.filter(|_| unix != 0).map(|c| c.at(unix)).map(|t| format!("{:02}:{:02}", t.hour, t.minute));
    let mmh = rain.mmh;
    if rain.raining {
        let first = match (at(rain.end_unix), rain.usual_min) {
            (Some(end), _) => format!("{} until ~{end}", rain.tier),
            (None, Some((lo, hi))) => format!("{}, usually {lo}-{hi} min", rain.tier),
            (None, None) => format!("{}, no end in sight", rain.tier),
        };
        let second = match rain.left_min {
            Some(left) => format!("~{} left, {mmh:.1} mm/h", minutes(left as i64)),
            None => format!("{mmh:.1} mm/h"),
        };
        (first, second)
    } else if rain.watch {
        let first = at(rain.start_unix).map_or("Rain possible".into(), |start| format!("Rain possible ~{start}"));
        (first, format!("{} only, {mmh:.1} mm/h", rain.source))
    } else {
        let radar = if rain.dry_km > 0 { format!("radar: dry within {} km", rain.dry_km) } else { "radar: clear".into() };
        ("No rain in the next 2 h".into(), radar)
    }
}

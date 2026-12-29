//! Rain in the next 105 minutes from Open-Meteo at 17 points: motion, start, end and intensity.

use alloc::{format, string::String, vec::Vec};
use core::f32::consts::{FRAC_1_SQRT_2, PI};

use serde_json::Value as Json;
use settings::*;

use crate::{Clock, RainAlert, geo};

pub(crate) const POINTS: usize = 17;
pub(crate) const PROBES: usize = 8;
const STEPS: usize = 10;
const FIRST_AHEAD: usize = 2;
const HORIZON_MIN: f32 = 105.0;
const PROBE_MIN: [f32; PROBES] = [10.0, 20.0, 30.0, 45.0, 60.0, 75.0, 90.0, 120.0];
const SPEEDS_KMH: [f32; 5] = [10.0, 20.0, 30.0, 45.0, 60.0];
const COMPASS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];

type Field = [[f32; POINTS]; STEPS];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Probe {
    NoRain,
    End(u32),
    Beyond,
}

pub(crate) struct Nowcast {
    pub(crate) every_ms: u64,
    motion_kmh: Option<(f32, f32)>,
}

impl Default for Nowcast {
    fn default() -> Self {
        Self { every_ms: NOWCAST_POLL_DRY_MS as u64, motion_kmh: None }
    }
}

const fn grid_point(index: usize) -> (f32, f32) {
    if index == 0 {
        return (0.0, 0.0);
    }
    let r = if index <= 8 { NOWCAST_RING1_KM } else { NOWCAST_RING2_KM };
    let d = r * FRAC_1_SQRT_2;
    [(0.0, r), (d, d), (r, 0.0), (d, -d), (0.0, -r), (-d, -d), (-r, 0.0), (-d, d)][(index - 1) % 8]
}

fn url(places: impl Iterator<Item = (f64, f64)>, slots: &str) -> String {
    let (mut lats, mut lons) = (String::new(), String::new());
    for (lat, lon) in places {
        let comma = if lats.is_empty() { "" } else { "," };
        lats += &format!("{comma}{lat:.5}");
        lons += &format!("{comma}{lon:.5}");
    }
    format!("https://api.open-meteo.com/v1/forecast?latitude={lats}&longitude={lons}&minutely_15=precipitation&{slots}&timeformat=unixtime")
}

fn at_point(field: &[f32; POINTS], x: f32, y: f32) -> f32 {
    let (mut weights, mut sum) = (0.0, 0.0);
    for (i, value) in field.iter().enumerate() {
        let (px, py) = grid_point(i);
        let square = (x - px) * (x - px) + (y - py) * (y - py);
        if square < 1e-4 {
            return *value;
        }
        let weight = 1.0 / square;
        weights += weight;
        sum += weight * value;
    }
    sum / weights
}

fn read_field(points: &[Json]) -> Option<Field> {
    let mut field = [[0.0; POINTS]; STEPS];
    for (p, point) in points.iter().take(POINTS).enumerate() {
        let rain = point["minutely_15"]["precipitation"].as_array()?;
        for (step, mm) in field.iter_mut().zip(rain) {
            step[p] = (mm.as_f64().unwrap_or(0.0) as f32).max(0.0) * 4.0;
        }
    }
    Some(field)
}

fn find_motion(field: &Field) -> Option<(f32, f32)> {
    let ahead = &field[FIRST_AHEAD..FIRST_AHEAD + 5];
    let error = |vx: f32, vy: f32| -> f32 {
        let mut sum = 0.0;
        for p in 0..POINTS {
            let (x, y) = grid_point(p);
            for pair in ahead.windows(2) {
                let moved = if vx == 0.0 && vy == 0.0 { pair[0][p] } else { at_point(&pair[0], x - vx * 0.25, y - vy * 0.25) };
                sum += (pair[1][p] - moved) * (pair[1][p] - moved);
            }
        }
        sum
    };
    let (mut best, mut motion) = (error(0.0, 0.0), None);
    for speed in SPEEDS_KMH {
        for eighth in 0..8 {
            let angle = eighth as f32 * 45.0 * (PI / 180.0);
            let v = (speed * libm::sinf(angle), speed * libm::cosf(angle));
            let e = error(v.0, v.1);
            if e < best {
                (best, motion) = (e, Some(v));
            }
        }
    }
    motion
}

fn compass_from(motion: Option<(f32, f32)>) -> &'static str {
    motion.map_or("", |(vx, vy)| {
        let degrees = libm::atan2f(-vx, -vy) * (180.0 / PI);
        COMPASS[((degrees + 360.0 + 22.5) / 45.0) as usize % 8]
    })
}

impl Nowcast {
    pub(crate) fn url(&self, place: (f64, f64)) -> String {
        let places = (0..POINTS).map(|i| {
            let (x, y) = grid_point(i);
            geo::offset(place, x.into(), y.into())
        });
        url(places, "past_minutely_15=2&forecast_minutely_15=8")
    }

    pub(crate) fn probe_url(&self, place: (f64, f64)) -> Option<String> {
        let (vx, vy) = self.motion_kmh?;
        let places = PROBE_MIN.iter().map(|m| geo::offset(place, (-vx * m / 60.0).into(), (-vy * m / 60.0).into()));
        Some(url(places, "past_minutely_15=1&forecast_minutely_15=2"))
    }

    pub(crate) fn read_probe(body: &[u8], now: u32, raining: bool) -> Option<Probe> {
        let points: Vec<Json> = serde_json::from_slice(body).ok().filter(|p: &Vec<Json>| p.len() >= PROBES)?;
        let mut wet = raining;
        let mut before = 0.0;
        let mut answer = None;
        for (point, &minutes) in points.iter().zip(&PROBE_MIN) {
            let slots = &point["minutely_15"];
            let (times, rain) = (slots["time"].as_array()?, slots["precipitation"].as_array()?);
            if rain.is_empty() || times.len() != rain.len() {
                return None;
            }
            let pick = times.iter().position(|t| t.as_f64().is_some_and(|t| t as u32 >= now)).unwrap_or(rain.len() - 1);
            let mmh = (rain[pick].as_f64().unwrap_or(0.0) as f32).max(0.0) * 4.0;
            if mmh >= NOWCAST_RAIN_MMH {
                wet = true;
            } else if wet && mmh < NOWCAST_RAIN_END_MMH && answer.is_none() {
                answer = Some(Probe::End(now + ((before + minutes) * 30.0) as u32));
            }
            before = minutes;
        }
        Some(answer.unwrap_or(if wet { Probe::Beyond } else { Probe::NoRain }))
    }

    pub(crate) fn read(&mut self, body: &[u8], clock: &Clock) -> Option<RainAlert> {
        let points: Vec<Json> = serde_json::from_slice(body).ok().filter(|p: &Vec<Json>| p.len() >= POINTS)?;
        let slot = points[0]["minutely_15"]["time"][FIRST_AHEAD].as_f64().map_or(0, |t| t as u32);
        let field = read_field(&points)?;

        if field[FIRST_AHEAD..].iter().flatten().all(|&mmh| mmh <= 0.05) {
            self.motion_kmh = None;
            self.every_ms = 15 * 60 * 1000;
            return Some(RainAlert { dry_km: 25, ..Default::default() });
        }

        self.motion_kmh = find_motion(&field);
        let (vx, vy) = self.motion_kmh.unwrap_or_default();
        let timed = clock.is_set() && slot > 0;
        let base = slot.saturating_sub(450);
        let now_min = if timed { ((f64::from(clock.unix) - f64::from(base)) as f32 / 60.0).clamp(0.0, 90.0) } else { 0.0 };
        let rain_at = |t: f32| {
            let k = (t / 15.0).min(7.0);
            let low = k as usize;
            let part = k - low as f32;
            let centre = (1.0 - part) * field[low + FIRST_AHEAD][0] + part * field[(low + 1).min(7) + FIRST_AHEAD][0];
            centre.max(at_point(&field[FIRST_AHEAD], -vx * t / 60.0, -vy * t / 60.0))
        };
        let steps = |from: f32| core::iter::successors(Some(from), |t| Some(t + 5.0)).take_while(|&t| t <= HORIZON_MIN);

        self.every_ms = NOWCAST_POLL_NEAR_MS as u64;
        let Some(start) = steps(now_min).find(|&t| rain_at(t) > NOWCAST_RAIN_MMH) else {
            return Some(RainAlert::default());
        };
        let raining = start == now_min;
        let end = steps(start).find(|&t| rain_at(t) < NOWCAST_RAIN_END_MMH);
        let peak = steps(start).take_while(|&t| end.is_none_or(|e| t < e)).map(rain_at).fold(0.0, f32::max);
        let eta = (start - now_min + 0.5) as u32;
        let unix = |t: f32| base + (t * 60.0) as u32;
        let alert = RainAlert {
            raining,
            active: !raining && eta <= NOWCAST_ALERT_ETA_MIN as u32,
            eta_min: if raining { 0 } else { eta },
            start: match (timed, raining) {
                (false, _) => 0,
                (true, true) => clock.unix,
                (true, false) => unix(start),
            },
            end: end.filter(|_| timed).map_or(0, unix),
            mmh: peak,
            from: compass_from(self.motion_kmh),
            ..Default::default()
        };
        if alert.warns() {
            self.every_ms = NOWCAST_POLL_RAIN_MS as u64;
        }
        Some(alert)
    }
}

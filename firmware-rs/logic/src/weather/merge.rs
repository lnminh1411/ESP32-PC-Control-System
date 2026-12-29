//! One rain answer per place out of Open-Meteo, OpenWeather, Tomorrow.io and the radar.

use alloc::{format, vec};

use settings::*;

use super::{ForecastHour, HOME, PHONE, Weather, ends::Estimates};
use crate::{
    Action, Actions, Clock, EndSource, RainAlert, RainKind, Tier, log,
    minutely::{Feed, Hour, HourRain},
    nowcast::Probe,
    radar::Radar,
    source::{OPEN_METEO, OPEN_WEATHER, RADAR, TOMORROW},
};

const HOURLY_WET_MM: f32 = 0.2;
const MODEL_FRESH_S: u32 = 20 * 60;
const RADAR_FRESH_S: u32 = 20 * 60;
const UPWIND_FRESH_S: u32 = 15 * 60;

struct Minutes<'a> {
    hour: Option<&'a Hour>,
    from_mmh: f32,
    held: u32,
    end_steady: bool,
}

impl<'a> Minutes<'a> {
    fn of(feed: &'a Feed, phone: bool, now: u32) -> Self {
        Self { hour: feed.fresh(phone, now), from_mmh: feed.rain_mmh(), held: feed.wet_polls, end_steady: feed.end_steady }
    }

    fn rain(&self, now: u32) -> Option<HourRain> {
        self.hour?.rain(now, self.from_mmh)
    }
}

fn wet_near(hours: &[ForecastHour], at: u32) -> bool {
    hours.iter().any(|h| h.ends > at && h.ends - 3600 <= at + 3600 && h.mm >= HOURLY_WET_MM)
}

fn hourly_end(hours: &[ForecastHour], start: u32) -> Option<u32> {
    let dry = hours.iter().find(|h| h.ends - 3600 >= start + 30 * 60 && h.mm < HOURLY_WET_MM)?;
    wet_near(hours, start).then_some(dry.ends - 3600)
}

fn kind_of(hours: &[ForecastHour], start: u32) -> RainKind {
    let codes = || hours.iter().filter(|h| h.ends > start && h.ends - 3600 <= start + 3600).map(|h| h.code);
    if codes().any(|c| c >= 95) {
        RainKind::Thunder
    } else if codes().any(|c| (51..=67).contains(&c)) && !codes().any(|c| (80..=82).contains(&c)) {
        RainKind::Steady
    } else {
        RainKind::Shower
    }
}

fn tier_of(hours: &[ForecastHour], a: &RainAlert) -> Tier {
    let to = if a.end > 0 { a.end } else { a.start + 2 * 3600 };
    let during = |i: usize, h: &ForecastHour| if a.start > 0 { h.ends > a.start && h.ends - 3600 < to } else { i < 2 };
    let mut mmh = a.mmh;
    for (_, hour) in hours.iter().enumerate().filter(|(i, h)| during(*i, h)) {
        if hour.code >= 95 || hour.gust_kmh as i32 >= WEATHER_STORM_GUST_KMH {
            return Tier::Storm;
        }
        mmh = mmh.max(hour.mm);
    }
    Tier::of_rain(mmh)
}

fn merge_models(mut a: RainAlert, fresh: bool, held: u32, open_weather: &Minutes, tomorrow: &Minutes, now: u32) -> RainAlert {
    let model_wet = a.warns();
    a.seen_by = if model_wet { OPEN_METEO } else { 0 };
    a.dry_by = if !model_wet && fresh { OPEN_METEO } else { 0 };
    a.end_source = if model_wet && a.end > 0 { EndSource::Nowcast } else { EndSource::None };

    let (o, t) = (open_weather.rain(now), tomorrow.rain(now));
    for (rain, bit) in [(o, OPEN_WEATHER), (t, TOMORROW)] {
        match rain {
            Some(rain) if rain.sees => a.seen_by |= bit,
            Some(_) => a.dry_by |= bit,
            None => {}
        }
    }
    let wet = [
        (o, open_weather.end_steady, EndSource::OpenWeather),
        (t, tomorrow.end_steady, EndSource::Tomorrow),
    ];
    let wet = wet.iter().filter_map(|&(rain, steady, name)| Some((rain.filter(|r| r.sees)?, steady, name)));
    if let Some((first, ..)) = wet.clone().min_by_key(|(r, ..)| r.start) {
        a.mmh = wet.clone().map(|(r, ..)| r.peak).fold(a.mmh, f32::max);
        if first.now {
            if !a.raining {
                a.start = first.start;
            }
            a.raining = true;
            a.active = false;
        } else if !a.raining {
            a.active = true;
            a.start = first.start;
            a.eta_min = (first.start - now + 30) / 60;
        }
        if !model_wet {
            a.end = 0;
        }
        for (rain, steady, name) in wet {
            if steady && rain.end > a.end {
                a.end = rain.end;
                a.end_source = name;
            }
        }
    }
    if a.end <= a.start {
        a.end = 0;
        a.end_source = EndSource::None;
    }
    if !a.seen_by.is_power_of_two() {
        return a;
    }

    let (lone, held) = match a.seen_by {
        OPEN_METEO => (None, held),
        OPEN_WEATHER => (o, open_weather.held),
        _ => (t, tomorrow.held),
    };
    let covers = |rain: Option<HourRain>| rain.is_some_and(|r| !r.sees && a.start < r.covers_until);
    let contradicted = a.dry_by & OPEN_METEO != 0 || covers(o) || covers(t);
    let eta = match a {
        RainAlert { raining: true, .. } => 0,
        RainAlert { start, .. } if start > now => (start - now) / 60,
        _ => a.eta_min,
    };
    let sure = if a.mmh >= WEATHER_RAIN_SURE_MMH {
        true
    } else if lone.is_some_and(|r| r.peak < OWM_RAIN_SOLID_MMH && r.run < OWM_RAIN_SOLID_MIN as u32) {
        false
    } else if contradicted {
        a.raining && held >= 3
    } else {
        eta <= WEATHER_RAIN_SURE_MIN as u32 || held >= 2
    };
    if !sure {
        only_watch(&mut a);
    }
    a
}

fn only_watch(a: &mut RainAlert) {
    a.watch = true;
    a.active = false;
    a.raining = false;
}

impl Weather {
    fn radar_for(&self, phone: bool, now: u32) -> Option<Radar> {
        self.radar.filter(|r| {
            self.radar_on_phone == phone
                && now.saturating_sub(r.fetched) < RADAR_FRESH_S
                && now.saturating_sub(r.frame) < RADAR_MAX_AGE_S as u32
        })
    }

    fn upwind_now(&self, now: u32) -> Option<Probe> {
        self.upwind.filter(|(at, _)| now.saturating_sub(*at) < UPWIND_FRESH_S).map(|(_, probe)| probe)
    }

    pub(super) fn upwind_beyond(&self, now: u32) -> bool {
        self.upwind_now(now) == Some(Probe::Beyond)
    }

    fn vetoed(&self, a: &RainAlert, radar: &Radar) -> bool {
        let backed = radar.near_km.is_some_and(|km| km <= 5 || (self.radar_near && km <= WEATHER_OM_RADAR_KM as u32));
        a.seen_by == OPEN_METEO && a.warns() && !backed
    }

    fn merge(&self, place: usize, open_weather: &Minutes, tomorrow: &Minutes, now: u32) -> (RainAlert, bool) {
        let p = &self.places[place];
        let fresh = p.model_at > 0 && now.saturating_sub(p.model_at) < MODEL_FRESH_S;
        let mut a = merge_models(p.model, fresh, p.model_wet, open_weather, tomorrow, now);
        let Some(radar) = self.radar_for(place == PHONE, now) else { return (a, p.vetoed) };
        if !radar.raining_here() {
            a.dry_by |= RADAR;
            let vetoed = self.vetoed(&a, &radar);
            if vetoed {
                only_watch(&mut a);
            }
            return (a, vetoed);
        }
        a.seen_by |= RADAR;
        if !a.raining {
            a.start = radar.frame;
            if a.end <= now {
                a.end = 0;
                a.end_source = EndSource::None;
            }
        }
        a.raining = true;
        a.active = false;
        a.watch = false;
        a.eta_min = 0;
        a.mmh = a.mmh.max(radar.mmh_here);
        (a, false)
    }

    fn fill_end(&self, a: &mut RainAlert, place: usize, now: u32) {
        if !a.any() || a.start == 0 {
            return;
        }
        a.kind = kind_of(&self.hours, a.start);
        if a.end > 0 {
            return;
        }
        match self.upwind_now(now) {
            Some(Probe::End(end)) if place == HOME && end > a.start.max(now) => {
                a.end = end;
                a.end_source = EndSource::Upwind;
            }
            _ => match hourly_end(&self.hours, a.start) {
                Some(end) => {
                    a.end = end;
                    a.end_source = EndSource::Hourly;
                }
                None => a.end_unknown = !wet_near(&self.hours, a.start),
            },
        }
    }

    fn estimates(&self, a: &RainAlert, now: u32) -> Estimates {
        let mut ends = Estimates::default();
        if !a.any() {
            return ends;
        }
        let mut set = |source: EndSource, end: u32| ends[source as usize] = end;
        let model = &self.places[HOME].model;
        if model.warns() {
            set(EndSource::Nowcast, model.end);
        }
        for (feed, source) in [(&self.open_weather, EndSource::OpenWeather), (&self.tomorrow, EndSource::Tomorrow)] {
            if feed.end_steady && feed.fresh(false, now).is_some() {
                set(source, feed.end);
            }
        }
        if let Some(Probe::End(end)) = self.upwind_now(now) {
            set(EndSource::Upwind, end);
        }
        if a.start > 0 {
            set(EndSource::Hourly, hourly_end(&self.hours, a.start).unwrap_or(0));
            if let Some((low, high)) = a.kind.usual_minutes() {
                set(EndSource::Range, a.start + (low + high) * 30);
            }
        }
        ends
    }

    pub(super) fn publish(&mut self, place: usize, clock: &Clock, out: &mut Actions) {
        let (phone, now) = (place == PHONE, clock.unix);
        let open_weather = Minutes::of(&self.open_weather, phone, now);
        let tomorrow = Minutes::of(&self.tomorrow, phone, now);
        let (mut a, vetoed) = self.merge(place, &open_weather, &tomorrow, now);
        if vetoed && !self.places[place].vetoed {
            let near = self.radar.and_then(|r| r.near_km).map_or("no echo on the tile".into(), |km| {
                format!("nearest echo {km} km, {}moving in", if self.radar_near { "" } else { "not " })
            });
            log!(out, "weather: {}: Open-Meteo alone sees rain, radar dry ({near}): a watch", if phone { "phone" } else { "home" });
        }
        self.places[place].vetoed = vetoed;
        if let Some(since) = self.ends.raining_since().filter(|_| a.raining && !phone) {
            a.start = a.start.min(since);
        }
        self.fill_end(&mut a, place, now);
        if a.any() {
            a.tier = if phone { Tier::of_rain(a.mmh) } else { tier_of(&self.hours, &a) };
        }
        if !phone {
            let estimates = self.estimates(&a, now);
            self.ends.track(&a, estimates, clock, out);
        }
        if self.places[place].rain != a {
            self.places[place].rain = a;
            out.push(Action::Redraw);
        }
    }

    pub(super) fn try_merge(&self, arg: &str, clock: &Clock, out: &mut Actions) {
        let digits = arg.trim_end_matches(|c: char| !c.is_ascii_digit());
        let from = digits.parse::<usize>().unwrap_or(0);
        let has = |letter: char| arg.chars().any(|c| c.eq_ignore_ascii_case(&letter));
        let mmh = if has('l') { 0.6 } else { 4.0 };
        let mut minutes = vec![0.0; 60];
        minutes.iter_mut().skip(from).take(20).for_each(|m| *m = mmh);
        let hour = Hour { fetched: clock.unix, first: clock.unix, mmh: minutes, alerts: vec![] };
        let pretend = |feed, made_up: bool| {
            let real = Minutes::of(feed, false, clock.unix);
            Minutes { hour: if made_up { Some(&hour) } else { real.hour }, end_steady: true, ..real }
        };
        let open_weather = pretend(&self.open_weather, !has('t'));
        let tomorrow = pretend(&self.tomorrow, has('t') || has('b'));
        let (mut a, _) = self.merge(HOME, &open_weather, &tomorrow, clock.unix);
        self.fill_end(&mut a, HOME, clock.unix);
        let state = match a {
            RainAlert { raining: true, .. } => "raining",
            RainAlert { active: true, .. } => "warning",
            RainAlert { watch: true, .. } => "watch",
            _ => "dry",
        };
        log!(
            out,
            "weather: owm-check rain from min {from} at {mmh:.1} mm/h: {state}, start {} end {} ({}, {:?}) {:.1} mm/h | {}",
            clock.text(a.start),
            clock.text(a.end),
            a.end_source.name(),
            a.kind,
            a.mmh,
            a.seen_by_line()
        );
    }
}

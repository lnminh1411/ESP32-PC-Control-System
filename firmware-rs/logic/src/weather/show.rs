//! The morning post for the whole day and the `weather show` lines.

use alloc::{format, string::String, vec::Vec};

use serde_json::Value as Json;
use settings::*;

use super::{
    Conditions, DAILY_CALLS, ForecastHour, HOME, Icon, PHONE, Reply, Request, Surroundings, Weather, forecast_url, read_conditions, read_hours,
    request,
    warn::{BLUE, post},
};
use crate::{Actions, Clock, RainAlert, Value, geo, log, minutely::Feed, save};

const FORECAST_FRESH_MS: u64 = 10 * 60_000;
const DAY_POST_LATE_H: i32 = 5;
const WET_HOUR_MM: f32 = 0.2;

fn wet_spells(hours: &[ForecastHour], clock: &Clock) -> String {
    let mut spells: Vec<(u32, u32, f32, u8)> = Vec::new();
    for hour in hours.iter().filter(|h| h.mm >= WET_HOUR_MM) {
        match spells.last_mut() {
            Some((_, ends, mm, code)) if *ends + 3600 >= hour.ends => (*ends, *mm, *code) = (hour.ends, *mm + hour.mm, hour.code.max(*code)),
            _ => spells.push((hour.ends - 3600, hour.ends, hour.mm, hour.code)),
        }
    }
    if spells.is_empty() {
        return "No rain expected today".into();
    }
    let said = |&(from, to, mm, code): &(u32, u32, f32, u8)| {
        let word = if code >= 95 { Icon::Storm.word() } else { "rain" };
        format!("{} {}-{} ({mm:.1} mm)", word[..1].to_uppercase() + &word[1..], clock.text(from), clock.text(to))
    };
    spells.iter().map(said).collect::<Vec<_>>().join("\n")
}

fn rain_line(r: &RainAlert, clock: &Clock) -> String {
    let tier = r.tier.name();
    match r {
        RainAlert { raining: true, end: 0, .. } => format!("{tier} now"),
        RainAlert { raining: true, .. } => format!("{tier} now, until ~{}", clock.text(r.end)),
        RainAlert { active: true, .. } => format!("{tier} in ~{} min", r.minutes_to_start(clock).unwrap_or(0)),
        RainAlert { watch: true, .. } => {
            let when = if r.start <= clock.unix + 60 { "now".into() } else { format!("from ~{}", clock.text(r.start)) };
            format!("{tier} possible {when} ({} only)", r.seen_by_short())
        }
        _ => "No rain in the next hour and a half".into(),
    }
}

fn detail(error: &str) -> String {
    if error.is_empty() { String::new() } else { format!(" | {error}") }
}

impl Weather {
    fn phone_km(&self, s: &Surroundings) -> f64 {
        self.home.zip(s.phone.fix).map_or(0.0, |(home, fix)| geo::distance_km(home, (fix.lat, fix.lon)))
    }

    pub(super) fn ask_update(&mut self, s: &Surroundings, out: &mut Actions) -> Option<Request> {
        let t = s.clock.local()?;
        let due = (WEATHER_DAY_HOUR..WEATHER_DAY_HOUR + DAY_POST_LATE_H).contains(&t.hour);
        let fresh = self.forecast_ms.is_some_and(|at| s.clock.ms.saturating_sub(at) <= FORECAST_FRESH_MS);
        let slot = t.year as u32 * 10_000 + t.day_of_year * 24;
        if !due || !fresh || self.update_slot == slot {
            return None;
        }
        self.update_slot = slot;
        save(out, "wx", "upd_slot", Value::U32(slot));
        if let Some(place) = self.away.filter(|_| self.calls < DAILY_CALLS) {
            return request(forecast_url(place, true));
        }
        self.post_day(None, s, out);
        None
    }

    pub(super) fn take_update(&mut self, reply: &Reply, s: &Surroundings, out: &mut Actions) {
        let body = self.check("phone update", reply, out);
        if body.is_some() {
            self.succeed("phone update");
            self.calls += 1;
            self.forecast_calls += 1;
        }
        let json = body.and_then(|b| serde_json::from_slice::<Json>(b).ok());
        let there = json.and_then(|json| {
            let hours = read_hours(&json, s.clock.utc_offset_s).unwrap_or_default();
            read_conditions(&json, "where you are", &s.clock).map(|now| (now, hours))
        });
        if there.is_none() {
            log!(out, "weather: day post: phone forecast failed, home instead");
        }
        self.post_day(there, s, out);
    }

    fn post_day(&self, there: Option<(Conditions, Vec<ForecastHour>)>, s: &Surroundings, out: &mut Actions) {
        let away = there.is_some();
        let (w, hours) = match (&there, &self.now) {
            (Some((w, hours)), _) => (w, hours),
            (None, Some(w)) => (w, &self.day_hours),
            (None, None) => return,
        };
        let mut text = format!("{}\u{b0} / {}\u{b0}, now {:.0}\u{b0} {}\nWind {:.0} km/h", w.high, w.low, w.temp, w.icon.word(), w.wind_kmh);
        if let Some(aqi) = w.aqi {
            text += &format!(", AQI {aqi}");
        }
        text += &format!("\n{}", wet_spells(hours, &s.clock));
        let c = &self.cyclone;
        if c.tracked {
            let what = if c.tropical_storm { "Tropical storm" } else { "Typhoon" };
            let when = if c.active { "active".into() } else { format!("expected ~{}", s.clock.text_with_day(c.arrives)) };
            text += &format!("\n{what} {} {when}", c.name);
        }
        for day in w.days.iter().filter(|d| !d.name.is_empty()) {
            text += &format!("\n{}: {}\u{b0} / {}\u{b0}, {}", day.name, day.high, day.low, day.icon.word());
        }
        post(out, if away { "Today's weather where you are" } else { "Today's weather" }.into(), text, BLUE, -1);
        log!(out, "weather: day post sent ({})", if away { "phone" } else { "home" });
    }

    /// One line for the assistant: no place, no coordinates.
    pub fn brief(&self, clock: &Clock) -> String {
        let Some(w) = self.conditions() else { return "unknown".into() };
        format!("{:.0} C, {} | {}", w.temp, w.icon.word(), rain_line(&self.places[HOME].rain, clock))
    }

    fn show_feed(&self, name: &str, feed: &Feed, clock: &Clock, out: &mut Actions) {
        if !feed.enabled() {
            log!(out, "weather: {name}: off (no key)");
            return;
        }
        let hour = feed.last.as_ref();
        let peak = hour.map_or(0.0, |h| h.mmh.iter().copied().fold(0.0, f32::max));
        let state = match hour.map(|h| h.rain(clock.unix, feed.rain_mmh())) {
            None => "no data yet",
            Some(None) => "hour run out",
            Some(Some(r)) if !r.sees => "dry for 60 min",
            Some(Some(r)) if r.now => "raining",
            Some(Some(_)) => "rain within the hour",
        };
        log!(
            out,
            "weather: {name}: {}, last {}: {state}, peak {peak:.1} mm/h, {} alert(s) | {}/{} calls today, {} this hour{}",
            if feed.on_phone { "phone" } else { "home" },
            clock.text(hour.map_or(0, |h| h.fetched)),
            hour.map_or(0, |h| h.alerts.len()),
            feed.calls_today,
            feed.daily_limit(),
            feed.calls_this_hour(clock.unix),
            detail(&feed.error)
        );
    }

    fn show_place(&self, name: &str, place: usize, clock: &Clock, out: &mut Actions) {
        let (p, every) = (&self.places[place], self.places[place].nowcast.every_ms / 60_000);
        let r = &p.rain;
        let state = if r.warns() {
            let end = if r.end > 0 { clock.text(r.end) } else { "12 h+".into() };
            let from = if r.from.is_empty() { "--" } else { r.from };
            let when = if r.raining { "now" } else { "soon" };
            format!("{} {when} ({} to {end}, {:.1} mm/h, from {from})", r.tier.name(), clock.text(r.start), r.mmh)
        } else if r.watch {
            format!("watch, {} possible from {} ({:.1} mm/h, not warned) | {}", r.tier.name(), clock.text(r.start), r.mmh, r.seen_by_line())
        } else if r.dry_km > 0 {
            format!("clear, dry within {} km", r.dry_km)
        } else {
            "clear".into()
        };
        log!(out, "weather: {name}: {state} | every {every} min");
    }

    fn show_phone(&self, s: &Surroundings, out: &mut Actions) {
        let age = s.phone.age_s();
        if !s.phone.enabled {
            log!(out, "weather: phone: off (MQTT_URI empty)");
        } else if s.phone.fix.is_none() {
            log!(out, "weather: phone: waiting for location");
        } else if !s.phone.valid {
            log!(out, "weather: phone: location expired (age {age} s)");
        } else if self.away.is_none() {
            log!(out, "weather: phone: merged with home (dist {:.2} km, age {age} s)", self.phone_km(s));
        } else {
            self.show_place(&format!("phone away ({:.2} km, age {age} s)", self.phone_km(s)), PHONE, &s.clock, out);
        }
    }

    fn show_radar(&self, clock: &Clock, out: &mut Actions) {
        let error = detail(&self.radar_error);
        let Some(r) = self.radar.filter(|_| RADAR_ENABLED != 0) else {
            log!(out, "weather: radar: {}{error}", if RADAR_ENABLED == 0 { "off (RADAR_ENABLED 0)" } else { "no frame yet" });
            return;
        };
        log!(
            out,
            "weather: radar: {}, last {} (frame {}): {}, here {} dBZ on {} px, nearest echo {}{}{error}",
            if self.radar_on_phone { "phone" } else { "home" },
            clock.text(r.fetched),
            clock.text(r.frame),
            if r.raining_here() { "raining" } else { "dry" },
            r.dbz_here.unwrap_or(0),
            r.pixels_here,
            r.near_km.map_or("none on the tile".into(), |km| format!("{km} km")),
            if self.radar_near { " (moving in)" } else { "" }
        );
    }

    fn show_storms(&self, clock: &Clock, out: &mut Actions) {
        let (Some(home), false) = (self.home, self.tracks.is_empty()) else {
            log!(out, "weather: cyclones: none near");
            return;
        };
        for track in &self.tracks {
            let c = track.judge(home, clock.unix);
            let threat = if c.active {
                "TYPHOON HERE".into()
            } else if c.tracked {
                clock.text_with_day(c.arrives)
            } else {
                "not a typhoon threat".into()
            };
            let shown = if c.tracked && self.cyclone.name == track.name { " (shown)" } else { "" };
            log!(
                out,
                "weather: cyclone {}{shown}: {} km now, closest {} km, peak {} km/h, {threat}",
                track.name,
                c.km,
                c.closest_km,
                c.wind_kmh
            );
        }
    }

    pub(super) fn show(&self, s: &Surroundings, out: &mut Actions) {
        let clock = &s.clock;
        match self.conditions() {
            Some(w) => log!(
                out,
                "weather: {} {:.1} C ({}/{}) wind {:.0} km/h from {} deg, AQI {} | {}",
                w.place,
                w.temp,
                w.high,
                w.low,
                w.wind_kmh,
                w.wind_from_deg,
                w.aqi.unwrap_or(-1),
                w.icon.word()
            ),
            None => {
                let why = match (s.net_up, self.home) {
                    (false, _) => "needs Wi-Fi",
                    (true, None) => "no home set",
                    _ => "fetching",
                };
                log!(out, "weather: {} (no forecast data yet; {why})", self.home_name);
            }
        }
        if !self.failed.is_empty() {
            log!(out, "weather: last error: {}", self.last_error);
        }
        self.show_place("home", HOME, clock, out);
        self.show_phone(s, out);
        self.show_feed("OpenWeather", &self.open_weather, clock, out);
        self.show_feed("Tomorrow.io", &self.tomorrow, clock, out);
        self.show_radar(clock, out);
        let [home, phone] = [HOME, PHONE].map(|p| self.places[p].rain.seen_by_short());
        log!(out, "weather: rain seen by: home {home}, phone {phone}");
        let rain = &self.places[HOME].rain;
        if rain.any() {
            let beyond = if self.upwind_beyond(clock.unix) { " | upwind: rain 2 h+ upstream" } else { "" };
            log!(out, "weather: end estimates: {} | used: {}{beyond}", self.ends.show_now(clock), rain.end_source.name());
        }
        self.ends.show(out);
        self.show_storms(clock, out);
        log!(
            out,
            "weather: budget: {}/{DAILY_CALLS} calls today (home: {}, phone: {}, forecast: {})",
            self.calls,
            self.places[HOME].calls,
            self.places[PHONE].calls,
            self.forecast_calls
        );
    }
}


//! Rain and storm posts: when one goes out, when it rings, and when it is cleared.

use alloc::{format, string::String, vec::Vec};

use settings::*;

use super::{HOME, PHONE, Surroundings, Weather};
use crate::{
    Action, Actions, Channel, Clock, RainAlert, Tier, Value, log, save,
    time::long_duration,
};

const YELLOW: u32 = 0xF1C40F;
pub(super) const RED: u32 = 0xE74C3C;
const GREEN: u32 = 0x2ECC71;
pub(super) const BLUE: u32 = 0x3498DB;

const SHIFT_S: u32 = 20 * 60;
const FOLLOW_GAP_S: u32 = 30 * 60;
const CLEAR_S: u32 = 20 * 60;
const SAVED_FOR_S: u32 = 3 * 3600;
const SAVE_BYTES: usize = 96;
const RAIN_BYTES: usize = 20;
const NAME_BYTES: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct RainWarn {
    tier: Tier,
    raining: bool,
    urgent: bool,
    start: u32,
    end: u32,
    followed: u32,
    quiet_since: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct StormWarn {
    event: u32,
    name: String,
    tropical_storm: bool,
    advisory: u32,
    near_at: u32,
    near_arrival: u32,
    here_at: u32,
    warned: bool,
    here: bool,
    near: bool,
    imminent: bool,
}

fn follow_priority(priority: i32, clock: &Clock) -> i32 {
    if priority >= 0 && clock.hours_between(22, 6) { -1 } else { priority.min(0) }
}

pub(super) fn post(out: &mut Actions, title: String, text: String, color: u32, priority: i32) {
    out.push(Action::Post { channel: Channel::Weather, title, text, color, priority });
}

fn post_warning(out: &mut Actions, title: String, text: String, color: u32, priority: i32) {
    let how = match priority {
        ..0 => " (quiet)",
        0 => " (no ring)",
        _ => "",
    };
    log!(out, "weather: warning posted: {title}{how}");
    post(out, title, text, color, priority);
}

impl RainWarn {
    fn is_out(&self) -> bool {
        self.tier != Tier::None
    }

    fn follow_up(&mut self, moved: bool, now: u32) -> bool {
        let due = moved && now.saturating_sub(self.followed) >= FOLLOW_GAP_S;
        if due {
            self.followed = now;
        }
        due
    }

    fn update(&mut self, a: &RainAlert, place: &str, priority: i32, clock: &Clock, out: &mut Actions) {
        let now = clock.unix;
        if a.any() {
            self.quiet_since = 0;
        } else if self.quiet_since == 0 {
            self.quiet_since = now;
        }
        let (tier, length, seen) = (a.tier.name(), a.length_line(clock), a.seen_by_line());
        if a.active {
            let eta = a.minutes_to_start(clock).unwrap_or(0);
            let urgent = eta <= WEATHER_RAIN_URGENT_MIN as u32;
            let rings = !self.is_out() || self.raining || a.tier > self.tier || (urgent && !self.urgent);
            let moved = a.start > 0 && self.start > 0 && a.start.abs_diff(self.start) >= SHIFT_S;
            if !rings && !self.follow_up(moved, now) {
                return;
            }
            let from = if a.from.is_empty() { String::new() } else { format!(", moving in from {}", a.from) };
            let color = if urgent { RED } else { YELLOW };
            let priority = if rings { priority } else { follow_priority(priority, clock) };
            post_warning(out, format!("{tier} in ~{eta} min | {place}"), format!("{length}\n{:.1} mm/h{from}\n{seen}", a.mmh), color, priority);
            self.tier = a.tier;
            self.raining = false;
            self.urgent = urgent;
            self.start = a.start;
        } else if a.raining {
            let rings = !self.raining || a.tier > self.tier;
            let moved = (a.end == 0) != (self.end == 0) || a.end.abs_diff(self.end) >= SHIFT_S;
            if !rings && !self.follow_up(moved, now) {
                return;
            }
            let priority = if rings { priority } else { follow_priority(priority, clock) };
            post_warning(out, format!("{tier} now | {place}"), format!("{length}\n{:.1} mm/h\n{seen}", a.mmh), RED, priority);
            self.tier = a.tier;
            self.raining = true;
            self.end = a.end;
        } else if self.is_out() && self.quiet_since > 0 && now.saturating_sub(self.quiet_since) >= CLEAR_S {
            let text = if self.raining { "The rain is over." } else { "The rain is no longer expected." };
            post(out, format!("Weather Warning Cleared | {place}"), text.into(), GREEN, follow_priority(priority, clock));
            log!(out, "weather: warning cleared ({place})");
            *self = Self::default();
        }
    }

    fn write(&self, blob: &mut Vec<u8>) {
        blob.extend([self.tier as u8, self.raining.into(), self.urgent.into(), 0]);
        for word in [self.start, self.end, self.followed, self.quiet_since] {
            blob.extend(word.to_le_bytes());
        }
    }

    fn read(b: &[u8]) -> Self {
        Self {
            tier: Tier::from_byte(b[0]),
            raining: b[1] != 0,
            urgent: b[2] != 0,
            start: word(b, 4),
            end: word(b, 8),
            followed: word(b, 12),
            quiet_since: word(b, 16),
        }
    }
}

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

impl StormWarn {
    fn write(&self, blob: &mut Vec<u8>) {
        blob.extend(self.event.to_le_bytes());
        let mut name = [0; NAME_BYTES];
        for (to, from) in name[..NAME_BYTES - 1].iter_mut().zip(self.name.bytes()) {
            *to = from;
        }
        blob.extend(name);
        blob.extend([self.tropical_storm.into(), 0, 0, 0]);
        for word in [self.advisory, self.near_at, self.near_arrival, self.here_at] {
            blob.extend(word.to_le_bytes());
        }
        blob.extend([self.warned, self.here, self.near, self.imminent].map(u8::from));
    }

    fn read(b: &[u8]) -> Self {
        let name = b[4..4 + NAME_BYTES].split(|&c| c == 0).next().unwrap_or_default();
        Self {
            event: word(b, 0),
            name: String::from_utf8_lossy(name).into_owned(),
            tropical_storm: b[24] != 0,
            advisory: word(b, 28),
            near_at: word(b, 32),
            near_arrival: word(b, 36),
            here_at: word(b, 40),
            warned: b[44] != 0,
            here: b[45] != 0,
            near: b[46] != 0,
            imminent: b[47] != 0,
        }
    }
}

impl Weather {
    pub(super) fn post_test_alert(&self, out: &mut Actions) {
        let text = "Rain at your location in ~25 min (2.5 mm/h, from NW) [TEST]";
        post(out, "Rain soon where you are".into(), text.into(), BLUE, WEATHER_ALERT_PRIO);
        log!(out, "weather: test-alert sent");
    }

    fn save_warns(&self, clock: &Clock, out: &mut Actions) {
        let mut blob = Vec::with_capacity(SAVE_BYTES);
        blob.extend((SAVE_BYTES as u32).to_le_bytes());
        blob.extend(clock.unix.to_le_bytes());
        for warn in &self.rain_warns {
            warn.write(&mut blob);
        }
        self.storm_warn.write(&mut blob);
        save(out, "wx", "warn", Value::Blob(blob));
    }

    fn restore_warns(&mut self, clock: &Clock, out: &mut Actions) {
        let saved = self.warns_loaded.take().filter(|b| b.len() == SAVE_BYTES && word(b, 0) == SAVE_BYTES as u32);
        let Some(b) = saved.filter(|b| clock.unix.wrapping_sub(word(b, 4)) <= SAVED_FOR_S) else { return };
        self.rain_warns = [RainWarn::read(&b[8..]), RainWarn::read(&b[8 + RAIN_BYTES..])];
        self.storm_warn = StormWarn::read(&b[8 + 2 * RAIN_BYTES..]);
        if self.rain_warns.iter().any(RainWarn::is_out) || self.storm_warn.warned {
            log!(out, "weather: warnings out before the restart kept (no second post)");
        }
    }

    pub(super) fn send_warnings(&mut self, s: &Surroundings, judge: bool, out: &mut Actions) {
        if !s.clock.is_set() {
            return;
        }
        self.restore_warns(&s.clock, out);
        let before = (self.rain_warns, self.storm_warn.clone());
        if judge {
            self.judge_storms(&s.clock, out);
        }
        self.warn_of_rain(&s.clock, out);
        if before != (self.rain_warns, self.storm_warn.clone()) {
            self.save_warns(&s.clock, out);
        }
    }

    fn warn_of_rain(&mut self, clock: &Clock, out: &mut Actions) {
        let away = self.away.is_some();
        if away {
            self.rain_warns[PHONE].update(&self.places[PHONE].rain, "where you are", WEATHER_ALERT_PRIO, clock, out);
        } else {
            self.rain_warns[PHONE] = RainWarn::default();
        }
        if core::mem::replace(&mut self.was_away, away) && !away && self.rain_warns[HOME].is_out() {
            self.rain_warns[HOME] = RainWarn::default();
        }
        if !self.cyclone.active {
            let priority = if away { -1 } else { WEATHER_ALERT_PRIO };
            self.rain_warns[HOME].update(&self.places[HOME].rain, &self.home_name, priority, clock, out);
        }
    }

    fn judge_storms(&mut self, clock: &Clock, out: &mut Actions) {
        let Some(home) = self.home else { return };
        let judged = self.tracks.iter().map(|t| (t.judge(home, clock.unix), t)).filter(|(c, _)| c.tracked);
        let worst = judged.min_by_key(|(c, _)| (!c.active, c.arrives));
        let (cyclone, track) = worst.map_or_else(Default::default, |(c, t)| (c, Some(t)));
        if (cyclone.tracked, cyclone.active) != (self.cyclone.tracked, self.cyclone.active) {
            out.push(Action::Redraw);
        }
        self.cyclone = cyclone;
        let (c, warn, home, now) = (&self.cyclone, &mut self.storm_warn, &self.home_name, clock.unix);
        let quiet = follow_priority(0, clock);
        let Some(track) = track else {
            if warn.warned {
                let what = if warn.tropical_storm { "Tropical storm" } else { "Typhoon" };
                let how = if warn.here { "has passed" } else { "is no longer heading here" };
                post(out, format!("Weather Warning Cleared | {home}"), format!("{what} {} {how}.", warn.name), GREEN, quiet);
                log!(out, "weather: storm {} cleared", warn.name);
                *warn = StormWarn::default();
            }
            return;
        };
        if warn.event != track.event {
            *warn = StormWarn { event: track.event, name: track.name.clone(), ..Default::default() };
        }
        warn.tropical_storm = c.tropical_storm;
        let ring = if c.tropical_storm { quiet } else { WEATHER_ALERT_PRIO };
        let kind = c.kind();
        if c.active {
            if warn.here && now.saturating_sub(warn.here_at) < 3600 {
                return;
            }
            let text = format!("Centre ~{} km away, peak wind {} km/h", c.km, c.wind_kmh);
            post(out, format!("{kind} {} Active | {home}", c.name), text, RED, if warn.here { quiet } else { ring });
            warn.here = true;
            warn.here_at = now;
        } else {
            let left = c.arrives.saturating_sub(now);
            let (when, clock_text) = (long_duration(left.into()), clock.text_with_day(c.arrives));
            if left <= WEATHER_TYPHOON_NEAR_S as u32 {
                let imminent = left <= WEATHER_TYPHOON_IMMINENT_S as u32;
                let rings = !warn.near || (imminent && !warn.imminent);
                let moved = c.arrives.abs_diff(warn.near_arrival) >= 30 * 60;
                if !rings && !moved && now.saturating_sub(warn.near_at) < 30 * 60 {
                    return;
                }
                let text = format!("Arrives ~{clock_text}, closest ~{} km\nPeak wind {} km/h", c.closest_km, c.wind_kmh);
                let color = if imminent { RED } else { YELLOW };
                post(out, format!("{kind} {} in ~{when} | {home}", c.name), text, color, if rings { ring } else { quiet });
                warn.near = true;
                warn.imminent |= imminent;
                warn.near_at = now;
                warn.near_arrival = c.arrives;
            } else {
                if warn.advisory == track.advisory {
                    return;
                }
                let title = format!("{kind} {} heading for {home}", c.name);
                let text = format!(
                    "Arrives ~{clock_text} (in ~{when}), closest ~{} km\nPeak wind {} km/h (GDACS advisory {})",
                    c.closest_km, c.wind_kmh, track.advisory
                );
                log!(out, "weather: {title}");
                post(out, title, text, YELLOW, if warn.warned { quiet } else { ring });
                warn.advisory = track.advisory;
            }
        }
        warn.warned = true;
    }
}

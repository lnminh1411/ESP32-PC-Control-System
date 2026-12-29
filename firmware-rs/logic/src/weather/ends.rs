//! How far off each source's first guess of a rain's end was.

use alloc::{format, string::String, vec::Vec};

use crate::{Actions, Clock, EndSource, RainAlert, Value, log, rain::END_NAMES, save};

const SETTLED_DRY_S: u32 = 10 * 60;
const STAT_BYTES: usize = 16;

pub(super) type Estimates = [u32; EndSource::COUNT];

#[derive(Clone, Copy, Default)]
struct Stat {
    rains: u16,
    off: i32,
    late: i32,
    ahead: i32,
}

#[derive(Default)]
struct Rain {
    since: Option<u32>,
    dry: Option<u32>,
    guesses: [Option<(u32, u32)>; EndSource::COUNT],
}

pub(super) struct Ends {
    stats: [Stat; EndSource::COUNT],
    now: Estimates,
    rain: Option<Rain>,
    last: String,
}

impl Ends {
    pub(super) fn load(saved: Option<Vec<u8>>) -> Self {
        let mut stats = [Stat::default(); EndSource::COUNT];
        let bytes = saved.filter(|b| b.len().is_multiple_of(STAT_BYTES)).unwrap_or_default();
        for (stat, b) in stats.iter_mut().zip(bytes.as_chunks::<STAT_BYTES>().0) {
            let word = |at: usize| i32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
            *stat = Stat { rains: u16::from_le_bytes([b[0], b[1]]), off: word(4), late: word(8), ahead: word(12) };
        }
        Self { stats, now: Default::default(), rain: None, last: String::new() }
    }

    fn save(&self, out: &mut Actions) {
        let words = self.stats.iter().flat_map(|s| [i32::from(s.rains), s.off, s.late, s.ahead]);
        save(out, "wx", "endst", Value::Blob(words.flat_map(i32::to_le_bytes).collect()));
    }

    pub(super) fn clear(&mut self, out: &mut Actions) {
        self.stats = Default::default();
        self.save(out);
    }

    pub(super) fn raining_since(&self) -> Option<u32> {
        self.rain.as_ref()?.since
    }

    pub(super) fn track(&mut self, alert: &RainAlert, estimates: Estimates, clock: &Clock, out: &mut Actions) {
        self.now = estimates;
        if !clock.is_set() {
            return;
        }
        let now = clock.unix;
        let wet = alert.raining || (alert.watch && alert.start > 0 && alert.start <= now);
        if self.rain.is_none() && !alert.any() {
            return;
        }
        let rain = self.rain.get_or_insert_default();
        if alert.any() {
            for (guess, &end) in rain.guesses.iter_mut().zip(&estimates) {
                if guess.is_none() && end > now {
                    *guess = Some((end, now));
                }
            }
        }
        if wet {
            rain.since.get_or_insert(now);
            rain.dry = None;
            return;
        }
        let Some(since) = rain.since else {
            if !alert.any() {
                self.rain = None;
            }
            return;
        };
        let dry = *rain.dry.get_or_insert(now);
        if now.saturating_sub(dry) < SETTLED_DRY_S {
            return;
        }
        let mut line = String::new();
        for ((stat, guess), name) in self.stats.iter_mut().zip(&rain.guesses).zip(END_NAMES) {
            let Some((end, at)) = *guess else { continue };
            let late = ((i64::from(end) - i64::from(dry)) / 60) as i32;
            if stat.rains < 60_000 {
                stat.rains += 1;
                stat.off += late.abs();
                stat.late += late;
                stat.ahead += (dry.saturating_sub(at) / 60) as i32;
            }
            line += &format!("{}{name} {late:+}", if line.is_empty() { "" } else { ", " });
        }
        self.rain = None;
        self.save(out);
        let guesses = if line.is_empty() { "none" } else { &line };
        self.last = format!("{}-{}, first end guesses off by (min): {guesses}", clock.text(since), clock.text(dry));
        log!(out, "weather: rain over: {}", self.last);
    }

    pub(super) fn show_now(&self, clock: &Clock) -> String {
        let each = END_NAMES.iter().zip(self.now).skip(1);
        each.map(|(name, end)| format!("{name} {}", clock.text(end))).collect::<Vec<_>>().join(", ")
    }

    pub(super) fn show(&self, out: &mut Actions) {
        for (stat, name) in self.stats.iter().zip(END_NAMES).filter(|(s, _)| s.rains > 0) {
            let n = i32::from(stat.rains);
            log!(
                out,
                "weather: end accuracy {name}: {n} rain(s), off by ~{} min (bias {:+}), guessed ~{} min ahead",
                stat.off / n,
                stat.late / n,
                stat.ahead / n
            );
        }
        if self.stats.iter().all(|s| s.rains == 0) {
            log!(out, "weather: end accuracy: no rain scored yet");
        }
        if !self.last.is_empty() {
            log!(out, "weather: last rain {}", self.last);
        }
    }
}

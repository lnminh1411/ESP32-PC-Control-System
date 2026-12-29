//! The next hour of rain minute by minute, from OpenWeather and Tomorrow.io, with their call budgets.

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

use serde_json::Value as Json;
use settings::*;

use crate::{Actions, Clock, Reply, Saved, Value, save, time::parse_stamp};

const MINUTES: usize = 60;
const TOMORROW_CALLS_PER_HOUR: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Provider {
    OpenWeather,
    Tomorrow,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Hour {
    pub(crate) fetched: u32,
    pub(crate) first: u32,
    pub(crate) mmh: Vec<f32>,
    pub(crate) alerts: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct HourRain {
    pub(crate) sees: bool,
    pub(crate) now: bool,
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) peak: f32,
    pub(crate) run: u32,
    pub(crate) covers_until: u32,
}

impl Hour {
    pub(crate) fn covers_until(&self) -> u32 {
        self.first + self.mmh.len() as u32 * 60
    }

    pub(crate) fn rain(&self, now: u32, from_mmh: f32) -> Option<HourRain> {
        let skip = (now.saturating_sub(self.first) / 60) as usize;
        if skip >= self.mmh.len() {
            return None;
        }
        let mut rain = HourRain { covers_until: self.covers_until(), ..Default::default() };
        let (mut span, mut run) = (None, 0);
        for (minute, &mmh) in self.mmh.iter().enumerate().skip(skip) {
            if mmh < from_mmh {
                run = 0;
                continue;
            }
            span = Some((span.map_or(minute, |(first, _)| first), minute));
            run += 1;
            rain.run = rain.run.max(run);
            rain.peak = rain.peak.max(mmh);
        }
        if let Some((first, last)) = span {
            rain.sees = true;
            rain.now = first == skip;
            rain.start = if rain.now { now } else { self.first + first as u32 * 60 };
            if last + 10 < self.mmh.len() {
                rain.end = self.first + (last as u32 + 1) * 60;
            }
        }
        Some(rain)
    }
}

pub(crate) struct WeatherAlert {
    pub(crate) event: String,
    pub(crate) sender: String,
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) text: String,
}

pub(crate) struct Feed {
    provider: Provider,
    day: u32,
    pub(crate) calls_today: u32,
    hour: u32,
    calls_hour: u32,
    paused_until: u32,
    pub(crate) error: String,
    answers: u32,
    blanks: u32,
    pub(crate) last: Option<Hour>,
    pub(crate) on_phone: bool,
    pub(crate) wet_polls: u32,
    pub(crate) end: u32,
    pub(crate) end_steady: bool,
    pub(crate) failed: u32,
    pub(crate) polled_ms: Option<u64>,
    pub(crate) tried_phone: Option<bool>,
    pub(crate) retried: bool,
    pub(crate) retry_at: Option<u64>,
}

impl Feed {
    pub(crate) fn load(provider: Provider, saved: &mut dyn Saved) -> Self {
        let keys = keys(provider);
        let mut read = |key: Option<&str>| key.and_then(|k| saved.u32("wx", k)).unwrap_or(0);
        Self {
            provider,
            day: read(Some(keys[0])),
            calls_today: read(Some(keys[1])),
            hour: read(keys.get(2).copied()),
            calls_hour: read(keys.get(3).copied()),
            paused_until: 0,
            error: String::new(),
            answers: 0,
            blanks: 0,
            last: None,
            on_phone: false,
            wet_polls: 0,
            end: 0,
            end_steady: false,
            failed: 0,
            polled_ms: None,
            tried_phone: None,
            retried: false,
            retry_at: None,
        }
    }

    pub(crate) fn save(&self, out: &mut Actions) {
        for (key, value) in keys(self.provider).iter().zip([self.day, self.calls_today, self.hour, self.calls_hour]) {
            save(out, "wx", key, Value::U32(value));
        }
    }

    fn key(&self) -> &'static str {
        match self.provider {
            Provider::OpenWeather => OWM_API_KEY,
            Provider::Tomorrow => TOMORROW_API_KEY,
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        crate::is_set(self.key())
    }

    pub(crate) fn rain_mmh(&self) -> f32 {
        match self.provider {
            Provider::OpenWeather => OWM_RAIN_MMH,
            Provider::Tomorrow => TOMORROW_RAIN_MMH,
        }
    }

    pub(crate) fn daily_limit(&self) -> u32 {
        (match self.provider {
            Provider::OpenWeather => OWM_CALLS_PER_DAY,
            Provider::Tomorrow => TOMORROW_CALLS_PER_DAY,
        }) as u32
    }

    pub(crate) fn may_call(&mut self, clock: &Clock, out: &mut Actions) -> bool {
        if !self.enabled() || !clock.is_set() {
            return false;
        }
        let now = clock.unix;
        if now / 3600 != self.hour {
            self.hour = now / 3600;
            self.calls_hour = 0;
        }
        if now / 86400 != self.day {
            self.day = now / 86400;
            self.calls_today = 0;
            self.save(out);
        }
        let limit = self.daily_limit();
        let head_start = if self.provider == Provider::OpenWeather { 60 } else { 30 };
        let share = (u64::from(limit) * u64::from(now % 86400) / 86400) as u32 + head_start;
        now >= self.paused_until
            && self.calls_today < limit.min(share)
            && (self.provider == Provider::OpenWeather || self.calls_hour < TOMORROW_CALLS_PER_HOUR)
    }

    pub(crate) fn hour_url(&self, place: (f64, f64)) -> String {
        let (lat, lon) = place;
        match self.provider {
            Provider::OpenWeather => {
                format!("https://api.openweathermap.org/data/4.0/onecall/timeline/1min?lat={lat:.4}&lon={lon:.4}&appid={}", self.key())
            }
            Provider::Tomorrow => format!(
                "https://api.tomorrow.io/v4/timelines?location={lat:.4},{lon:.4}&fields=precipitationIntensity&timesteps=1m&startTime=now&endTime=nowPlus1h&units=metric&apikey={}",
                self.key()
            ),
        }
    }

    pub(crate) fn alert_url(&self, id: &str) -> String {
        format!("https://api.openweathermap.org/data/4.0/onecall/alert/{id}?appid={}", self.key())
    }

    pub(crate) fn accept(&mut self, reply: &Reply, clock: &Clock, out: &mut Actions) -> bool {
        if reply.status == 0 {
            self.error = reply.error.to_string();
            return false;
        }
        self.calls_today += 1;
        self.calls_hour += 1;
        let every = if self.provider == Provider::OpenWeather { 10 } else { 5 };
        if self.calls_today.is_multiple_of(every) {
            self.save(out);
        }
        let pause = match reply.status {
            401 => 30,
            429 => 15,
            _ => 0,
        };
        if pause > 0 {
            self.paused_until = clock.unix + pause * 60;
        }
        self.error = match reply.status {
            401 => "key rejected (401)".into(),
            429 => "rate limited (429)".into(),
            200..=299 if !reply.body.is_empty() => String::new(),
            status => format!("HTTP {status}"),
        };
        self.error.is_empty()
    }

    pub(crate) fn parse_hour(&mut self, body: &[u8], clock: &Clock) -> Option<Hour> {
        self.answers += 1;
        let json: Json = serde_json::from_slice(body).unwrap_or_default();
        let hour = match self.provider {
            Provider::OpenWeather => open_weather_hour(&json, clock.unix),
            Provider::Tomorrow => tomorrow_hour(&json, clock.unix),
        };
        if hour.is_none() {
            self.blanks += 1;
            let why = match (&json, json["message"].as_str()) {
                (Json::Null, _) => "not JSON (cut short?)",
                (_, Some(message)) => message,
                _ => "no minutes in it",
            };
            self.error = format!("no minutes in the answer ({} bytes, {why:.60}; {} of {} since boot)", body.len(), self.blanks, self.answers);
        }
        hour
    }

    pub(crate) fn take_hour(&mut self, hour: Hour, phone: bool, now: u32) {
        let moved = phone != self.on_phone;
        let rain = hour.rain(now, self.rain_mmh()).filter(|r| r.sees);
        self.wet_polls = match rain {
            None => 0,
            Some(_) if moved => 1,
            Some(_) => self.wet_polls + 1,
        };
        let before = if moved { 0 } else { self.end };
        self.end = rain.map_or(0, |r| r.end);
        self.end_steady = self.end > 0 && before > 0 && self.end.abs_diff(before) <= 5 * 60;
        self.last = Some(hour);
        self.on_phone = phone;
        self.retried = false;
    }

    pub(crate) fn fresh(&self, phone: bool, now: u32) -> Option<&Hour> {
        let hour = self.last.as_ref().filter(|_| self.on_phone == phone)?;
        let age = now.saturating_sub(hour.fetched);
        let good = match self.provider {
            Provider::Tomorrow => age < 8 * 60,
            Provider::OpenWeather => {
                age < 5 * 60 || (self.failed > hour.fetched && age < 15 * 60 && hour.covers_until() > now + 30 * 60)
            }
        };
        good.then_some(hour)
    }

    pub(crate) fn calls_this_hour(&self, now: u32) -> u32 {
        if self.hour == now / 3600 { self.calls_hour } else { 0 }
    }
}

fn keys(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::OpenWeather => &["o_day", "o_calls"],
        Provider::Tomorrow => &["t_day", "t_calls", "t_hour", "t_hcalls"],
    }
}

fn is_safe_id(id: &&str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn open_weather_hour(json: &Json, now: u32) -> Option<Hour> {
    let minutes = json["data"].as_array().filter(|d| !d.is_empty())?;
    let alerts = minutes[0]["alerts"].as_array().into_iter().flatten().filter_map(Json::as_str).filter(is_safe_id);
    Some(Hour {
        fetched: now,
        first: minutes[0]["dt"].as_f64().map_or(now, |t| t as u32),
        mmh: minutes.iter().take(MINUTES).map(|m| m["precipitation"].as_f64().unwrap_or(0.0) as f32).collect(),
        alerts: alerts.take(4).map(String::from).collect(),
    })
}

fn tomorrow_hour(json: &Json, now: u32) -> Option<Hour> {
    let minutes = json["data"]["timelines"][0]["intervals"].as_array().filter(|d| !d.is_empty())?;
    Some(Hour {
        fetched: now,
        first: parse_stamp(minutes[0]["startTime"].as_str()?)? as u32,
        mmh: minutes.iter().take(MINUTES).map(|m| m["values"]["precipitationIntensity"].as_f64().unwrap_or(0.0) as f32).collect(),
        alerts: Vec::new(),
    })
}

pub(crate) fn parse_alert(body: &[u8]) -> Option<WeatherAlert> {
    let json: Json = serde_json::from_slice(body).ok()?;
    let alert = match &json["data"] {
        Json::Array(list) => list.first()?,
        Json::Null => &json,
        data => data,
    };
    let text = |value: &Json, limit: usize| value.as_str().unwrap_or("").chars().take(limit).collect::<String>();
    let description = match &alert["description"] {
        Json::Array(list) => list.first().map_or(&Json::Null, |d| &d["description"]),
        plain => plain,
    };
    Some(WeatherAlert {
        event: Some(text(&alert["event"], 60)).filter(|e| !e.is_empty())?,
        sender: text(&alert["sender_name"], 48),
        start: alert["start"].as_f64().unwrap_or(0.0) as u32,
        end: alert["end"].as_f64().unwrap_or(0.0) as u32,
        text: text(description, 200),
    })
}

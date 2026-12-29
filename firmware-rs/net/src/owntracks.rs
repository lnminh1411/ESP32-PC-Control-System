//! Where the phone is: sealed OwnTracks messages in, settled positions and location requests out.

use crate::mqtt::{MESSAGE_MAX, Publish};
use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use crypto_secretbox::{KeyInit, XSalsa20Poly1305, aead::Aead};
use serde_json::{Value, json};

const NONCE: usize = 24;
const TAG: usize = 16;
const ASK_GAP_MS: u64 = 60_000;
const DEPTH_MAX: i32 = 8;

pub struct Rules {
    pub secret: &'static str,
    pub settle_ms: u64,
    pub settle_max_ms: u64,
    pub replay_s: i64,
    pub max_age_s: i64,
    pub ask_after_s: i64,
    pub home_km: f64,
    pub away_km: f64,
    pub switch_acc_m: u32,
    pub presence_away_km: f64,
}

pub const RULES: Rules = Rules {
    secret: settings::OWNTRACKS_SECRET,
    settle_ms: settings::OWNTRACKS_SETTLE_S as u64 * 1000,
    settle_max_ms: settings::OWNTRACKS_SETTLE_MAX_S as u64 * 1000,
    replay_s: settings::OWNTRACKS_REPLAY_S as i64,
    max_age_s: settings::OWNTRACKS_MAX_AGE_S as i64,
    ask_after_s: settings::OWNTRACKS_ASK_AFTER_S as i64,
    home_km: settings::OWNTRACKS_HOME_KM as f64,
    away_km: settings::OWNTRACKS_AWAY_KM as f64,
    switch_acc_m: settings::OWNTRACKS_SWITCH_ACC_M as u32,
    presence_away_km: settings::PRESENCE_AWAY_KM as f64,
};

pub fn enabled() -> bool {
    !settings::MQTT_URI.is_empty()
}

pub fn topic() -> &'static str {
    if settings::OWNTRACKS_TOPIC.is_empty() { "owntracks/#" } else { settings::OWNTRACKS_TOPIC }
}

#[derive(Clone, Copy)]
pub struct Now {
    pub ms: u64,
    pub unix_s: Option<i64>,
    pub nonce: [u8; NONCE],
}

#[derive(Clone, Copy)]
struct Fix {
    lat: f64,
    lon: f64,
    taken_s: u32,
    accuracy_m: u32,
    arrived_ms: u64,
    lag_s: Option<i64>,
    network: Option<char>,
    trigger: Option<char>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Position {
    pub lat: f64,
    pub lon: f64,
    pub taken_s: u32,
    pub accuracy_m: u32,
    pub age_s: i64,
    pub valid: bool,
    pub replay: bool,
}

#[derive(Default, Debug)]
pub struct Out {
    pub log: Vec<String>,
    pub publish: Option<Publish>,
}

struct Burst {
    newest: Fix,
    first_ms: u64,
    count: u32,
}

pub struct Tracker {
    rules: Rules,
    current: Option<Fix>,
    burst: Option<Burst>,
    phone_topic: String,
    connected: bool,
    asked_ms: Option<u64>,
    request_on_broker: bool,
    told_unsealed: bool,
    at_home: bool,
}

pub fn distance_km(from: (f64, f64), to: (f64, f64)) -> f64 {
    let (lat1, lat2) = (from.0.to_radians(), to.0.to_radians());
    let half_lat = libm::sin((lat2 - lat1) / 2.0);
    let half_lon = libm::sin((to.1 - from.1).to_radians() / 2.0);
    let a = half_lat * half_lat + libm::cos(lat1) * libm::cos(lat2) * half_lon * half_lon;
    6371.0 * 2.0 * libm::atan2(libm::sqrt(a), libm::sqrt(1.0 - a))
}

fn cipher(secret: &str) -> XSalsa20Poly1305 {
    let mut key = [0; 32];
    let used = secret.len().min(32);
    key[..used].copy_from_slice(&secret.as_bytes()[..used]);
    XSalsa20Poly1305::new(&key.into())
}

fn open(secret: &str, data: &str) -> Option<Vec<u8>> {
    let raw = (data.len() <= MESSAGE_MAX).then(|| STANDARD.decode(data).ok())??;
    let (nonce, sealed) = raw.split_first_chunk::<NONCE>().filter(|(_, sealed)| sealed.len() > TAG)?;
    cipher(secret).decrypt(nonce.into(), sealed).ok()
}

fn seal(secret: &str, plain: &str, nonce: [u8; NONCE]) -> Option<String> {
    let mut raw = Vec::from(nonce);
    raw.extend(cipher(secret).encrypt(&nonce.into(), plain.as_bytes()).ok()?);
    Some(format!("{{\"_type\":\"encrypted\",\"data\":\"{}\"}}", STANDARD.encode(raw)))
}

fn parse(json: &[u8]) -> Option<Value> {
    let (mut depth, mut quoted, mut escaped) = (0_i32, false, false);
    for byte in json {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'{' | b'[' if !quoted => depth += 1,
            b'}' | b']' if !quoted => depth -= 1,
            _ => {}
        }
        if depth > DEPTH_MAX {
            return None;
        }
    }
    serde_json::from_slice(json).ok()
}

fn network_name(network: Option<char>) -> &'static str {
    match network {
        Some('w') => "Wi-Fi",
        Some('m') => "mobile data",
        Some('o') => "offline",
        _ => "conn not given",
    }
}

fn trigger_name(trigger: Option<char>) -> &'static str {
    match trigger {
        None => "moved",
        Some('p') => "ping",
        Some('c') => "region",
        Some('b') => "beacon",
        Some('r') => "asked by the board",
        Some('u') => "sent by hand",
        Some('t') => "timer",
        Some('v') => "visit",
        _ => "other trigger",
    }
}

impl Fix {
    fn lag_s(&self, now: Now) -> Option<i64> {
        let since_arrival = (now.ms - self.arrived_ms) as i64 / 1000;
        self.lag_s.or_else(|| now.unix_s.map(|unix| (unix - since_arrival - self.taken_s as i64).max(0)))
    }

    fn is_replay(&self, now: Now, rules: &Rules) -> bool {
        self.lag_s(now).is_none_or(|lag| lag >= rules.replay_s)
    }

    fn age_s(&self, now: Now) -> i64 {
        let taken = self.taken_s as i64;
        now.unix_s.filter(|unix| taken <= *unix).map_or((now.ms - self.arrived_ms) as i64 / 1000, |unix| unix - taken)
    }

    fn is_valid(&self, now: Now, rules: &Rules) -> bool {
        match now.unix_s {
            Some(unix) => (-120..rules.max_age_s).contains(&(unix - self.taken_s as i64)),
            None => ((now.ms - self.arrived_ms) as i64) < rules.max_age_s * 1000,
        }
    }
}

impl Tracker {
    pub fn new(rules: Rules) -> Self {
        Self {
            rules,
            current: None,
            burst: None,
            phone_topic: String::new(),
            connected: false,
            asked_ms: None,
            request_on_broker: true,
            told_unsealed: false,
            at_home: true,
        }
    }

    pub fn set_connected(&mut self, connected: bool) {
        self.connected = connected;
    }

    pub fn message(&mut self, topic: &str, payload: &[u8], now: Now) -> Out {
        let mut out = Out::default();
        let Some(message) = parse(payload) else { return out };
        let sealed = message["_type"] == "encrypted";
        if self.rules.secret.is_empty() {
            if !sealed {
                self.take(&message, topic, now, &mut out);
            }
        } else if sealed {
            let plain = message["data"].as_str().and_then(|data| open(self.rules.secret, data));
            match plain.and_then(|plain| parse(&plain)) {
                Some(inner) => self.take(&inner, topic, now, &mut out),
                None => out.log.push("owntracks: encrypted message that the key doesn't open, ignored".into()),
            }
        } else if message["_type"] == "location" && !core::mem::replace(&mut self.told_unsealed, true) {
            out.log.push("owntracks: unencrypted location ignored (OWNTRACKS_SECRET is set: set the same key in the app)".into());
        }
        out
    }

    fn take(&mut self, message: &Value, topic: &str, now: Now, out: &mut Out) {
        let number = |key: &str| message[key].as_f64();
        let letter = |key: &str| message[key].as_str().and_then(|s| s.chars().next());
        let (Some(lat), Some(lon), Some(taken)) = (number("lat"), number("lon"), number("tst")) else { return };
        if message["_type"] != "location" || lat.abs() > 90.0 || lon.abs() > 180.0 {
            return;
        }
        let taken_s = taken as u32;
        let newest = self.burst.as_ref().map(|b| b.newest.taken_s).or(self.current.map(|c| c.taken_s));
        if let Some(newest) = newest.filter(|newest| taken_s <= *newest) {
            if taken_s < newest {
                out.log.push("owntracks: fix older than the last one, ignored".into());
            }
            return;
        }
        let fix = Fix {
            lat,
            lon,
            taken_s,
            accuracy_m: number("acc").unwrap_or(0.0) as u32,
            arrived_ms: now.ms,
            lag_s: now.unix_s.map(|unix| if taken_s == 0 { 0 } else { (unix - taken_s as i64).max(0) }),
            network: letter("conn"),
            trigger: letter("t"),
        };
        let (first_ms, count) = self.burst.as_ref().map_or((now.ms, 0), |b| (b.first_ms, b.count));
        self.burst = Some(Burst { newest: fix, first_ms, count: count + 1 });
        self.phone_topic = topic.into();
        if core::mem::take(&mut self.request_on_broker) {
            out.publish = Some(Publish { topic: format!("{topic}/cmd"), payload: String::new() });
        }
    }

    pub fn poll(&mut self, home: Option<(f64, f64)>, now: Now) -> Out {
        let mut out = Out::default();
        let rules = &self.rules;
        let Some(burst) = self.burst.take_if(|b| now.ms - b.newest.arrived_ms >= rules.settle_ms || now.ms - b.first_ms >= rules.settle_max_ms) else {
            return out;
        };
        let fix = burst.newest;
        self.current = Some(fix);
        let km = home.map(|home| distance_km(home, (fix.lat, fix.lon)));
        let place = km.map_or("no home set".to_string(), |km| format!("{km:.2} km from home"));
        let age = fix.lag_s(now).map_or("age unknown".to_string(), |lag| format!("{lag} s old"));
        let of = if burst.count > 1 { format!(", newest of {}", burst.count) } else { String::new() };
        let replay = fix.is_replay(now, rules);
        let note = if replay { ", replay: never switches to away" } else { "" };
        out.log.push(format!(
            "owntracks: location updated (acc {} m, {place}, {}, {}, {age}{of}{note})",
            fix.accuracy_m,
            network_name(fix.network),
            trigger_name(fix.trigger)
        ));
        if replay && km.is_some_and(|km| km > rules.presence_away_km) && self.asked_ms.is_none_or(|t| now.ms - t >= ASK_GAP_MS) {
            let asked = self.ask(now);
            out.log.extend(asked.log);
            out.publish = asked.publish;
        }
        out
    }

    pub fn position(&self, now: Now) -> Option<Position> {
        self.current.map(|fix| Position {
            lat: fix.lat,
            lon: fix.lon,
            taken_s: fix.taken_s,
            accuracy_m: fix.accuracy_m,
            age_s: fix.age_s(now),
            valid: fix.is_valid(now, &self.rules),
            replay: fix.is_replay(now, &self.rules),
        })
    }

    pub fn is_at_home(&mut self, home: (f64, f64), now: Now) -> bool {
        let Some(at) = self.position(now).filter(|p| p.valid) else { return true };
        if at.accuracy_m <= self.rules.switch_acc_m {
            let km = distance_km(home, (at.lat, at.lon));
            self.at_home = km < if self.at_home { self.rules.away_km } else { self.rules.home_km };
        }
        self.at_home
    }

    pub fn ask(&mut self, now: Now) -> Out {
        let mut out = Out::default();
        let Some(fix) = self.current.filter(|_| self.connected && !self.phone_topic.is_empty()) else { return out };
        self.asked_ms = Some(now.ms);
        let command = json!({"_type": "cmd", "action": "reportLocation"}).to_string();
        let payload = if self.rules.secret.is_empty() { Some(command) } else { seal(self.rules.secret, &command, now.nonce) };
        let failed = if payload.is_none() { " (sealing failed)" } else { "" };
        out.publish = payload.map(|payload| Publish { topic: format!("{}/cmd", self.phone_topic), payload });
        self.request_on_broker |= out.publish.is_some();
        out.log.push(format!("owntracks: fix {} min old, asked the phone for its location{failed}", fix.age_s(now) / 60));
        out
    }

    pub fn ask_if_stale(&mut self, now: Now) -> Out {
        let stale = self.current.is_some_and(|fix| fix.age_s(now) >= self.rules.ask_after_s);
        let recent = self.asked_ms.is_some_and(|t| ((now.ms - t) as i64) < self.rules.ask_after_s * 1000);
        if stale && !recent { self.ask(now) } else { Out::default() }
    }
}

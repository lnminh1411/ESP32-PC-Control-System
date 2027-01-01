//! Weather: what to fetch next, how the sources become one answer, and what is posted.

mod ends;
mod merge;
mod show;
mod warn;

use alloc::{collections::VecDeque, format, string::String, vec::Vec};

use serde_json::Value as Json;
use settings::*;

use crate::{
    Action, Actions, Channel, Clock, Cyclone, Phone, RainAlert, Saved, Tier, Value,
    cyclone::{self, Candidate, MAX_STORMS, Track},
    elapsed, geo, log,
    minutely::{self, Feed, Provider},
    nowcast::{Nowcast, POINTS, PROBES, Probe},
    radar::{self, Radar},
    save,
    time::{day_name, parse_stamp},
};
use ends::Ends;
use warn::{RainWarn, StormWarn};

const DAILY_CALLS: u32 = 9500;
const RETRY_MS: u64 = 60_000;
const NO_CONTENT: u16 = 204;
const STORM_RETRY_MS: u64 = 5 * 60_000;
const DISCORD_FIRST_MS: i64 = 30_000;
const DEMO_MS: u64 = 5 * 60_000;
const SAVE_EVERY_MS: i64 = 15 * 60_000;
const BODY_BYTES: usize = 48 * 1024;
const TRACK_BYTES: usize = 1024 * 1024;
const NEAR_ECHO_KM: u32 = 30;

const HOME: usize = 0;
const PHONE: usize = 1;

#[derive(Clone, Copy)]
pub struct Surroundings {
    pub clock: Clock,
    pub phone: Phone,
    pub net_up: bool,
    pub discord_up: bool,
}

#[derive(Clone, PartialEq)]
pub struct Request {
    pub url: String,
    pub timeout_ms: u32,
    pub max_bytes: usize,
}

#[derive(Clone, Copy)]
pub struct Reply<'a> {
    pub status: u16,
    pub body: &'a [u8],
    pub error: &'a str,
}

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

impl Icon {
    fn from_wmo(code: i64) -> Self {
        match code {
            ..=1 => Self::Clear,
            2 => Self::Partly,
            45 | 48 => Self::Fog,
            51..=57 => Self::Drizzle,
            61..=67 => Self::Rain,
            71..=77 | 85 | 86 => Self::Snow,
            80..=82 => Self::Showers,
            95..=99 => Self::Storm,
            _ => Self::Cloudy,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::Partly => "partly cloudy",
            Self::Cloudy => "cloudy",
            Self::Fog => "fog",
            Self::Drizzle => "drizzle",
            Self::Rain => "rain",
            Self::Showers => "showers",
            Self::Snow => "snow",
            Self::Storm => "thunderstorms",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Day {
    pub name: &'static str,
    pub icon: Icon,
    pub high: i32,
    pub low: i32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Conditions {
    pub place: String,
    pub updated: String,
    pub temp: f32,
    pub high: i32,
    pub low: i32,
    pub icon: Icon,
    pub is_day: bool,
    pub wind_kmh: f32,
    pub wind_from_deg: u32,
    pub aqi: Option<i32>,
    pub days: [Day; 3],
}

#[derive(Clone, Copy)]
struct ForecastHour {
    ends: u32,
    mm: f32,
    code: u8,
    gust_kmh: f32,
}

#[derive(Default)]
struct Place {
    model: RainAlert,
    model_at: u32,
    model_wet: u32,
    rain: RainAlert,
    vetoed: bool,
    nowcast: Nowcast,
    polled_ms: Option<u64>,
    calls: u32,
    throttled: bool,
}

struct Demo {
    until: u64,
    now: Conditions,
    rain: RainAlert,
    cyclone: Cyclone,
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Forecast,
    Air,
    Storms,
    StormTracks,
    HomeNowcast,
    Upwind,
    PhoneNowcast,
    OpenWeather,
    WeatherAlert,
    RadarList,
    RadarTile,
    Tomorrow,
    Warnings,
    Update,
    City,
    Save,
}

const CITY_MOVED_KM: f64 = 3.0;
const CITY_GAP_MS: u64 = 10 * 60_000;

const STEPS: [Step; 16] = [
    Step::Forecast,
    Step::Air,
    Step::Storms,
    Step::StormTracks,
    Step::HomeNowcast,
    Step::Upwind,
    Step::PhoneNowcast,
    Step::OpenWeather,
    Step::WeatherAlert,
    Step::RadarList,
    Step::RadarTile,
    Step::Tomorrow,
    Step::Warnings,
    Step::Update,
    Step::City,
    Step::Save,
];

pub struct Weather {
    home: Option<(f64, f64)>,
    home_name: String,
    now: Option<Conditions>,
    city: String,
    city_at: Option<(f64, f64)>,
    city_due: u64,
    hours: Vec<ForecastHour>,
    day_hours: Vec<ForecastHour>,
    forecast_ms: Option<u64>,
    places: [Place; 2],
    open_weather: Feed,
    tomorrow: Feed,
    radar: Option<Radar>,
    radar_on_phone: bool,
    radar_wet: bool,
    radar_near: bool,
    radar_ms: Option<u64>,
    radar_retry: Option<u64>,
    radar_error: String,
    radar_tile: Option<(String, u32)>,
    upwind: Option<(u32, Probe)>,
    upwind_ms: Option<u64>,
    ends: Ends,
    tracks: Vec<Track>,
    storms_to_fetch: VecDeque<Candidate>,
    cyclone: Cyclone,
    judged_ms: Option<u64>,
    alerts_unread: bool,
    alerts_seen: VecDeque<String>,
    day: u32,
    calls: u32,
    forecast_calls: u32,
    rain_warns: [RainWarn; 2],
    storm_warn: StormWarn,
    warns_loaded: Option<Vec<u8>>,
    was_away: bool,
    update_slot: u32,
    demo: Option<Demo>,
    failed: Vec<&'static str>,
    last_error: String,
    merged: bool,
    away: Option<(f64, f64)>,
    step: usize,
    asked: Option<(Step, bool)>,
    forced: bool,
    refresh: bool,
    refresh_storms: bool,
    test_alert: bool,
    pass_ms: Option<u64>,
    net_since: Option<u64>,
    forecast_due: u64,
    air_due: u64,
    storms_due: u64,
    saved_ms: Option<u64>,
    drawn_minute: u32,
}

const DAY_HOURS: usize = 18;
const RAIN_HOURS: usize = 12;

fn request(url: String) -> Option<Request> {
    Some(Request { url, timeout_ms: 10_000, max_bytes: BODY_BYTES })
}

fn is_past(now: u64, at: Option<u64>) -> bool {
    at.is_some_and(|at| now >= at)
}

fn number(json: &Json) -> f64 {
    json.as_f64().unwrap_or(0.0)
}

fn whole(json: &Json) -> i32 {
    libm::round(number(json)) as i32
}

fn forecast_url(place: (f64, f64), hourly: bool) -> String {
    let hours = if hourly { "&hourly=precipitation,weather_code,wind_gusts_10m&forecast_hours=18" } else { "" };
    format!(
        "https://api.open-meteo.com/v1/forecast?latitude={:.5}&longitude={:.5}&current=temperature_2m,weather_code,is_day,wind_speed_10m,wind_direction_10m&daily=weather_code,temperature_2m_max,temperature_2m_min{hours}&timezone=auto&forecast_days=4",
        place.0, place.1
    )
}

fn read_conditions(json: &Json, place: &str, clock: &Clock) -> Option<Conditions> {
    let (now, daily) = (json["current"].as_object()?, json["daily"].as_object()?);
    let of = |key: &str| now.get(key).unwrap_or(&Json::Null);
    let day = |key: &str, index: usize| daily.get(key).map_or(&Json::Null, |d| &d[index]);
    Some(Conditions {
        place: place.into(),
        updated: clock.text(clock.unix),
        temp: number(of("temperature_2m")) as f32,
        high: whole(day("temperature_2m_max", 0)),
        low: whole(day("temperature_2m_min", 0)),
        icon: Icon::from_wmo(of("weather_code").as_i64().unwrap_or(0)),
        is_day: of("is_day").as_i64() != Some(0),
        wind_kmh: number(of("wind_speed_10m")) as f32,
        wind_from_deg: number(of("wind_direction_10m")) as u32,
        aqi: None,
        days: core::array::from_fn(|i| Day {
            name: day("time", i + 1).as_str().map_or("", day_name),
            icon: Icon::from_wmo(day("weather_code", i + 1).as_i64().unwrap_or(0)),
            high: whole(day("temperature_2m_max", i + 1)),
            low: whole(day("temperature_2m_min", i + 1)),
        }),
    })
}

fn read_hours(json: &Json, utc_offset_s: i32) -> Option<Vec<ForecastHour>> {
    let hourly = &json["hourly"];
    let times = hourly["time"].as_array()?;
    let hours = times.iter().enumerate().filter_map(|(i, time)| {
        Some(ForecastHour {
            ends: (parse_stamp(time.as_str()?)? - i64::from(utc_offset_s)) as u32,
            mm: number(&hourly["precipitation"][i]) as f32,
            code: number(&hourly["weather_code"][i]) as u8,
            gust_kmh: number(&hourly["wind_gusts_10m"][i]) as f32,
        })
    });
    Some(hours.take(DAY_HOURS).collect())
}

fn parse_home(setting: &str) -> Option<((f64, f64), String)> {
    let mut parts = setting.splitn(3, ',');
    let place = (parts.next()?.trim().parse().ok()?, parts.next()?.trim().parse().ok()?);
    let name = parts.next().unwrap_or("").trim();
    let bare = ['\'', '"'].iter().find_map(|&q| name.strip_prefix(q)?.strip_suffix(q)).unwrap_or(name);
    let bare = if bare.is_empty() { WEATHER_HOME_NAME } else { bare };
    geo::valid(place).then(|| (place, bare.into()))
}

impl Weather {
    pub fn load(saved: &mut dyn Saved, out: &mut Actions) -> Self {
        let mut count = |key| saved.u32("wx", key).unwrap_or(0);
        let (day, calls, forecast_calls, update_slot) = (count("b_day"), count("b_tot"), count("b_fc"), count("upd_slot"));
        let place_calls = [count("b_home"), count("b_phone")];
        let mut degrees = |key| saved.str("wx", key).and_then(|v| v.trim().parse::<f64>().ok());
        let home = degrees("home_lat").zip(degrees("home_lon")).filter(|&p| geo::valid(p));
        let mut weather = Self {
            home,
            home_name: saved.str("wx", "home_name").filter(|_| home.is_some()).unwrap_or_else(|| WEATHER_HOME_NAME.into()),
            now: None,
            city: String::new(),
            city_at: None,
            city_due: 0,
            hours: Vec::new(),
            day_hours: Vec::new(),
            forecast_ms: None,
            places: place_calls.map(|calls| Place { calls, ..Default::default() }),
            open_weather: Feed::load(Provider::OpenWeather, saved),
            tomorrow: Feed::load(Provider::Tomorrow, saved),
            radar: None,
            radar_on_phone: false,
            radar_wet: false,
            radar_near: false,
            radar_ms: None,
            radar_retry: None,
            radar_error: String::new(),
            radar_tile: None,
            upwind: None,
            upwind_ms: None,
            ends: Ends::load(saved.blob("wx", "endst")),
            tracks: Vec::new(),
            storms_to_fetch: VecDeque::new(),
            cyclone: Cyclone::default(),
            judged_ms: None,
            alerts_unread: false,
            alerts_seen: VecDeque::new(),
            day,
            calls,
            forecast_calls,
            rain_warns: Default::default(),
            storm_warn: StormWarn::default(),
            warns_loaded: saved.blob("wx", "warn"),
            was_away: false,
            update_slot,
            demo: None,
            failed: Vec::new(),
            last_error: String::new(),
            merged: true,
            away: None,
            step: STEPS.len(),
            asked: None,
            forced: false,
            refresh: false,
            refresh_storms: false,
            test_alert: false,
            pass_ms: None,
            net_since: None,
            forecast_due: 0,
            air_due: 0,
            storms_due: 0,
            saved_ms: None,
            drawn_minute: 0,
        };
        weather.use_configured_home(out);
        weather
    }

    fn use_configured_home(&mut self, out: &mut Actions) {
        if !crate::is_set(WEATHER_HOME) {
            return;
        }
        let Some((place, name)) = parse_home(WEATHER_HOME) else {
            log!(out, "weather: WEATHER_HOME in settings.h is not \"lat,lon[,name]\"; ignored");
            return;
        };
        let same = self.home.is_some_and(|h| (h.0 - place.0).abs() < 1e-5 && (h.1 - place.1).abs() < 1e-5) && self.home_name == name;
        if !same {
            self.set_home(place, name, out);
            log!(out, "weather: home from settings.h");
        }
    }

    fn set_home(&mut self, place: (f64, f64), name: String, out: &mut Actions) {
        save(out, "wx", "home_lat", Value::Str(format!("{:.5}", place.0)));
        save(out, "wx", "home_lon", Value::Str(format!("{:.5}", place.1)));
        save(out, "wx", "home_name", Value::Str(name.clone()));
        self.home = Some(place);
        self.home_name = name;
        self.refresh = true;
    }

    pub fn home(&self) -> Option<(f64, f64)> {
        self.home
    }

    pub fn conditions(&self) -> Option<&Conditions> {
        self.demo.as_ref().map(|d| &d.now).or(self.now.as_ref())
    }

    pub fn home_rain(&self) -> &RainAlert {
        self.demo.as_ref().map_or(&self.places[HOME].rain, |d| &d.rain)
    }

    pub fn phone_rain(&self) -> &RainAlert {
        &self.places[PHONE].rain
    }

    pub fn cyclone(&self) -> &Cyclone {
        self.demo.as_ref().map_or(&self.cyclone, |d| &d.cyclone)
    }

    pub fn may_ask_phone(&self, phone: &Phone) -> bool {
        let km = self.home.zip(phone.fix).map(|(home, fix)| geo::distance_km(home, (fix.lat, fix.lon)));
        km.is_none_or(|km| km >= f64::from(OWNTRACKS_HOME_KM))
    }

    fn fail(&mut self, what: &'static str, text: String, out: &mut Actions) {
        self.last_error = format!("weather: {what}: {text}");
        if !self.failed.contains(&what) {
            self.failed.push(what);
            out.push(Action::Log(self.last_error.clone()));
        }
    }

    fn succeed(&mut self, what: &'static str) {
        self.failed.retain(|f| *f != what);
    }

    fn check<'a>(&mut self, what: &'static str, reply: &Reply<'a>, out: &mut Actions) -> Option<&'a [u8]> {
        if (200..300).contains(&reply.status) && !reply.body.is_empty() {
            return Some(reply.body);
        }
        self.fail(what, format!("HTTP failed ({} {})", reply.status, reply.error), out);
        None
    }

    fn follow_phone(&mut self, phone: &Phone) {
        let Some((home, fix)) = self.home.zip(phone.usable()) else {
            self.away = None;
            return;
        };
        if fix.accuracy_m <= OWNTRACKS_SWITCH_ACC_M as u32 {
            let km = geo::distance_km(home, (fix.lat, fix.lon));
            let limit = if self.merged { OWNTRACKS_AWAY_KM } else { OWNTRACKS_HOME_KM };
            self.merged = km < f64::from(limit);
        }
        self.away = (!self.merged).then_some((fix.lat, fix.lon));
    }

    fn watched_place(&self) -> (bool, (f64, f64)) {
        (self.away.is_some(), self.away.or(self.home).unwrap_or_default())
    }

    fn rain_near(&self, phone: bool) -> bool {
        self.places[usize::from(phone)].rain.any()
    }

    fn start_pass(&mut self, s: &Surroundings, out: &mut Actions) -> bool {
        let now = s.clock.ms;
        if !self.refresh && !elapsed(now, self.pass_ms, 1000) {
            return false;
        }
        self.pass_ms = Some(now);
        self.redraw_each_minute(&s.clock, out);
        if self.demo.take_if(|d| now >= d.until).is_some() {
            log!(out, "weather: demo over, real data back");
            out.push(Action::Redraw);
        }
        if !s.net_up {
            self.net_since = None;
            return false;
        }
        if self.net_since.is_none() {
            self.net_since = Some(now);
            self.refresh = true;
        }
        if !s.discord_up && !elapsed(now, self.net_since, DISCORD_FIRST_MS) {
            return false;
        }
        if core::mem::take(&mut self.test_alert) {
            self.post_test_alert(out);
        }
        if self.home.is_none() {
            return false;
        }
        self.forced = core::mem::take(&mut self.refresh);
        self.follow_phone(&s.phone);
        self.step = 0;
        true
    }

    fn redraw_each_minute(&mut self, clock: &Clock, out: &mut Actions) {
        let minute = clock.unix / 60;
        if clock.is_set() && minute != self.drawn_minute && (self.home_rain().warns() || self.cyclone().tracked) {
            self.drawn_minute = minute;
            out.push(Action::Redraw);
        }
    }

    pub fn next_request(&mut self, s: &Surroundings, out: &mut Actions) -> Option<Request> {
        if self.asked.is_some() || (self.step >= STEPS.len() && !self.start_pass(s, out)) {
            return None;
        }
        while let Some(&step) = STEPS.get(self.step) {
            let phone = self.away.is_some();
            if let Some(request) = self.ask(step, s, out) {
                self.asked = Some((step, phone));
                return Some(request);
            }
            self.step += 1;
        }
        self.forced = false;
        None
    }

    fn ask(&mut self, step: Step, s: &Surroundings, out: &mut Actions) -> Option<Request> {
        let (now, home) = (s.clock.ms, self.home?);
        match step {
            Step::Forecast => {
                let due = (self.forced || now >= self.forecast_due) && self.calls < DAILY_CALLS;
                due.then(|| forecast_url(home, true)).and_then(request)
            }
            Step::Air => {
                let due = (self.forced || now >= self.air_due) && self.calls < DAILY_CALLS;
                let url = || format!("https://air-quality-api.open-meteo.com/v1/air-quality?latitude={:.5}&longitude={:.5}&current=us_aqi", home.0, home.1);
                due.then(url).and_then(request)
            }
            Step::Storms => {
                if !s.clock.is_set() || !(self.forced || self.refresh_storms || now >= self.storms_due) {
                    return None;
                }
                if core::mem::take(&mut self.refresh_storms) {
                    self.tracks.clear();
                }
                self.succeed("GDACS list");
                self.succeed("GDACS track");
                request(cyclone::list_url(s.clock.unix))
            }
            Step::StormTracks => {
                let storm = self.storms_to_fetch.front()?;
                Some(Request { url: cyclone::track_url(storm), timeout_ms: 30_000, max_bytes: TRACK_BYTES })
            }
            Step::City => self.ask_city(s),
            Step::HomeNowcast => self.ask_nowcast(HOME, home, s, out),
            Step::PhoneNowcast => self.ask_nowcast(PHONE, self.away?, s, out),
            Step::Upwind => {
                let due = elapsed(now, self.upwind_ms, WEATHER_UPWIND_POLL_MS.into());
                if !self.places[HOME].rain.any() || !due || self.calls + PROBES as u32 > DAILY_CALLS {
                    return None;
                }
                let url = self.places[HOME].nowcast.probe_url(home)?;
                self.upwind_ms = Some(now);
                request(url)
            }
            Step::OpenWeather => self.ask_minutes(Provider::OpenWeather, s, out),
            Step::Tomorrow => self.ask_minutes(Provider::Tomorrow, s, out),
            Step::WeatherAlert => {
                if !core::mem::take(&mut self.alerts_unread) {
                    return None;
                }
                let id = self.unread_alert()?;
                self.open_weather.may_call(&s.clock, out).then(|| self.open_weather.alert_url(&id)).and_then(request)
            }
            Step::RadarList => self.ask_radar(now),
            Step::RadarTile => request(self.radar_tile.as_ref()?.0.clone()),
            Step::Warnings => {
                let judge = elapsed(now, self.judged_ms, 30_000);
                if judge {
                    self.judged_ms = Some(now);
                }
                self.send_warnings(s, judge, out);
                None
            }
            Step::Update => self.ask_update(s, out),
            Step::Save => {
                if elapsed(now, Some(*self.saved_ms.get_or_insert(now)), SAVE_EVERY_MS) {
                    self.saved_ms = Some(now);
                    self.save_calls(&s.clock, out);
                    self.open_weather.save(out);
                    self.tomorrow.save(out);
                }
                None
            }
        }
    }

    pub fn answer(&mut self, reply: &Reply, s: &Surroundings, out: &mut Actions) {
        let Some((step, phone)) = self.asked.take() else { return };
        self.step += 1;
        match step {
            Step::Forecast => self.take_forecast(reply, s, out),
            Step::Air => self.take_air(reply, s.clock.ms, out),
            Step::Storms => self.take_storms(reply, s, out),
            Step::StormTracks => self.take_track(reply, s, out),
            Step::HomeNowcast => self.take_nowcast(HOME, reply, s, out),
            Step::PhoneNowcast => self.take_nowcast(PHONE, reply, s, out),
            Step::Upwind => self.take_upwind(reply, s, out),
            Step::OpenWeather => self.take_minutes(Provider::OpenWeather, phone, reply, s, out),
            Step::Tomorrow => self.take_minutes(Provider::Tomorrow, phone, reply, s, out),
            Step::WeatherAlert => self.take_alert(reply, s, out),
            Step::RadarList => self.take_radar_list(phone, reply, s, out),
            Step::RadarTile => self.take_radar_tile(phone, reply, s, out),
            Step::Update => self.take_update(reply, s, out),
            Step::City => self.take_city(reply, out),
            Step::Warnings | Step::Save => {}
        }
    }

    /// The phone's city, never anything finer: for a place in Vietnam the province-level city, not the ward.
    pub fn city(&self) -> &str {
        &self.city
    }

    fn ask_city(&mut self, s: &Surroundings) -> Option<Request> {
        let fix = s.phone.usable()?;
        let place = (fix.lat, fix.lon);
        let moved = self.city_at.is_none_or(|at| geo::distance_km(at, place) >= CITY_MOVED_KM);
        if OWM_API_KEY.is_empty() || !moved || s.clock.ms < self.city_due {
            return None;
        }
        self.city_due = s.clock.ms + CITY_GAP_MS;
        self.city_at = Some(place);
        // two decimals: about 1 km, enough for a city
        request(format!("https://api.openweathermap.org/geo/1.0/reverse?lat={:.2}&lon={:.2}&limit=1&appid={OWM_API_KEY}", place.0, place.1))
    }

    fn take_city(&mut self, reply: &Reply, out: &mut Actions) {
        let Some(body) = self.check("city", reply, out) else {
            self.city_at = None;
            return;
        };
        let json: Json = serde_json::from_slice(body).unwrap_or_default();
        let text = |key: &str| json[0][key].as_str().filter(|t| !t.is_empty());
        let Some(city) = text("state").or(text("name")) else { return self.city.clear() };
        self.city = text("country").map_or(city.into(), |country| format!("{city}, {country}"));
        log!(out, "weather: the phone is in {}", self.city);
    }

    fn take_forecast(&mut self, reply: &Reply, s: &Surroundings, out: &mut Actions) {
        self.forecast_due = s.clock.ms + RETRY_MS;
        let Some(body) = self.check("forecast", reply, out) else { return };
        self.calls += 1;
        self.forecast_calls += 1;
        let Ok(json) = serde_json::from_slice::<Json>(body) else {
            self.fail("forecast", "JSON parse failed".into(), out);
            return;
        };
        self.succeed("forecast");
        self.forecast_due = s.clock.ms + WEATHER_FORECAST_POLL_MS as u64;
        let offset = json["utc_offset_seconds"].as_i64().map(|v| v as i32);
        if let Some(offset) = offset {
            out.push(Action::UtcOffset(offset));
        }
        let clock = Clock { utc_offset_s: offset.unwrap_or(s.clock.utc_offset_s), ..s.clock };
        if let Some(hours) = read_hours(&json, offset.unwrap_or(0)) {
            self.hours = hours.iter().take(RAIN_HOURS).copied().collect();
            self.day_hours = hours;
        }
        if let Some(conditions) = read_conditions(&json, &self.home_name, &clock) {
            let aqi = self.now.as_ref().and_then(|n| n.aqi);
            self.now = Some(Conditions { aqi, ..conditions });
            self.forecast_ms = Some(clock.ms);
            out.push(Action::Redraw);
        }
    }

    fn take_air(&mut self, reply: &Reply, now: u64, out: &mut Actions) {
        self.air_due = now + WEATHER_AQI_POLL_MS as u64;
        let Some(body) = self.check("air quality", reply, out) else { return };
        self.calls += 1;
        self.forecast_calls += 1;
        let Ok(json) = serde_json::from_slice::<Json>(body) else {
            self.fail("air quality", "JSON parse failed".into(), out);
            return;
        };
        self.succeed("air quality");
        if let (Some(aqi), Some(now)) = (json["current"]["us_aqi"].as_f64(), &mut self.now) {
            now.aqi = Some(aqi as i32);
            out.push(Action::Redraw);
        }
    }

    fn take_storms(&mut self, reply: &Reply, s: &Surroundings, out: &mut Actions) {
        self.judged_ms = None;
        self.storms_due = s.clock.ms + STORM_RETRY_MS;
        let none_now = reply.status == NO_CONTENT;
        let body = if none_now { Some(&[][..]) } else { self.check("GDACS list", reply, out) };
        let (Some(home), Some(body)) = (self.home, body) else { return };
        self.storms_due = s.clock.ms + WEATHER_CYCLONE_POLL_MS as u64;
        let storms = if none_now { Vec::new() } else { cyclone::read_list(body, home) };
        self.tracks.retain(|t| storms.iter().any(|c| c.event == t.event));
        self.storms_to_fetch =
            storms.into_iter().filter(|c| !self.tracks.iter().any(|t| (t.event, t.advisory) == (c.event, c.advisory))).collect();
    }

    fn take_track(&mut self, reply: &Reply, s: &Surroundings, out: &mut Actions) {
        self.step -= 1;
        let Some(storm) = self.storms_to_fetch.pop_front() else { return };
        let Some(body) = self.check("GDACS track", reply, out) else { return };
        let Some(track) = cyclone::read_track(body, &storm, s.clock.unix) else {
            self.fail("GDACS track", format!("no points for {} in {} KB", storm.name, body.len() / 1024), out);
            return;
        };
        self.succeed("GDACS track");
        log!(out, "weather: cyclone {}: track from {} KB, advisory {}, {:.0} km away", storm.name, body.len() / 1024, storm.advisory, storm.km);
        self.tracks.retain(|t| t.event != track.event);
        self.tracks.push(track);
        self.tracks.truncate(MAX_STORMS);
    }

    fn may_nowcast(&mut self, place: usize, clock: &Clock, out: &mut Actions) -> bool {
        let day = clock.unix / 86400;
        if clock.is_set() && day != self.day {
            self.day = day;
            self.calls = 0;
            self.forecast_calls = 0;
            for p in &mut self.places {
                p.calls = 0;
                p.throttled = false;
            }
            self.save_calls(clock, out);
        }
        if self.calls + POINTS as u32 > DAILY_CALLS {
            return false;
        }
        let share = match (self.away, place) {
            (None, _) => 1.0,
            (Some(_), PHONE) => 0.65,
            (Some(_), _) => 0.35,
        };
        let passed = if clock.is_set() { f64::from(clock.unix % 86400) / 86400.0 } else { 1.0 };
        let p = &mut self.places[place];
        let within = f64::from(p.calls + POINTS as u32) <= share * (passed * 9100.0 + 300.0);
        if !within && !p.throttled {
            log!(out, "weather: {} engine throttled by budget ({} used)", ["home", "phone"][place], p.calls);
        }
        p.throttled = !within;
        within
    }

    fn save_calls(&self, clock: &Clock, out: &mut Actions) {
        if !clock.is_set() {
            return;
        }
        let counts = [
            ("b_day", clock.unix / 86400),
            ("b_tot", self.calls),
            ("b_home", self.places[HOME].calls),
            ("b_phone", self.places[PHONE].calls),
            ("b_fc", self.forecast_calls),
        ];
        for (key, value) in counts {
            save(out, "wx", key, Value::U32(value));
        }
    }

    fn ask_nowcast(&mut self, place: usize, at: (f64, f64), s: &Surroundings, out: &mut Actions) -> Option<Request> {
        let (now, p) = (s.clock.ms, &self.places[place]);
        let due = (self.forced && place == HOME) || elapsed(now, p.polled_ms, p.nowcast.every_ms as i64);
        if !due || !self.may_nowcast(place, &s.clock, out) {
            return None;
        }
        self.places[place].polled_ms = Some(now);
        request(self.places[place].nowcast.url(at))
    }

    fn take_nowcast(&mut self, place: usize, reply: &Reply, s: &Surroundings, out: &mut Actions) {
        let what = ["home nowcast", "phone nowcast"][place];
        let Some(body) = self.check(what, reply, out) else { return };
        self.calls += POINTS as u32;
        let p = &mut self.places[place];
        p.calls += POINTS as u32;
        let Some(rain) = p.nowcast.read(body, &s.clock) else {
            self.fail(what, "answer unusable".into(), out);
            return;
        };
        let same = (rain.start, rain.end, rain.mmh) == (p.model.start, p.model.end, p.model.mmh);
        if !rain.warns() {
            p.model_wet = 0;
        } else if !same || p.model_wet == 0 {
            p.model_wet += 1;
        }
        p.model = rain;
        p.model_at = s.clock.unix;
        self.succeed(what);
        self.publish(place, &s.clock, out);
    }

    fn take_upwind(&mut self, reply: &Reply, s: &Surroundings, out: &mut Actions) {
        let Some(body) = self.check("upwind probe", reply, out) else { return };
        self.calls += PROBES as u32;
        self.places[HOME].calls += PROBES as u32;
        match Nowcast::read_probe(body, s.clock.unix, self.places[HOME].rain.raining) {
            None => self.fail("upwind probe", "answer unusable".into(), out),
            Some(probe) => {
                self.succeed("upwind probe");
                self.upwind = Some((s.clock.unix, probe));
                self.publish(HOME, &s.clock, out);
            }
        }
    }

    fn feed(&mut self, provider: Provider) -> &mut Feed {
        match provider {
            Provider::OpenWeather => &mut self.open_weather,
            Provider::Tomorrow => &mut self.tomorrow,
        }
    }

    fn minutes_every(&self, provider: Provider, phone: bool, now: u32) -> u64 {
        let rain = self.rain_near(phone);
        (match provider {
            Provider::OpenWeather => {
                let alerted = self.open_weather.last.as_ref().is_some_and(|h| !h.alerts.is_empty() && now.saturating_sub(h.fetched) < 10 * 60);
                if rain || alerted { OWM_POLL_RAIN_MS } else { OWM_POLL_MS }
            }
            Provider::Tomorrow => {
                if rain || self.radar.is_some_and(|r| r.echo_within(NEAR_ECHO_KM)) { TOMORROW_POLL_RAIN_MS } else { TOMORROW_POLL_MS }
            }
        }) as u64
    }

    fn ask_minutes(&mut self, provider: Provider, s: &Surroundings, out: &mut Actions) -> Option<Request> {
        let (phone, place) = self.watched_place();
        let (now, forced) = (s.clock.ms, self.forced);
        let every = self.minutes_every(provider, phone, s.clock.unix);
        let feed = self.feed(provider);
        let moved = phone != feed.on_phone && feed.tried_phone != Some(phone);
        let due = forced || moved || is_past(now, feed.retry_at) || elapsed(now, feed.polled_ms, every as i64);
        if !due || !feed.may_call(&s.clock, out) {
            return None;
        }
        feed.polled_ms = Some(now);
        feed.retry_at = None;
        feed.tried_phone = Some(phone);
        request(feed.hour_url(place))
    }

    fn take_minutes(&mut self, provider: Provider, phone: bool, reply: &Reply, s: &Surroundings, out: &mut Actions) {
        let (what, retry_ms) = match provider {
            Provider::OpenWeather => ("OpenWeather", 30_000),
            Provider::Tomorrow => ("Tomorrow.io", 60_000),
        };
        let feed = self.feed(provider);
        let hour = if feed.accept(reply, &s.clock, out) { feed.parse_hour(reply.body, &s.clock) } else { None };
        let Some(hour) = hour else {
            feed.failed = s.clock.unix;
            if !core::mem::replace(&mut feed.retried, true) {
                feed.retry_at = Some(s.clock.ms + retry_ms);
            }
            let error = feed.error.clone();
            self.fail(what, error, out);
            return;
        };
        let moved = phone != feed.on_phone;
        feed.take_hour(hour, phone, s.clock.unix);
        self.alerts_unread |= provider == Provider::OpenWeather;
        self.succeed(what);
        self.publish(HOME, &s.clock, out);
        if phone || moved {
            self.publish(PHONE, &s.clock, out);
        }
    }

    fn unread_alert(&self) -> Option<String> {
        self.open_weather.last.as_ref()?.alerts.iter().find(|id| !self.alerts_seen.contains(id)).cloned()
    }

    fn take_alert(&mut self, reply: &Reply, s: &Surroundings, out: &mut Actions) {
        let (Some(id), true) = (self.unread_alert(), self.open_weather.accept(reply, &s.clock, out)) else { return };
        let Some(alert) = minutely::parse_alert(reply.body) else {
            self.open_weather.error = "alert without an event name".into();
            return;
        };
        if self.alerts_seen.len() >= 8 {
            self.alerts_seen.pop_front();
        }
        self.alerts_seen.push_back(id);
        let place = if self.open_weather.on_phone { "where you are" } else { &self.home_name };
        let from = if alert.sender.is_empty() { String::new() } else { format!(", from {}", alert.sender) };
        let (start, end) = (s.clock.text_with_day(alert.start), s.clock.text_with_day(alert.end));
        log!(out, "weather: OpenWeather alert posted: {}", alert.event);
        out.push(Action::Post {
            channel: Channel::Weather,
            title: format!("{} | {place}", alert.event),
            text: format!("{start} to {end}{from}\n{}", alert.text),
            color: warn::RED,
            priority: WEATHER_ALERT_PRIO,
        });
    }

    fn ask_radar(&mut self, now: u64) -> Option<Request> {
        if RADAR_ENABLED == 0 {
            return None;
        }
        let phone = self.away.is_some();
        let near = self.rain_near(phone) || self.radar.is_some_and(|r| r.echo_within(NEAR_ECHO_KM));
        let every = if near { RADAR_POLL_MS } else { RADAR_POLL_DRY_MS };
        if !(self.forced || phone != self.radar_on_phone || is_past(now, self.radar_retry) || elapsed(now, self.radar_ms, every.into())) {
            return None;
        }
        self.radar_ms = Some(now);
        self.radar_retry = None;
        request(radar::LIST_URL.into())
    }

    fn radar_failed(&mut self, phone: bool, error: String, now: u64, out: &mut Actions) {
        self.radar_error.clone_from(&error);
        self.fail("radar", error, out);
        self.radar_retry = Some(now + RETRY_MS);
        if phone != self.radar_on_phone {
            self.radar = None;
            self.radar_on_phone = phone;
        }
    }

    fn take_radar_list(&mut self, phone: bool, reply: &Reply, s: &Surroundings, out: &mut Actions) {
        self.radar_tile = None;
        let place = self.watched_place().1;
        match self.check("radar", reply, out).map(|list| radar::tile_url(list, place)) {
            Some(Some(tile)) => self.radar_tile = Some(tile),
            Some(None) => self.radar_failed(phone, "no radar frame in the list".into(), s.clock.ms, out),
            None => self.radar_failed(phone, format!("HTTP {} {}", reply.status, reply.error), s.clock.ms, out),
        }
    }

    fn take_radar_tile(&mut self, phone: bool, reply: &Reply, s: &Surroundings, out: &mut Actions) {
        let Some((_, frame)) = self.radar_tile.take() else { return };
        let latitude = self.watched_place().1.0;
        let read = match self.check("radar", reply, out) {
            Some(png) => radar::read_tile(png, latitude, frame, s.clock.unix),
            None => Err(format!("HTTP {} {}", reply.status, reply.error)),
        };
        let seen = match read {
            Ok(seen) => seen,
            Err(why) => return self.radar_failed(phone, why, s.clock.ms, out),
        };
        self.succeed("radar");
        self.radar_error.clear();
        let moved = phone != self.radar_on_phone;
        match self.radar.filter(|_| !moved) {
            None => self.radar_near = false,
            Some(before) if before.frame != seen.frame => {
                self.radar_near = before.near_km.zip(seen.near_km).is_some_and(|(was, is)| is + 2 <= was);
            }
            Some(_) => {}
        }
        self.radar = Some(seen);
        self.radar_on_phone = phone;
        let (wet, place) = (seen.raining_here(), if phone { "the phone" } else { "home" });
        if wet && (!self.radar_wet || moved) {
            log!(
                out,
                "weather: radar: rain at {place}, {} dBZ (~{:.1} mm/h) on {} px, frame {}",
                seen.dbz_here.unwrap_or(0),
                seen.mmh_here,
                seen.pixels_here,
                s.clock.text(seen.frame)
            );
        } else if self.radar_wet && !wet && !moved {
            log!(out, "weather: radar: dry at {place} again, frame {}", s.clock.text(seen.frame));
        }
        self.radar_wet = wet;
        self.publish(HOME, &s.clock, out);
        if phone || moved {
            self.publish(PHONE, &s.clock, out);
        }
    }

    fn load_demo(&mut self, kind: &str, clock: &Clock) {
        let at = |minutes: u32| if clock.is_set() { clock.unix + minutes * 60 } else { 0 };
        let day = |name, icon, high, low| Day { name, icon, high, low };
        let now = Conditions {
            place: "Demo City".into(),
            updated: "21:40".into(),
            temp: 29.0,
            high: 33,
            low: 25,
            icon: Icon::Rain,
            is_day: true,
            wind_kmh: 12.0,
            wind_from_deg: 225,
            aqi: Some(42),
            days: [day("Mon", Icon::Rain, 33, 24), day("Tue", Icon::Clear, 33, 24), day("Wed", Icon::Showers, 31, 24)],
        };
        let rain = match kind {
            "rain" => RainAlert {
                active: true,
                eta_min: 25,
                start: at(25),
                end: at(95),
                mmh: 9.2,
                tier: Tier::HeavyShower,
                seen_by: crate::source::OPEN_METEO | crate::source::OPEN_WEATHER,
                from: "NW",
                ..Default::default()
            },
            "typhoon" => RainAlert::default(),
            _ => RainAlert { dry_km: 40, ..Default::default() },
        };
        let cyclone = if kind == "typhoon" {
            Cyclone { tracked: true, active: true, name: "KAJIKI".into(), km: 80, closest_km: 45, wind_kmh: 150, ..Default::default() }
        } else {
            Cyclone::default()
        };
        self.demo = Some(Demo { until: clock.ms + DEMO_MS, now, rain, cyclone });
    }

    pub fn command(&mut self, args: &str, s: &Surroundings, out: &mut Actions) {
        let mut words = args.split_whitespace();
        let (name, rest) = (words.next().unwrap_or("show"), words.next());
        match name {
            "demo" => {
                self.load_demo(rest.unwrap_or(""), &s.clock);
                log!(out, "weather: demo data on the screens for 5 min (never posted)");
            }
            "clear" => {
                self.now = None;
                self.demo = None;
                self.cyclone = Cyclone::default();
                for p in &mut self.places {
                    p.rain = RainAlert::default();
                }
                self.rain_warns = Default::default();
                log!(out, "weather: cleared");
            }
            "home" => match rest.and_then(|place| self.home_command(place, words.next(), out)) {
                Some(()) => log!(out, "weather: home set to {}", self.home_name),
                None => {
                    log!(out, "weather: usage weather home <lat>,<lon> [name] (-90..90, -180..180)");
                    return;
                }
            },
            "refresh" => {
                self.refresh = true;
                self.refresh_storms = true;
                log!(out, "weather: refresh queued");
            }
            "storms" => {
                self.refresh_storms = true;
                log!(out, "weather: cyclone refresh queued");
            }
            "end-reset" => {
                self.ends.clear(out);
                log!(out, "weather: rain-end accuracy stats cleared");
            }
            "test-alert" => {
                self.test_alert = true;
                log!(out, "weather: test-alert queued{}", if s.net_up { "" } else { " (sends when Wi-Fi is up)" });
            }
            "owm-check" => self.try_merge(rest.unwrap_or("10"), &s.clock, out),
            "show" => self.show(s, out),
            _ => log!(out, "weather: usage weather <show|refresh|demo [rain|typhoon]|clear|storms|home <lat>,<lon> [name]|end-reset|owm-check <min>|test-alert>"),
        }
        out.push(Action::Redraw);
    }

    fn home_command(&mut self, place: &str, name: Option<&str>, out: &mut Actions) -> Option<()> {
        let mut parts = place.splitn(3, ',');
        let place = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
        let name = parts.next().or(name).unwrap_or(WEATHER_HOME_NAME).replace('_', " ");
        geo::valid(place).then(|| self.set_home(place, name, out))
    }
}

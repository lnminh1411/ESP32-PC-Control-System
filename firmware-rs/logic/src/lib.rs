//! Weather, night mode, presence, power and shutdown rules.

#![no_std]

extern crate alloc;

use alloc::{string::String, vec::Vec};

mod cyclone;
mod geo;
mod going;
mod light;
mod minutely;
mod night;
mod nowcast;
mod optos;
mod power;
mod presence;
mod radar;
mod rain;
mod rules;
mod time;
mod weather;

pub use cyclone::Cyclone;
pub use going::Going;
pub use light::{LedMode, Light, PANELS, PWM_MAX};
pub use night::night_window;
pub use optos::Line;
pub use power::{Deed, confirm_question};
pub use rain::{EndSource, RainAlert, RainKind, Tier, source};
pub use rules::Rules;
pub use time::{Clock, Local};
pub use weather::{Conditions, Day, Icon, Reply, Request, Surroundings, Weather};

pub trait Stats {
    fn num(&self, key: &str) -> f64;
    fn text(&self, key: &str) -> &str;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PcState {
    #[default]
    Unknown,
    On,
    Off,
}

#[derive(Clone, Copy)]
pub struct Pc<'a> {
    pub stats: &'a dyn Stats,
    pub state: PcState,
    pub fresh: bool,
    pub samples: u32,
}

impl Pc<'_> {
    pub(crate) fn num(&self, key: &str) -> f64 {
        self.stats.num(key)
    }

    pub(crate) fn text(&self, key: &str) -> &str {
        self.stats.text(key)
    }

    pub(crate) fn at_least_one(&self, key: &str) -> bool {
        self.num(key) >= 1.0
    }

    pub(crate) fn idle_s(&self) -> Option<f64> {
        let idle = self.num("pc.idle_s");
        (self.fresh && self.at_least_one("idle.ok") && !idle.is_nan()).then_some(idle)
    }

    pub(crate) fn reachable(&self) -> bool {
        self.state == PcState::On && self.fresh && self.at_least_one("hw.ok")
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    pub lat: f64,
    pub lon: f64,
    pub accuracy_m: u32,
    pub taken_unix: u32,
    pub replay: bool,
    pub age_s: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Phone {
    pub enabled: bool,
    pub valid: bool,
    pub fix: Option<Fix>,
}

impl Phone {
    pub(crate) fn usable(&self) -> Option<Fix> {
        self.fix.filter(|_| self.enabled && self.valid)
    }

    pub(crate) fn age_s(&self) -> u32 {
        self.fix.map_or(u32::MAX, |f| f.age_s)
    }
}

#[derive(Clone, Copy)]
pub struct Inputs<'a> {
    pub clock: Clock,
    pub pc: Pc<'a>,
    pub phone: Phone,
    pub home: Option<(f64, f64)>,
    pub usb_suspended: bool,
    pub net_up: bool,
    pub mac_known: bool,
    pub random: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    U8(u8),
    I8(i8),
    U32(u32),
    Str(String),
    Blob(Vec<u8>),
}

pub trait Saved {
    fn u8(&mut self, space: &str, key: &str) -> Option<u8>;
    fn i8(&mut self, space: &str, key: &str) -> Option<i8>;
    fn u32(&mut self, space: &str, key: &str) -> Option<u32>;
    fn str(&mut self, space: &str, key: &str) -> Option<String>;
    fn blob(&mut self, space: &str, key: &str) -> Option<Vec<u8>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Pc,
    Weather,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemKey {
    PowerDown = 1,
    Sleep = 2,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Pulse { line: Line, ms: u32 },
    PcLine(String),
    PressSystemKey(SystemKey),
    ApplyLight,
    Wake { usb: bool, lan: bool },
    AskPhone,
    StatusScreens(bool),
    Redraw,
    Post { channel: Channel, title: String, text: String, color: u32, priority: i32 },
    Notify(String),
    Note(String),
    Log(String),
    Save { space: &'static str, key: &'static str, value: Value },
    UtcOffset(i32),
}

pub type Actions = Vec<Action>;

macro_rules! log {
    ($out:expr, $($text:tt)+) => {
        $out.push($crate::Action::Log(alloc::format!($($text)+)))
    };
}
pub(crate) use log;

pub(crate) fn save(out: &mut Actions, space: &'static str, key: &'static str, value: Value) {
    out.push(Action::Save { space, key, value });
}

pub(crate) fn is_set(setting: &str) -> bool {
    !setting.is_empty()
}

pub(crate) fn elapsed(now: u64, since: Option<u64>, ms: i64) -> bool {
    since.is_none_or(|t| now.saturating_sub(t) >= ms as u64)
}

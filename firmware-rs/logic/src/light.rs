//! Backlight and status LED levels, as PWM duty.

use core::f32::consts::PI;

use settings::*;

use crate::{Actions, PcState, Saved, Value, going::Going, save};

pub const PANELS: usize = PIN_BL_LIST.len();
pub const PWM_MAX: u32 = 1023;

const LEVEL_KEYS: [&str; 3] = ["bl0", "bl1", "bl2"];
const VIEW_KEYS: [&str; 3] = ["view0", "view1", "view2"];
const SAVE_GAP_MS: u64 = 2000;
const WAKE_LIMIT_MS: u64 = 10_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LedMode {
    #[default]
    Auto,
    On,
    Off,
    Sweep,
}

struct Slot {
    key: &'static str,
    value: Option<u8>,
    unsaved: bool,
    saved_ms: Option<u64>,
}

impl Slot {
    fn load(saved: &mut dyn Saved, key: &'static str) -> Self {
        Self { key, value: saved.u8("disp", key), unsaved: false, saved_ms: None }
    }

    fn set(&mut self, value: u8) {
        self.value = Some(value);
        self.unsaved = true;
    }

    fn poll(&mut self, now: u64, out: &mut Actions) {
        if let Some(value) = self.value
            && self.unsaved
            && self.saved_ms.is_none_or(|t| now - t >= SAVE_GAP_MS)
        {
            self.unsaved = false;
            self.saved_ms = Some(now);
            save(out, "disp", self.key, Value::U8(value));
        }
    }
}

pub struct Light {
    levels: [Slot; PANELS],
    views: [Slot; PANELS],
    last_on: [u8; PANELS],
    cap: u8,
    screens_idle: bool,
    forced_off: bool,
    wake_dark_until: u64,
    pub led_mode: LedMode,
    led_level: u8,
    led_cap: u8,
    ready_ms: Option<u64>,
}

impl Light {
    pub(crate) fn load(saved: &mut dyn Saved) -> Self {
        Self {
            levels: LEVEL_KEYS.map(|key| Slot::load(saved, key)),
            views: VIEW_KEYS.map(|key| Slot::load(saved, key)),
            last_on: [100; PANELS],
            cap: 100,
            screens_idle: false,
            forced_off: false,
            wake_dark_until: 0,
            led_mode: if saved.u8("led", "off").is_some_and(|v| v != 0) { LedMode::Off } else { LedMode::Auto },
            led_level: saved.u8("led", "pct").unwrap_or(100).min(100),
            led_cap: 100,
            ready_ms: None,
        }
    }

    pub fn level(&self, panel: usize) -> u8 {
        self.levels.get(panel).map_or(0, |s| s.value.filter(|&v| v <= 100).unwrap_or(100))
    }

    pub fn set_level(&mut self, panel: usize, pct: u8) {
        let before = self.level(panel);
        let Some(slot) = self.levels.get_mut(panel) else { return };
        slot.set(pct.min(100));
        if before > 0 {
            self.last_on[panel] = before;
        }
    }

    pub fn switch_on(&mut self, panel: usize) {
        if let Some(&last) = self.last_on.get(panel) {
            let now = self.level(panel);
            self.set_level(panel, if now > 0 { now } else { last });
        }
    }

    pub fn stored_view(&self, panel: usize) -> Option<u8> {
        self.views.get(panel)?.value
    }

    pub fn store_view(&mut self, panel: usize, view: u8) {
        if let Some(slot) = self.views.get_mut(panel) {
            slot.set(view);
        }
    }

    pub fn set_screens_idle(&mut self, idle: bool) {
        self.screens_idle = idle;
    }

    pub fn is_idle(&self) -> bool {
        self.screens_idle
    }

    pub fn force_off(&mut self, off: bool) {
        self.forced_off = off;
    }

    pub fn is_forced_off(&self) -> bool {
        self.forced_off
    }

    pub fn cap(&self) -> u8 {
        self.cap
    }

    pub(crate) fn dim(&mut self, panels: u8, led: u8) {
        self.cap = panels.min(100);
        self.led_cap = led.min(100);
    }

    pub(crate) fn dark_for_wake(&mut self, now: u64) {
        self.wake_dark_until = now + WAKE_LIMIT_MS;
    }

    pub(crate) fn wake_sent(&mut self, now: u64) {
        self.wake_dark_until = now + POWER_WAKE_DIM_MS as u64;
    }

    pub fn panel_duty(&self, panel: usize, now: u64) -> u32 {
        if self.screens_idle || self.forced_off || now < self.wake_dark_until {
            return 0;
        }
        PWM_MAX * u32::from(self.level(panel).min(self.cap)) / 100
    }

    pub fn started(&mut self, now: u64) {
        self.ready_ms = Some(now);
    }

    pub fn led_level(&self) -> u8 {
        self.led_level
    }

    pub fn set_led_level(&mut self, pct: u8) {
        self.led_level = pct.min(100);
    }

    pub fn save_led(&self, out: &mut Actions) {
        save(out, "led", "pct", Value::U8(self.led_level));
        save(out, "led", "off", Value::U8((self.led_mode == LedMode::Off).into()));
    }

    pub fn led_duty(&self, now: u64, going: Going, pc: PcState, pc_fresh: bool) -> u32 {
        let blink = |period: i32| if now % (period as u64) < period as u64 / 2 { 1.0 } else { 0.0 };
        let level = match self.led_mode {
            LedMode::Sweep => match (now % 3000) as f32 {
                t if t < 2000.0 => 1.0 - t / 2000.0,
                t => (t - 2000.0) / 1000.0,
            },
            LedMode::On => 1.0,
            LedMode::Off => 0.0,
            LedMode::Auto if going.comes_back() => blink(LED_RESTART_BLINK_MS),
            LedMode::Auto if self.is_loading(now, pc, pc_fresh) => blink(LED_LOADING_BLINK_MS),
            LedMode::Auto if pc == PcState::On => 1.0,
            LedMode::Auto => 0.5 - 0.5 * libm::cosf((now % LED_BREATHE_MS as u64) as f32 * (2.0 * PI / LED_BREATHE_MS as f32)),
        };
        let perceived = f32::from(self.led_level.min(self.led_cap)) / 100.0 * level;
        (PWM_MAX as f32 * LED_DUTY_CEIL * libm::powf(perceived, LED_GAMMA) + 0.5) as u32
    }

    fn is_loading(&self, now: u64, pc: PcState, pc_fresh: bool) -> bool {
        self.ready_ms.is_none_or(|ready| match pc {
            PcState::On => !pc_fresh,
            PcState::Unknown => now - ready < 5000,
            PcState::Off => false,
        })
    }

    pub(crate) fn poll(&mut self, now: u64, out: &mut Actions) {
        self.views.iter_mut().chain(&mut self.levels).for_each(|slot| slot.poll(now, out));
    }
}

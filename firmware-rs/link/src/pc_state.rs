//! PC on or off from the USB link, and the status LED that shows it.

use alloc::{format, string::String};
use core::f32::consts::PI;

use settings::{LED_BREATHE_MS, LED_DUTY_CEIL, LED_GAMMA, LED_LOADING_BLINK_MS, LED_RESTART_BLINK_MS, USB_GUARD_MS};

const NO_HOST_MS: u64 = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbEvent {
    Started,
    Resume,
    Suspend,
    Stopped,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pc {
    #[default]
    Unknown,
    On,
    Off,
}

impl Pc {
    pub fn name(self) -> &'static str {
        match self {
            Pc::On => "on",
            Pc::Off => "asleep/off",
            Pc::Unknown => "unknown (no USB host yet)",
        }
    }
}

#[derive(Default)]
pub struct PcState {
    usb: Pc,
    guard_ms: Option<u64>,
    pub simulated: Option<Pc>,
}

impl PcState {
    pub fn get(&self) -> Pc {
        self.simulated.unwrap_or(self.usb)
    }

    pub fn up_since_ms(&self) -> Option<u64> {
        self.guard_ms
    }

    pub fn guard_left_ms(&self, now_ms: u64) -> u64 {
        self.guard_ms.map_or(0, |t| (USB_GUARD_MS as u64).saturating_sub(now_ms.saturating_sub(t)))
    }

    pub fn usb(&mut self, event: UsbEvent, at_ms: u64) -> (bool, String) {
        match event {
            UsbEvent::Started | UsbEvent::Resume => {
                self.guard_ms = Some(at_ms);
                self.usb = Pc::On;
                let what = if event == UsbEvent::Started { "started" } else { "resume" };
                (true, format!("usb: {what} -> PC on (30 s guard armed)"))
            }
            UsbEvent::Suspend if self.guard_left_ms(at_ms) > 0 => {
                let inside = at_ms - self.guard_ms.unwrap_or(at_ms);
                (false, format!("usb: suspend inside guard ({inside} ms) -> ignored"))
            }
            UsbEvent::Suspend => {
                self.usb = Pc::Off;
                (true, "usb: suspend -> PC asleep/off, screens idle".into())
            }
            UsbEvent::Stopped => (false, "usb: stopped (logged only)".into()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LedMode {
    #[default]
    Auto,
    On,
    Off,
    Sweep,
}

pub struct Led {
    pub mode: LedMode,
    pub percent: u8,
    pub cap_percent: u8,
    pub ready_ms: Option<u64>,
}

impl Default for Led {
    fn default() -> Self {
        Led { mode: LedMode::Auto, percent: 100, cap_percent: 100, ready_ms: None }
    }
}

impl Led {
    pub fn duty(&self, now_ms: u64, pc: Pc, stats_fresh: bool, restarting: bool) -> f32 {
        let blink = |period: i32| if now_ms % (period as u64) < period as u64 / 2 { 1.0 } else { 0.0 };
        let loading = match (self.ready_ms, pc) {
            (None, _) => true,
            (_, Pc::On) => !stats_fresh,
            (Some(ready), Pc::Unknown) => now_ms.saturating_sub(ready) < NO_HOST_MS,
            (_, Pc::Off) => false,
        };
        let level = match self.mode {
            LedMode::Sweep => {
                let p = (now_ms % 3000) as f32;
                if p < 2000.0 { 1.0 - p / 2000.0 } else { (p - 2000.0) / 1000.0 }
            }
            LedMode::On => 1.0,
            LedMode::Off => 0.0,
            LedMode::Auto if restarting => blink(LED_RESTART_BLINK_MS),
            LedMode::Auto if loading => blink(LED_LOADING_BLINK_MS),
            LedMode::Auto if pc == Pc::On => 1.0,
            LedMode::Auto => 0.5 - 0.5 * libm::cosf((now_ms % LED_BREATHE_MS as u64) as f32 * (2.0 * PI / LED_BREATHE_MS as f32)),
        };
        let brightness = f32::from(self.percent.min(self.cap_percent)) / 100.0;
        LED_DUTY_CEIL * libm::powf(brightness * level, LED_GAMMA)
    }
}

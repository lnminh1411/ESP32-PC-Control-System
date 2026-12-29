//! Door buttons and the PC reset line: which pulse may go out, and how long.

use alloc::format;

use settings::*;

use crate::{Action, Actions, Rules, log};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Door(u8),
    PcReset,
}

pub const DOORS: usize = PIN_DOOR_LIST.len();
const DOOR_MS: core::ops::RangeInclusive<u32> = 50..=5000;
const RESET_LIMIT_MS: u32 = 1000;
const _: () = assert!(MOBO_RST_MS > 0 && MOBO_RST_MS as u32 <= RESET_LIMIT_MS);

impl Line {
    pub const fn limit_ms(self) -> u32 {
        match self {
            Self::Door(_) => *DOOR_MS.end(),
            Self::PcReset => RESET_LIMIT_MS,
        }
    }
}

#[derive(Default)]
pub(crate) struct Optos {
    door: Option<(u8, u64)>,
    reset_until: u64,
}

impl Rules {
    pub fn press_door(&mut self, door: u8, ms: Option<u32>, now: u64, out: &mut Actions) -> Result<(), &'static str> {
        let ms = ms.unwrap_or(DOOR_PRESS_MS as u32);
        if !DOOR_MS.contains(&ms) {
            return Err("usage door <1-4> [50-5000 ms]");
        }
        if !(1..=DOORS as u8).contains(&door) {
            return Err("button must be 1-4");
        }
        match self.optos.door {
            Some((_, until)) if now < until => return Err("another button is being pressed"),
            Some((_, until)) if now < until + DOOR_GAP_MS as u64 => return Err("too soon after the last press (500 ms gap)"),
            _ => {}
        }
        self.optos.door = Some((door, now + u64::from(ms)));
        out.push(Action::Pulse { line: Line::Door(door), ms });
        log!(out, "door: B{door} pressed for {ms} ms");
        out.push(Action::Note(format!("door B{door}")));
        out.push(Action::Notify(format!("door B{door}")));
        Ok(())
    }

    pub fn reset_pc(&mut self, now: u64, out: &mut Actions) -> Result<(), &'static str> {
        if self.reset_active(now) {
            return Err("reset pulse already running");
        }
        self.optos.reset_until = now + MOBO_RST_MS as u64;
        out.push(Action::Pulse { line: Line::PcReset, ms: MOBO_RST_MS as u32 });
        log!(out, "reset: motherboard RST pulsed for {MOBO_RST_MS} ms");
        out.push(Action::Note("PC reset".into()));
        out.push(Action::Notify("PC reset".into()));
        Ok(())
    }

    pub fn door_pressed(&self, now: u64) -> Option<u8> {
        self.optos.door.filter(|d| now < d.1).map(|d| d.0)
    }

    pub fn reset_active(&self, now: u64) -> bool {
        now < self.optos.reset_until
    }
}

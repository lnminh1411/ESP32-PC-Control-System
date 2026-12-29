//! The PC's shutdown and restart announcements, until it is back or known to be off.

use alloc::{format, string::String};

use settings::*;

use crate::{Action, Actions, Inputs, Pc, PcState, Rules, log};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Going {
    #[default]
    None,
    Restart,
    Shutdown,
    UpdateRestart,
    UpdateShutdown,
    Sleep,
    Hibernate,
}

impl Going {
    fn parse(name: &str) -> Self {
        match name {
            "restart" => Self::Restart,
            "shutdown" => Self::Shutdown,
            "update_restart" => Self::UpdateRestart,
            "update_shutdown" => Self::UpdateShutdown,
            "sleep" => Self::Sleep,
            "hibernate" => Self::Hibernate,
            _ => Self::None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Restart => "RESTARTING",
            Self::UpdateRestart | Self::UpdateShutdown => "UPDATING",
            Self::Shutdown => "SHUTTING DOWN",
            Self::Sleep => "GOING TO SLEEP",
            Self::Hibernate => "HIBERNATING",
        }
    }

    fn sentence(self) -> &'static str {
        match self {
            Self::None => "PC going",
            Self::Restart => "PC restarting",
            Self::UpdateRestart => "PC updating and restarting",
            Self::UpdateShutdown => "PC updating and shutting down",
            Self::Shutdown => "PC shutting down",
            Self::Sleep => "PC going to sleep",
            Self::Hibernate => "PC hibernating",
        }
    }

    pub fn comes_back(self) -> bool {
        matches!(self, Self::Restart | Self::UpdateRestart | Self::UpdateShutdown)
    }

    fn updates(self) -> bool {
        matches!(self, Self::UpdateRestart | Self::UpdateShutdown)
    }

    fn restarts(self) -> bool {
        matches!(self, Self::Restart | Self::UpdateRestart)
    }

    fn off_within_ms(self) -> u64 {
        (if self.updates() { PCGOING_PREOFF_UPDATE_MS } else { PCGOING_PREOFF_MS }) as u64
    }

    fn back_within_ms(self) -> u64 {
        (if self == Self::UpdateRestart { PCGOING_BACK_UPDATE_MS } else { PCGOING_BACK_MS }) as u64
    }
}

#[derive(Default)]
pub(crate) struct Notice {
    pub(crate) kind: Going,
    by: String,
    why: String,
    announced_ms: Option<u64>,
    off_ms: Option<u64>,
    samples_at_off: u32,
    from_pc: bool,
    last_id: u64,
    screens_held: bool,
    last_down: String,
    last_down_at: String,
}

fn updating(pc: &Pc) -> bool {
    pc.fresh && pc.num("pc.update") == 1.0
}

fn given(text: &str) -> &str {
    if text == "-" { "" } else { text }
}

impl Notice {
    fn announce(&mut self, out: &mut Actions) {
        let mut text = String::from(self.kind.sentence());
        match (self.by.as_str(), self.why.as_str()) {
            ("", "") => {}
            ("", one) | (one, "") => text += &format!(" -- {one}"),
            (by, why) => text += &format!(" -- {by}: {why}"),
        }
        log!(out, "pc: {text}");
        out.push(Action::Notify(text));
    }

    fn clear(&mut self) {
        self.kind = Going::None;
        self.by.clear();
        self.why.clear();
        self.announced_ms = None;
        self.off_ms = None;
    }

    fn hold_screens(&mut self, pc: PcState, out: &mut Actions) {
        let hold = pc == PcState::Off && self.kind.comes_back();
        if hold != self.screens_held {
            self.screens_held = hold;
            out.push(Action::StatusScreens(hold));
        }
    }

    fn back(&mut self, text: String, out: &mut Actions) {
        log!(out, "pc: {text}");
        out.push(Action::Notify(text));
        self.clear();
    }

    fn age_ms(&self, now: u64) -> u64 {
        self.announced_ms.map_or(0, |t| now - t)
    }

    fn left_ms(&self, now: u64) -> u64 {
        if !self.kind.comes_back() {
            return 0;
        }
        self.kind.back_within_ms().saturating_sub(self.off_ms.map_or(0, |t| now - t))
    }

    fn follow_sample(&mut self, pc: &Pc, now: u64, out: &mut Actions) {
        for (key, kept) in [("pc.last_down", &mut self.last_down), ("pc.last_down_at", &mut self.last_down_at)] {
            let text = given(pc.text(key));
            if !text.is_empty() && kept != text {
                *kept = text.into();
            }
        }
        if updating(pc) && !self.kind.updates() {
            self.kind = Going::UpdateRestart;
            self.from_pc = true;
            self.by = "Windows Update".into();
            self.why.clear();
            self.announced_ms.get_or_insert(now);
            self.off_ms = Some(now);
            self.samples_at_off = pc.samples;
            log!(out, "pc: PC reports updates installing");
            out.push(Action::Notify("PC installing updates".into()));
            return;
        }
        let id = pc.num("pc.going_id");
        if self.kind != Going::None && self.from_pc && self.off_ms.is_none() && id == 0.0 && !updating(pc) {
            let rebooted = pc.num("uptime") * 1000.0 < self.age_ms(now) as f64;
            if rebooted && self.kind.restarts() {
                let text = format!("PC back after restart ({} s)", self.age_ms(now) / 1000);
                self.back(text, out);
            } else if !rebooted {
                log!(out, "pc: shutdown cancelled");
            }
            self.clear();
            self.last_id = 0;
            return;
        }
        if id.is_nan() || id == 0.0 || id as u64 == self.last_id {
            return;
        }
        let kind = Going::parse(pc.text("pc.going"));
        if kind != Going::None {
            self.last_id = id as u64;
            self.kind = kind;
            self.from_pc = true;
            self.by = given(pc.text("pc.going_by")).into();
            self.why = given(pc.text("pc.going_why")).into();
            self.announced_ms = Some(now);
            self.off_ms = None;
            self.announce(out);
        }
    }

    fn follow_state(&mut self, pc: &Pc, now: u64, out: &mut Actions) {
        let kind = self.kind;
        let Some(off_ms) = self.off_ms else {
            if pc.state == PcState::Off {
                self.off_ms = Some(now);
                self.samples_at_off = pc.samples;
            } else if !updating(pc) && self.age_ms(now) >= kind.off_within_ms() {
                log!(out, "pc: announcement timed out (PC still on)");
                self.clear();
            }
            return;
        };
        if pc.state == PcState::Off {
            self.samples_at_off = pc.samples;
        }
        let off = now - off_ms;
        if !kind.restarts() {
            if off >= 5000 {
                self.clear();
            }
        } else if updating(pc) {
        } else if pc.state == PcState::On && pc.fresh && pc.samples != self.samples_at_off {
            let what = if kind == Going::Restart { "restart" } else { "updates" };
            self.back(format!("PC back after {what} ({} min {} s)", off / 60_000, off / 1000 % 60), out);
        } else if off >= kind.back_within_ms() {
            log!(out, "pc: did not come back");
            self.clear();
        }
    }
}

impl Rules {
    pub fn new_sample(&mut self, i: &Inputs, out: &mut Actions) {
        self.going.follow_sample(&i.pc, i.clock.ms, out);
        self.going.hold_screens(i.pc.state, out);
    }

    pub(crate) fn poll_going(&mut self, i: &Inputs, out: &mut Actions) {
        self.going.hold_screens(i.pc.state, out);
        if self.going.kind != Going::None {
            self.going.follow_state(&i.pc, i.clock.ms, out);
            self.going.hold_screens(i.pc.state, out);
        }
    }

    pub fn going(&self) -> Going {
        self.going.kind
    }

    pub fn going_by(&self) -> &str {
        &self.going.by
    }

    pub fn going_why(&self) -> &str {
        &self.going.why
    }

    pub fn going_age_ms(&self, now: u64) -> u64 {
        self.going.age_ms(now)
    }

    pub fn going_left_ms(&self, now: u64) -> u64 {
        self.going.left_ms(now)
    }

    pub fn last_down(&self) -> (&str, &str) {
        (&self.going.last_down, &self.going.last_down_at)
    }

    pub fn holds_status_screens(&self) -> bool {
        self.going.screens_held
    }

    pub fn wake_block(&self, now: u64) -> Option<String> {
        let minutes = self.going.left_ms(now).div_ceil(60_000).max(1);
        match self.going.kind {
            Going::Restart => Some(format!("PC is restarting (back in ~{minutes} min)")),
            k if k.updates() => Some(format!("PC is installing updates ({minutes} min)")),
            _ => None,
        }
    }

    pub fn inject_going(&mut self, kind: &str, i: &Inputs, out: &mut Actions) -> Result<(), &'static str> {
        let going = Going::parse(kind);
        if kind == "clear" {
            self.going.clear();
        } else if going == Going::None {
            return Err("usage going <restart|shutdown|update_restart|update_shutdown|sleep|clear>");
        } else {
            self.going.clear();
            self.going.kind = going;
            self.going.by = "test".into();
            self.going.why = "injected".into();
            self.going.announced_ms = Some(i.clock.ms);
            self.going.from_pc = false;
            self.going.announce(out);
        }
        self.going.hold_screens(i.pc.state, out);
        Ok(())
    }
}

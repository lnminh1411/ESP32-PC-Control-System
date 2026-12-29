//! Power requests to the PC, their answers and fallbacks, wake-up and the screenshot request.

use alloc::{
    format,
    string::{String, ToString},
};

use settings::*;

use crate::{Action, Actions, Inputs, PcState, Rules, Saved, SystemKey, Value, elapsed, is_set, log, save};

const HIBERNATE_SAVE_GAP_MS: i64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deed {
    Sleep,
    Hibernate,
    Restart,
    Shutdown,
    Lock,
}

impl Deed {
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Sleep, Self::Hibernate, Self::Restart, Self::Shutdown, Self::Lock].into_iter().find(|d| d.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Sleep => "sleep",
            Self::Hibernate => "hibernate",
            Self::Restart => "restart",
            Self::Shutdown => "shutdown",
            Self::Lock => "lock",
        }
    }

    fn key(self) -> Option<SystemKey> {
        match self {
            Self::Sleep => Some(SystemKey::Sleep),
            Self::Shutdown => Some(SystemKey::PowerDown),
            _ => None,
        }
    }
}

pub fn confirm_question(button: &str) -> Option<&'static str> {
    Some(match button {
        "reset" => "Reset the PC?",
        "sleep" => "Put PC to sleep?",
        "restart" => "Restart the PC?",
        "shutdown" => "Shut down the PC?",
        "hibernate" => "Hibernate the PC?",
        "reboot" => "Restart the board? (the PC is not touched)",
        _ => return None,
    })
}

struct Pending {
    deed: Deed,
    nonce: String,
    sent_ms: u64,
    quiet: bool,
}

pub(crate) struct Power {
    pending: Option<Pending>,
    hibernation: Option<bool>,
    unsaved: bool,
    saved_ms: Option<u64>,
}

impl Power {
    pub(crate) fn load(saved: &mut dyn Saved) -> Self {
        let hibernation = saved.i8("power", "hib").filter(|&v| v >= 0).map(|v| v != 0);
        Self { pending: None, hibernation, unsaved: false, saved_ms: None }
    }
}

fn tell(out: &mut Actions, text: String) {
    out.push(Action::Note(text.clone()));
    out.push(Action::Notify(text));
}

impl Rules {
    pub fn hibernation(&self) -> Option<bool> {
        self.power.hibernation
    }

    pub(crate) fn hibernation_off(&self) -> bool {
        self.power.hibernation == Some(false)
    }

    pub fn request_power(&mut self, deed: Deed, i: &Inputs, out: &mut Actions) -> Result<(), &'static str> {
        self.start_power(deed, false, i, out)
    }

    pub(crate) fn lock_quietly(&mut self, i: &Inputs, out: &mut Actions) -> Result<(), &'static str> {
        self.start_power(Deed::Lock, true, i, out)
    }

    fn start_power(&mut self, deed: Deed, quiet: bool, i: &Inputs, out: &mut Actions) -> Result<(), &'static str> {
        if deed == Deed::Hibernate && self.hibernation_off() {
            return Err("hibernation is off on the PC (powercfg /h on)");
        }
        if i.pc.state != PcState::On && !i.pc.fresh {
            return Err("PC not on");
        }
        if self.power.pending.is_some() {
            return Err("another request pending");
        }
        if !i.pc.fresh {
            let key = deed.key().ok_or("needs the PC stats service")?;
            out.push(Action::PressSystemKey(key));
            return Ok(());
        }
        let nonce = format!("{:x}", i.random);
        out.push(Action::PcLine(format!("!power {} {nonce}\n", deed.name())));
        log!(out, "power: requesting {} (nonce {nonce})", deed.name());
        self.power.pending = Some(Pending { deed, nonce, sent_ms: i.clock.ms, quiet });
        Ok(())
    }

    pub fn pc_line_told(&mut self, line: &str, sent: bool, now: u64, out: &mut Actions) {
        let mut words = line.trim_end().splitn(3, ' ');
        let (verb, first, rest) = (words.next().unwrap_or(""), words.next().unwrap_or(""), words.next().unwrap_or(""));
        let id = u32::from_str_radix(first, 16).ok();
        match verb {
            "!power" => self.power_line_told(rest, sent, out),
            _ if sent => {}
            "!mon" => self.display_line_failed(id, rest, now, out),
            "!hw" => self.rgb_line_failed(id, now, out),
            "!pres" if first != "now" => self.presence_line_failed(),
            _ => {}
        }
    }

    fn power_line_told(&mut self, nonce: &str, sent: bool, out: &mut Actions) {
        self.leaving_told(sent, out);
        if let Some(p) = self.power.pending.take_if(|p| !sent && p.nonce == nonce) {
            log!(out, "power: {} not sent, USB send failed", p.deed.name());
            self.night_power_failed(p.sent_ms);
        }
    }

    pub fn system_key_done(&mut self, key: SystemKey, sent: bool, out: &mut Actions) {
        self.leaving_told(sent, out);
        let deed = if key == SystemKey::Sleep { "sleep" } else { "shutdown" };
        log!(out, "power: {deed} key {}", if sent { "sent (Windows applies its power/sleep button settings)" } else { "failed" });
        tell(out, format!("PC {deed} {}", if sent { "(key)" } else { "failed" }));
    }

    pub(crate) fn poll_power(&mut self, i: &Inputs, out: &mut Actions) {
        self.follow_hibernation(i, out);
        let Some(p) = &self.power.pending else { return };
        let deed = p.deed.name();
        let answer = i.pc.text("power.ack");
        let mut words = answer.split_whitespace();
        if let (Some(verdict), Some(nonce)) = (words.next(), words.next())
            && nonce.eq_ignore_ascii_case(&p.nonce)
        {
            if verdict == deed {
                log!(out, "power: PC accepted {deed}");
                let text = format!("PC accepted {deed}");
                out.push(Action::Note(text.clone()));
                if !p.quiet && !self.night_power_quiet(i.clock.ms) {
                    out.push(Action::Notify(text));
                }
                self.power.pending = None;
                return;
            }
            if verdict == "error" {
                let reason = answer.split_once(nonce).map_or("", |(_, rest)| rest.trim());
                let reason = if reason.is_empty() { "refused" } else { reason };
                log!(out, "power: PC refused {deed} ({reason})");
                out.push(Action::Note(format!("PC refused {deed}")));
                out.push(Action::Notify(format!("PC refused {deed}: {reason}")));
                self.power.pending = None;
                return;
            }
        }
        if i.clock.ms - p.sent_ms >= POWER_ACK_TIMEOUT_MS as u64 {
            log!(out, "power: no answer from the PC service");
            match p.deed.key() {
                Some(key) => out.push(Action::PressSystemKey(key)),
                None => tell(out, format!("power {deed} timed out")),
            }
            self.power.pending = None;
        }
    }

    fn follow_hibernation(&mut self, i: &Inputs, out: &mut Actions) {
        let (now, reported) = (i.clock.ms, i.pc.num("pc.hib"));
        if reported.is_nan() {
            return;
        }
        let on = reported >= 0.5;
        if self.power.hibernation != Some(on) {
            log!(out, "power: hibernation on the PC is {}", if on { "on" } else { "off" });
            self.power.hibernation = Some(on);
            self.power.unsaved = true;
        }
        if self.power.unsaved && elapsed(now, self.power.saved_ms, HIBERNATE_SAVE_GAP_MS) {
            self.power.unsaved = false;
            self.power.saved_ms = Some(now);
            save(out, "power", "hib", Value::I8(on.into()));
        }
    }

    pub fn request_screenshot(&mut self, i: &Inputs, out: &mut Actions) -> Result<(), &'static str> {
        if !is_set(DISCORD_SHOT_WEBHOOK) {
            return Err("no screenshot webhook in settings.h");
        }
        if !i.pc.fresh {
            return Err("PC offline (service not connected)");
        }
        out.push(Action::PcLine(format!("!shot {:x}\n", i.random)));
        log!(out, "shot: screenshot requested (nonce {:x})", i.random);
        Ok(())
    }

    pub fn wake_pc(&mut self, force: bool, i: &Inputs, out: &mut Actions) -> Result<(), String> {
        if !force && let Some(block) = self.wake_block(i.clock.ms) {
            return Err(block);
        }
        if !i.usb_suspended && !i.net_up {
            return Err(if i.mac_known { "network down and USB not suspended" } else { "no MAC known, network down and USB not suspended" }.into());
        }
        self.light.dark_for_wake(i.clock.ms);
        out.push(Action::ApplyLight);
        out.push(Action::Wake { usb: i.usb_suspended, lan: i.net_up });
        Ok(())
    }

    pub fn wake_done(&mut self, usb: Option<bool>, lan: Option<Result<(), &str>>, now: u64, out: &mut Actions) -> Result<(), String> {
        self.light.wake_sent(now);
        let result = if usb == Some(true) || lan == Some(Ok(())) {
            out.push(Action::Note("wake PC".into()));
            if !self.night_power_quiet(now) {
                out.push(Action::Notify("wake PC".into()));
            }
            Ok(())
        } else {
            let usb = if usb.is_some() { "USB remote wakeup failed" } else { "USB not suspended" };
            Err(match lan {
                Some(Err(why)) => format!("{usb}, WoL: {why}"),
                _ => format!("{usb}, network down"),
            })
        };
        match &result {
            Ok(()) => log!(out, "wake: wake initiated"),
            Err(why) => log!(out, "wake: refused, {why}"),
        }
        self.night_wake_done(result.as_ref().err().map(ToString::to_string), out);
        result
    }
}

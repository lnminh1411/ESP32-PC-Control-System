//! Night mode and low power mode: dimming, displays off, sleep, hibernate on leaving home, evening monitor dimming.

use alloc::{format, string::String};

use settings::*;

use crate::{
    Action, Actions, Channel, Inputs, Pc, PcState, Phone, Rules, Saved, Value, elapsed, geo, log,
    power::Deed,
    presence::Seen,
    save,
};

const GREY: u32 = 0x95A5A6;
const DARK: u32 = 0x2C3E50;
const YELLOW: u32 = 0xF1C40F;
const POWER_WAIT_MS: i64 = 3 * 60 * 1000;
const FIRST_CHECK_MS: i64 = 20_000;
const RETRY_MS: i64 = 30_000;

#[derive(Default)]
struct Retry {
    id: Option<u32>,
    sent_ms: Option<u64>,
}

#[derive(PartialEq)]
enum Next {
    Wait,
    Done,
    Send,
}

impl Retry {
    fn next(&mut self, replies: &str, what: &str, now: u64, out: &mut Actions) -> Next {
        if let Some(answer) = self.id.and_then(|id| answer_to(replies, id)) {
            self.id = None;
            if answer.starts_with("ok") {
                self.sent_ms = None;
                return Next::Done;
            }
            log!(out, "night: {what}: {answer}, again in 30 s");
        }
        if elapsed(now, self.sent_ms, RETRY_MS) { Next::Send } else { Next::Wait }
    }

    fn sent(&mut self, id: Option<u32>, now: u64) {
        self.id = id;
        self.sent_ms = Some(now);
    }
}

fn answer_to(replies: &str, id: u32) -> Option<&str> {
    let (number, text) = replies.split_once(' ')?;
    (u32::from_str_radix(number, 16) == Ok(id)).then_some(text)
}

struct Guard {
    until: u64,
    manual: bool,
    px: f64,
    presses: f64,
    checks: u32,
}

#[derive(Default)]
pub(crate) struct Night {
    enabled: bool,
    engaged: bool,
    manual: bool,
    engaged_minute: u32,
    engaged_ms: u64,
    low_power: bool,
    low_pc_only: bool,
    low_minute: u32,
    low_rgb_waiting: bool,
    low_applied: bool,
    guard: Option<Guard>,
    veto_ms: Option<u64>,
    false_wakes: u32,
    due: Option<(u64, u32)>,
    desk_since: Option<u64>,
    input_ms: i64,
    sleep_sent: Option<u64>,
    hibernate_sent: Option<u64>,
    slept: bool,
    woken: Option<u64>,
    woken_before: Option<u64>,
    leaving: Option<&'static str>,
    wake_announced: bool,
    off_by_night: bool,
    quiet_from: Option<u64>,
    tried_ms: Option<u64>,
    net_average: f64,
    last_hold: String,
    displays_owed: bool,
    displays_on: Retry,
    saved_rgb: Option<i8>,
    rgb_restore: Retry,
    rgb_lowering: Option<(u32, bool)>,
    rgb_announce: bool,
    polled_ms: Option<u64>,
    lasso_ms: Option<u64>,
    was_fresh: bool,
    at_home: Option<bool>,
    far_fix: Option<u32>,
    dim_ms: Option<u64>,
    morning_owed: bool,
    morning: Retry,
}

impl Night {
    pub(crate) fn load(saved: &mut dyn Saved) -> Self {
        let mut flag = |key| saved.u8("night", key).is_some_and(|v| v != 0);
        let low_power = flag("low");
        let low_pc_only = low_power && flag("lowpc");
        Self {
            enabled: flag("on"),
            displays_owed: flag("monon"),
            morning_owed: flag("mowed"),
            low_power,
            low_pc_only,
            low_rgb_waiting: low_power && !low_pc_only,
            saved_rgb: saved.i8("night", "rgb").filter(|&v| v >= 0),
            ..Default::default()
        }
    }

    fn save(&self, out: &mut Actions) {
        let mut put = |key, value| save(out, "night", key, value);
        put("on", Value::U8(self.enabled.into()));
        put("rgb", Value::I8(self.saved_rgb.unwrap_or(-1)));
        put("monon", Value::U8(self.displays_owed.into()));
        put("low", Value::U8(self.low_power.into()));
        put("lowpc", Value::U8(self.low_pc_only.into()));
    }

    fn low_dims(&self) -> bool {
        self.low_power && !self.low_pc_only
    }

    fn follow_network(&mut self, pc: &Pc) {
        if pc.fresh {
            let busier = pc.num("net_down").max(pc.num("net_up"));
            let bytes = if busier.is_nan() { 0.0 } else { busier };
            self.net_average += (bytes - self.net_average) / 60.0;
        }
    }

    fn sleep_hold(&self, pc: &Pc) -> String {
        let requested = |key: &str, by: &str| {
            let holders = pc.num(key);
            holders >= 1.0 && !(holders < 2.0 && ignored(pc.text(by)))
        };
        let held = |by: &str, what: &str| format!("{:.40} {what}", pc.text(by));
        if pc.at_least_one("pc.heavy") {
            held("pc.heavy_by", "busy")
        } else if pc.at_least_one("pc.disp_req") {
            held("pc.disp_req_by", "keeps the display on")
        } else if requested("pc.sys_req", "pc.sys_req_by") {
            held("pc.sys_req_by", "keeps the PC up")
        } else if requested("pc.exec_req", "pc.exec_req_by") {
            held("pc.exec_req_by", "keeps running")
        } else if self.net_average > f64::from(NIGHT_NET_HOLD_BPS) {
            format!("network {:.1} MB/s", self.net_average / 1e6)
        } else {
            String::new()
        }
    }
}

fn ignored(holder: &str) -> bool {
    !holder.is_empty() && NIGHT_REQ_IGNORE.split(',').any(|name| name.trim().eq_ignore_ascii_case(holder))
}

fn same_hold(a: &str, b: &str) -> bool {
    let words = |s: &str| -> String { s.chars().filter(|c| !c.is_ascii_digit() && *c != '.').collect() };
    words(a) == words(b)
}

fn counted_since(pc: &Pc, key: &str, from: f64) -> f64 {
    let passed = pc.num(key) - from;
    if passed < 0.0 { passed + 1_000_000.0 } else { passed }
}

fn clock_text(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

pub fn night_window() -> String {
    format!("{NIGHT_START_HOUR:02}:00-{NIGHT_END_HOUR:02}:00 after {} min", NIGHT_IDLE_ENGAGE_S / 60)
}

fn post(out: &mut Actions, title: &str, text: String, color: u32) {
    out.push(Action::Post { channel: Channel::Pc, title: title.into(), text, color, priority: 0 });
}

impl Rules {
    fn numbered(&mut self, verb: &str, command: &str, i: &Inputs, out: &mut Actions) -> Result<u32, &'static str> {
        if !i.pc.fresh {
            return Err("PC service not connected");
        }
        self.next_id = self.next_id.wrapping_add(1);
        out.push(Action::PcLine(format!("!{verb} {:x} {command}\n", self.next_id)));
        Ok(self.next_id)
    }

    pub(crate) fn send_monitors(&mut self, command: &str, i: &Inputs, out: &mut Actions) -> Result<u32, &'static str> {
        self.numbered("mon", command, i, out)
    }

    fn announce(&self, text: String, color: u32, out: &mut Actions) {
        if self.presence.dry {
            log!(out, "night: dry, would post: {text}");
        } else {
            post(out, "Night mode", text, color);
        }
    }

    fn send_lasso(&self, out: &mut Actions) {
        let on = self.night.engaged || self.night.low_power;
        out.push(Action::PcLine(format!("!night {}\n", u8::from(on))));
    }

    fn apply_dimming(&mut self, out: &mut Actions) {
        let dim = self.night.engaged || self.night.low_dims();
        let (panels, led) = if dim { (NIGHT_PANEL_PCT as u8, NIGHT_STATUS_LED_PCT as u8) } else { (100, 100) };
        self.light.dim(panels, led);
        out.push(Action::ApplyLight);
        out.push(Action::Redraw);
    }

    fn lower_rgb(&mut self, i: &Inputs, out: &mut Actions) {
        let command = format!("rgb brightness {NIGHT_RGB_PCT}");
        if self.night.saved_rgb.is_some() {
            if self.night.rgb_restore.sent_ms.is_some()
                && let Ok(id) = self.numbered("hw", &command, i, out)
            {
                self.night.rgb_restore = Retry::default();
                self.night.rgb_lowering = Some((id, false));
            }
            return;
        }
        let level = i.pc.num("hw.rgb.bright");
        if level > f64::from(NIGHT_RGB_PCT)
            && i.pc.reachable()
            && let Ok(id) = self.numbered("hw", &command, i, out)
        {
            self.night.saved_rgb = Some(libm::round(level) as i8);
            self.night.rgb_lowering = Some((id, true));
            self.night.save(out);
        }
    }

    pub(crate) fn rgb_line_failed(&mut self, id: Option<u32>, now: u64, out: &mut Actions) {
        let Some((_, first)) = self.night.rgb_lowering.take_if(|(lowering, _)| id == Some(*lowering)) else { return };
        if first {
            self.night.saved_rgb = None;
            self.night.save(out);
        } else {
            self.night.rgb_restore.sent_ms = Some(now);
        }
    }

    fn restore_rgb(&mut self, announce: bool, i: &Inputs, out: &mut Actions) {
        let Some(level) = self.night.saved_rgb.filter(|_| i.pc.reachable()) else { return };
        self.night.rgb_announce |= announce;
        let now = i.clock.ms;
        match self.night.rgb_restore.next(i.pc.text("hw.reply"), "PC LEDs back", now, out) {
            Next::Wait => {}
            Next::Send => {
                let id = self.numbered("hw", &format!("rgb brightness {level}"), i, out).ok();
                self.night.rgb_restore.sent(id, now);
            }
            Next::Done => {
                log!(out, "night: PC LEDs back to {level} %");
                if core::mem::take(&mut self.night.rgb_announce) {
                    self.announce(format!("PC LEDs back to {level} %"), YELLOW, out);
                }
                self.night.saved_rgb = None;
                self.night.save(out);
            }
        }
    }

    pub(crate) fn displays_off(&mut self, i: &Inputs, out: &mut Actions) -> Result<u32, &'static str> {
        self.night.displays_owed = true;
        self.night.displays_on = Retry::default();
        self.night.save(out);
        self.send_monitors("power all off", i, out)
    }

    fn try_displays_on(&mut self, i: &Inputs, out: &mut Actions) {
        if !self.night.displays_owed || self.night.engaged || self.presence.displays_off() || !i.pc.reachable() {
            return;
        }
        let now = i.clock.ms;
        match self.night.displays_on.next(i.pc.text("monctl.reply"), "displays on", now, out) {
            Next::Wait => {}
            Next::Send => {
                let id = self.send_monitors("power all on", i, out).ok();
                self.night.displays_on.sent(id, now);
            }
            Next::Done => {
                self.night.displays_owed = false;
                self.night.save(out);
                log!(out, "night: PC displays on");
            }
        }
    }

    pub(crate) fn displays_on_now(&mut self, i: &Inputs, out: &mut Actions) {
        self.night.displays_on.sent_ms = None;
        self.try_displays_on(i, out);
    }

    fn check_sleep(&mut self, i: &Inputs, out: &mut Actions) {
        let (now, n) = (i.clock.ms, &self.night);
        if n.sleep_sent.is_some() || n.hibernate_sent.is_some() || n.slept || n.off_by_night {
            return;
        }
        if i.pc.state != PcState::On || !i.pc.fresh {
            return;
        }
        let inactive = now as i64 - n.input_ms;
        let nobody = !n.manual && self.presence.nobody(now);
        if inactive < i64::from(NIGHT_SLEEP_S) * 1000 && !nobody {
            self.night.last_hold.clear();
            return;
        }
        let hold = n.sleep_hold(&i.pc);
        if !same_hold(&hold, &n.last_hold) {
            if hold.is_empty() {
                log!(out, "night: sleep no longer held");
            } else {
                log!(out, "night: sleep held, {hold}");
            }
        }
        let held = !hold.is_empty();
        self.night.last_hold = hold;
        if held || !elapsed(now, self.night.tried_ms, 60_000) {
            return;
        }
        self.night.tried_ms = Some(now);
        if self.presence.dry {
            log!(out, "night: dry, would sleep the PC");
            return;
        }
        if self.night_power(Deed::Sleep, i, out) {
            let seen = if nobody { ", nobody at the desk" } else { "" };
            log!(out, "night: {} min without input{seen}, putting the PC to sleep", inactive / 60_000);
        }
    }

    fn night_power(&mut self, deed: Deed, i: &Inputs, out: &mut Actions) -> bool {
        let now = i.clock.ms;
        self.night.tried_ms = Some(now);
        self.night.quiet_from = Some(now);
        self.night.woken_before = None;
        match self.request_power(deed, i, out) {
            Ok(()) if deed == Deed::Sleep => self.night.sleep_sent = Some(now),
            Ok(()) => self.night.hibernate_sent = Some(now),
            Err(why) => {
                log!(out, "night: {} not sent ({why})", deed.name());
                return false;
            }
        }
        true
    }

    pub(crate) fn night_power_failed(&mut self, asked_ms: u64) {
        let n = &mut self.night;
        n.sleep_sent.take_if(|t| *t == asked_ms);
        if n.hibernate_sent.take_if(|t| *t == asked_ms).is_some() {
            n.woken = n.woken_before.take();
        }
    }

    pub(crate) fn leaving_told(&mut self, sent: bool, out: &mut Actions) {
        let Some(text) = self.night.leaving.take() else { return };
        if sent {
            log!(out, "night: {text}");
            self.announce(text.into(), DARK, out);
        } else {
            self.night.sleep_sent = None;
            log!(out, "night: left home, the PC could not be told");
        }
    }

    fn follow_power(&mut self, i: &Inputs, out: &mut Actions) {
        let (now, on) = (i.clock.ms, i.pc.state == PcState::On);
        if self.night.sleep_sent.is_some() {
            if !on {
                self.night.sleep_sent = None;
                self.night.slept = true;
                self.night.off_by_night = true;
                let text = if self.hibernation_off() { "PC asleep" } else { "PC asleep; hibernated when you leave home" };
                log!(out, "night: {text}");
                self.announce(text.into(), DARK, out);
            } else if elapsed(now, self.night.sleep_sent, POWER_WAIT_MS) {
                self.night.sleep_sent = None;
                log!(out, "night: the PC did not go to sleep");
            }
        }
        if self.night.hibernate_sent.is_some() {
            if !on {
                self.night.hibernate_sent = None;
                self.night.slept = false;
                self.night.woken = None;
                self.night.off_by_night = true;
                log!(out, "night: PC hibernating");
                self.announce("PC hibernating, until someone powers it on".into(), DARK, out);
            } else if elapsed(now, self.night.hibernate_sent, POWER_WAIT_MS) {
                self.night.hibernate_sent = None;
                log!(out, "night: the PC did not hibernate");
            }
        }
        if self.night.woken.is_some() {
            if on && i.pc.fresh {
                if elapsed(now, self.night.tried_ms, 5000) && self.night_power(Deed::Hibernate, i, out) {
                    self.night.woken_before = self.night.woken.take();
                    log!(out, "night: woken, hibernating");
                }
            } else if elapsed(now, self.night.woken, POWER_WAIT_MS) {
                self.night.woken = None;
                self.night.slept = false;
                let how = if on { "came up without the PC service" } else { "did not come up" };
                log!(out, "night: the PC {how} after the wake, hibernate dropped");
            }
            return;
        }
        if on && self.night.off_by_night && self.night.sleep_sent.is_none() && self.night.hibernate_sent.is_none() {
            self.night.off_by_night = false;
            self.night.slept = false;
            log!(out, "night: PC powered on");
            if self.night.engaged {
                self.disengage("PC powered on", true, i, out);
            }
        }
    }

    fn has_left_home(&mut self, phone: &Phone, home: (f64, f64), out: &mut Actions) -> bool {
        let Some(fix) = phone.usable() else { return false };
        let km = geo::distance_km(home, (fix.lat, fix.lon));
        let at_home = km <= f64::from(NIGHT_LEAVE_KM);
        if !at_home && (fix.replay || fix.accuracy_m > OWNTRACKS_SWITCH_ACC_M as u32) {
            return false;
        }
        if !at_home && self.night.at_home == Some(true) {
            match self.night.far_fix {
                None => {
                    self.night.far_fix = Some(fix.taken_unix);
                    log!(out, "night: phone {km:.2} km from home (acc {} m), asking it to confirm before counting it as leaving", fix.accuracy_m);
                    out.push(Action::AskPhone);
                    return false;
                }
                Some(first) if fix.taken_unix <= first => return false,
                Some(_) => {}
            }
        }
        self.night.far_fix = None;
        self.night.at_home.replace(at_home) == Some(true) && !at_home
    }

    fn check_leaving(&mut self, i: &Inputs, out: &mut Actions) {
        let Some(home) = i.home else { return };
        if !self.has_left_home(&i.phone, home, out) {
            return;
        }
        let (now, on, n) = (i.clock.ms, i.pc.state == PcState::On, &self.night);
        if !n.enabled && !n.engaged && !n.slept {
            log!(out, "night: left home, night mode off, PC left as it is");
            return;
        }
        if n.woken.is_some() || n.hibernate_sent.is_some() {
            return;
        }
        let sleep_only = self.hibernation_off();
        if !on && sleep_only {
            log!(out, "night: left home, hibernation is off on the PC: PC left as it is");
            return;
        }
        if !on && n.slept {
            self.night.slept = false;
            self.night.woken = Some(now);
            self.night.quiet_from = Some(now);
            self.night.wake_announced = false;
            log!(out, "night: left home, waking the PC to hibernate it");
            if let Err(why) = self.wake_pc(true, i, out) {
                self.night_wake_done(Some(why), out);
            }
            return;
        }
        if !on {
            log!(out, "night: left home, PC off (not by night mode), left as it is");
            return;
        }
        let idle = i.pc.num("pc.idle_s");
        if idle < f64::from(NIGHT_LEAVE_IDLE_S) {
            let kept = if sleep_only { "put to sleep" } else { "hibernated" };
            let text = format!("You left home, but the PC was used {idle:.0} s ago: not {kept}");
            log!(out, "night: {text}");
            self.announce(text, YELLOW, out);
            return;
        }
        let (deed, text) = if sleep_only {
            (Deed::Sleep, "You left home: putting the PC to sleep (hibernation is off)")
        } else {
            (Deed::Hibernate, "You left home: hibernating the PC")
        };
        if self.night_power(deed, i, out) {
            self.night.leaving = Some(text);
        }
    }

    pub(crate) fn night_wake_done(&mut self, failure: Option<String>, out: &mut Actions) {
        if self.night.woken.is_none() || core::mem::replace(&mut self.night.wake_announced, true) {
            return;
        }
        let text = match failure {
            None => "You left home: waking the PC to hibernate it",
            Some(why) => {
                self.night.woken = None;
                log!(out, "night: wake failed: {why}");
                "You left home; the PC could not be woken to hibernate"
            }
        };
        self.announce(text.into(), DARK, out);
    }

    pub fn night_power_quiet(&self, now: u64) -> bool {
        self.night.quiet_from.is_some_and(|t| now - t < POWER_WAIT_MS as u64 + 30_000)
    }

    fn engage(&mut self, manual: bool, i: &Inputs, out: &mut Actions) {
        let now = i.clock.ms;
        let idle = Some(i.pc.num("pc.idle_s")).filter(|&s| s > 0.0 && s < 86400.0).unwrap_or(0.0);
        let n = &mut self.night;
        n.engaged = true;
        n.manual = manual;
        n.engaged_ms = now;
        n.guard = None;
        n.false_wakes = 0;
        n.due = None;
        n.desk_since = None;
        n.input_ms = now as i64 - (idle * 1000.0) as i64;
        n.engaged_minute = i.clock.minute_of_day();
        self.apply_dimming(out);
        self.lower_rgb(i, out);
        let displays = self.displays_off(i, out);
        let by = if manual { " by hand" } else { "" };
        let leds = if self.night.saved_rgb.is_some() { format!("{NIGHT_RGB_PCT} %") } else { "unchanged".into() };
        log!(out, "night: engaged{by} (PC LEDs {leds}, displays {})", displays.err().unwrap_or("off"));
        let displays = if displays.is_ok() { "off" } else { "not reached" };
        self.announce(
            format!("Engaged{by}: PC LEDs {leds}, board panels {NIGHT_PANEL_PCT} % on the PC-off screens, status LED {NIGHT_STATUS_LED_PCT} %, PC displays {displays}"),
            DARK,
            out,
        );
        self.send_lasso(out);
    }

    fn announce_end(&self, why: &str, out: &mut Actions) {
        let owed = self.night.saved_rgb.is_some();
        if self.night.low_dims() {
            log!(out, "night: off again ({why}), low power mode stays on");
            self.announce(format!("Over ({why}); low power mode stays on (PC LEDs, panels and status LED stay dimmed)"), YELLOW, out);
            return;
        }
        log!(out, "night: off again ({why}){}", if owed { ", PC LEDs go back when PcHwCtl answers" } else { "" });
        self.announce(format!("Back to normal ({why}){}", if owed { "; PC LEDs go back once the PC is on" } else { "" }), YELLOW, out);
    }

    fn disengage(&mut self, why: &str, announce: bool, i: &Inputs, out: &mut Actions) {
        self.night.engaged = false;
        self.night.manual = false;
        self.night.guard = None;
        self.apply_dimming(out);
        self.send_lasso(out);
        self.displays_on_now(i, out);
        if !self.night.low_dims() {
            self.restore_rgb(false, i, out);
        }
        if announce {
            self.announce_end(why, out);
        }
    }

    fn engage_again(&mut self, manual: bool, i: &Inputs, out: &mut Actions) {
        self.night.engaged = true;
        self.night.manual = manual;
        self.night.engaged_ms = i.clock.ms;
        self.apply_dimming(out);
        self.lower_rgb(i, out);
        let displays = self.displays_off(i, out);
        self.send_lasso(out);
        log!(out, "night: back on after a false wake (displays {})", displays.err().unwrap_or("off"));
    }

    fn dim_evening(&mut self, i: &Inputs, out: &mut Actions) {
        if MON_DIM_ENABLED == 0 || !i.clock.is_set() || !i.pc.reachable() {
            return;
        }
        let now = i.clock.ms;
        if i.clock.hours_between(MON_DIM_START_HOUR, NIGHT_END_HOUR) {
            if !self.night.morning_owed {
                self.night.morning_owed = true;
                save(out, "night", "mowed", Value::U8(1));
                log!(out, "night: evening, PC monitors dim {MON_DIM_STEP_PCT} % a minute");
            }
            if !elapsed(now, self.night.dim_ms, 60_000) {
                return;
            }
            self.night.dim_ms = Some(now);
            for monitor in 1..=(i.pc.num("mon.count") as u32).min(8) {
                let level = i.pc.num(&format!("mon.{monitor}.bright"));
                let off = i.pc.num(&format!("mon.{monitor}.power")) < 1.0;
                if !off && level > 0.0 {
                    let to = (libm::round(level) as i32 - MON_DIM_STEP_PCT).max(0);
                    let _ = self.send_monitors(&format!("bright {monitor} {to}"), i, out);
                }
            }
            return;
        }
        if !self.night.morning_owed {
            return;
        }
        match self.night.morning.next(i.pc.text("monctl.reply"), "morning brightness", now, out) {
            Next::Wait => {}
            Next::Send => {
                let id = self.send_monitors(&format!("bright all {MON_MORNING_PCT}"), i, out).ok();
                self.night.morning.sent(id, now);
            }
            Next::Done => {
                self.night.morning_owed = false;
                save(out, "night", "mowed", Value::U8(0));
                log!(out, "night: morning, PC monitors at {MON_MORNING_PCT} %");
            }
        }
    }

    fn check_wake(&mut self, guard: Guard, i: &Inputs, out: &mut Actions) {
        let now = i.clock.ms;
        let px = counted_since(&i.pc, "pc.in_px", guard.px);
        let presses = counted_since(&i.pc, "pc.in_press", guard.presses);
        let moved = px > f64::from(NIGHT_GUARD_PX) || presses >= f64::from(NIGHT_GUARD_PRESSES);
        let over = now >= guard.until;
        let seen = (self.presence.checks != guard.checks).then(|| self.presence.seen());
        let someone = seen == Some(Seen::Someone);
        let veto = seen == Some(Seen::Nobody) && moved && elapsed(now, self.night.veto_ms, i64::from(NIGHT_GUARD_VETO_MS));
        if someone || (moved && !veto && (seen.is_some() || over)) {
            self.announce_end(if someone { "someone at the desk" } else { "input on the PC" }, out);
        } else if veto || over {
            self.night.false_wakes += 1;
            if veto {
                self.night.veto_ms = Some(now);
            }
            let nobody = if seen == Some(Seen::Nobody) { ", nobody at the desk" } else { "" };
            log!(out, "night: false wake ({px:.0} px, {presses:.0} presses in {} s{nobody})", NIGHT_GUARD_MS / 1000);
            self.engage_again(guard.manual, i, out);
        } else {
            self.night.guard = Some(guard);
        }
    }

    fn poll_engaged(&mut self, in_window: bool, i: &Inputs, out: &mut Actions) {
        let now = i.clock.ms;
        let n = &self.night;
        let since_s = (now - n.engaged_ms) as f64 / 1000.0;
        let going_down = n.woken.is_some() || n.hibernate_sent.is_some() || n.sleep_sent.is_some();
        if !n.enabled && !n.manual {
            self.disengage("turned off", true, i, out);
        } else if !in_window && !n.manual {
            self.disengage(&format!("{NIGHT_END_HOUR:02}:00"), true, i, out);
        } else if i.pc.idle_s().is_some_and(|idle| idle + 3.0 < since_s) && !going_down {
            let (px, presses, manual, checks) = (i.pc.num("pc.in_px"), i.pc.num("pc.in_press"), n.manual, self.presence.checks);
            self.check_presence_now(out);
            let counted = !px.is_nan() && !presses.is_nan();
            self.disengage("input on the PC", !counted, i, out);
            if counted {
                self.night.guard = Some(Guard { until: now + NIGHT_GUARD_MS as u64, manual, px, presses, checks });
                log!(out, "night: input on the PC, off at once, checking for {} s", NIGHT_GUARD_MS / 1000);
            }
        } else if in_window {
            self.check_sleep(i, out);
        }
    }

    fn check_engage(&mut self, in_window: bool, i: &Inputs, out: &mut Actions) {
        let now = i.clock.ms;
        let idle_long = i.pc.idle_s().is_some_and(|s| s >= f64::from(NIGHT_IDLE_ENGAGE_S));
        if !in_window || i.pc.state != PcState::On || !idle_long || i.pc.at_least_one("pc.disp_req") {
            self.night.due = None;
            self.night.desk_since = None;
            return;
        }
        let (due_ms, checks) = *self.night.due.get_or_insert((now, self.presence.checks));
        let checked = self.presence.checks != checks;
        if !checked && !elapsed(now, Some(due_ms), FIRST_CHECK_MS) {
            return;
        }
        let seen = if checked { self.presence.seen() } else { Seen::Unknown };
        if seen == Seen::Someone && self.night.desk_since.is_none() {
            self.night.desk_since = Some(now);
            log!(out, "night: idle, but someone at the desk: held for {} min", NIGHT_DESK_HOLD_S / 60);
        }
        if seen == Seen::Nobody && !self.presence.nobody(now) {
            return;
        }
        let held = self.night.desk_since.is_some_and(|t| {
            seen != Seen::Nobody && (!elapsed(now, Some(t), i64::from(NIGHT_DESK_HOLD_S) * 1000) || !self.night.sleep_hold(&i.pc).is_empty())
        });
        if !held {
            self.engage(false, i, out);
        }
    }

    pub(crate) fn poll_night(&mut self, i: &Inputs, out: &mut Actions) {
        let now = i.clock.ms;
        if !elapsed(now, self.night.polled_ms, 1000) {
            return;
        }
        self.night.polled_ms = Some(now);
        let back = i.pc.fresh && !self.night.was_fresh;
        self.night.was_fresh = i.pc.fresh;
        if back || elapsed(now, self.night.lasso_ms, i64::from(NIGHT_LASSO_REPEAT_MS)) {
            self.night.lasso_ms = Some(now);
            self.send_lasso(out);
        }
        self.night.follow_network(&i.pc);
        self.follow_power(i, out);
        self.check_leaving(i, out);
        if !core::mem::replace(&mut self.night.low_applied, true) && self.night.low_power {
            self.apply_dimming(out);
        }
        if self.night.low_rgb_waiting && i.pc.reachable() {
            self.night.low_rgb_waiting = false;
            self.lower_rgb(i, out);
        }
        if !self.night.engaged && !self.night.low_dims() {
            self.restore_rgb(true, i, out);
        }
        self.try_displays_on(i, out);
        self.dim_evening(i, out);
        self.presence.watching = self.night.engaged || self.night.guard.is_some() || self.night.due.is_some();

        if let Some(guard) = self.night.guard.take() {
            self.check_wake(guard, i, out);
            return;
        }
        let in_window = i.clock.hours_between(NIGHT_START_HOUR, NIGHT_END_HOUR);
        if self.night.engaged {
            self.poll_engaged(in_window, i, out);
        } else if self.night.enabled {
            self.check_engage(in_window, i, out);
        } else {
            self.night.due = None;
            self.night.desk_since = None;
        }
    }

    pub fn enable_night(&mut self, on: bool, i: &Inputs, out: &mut Actions) {
        self.night.enabled = on;
        self.night.save(out);
        log!(out, "night: mode {}", if on { "on" } else { "off" });
        let text = if on { format!("Turned on: engages {} without input on the PC", night_window()) } else { "Turned off".into() };
        self.announce(text, GREY, out);
        if on {
            return;
        }
        if self.night.guard.take_if(|g| !g.manual).is_some() {
            self.announce_end("turned off", out);
        }
        if self.night.engaged {
            self.disengage("turned off", true, i, out);
        }
    }

    pub fn start_night(&mut self, on: bool, i: &Inputs, out: &mut Actions) {
        if self.night.guard.take().is_some() && !on {
            self.announce_end("ended by hand", out);
        }
        if on && !self.night.engaged {
            self.engage(true, i, out);
        } else if !on && self.night.engaged {
            self.disengage("ended by hand", true, i, out);
        }
    }

    pub fn set_low_power(&mut self, on: bool, i: &Inputs, out: &mut Actions) {
        self.switch_low_power(on, "by hand", false, i, out);
    }

    pub(crate) fn switch_low_power(&mut self, on: bool, why: &str, pc_only: bool, i: &Inputs, out: &mut Actions) {
        let upgrade = on && self.night.low_pc_only && !pc_only;
        if on == self.night.low_power && !upgrade {
            return;
        }
        let was_pc_only = self.night.low_pc_only;
        self.night.low_power = on;
        self.night.low_pc_only = on && pc_only;
        self.night.save(out);
        self.apply_dimming(out);
        self.send_lasso(out);
        if on && !upgrade {
            self.night.low_minute = i.clock.minute_of_day();
        }
        self.night.low_rgb_waiting = false;
        let (text, color) = if on && pc_only {
            (format!("On {why}: Process Lasso night config (E-cores, efficiency mode) on the PC only; PC LEDs, board panels and status LED unchanged"), DARK)
        } else if on {
            self.lower_rgb(i, out);
            self.night.low_rgb_waiting = self.night.saved_rgb.is_none() && !i.pc.reachable();
            let leds = if self.night.saved_rgb.is_some() {
                format!("{NIGHT_RGB_PCT} %")
            } else if self.night.low_rgb_waiting {
                format!("{NIGHT_RGB_PCT} % once PcHwCtl answers")
            } else {
                "unchanged".into()
            };
            (format!("On {why}: Process Lasso night config (E-cores, efficiency mode), PC LEDs {leds}, board panels {NIGHT_PANEL_PCT} %, status LED {NIGHT_STATUS_LED_PCT} %"), DARK)
        } else if self.night.engaged {
            (format!("Off {why}; night mode is still engaged"), YELLOW)
        } else {
            self.restore_rgb(false, i, out);
            let board = if was_pc_only { "" } else { ", panels and status LED back to normal" };
            let leds = if self.night.saved_rgb.is_some() { "; PC LEDs go back once the PC is on" } else { "" };
            (format!("Off {why}: Process Lasso day config{board}{leds}"), YELLOW)
        };
        log!(out, "night: low power mode {}", text.replacen('O', "o", 1));
        post(out, "Low power mode", text, color);
    }

    pub fn low_power(&self) -> bool {
        self.night.low_power
    }

    pub fn low_power_pc_only(&self) -> bool {
        self.night.low_pc_only
    }

    pub fn night_enabled(&self) -> bool {
        self.night.enabled
    }

    pub fn night_engaged(&self) -> bool {
        self.night.engaged
    }

    pub(crate) fn night_covers(&self, i: &Inputs) -> bool {
        self.night.enabled && i.clock.hours_between(NIGHT_START_HOUR, NIGHT_END_HOUR)
    }

    pub fn sleep_hold(&self, pc: &Pc) -> String {
        self.night.sleep_hold(pc)
    }

    pub fn low_power_status(&self) -> String {
        let since = clock_text(self.night.low_minute);
        if !self.night.low_power {
            "off".into()
        } else if self.night.low_pc_only {
            format!("on since {since}, PC only (Lasso night config; nobody at the desk)")
        } else {
            format!("on since {since} (Lasso night config, LEDs {NIGHT_RGB_PCT} %, panels {NIGHT_PANEL_PCT} %, status LED {NIGHT_STATUS_LED_PCT} %)")
        }
    }

    pub fn night_status(&self, i: &Inputs) -> String {
        let (n, now) = (&self.night, i.clock.ms);
        let owed = if n.saved_rgb.is_some() { ", LED restore owed" } else { "" };
        if n.woken.is_some() {
            "PC woken to hibernate (you left home)".into()
        } else if n.slept {
            if self.hibernation_off() { "PC asleep (hibernation off on the PC)" } else { "PC asleep, hibernated when you leave home" }.into()
        } else if let Some(guard) = &n.guard {
            format!("off for input on the PC, back on in {} s unless it is used", guard.until.saturating_sub(now) / 1000 + 1)
        } else if n.engaged {
            let left = i64::from(NIGHT_SLEEP_S) * 1000 - (now as i64 - n.input_ms);
            let nobody = !n.manual && self.presence.nobody(now);
            let hold = n.sleep_hold(&i.pc);
            let sleep = if !hold.is_empty() && (left <= 0 || nobody) {
                format!(", sleep held: {hold:.28}")
            } else if nobody {
                ", nobody at the desk: sleeping".into()
            } else if left > 0 {
                format!(", sleep in {} min", left / 60_000 + 1)
            } else {
                String::new()
            };
            let by = if n.manual { ", by hand" } else { "" };
            let wakes = if n.false_wakes > 0 { ", false wakes ignored" } else { "" };
            format!("engaged since {}{by}{wakes}{sleep}", clock_text(n.engaged_minute))
        } else if !n.enabled {
            format!("off{owed}")
        } else if let Some(since) = n.desk_since {
            match (i64::from(NIGHT_DESK_HOLD_S) * 1000 - (now - since) as i64) / 60_000 {
                left if !elapsed(now, Some(since), i64::from(NIGHT_DESK_HOLD_S) * 1000) => format!("on, held off: someone at the desk ({} min left)", left + 1),
                _ => "on, held off: someone at the desk, sleep blocked".into(),
            }
        } else if i.pc.at_least_one("pc.disp_req") {
            format!("on, held off: {:.20} keeps the display on", i.pc.text("pc.disp_req_by"))
        } else {
            format!("on: {} idle{owed}", night_window())
        }
    }

    pub fn night_command(&mut self, args: &str, i: &Inputs, out: &mut Actions) {
        match args.trim() {
            "on" => self.enable_night(true, i, out),
            "off" => self.enable_night(false, i, out),
            "start" | "test" => self.start_night(true, i, out),
            "end" => self.start_night(false, i, out),
            "low on" => self.set_low_power(true, i, out),
            "low off" => self.set_low_power(false, i, out),
            "" | "status" => {}
            _ => {
                log!(out, "night: usage night [on|off|start|end|low on|low off|status]");
                return;
            }
        }
        log!(out, "night: low power {}", self.low_power_status());
        let hold = self.sleep_hold(&i.pc);
        let pc = &i.pc;
        log!(
            out,
            "night: {} | PC idle {}{:.0} s, input {:.0} px / {:.0} presses, requests display {:.0} system {:.0} execution {:.0}, heavy {:.0}, net {:.2} MB/s | {}",
            self.night_status(i),
            if pc.at_least_one("idle.ok") { "" } else { "(stale) " },
            pc.num("pc.idle_s"),
            pc.num("pc.in_px"),
            pc.num("pc.in_press"),
            pc.num("pc.disp_req"),
            pc.num("pc.sys_req"),
            pc.num("pc.exec_req"),
            pc.num("pc.heavy"),
            self.night.net_average / 1e6,
            if hold.is_empty() { "sleep not held" } else { &hold }
        );
    }
}

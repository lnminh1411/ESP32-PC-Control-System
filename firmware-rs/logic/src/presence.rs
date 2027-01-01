//! Who is at the desk: displays off when nobody is, displays off while away, and the alert for a stranger.

use alloc::{format, string::String};

use settings::*;

use crate::{Action, Actions, Channel, Inputs, PcState, Phone, Rules, Saved, Value, elapsed, geo, log, save};

const RED: u32 = 0xE74C3C;
const RETRY_MS: i64 = 30_000;
const NOBODY_VALID_MS: u64 = 30_000;
const CHECK_JITTER_MS: u64 = 5000;
const FEED_LAG_S: f64 = 3.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Seen {
    #[default]
    Unknown,
    Nobody,
    Someone,
}

#[derive(Default)]
pub(crate) struct Presence {
    enabled: bool,
    pub(crate) dry: bool,
    pub(crate) watching: bool,
    last: Seen,
    pub(crate) checks: u32,
    checked_ms: Option<u64>,
    confidence: i32,
    why: String,
    in_room: bool,
    last_number: Option<i32>,
    nobody_run: u32,
    away: bool,
    pretend_away: Option<bool>,
    away_input: bool,
    unconfirmed_fix: Option<u32>,
    someone_run: u32,
    room_logged: bool,
    alert_ms: Option<u64>,
    alert_waiting: Option<u64>,
    desk_off: bool,
    nobody_since: Option<u64>,
    windows_off: bool,
    windows_tried: Option<u64>,
    dry_low_power: bool,
    last_hold: String,
    away_off_sent: bool,
    away_off_id: Option<u32>,
    off_ms: Option<u64>,
    off_tried: Option<u64>,
    polled_ms: Option<u64>,
    sent_every: Option<i32>,
    sent_ms: Option<u64>,
    pub(crate) afk: bool,
}

struct Report<'a> {
    seen: Seen,
    confidence: i32,
    why: &'a str,
    in_room: bool,
}

fn parse_report(text: &str) -> Option<(i32, Report<'_>)> {
    let mut words = text.split_whitespace();
    let number = words.next()?.parse().ok()?;
    let (answer, why, confidence) = (words.next()?, words.next()?, words.next()?.parse().ok()?);
    let in_room = answer == "yes" && words.next() == Some("room");
    let seen = match answer {
        "yes" if !in_room => Seen::Someone,
        "yes" | "no" => Seen::Nobody,
        _ => Seen::Unknown,
    };
    Some((number, Report { seen, confidence, why, in_room }))
}

impl Presence {
    pub(crate) fn load(saved: &mut dyn Saved) -> Self {
        Self { enabled: saved.u8("presence", "on").is_none_or(|v| v != 0), ..Default::default() }
    }

    pub(crate) fn seen(&self) -> Seen {
        if self.enabled { self.last } else { Seen::Unknown }
    }

    pub(crate) fn nobody(&self, now: u64) -> bool {
        self.enabled && self.nobody_run >= 2 && self.checked_ms.is_some_and(|t| now - t < NOBODY_VALID_MS)
    }

    pub(crate) fn displays_off(&self) -> bool {
        self.away && !self.away_input
    }

    fn note(&mut self, report: &Report, now: u64) {
        self.in_room = report.in_room;
        self.last = report.seen;
        self.confidence = report.confidence;
        self.why = report.why.into();
        self.checked_ms = Some(now);
    }

    fn is_away(&mut self, phone: &Phone, home: Option<(f64, f64)>) -> bool {
        if let Some(away) = self.pretend_away {
            return away;
        }
        let (Some(fix), Some(home)) = (phone.usable(), home) else { return false };
        if fix.accuracy_m > PRESENCE_ACC_M as u32 {
            return self.away;
        }
        let km = geo::distance_km(home, (fix.lat, fix.lon));
        if km > f64::from(PRESENCE_AWAY_KM) && !fix.replay {
            true
        } else {
            self.away && km >= f64::from(PRESENCE_HOME_KM)
        }
    }
}

impl Rules {
    pub(crate) fn check_presence_now(&self, out: &mut Actions) {
        if self.presence.enabled {
            out.push(Action::PcLine("!pres now\n".into()));
        }
    }

    fn check_intruder(&mut self, i: &Inputs, out: &mut Actions) {
        let (now, p) = (i.clock.ms, &mut self.presence);
        if !p.away {
            p.someone_run = 0;
            p.room_logged = false;
            return;
        }
        if let Some(first) = p.unconfirmed_fix {
            if p.pretend_away.is_none() && i.phone.fix.is_none_or(|f| f.taken_unix <= first) {
                p.someone_run = 0;
                return;
            }
            p.unconfirmed_fix = None;
            log!(out, "presence: a newer fix agrees the phone is away: lock and alert armed");
        }
        match p.last {
            Seen::Nobody => p.someone_run = 0,
            Seen::Someone => p.someone_run += 1,
            Seen::Unknown => {}
        }
        if p.last != Seen::Someone || p.someone_run < 2 {
            return;
        }
        let pc_used = i.pc.idle_s().is_some_and(|s| s <= f64::from(PRESENCE_USE_S));
        if p.alert_ms.is_none() && p.alert_waiting.is_none() && !pc_used {
            if !core::mem::replace(&mut p.room_logged, true) {
                log!(out, "presence: someone seen while away ({} %), PC not in use: no alert", p.confidence);
            }
            return;
        }
        p.room_logged = false;
        if p.dry {
            log!(out, "presence: dry, would lock the PC");
        } else if let Err(why) = self.lock_quietly(i, out) {
            log!(out, "presence: lock not sent ({why})");
        }
        let p = &mut self.presence;
        if p.alert_waiting.is_some() || !elapsed(now, p.alert_ms, i64::from(PRESENCE_ALERT_REPEAT_S) * 1000) {
            return;
        }
        p.alert_waiting = Some(now);
        log!(out, "presence: someone using the PC while away ({} %), PC locked", p.confidence);
        if p.pretend_away.is_none() && i.phone.age_s() > PRESENCE_FIX_FRESH_S as u32 {
            out.push(Action::AskPhone);
        }
    }

    fn follow_alert(&mut self, i: &Inputs, out: &mut Actions) {
        let (now, p) = (i.clock.ms, &mut self.presence);
        if p.alert_waiting.is_none() {
            return;
        }
        let age = if p.pretend_away.is_none() { i.phone.age_s() } else { 0 };
        let old = age > PRESENCE_FIX_FRESH_S as u32;
        if old && !elapsed(now, p.alert_waiting, i64::from(PRESENCE_ASK_WAIT_S) * 1000) {
            return;
        }
        p.alert_waiting = None;
        p.alert_ms = Some(now);
        let stale = if old { format!(" Last phone fix {} min old.", age / 60) } else { String::new() };
        let text = format!("Someone is using your PC while you are away ({} % sure). PC locked.{stale}", p.confidence);
        if p.dry {
            log!(out, "presence: dry, would alert: {text}");
        } else {
            out.push(Action::Post { channel: Channel::Pc, title: "Someone at your PC".into(), text, color: RED, priority: 2 });
        }
    }

    fn desk_back(&mut self, why: &str, i: &Inputs, out: &mut Actions) {
        let p = &mut self.presence;
        p.nobody_since = None;
        if core::mem::take(&mut p.desk_off) {
            log!(out, "presence: {why}, displays on");
        }
        if core::mem::take(&mut p.dry_low_power) {
            log!(out, "presence: dry, would end low power mode");
        }
        if self.low_power_pc_only() {
            self.switch_low_power(false, why, false, i, out);
        }
    }

    fn desk_low_power(&mut self, i: &Inputs, out: &mut Actions) {
        if self.presence.dry_low_power || self.low_power() {
            return;
        }
        let hold = self.sleep_hold(&i.pc);
        let p = &mut self.presence;
        if !hold.is_empty() {
            if hold != p.last_hold {
                log!(out, "presence: low power mode held, {hold}");
            }
            p.last_hold = hold;
            return;
        }
        p.last_hold.clear();
        if p.dry {
            p.dry_low_power = true;
            log!(out, "presence: dry, would turn low power mode on (PC only)");
        } else {
            self.switch_low_power(true, "with nobody at the desk", true, i, out);
        }
    }

    fn check_desk(&mut self, i: &Inputs, out: &mut Actions) {
        let now = i.clock.ms;
        if self.presence.last == Seen::Someone {
            self.desk_back("with someone at the desk", i, out);
            return;
        }
        if self.presence.last != Seen::Nobody || self.presence.away || self.night_engaged() || self.night_covers(i) {
            return;
        }
        let nobody_ms = now - *self.presence.nobody_since.get_or_insert(now);
        if self.presence.desk_off {
            if nobody_ms >= PRESENCE_DAY_LOW_S as u64 * 1000 {
                self.desk_low_power(i, out);
            }
            return;
        }
        let long_enough = nobody_ms + CHECK_JITTER_MS >= PRESENCE_DAY_OFF_S as u64 * 1000;
        let unused = i.pc.idle_s().is_some_and(|s| s >= f64::from(PRESENCE_DAY_IDLE_S));
        if long_enough && unused && !i.pc.at_least_one("pc.disp_req") {
            self.presence.desk_off = true;
            self.presence.off_ms = Some(now);
            log!(out, "presence: nobody at the desk, displays off");
        }
    }

    fn follow_report(&mut self, report: &Report, i: &Inputs, out: &mut Actions) {
        let p = &mut self.presence;
        p.note(report, i.clock.ms);
        p.checks = p.checks.wrapping_add(1);
        p.nobody_run = if report.seen == Seen::Nobody { p.nobody_run + 1 } else { 0 };
        self.check_intruder(i, out);
        self.check_desk(i, out);
    }

    fn read_report(&mut self, i: &Inputs, out: &mut Actions) {
        let Some((number, report)) = parse_report(i.pc.text("pc.present")) else { return };
        match self.presence.last_number.replace(number) {
            Some(before) if before == number => {}
            Some(_) => self.follow_report(&report, i, out),
            None => self.presence.note(&report, i.clock.ms),
        }
    }

    fn follow_phone(&mut self, i: &Inputs, out: &mut Actions) {
        let away = self.presence.is_away(&i.phone, i.home);
        if away == self.presence.away {
            return;
        }
        let in_use = away && i.pc.idle_s().is_some_and(|s| s < f64::from(PRESENCE_AWAY_IDLE_S));
        let p = &mut self.presence;
        p.away = away;
        p.away_input = in_use;
        p.someone_run = 0;
        p.alert_ms = None;
        p.alert_waiting = None;
        p.unconfirmed_fix = i.phone.fix.filter(|_| in_use && p.pretend_away.is_none()).map(|f| f.taken_unix);
        if in_use {
            log!(
                out,
                "presence: phone away from home, PC in use: displays stay on until {} min without input; lock and alert wait for a second fix",
                PRESENCE_AWAY_IDLE_S / 60
            );
        } else {
            log!(out, "presence: phone {}", if away { "away from home" } else { "back home" });
        }
        if p.unconfirmed_fix.is_some() {
            out.push(Action::AskPhone);
        }
        if away {
            p.desk_off = false;
            p.nobody_since = None;
        } else {
            self.desk_back("with you back home", i, out);
        }
    }

    fn follow_windows_displays(&mut self, i: &Inputs, out: &mut Actions) {
        let (now, p) = (i.clock.ms, &self.presence);
        if p.desk_off == p.windows_off || !i.pc.reachable() || !elapsed(now, p.windows_tried, RETRY_MS) {
            return;
        }
        let command = if p.desk_off { "power all sleep" } else { "power all wake" };
        let sent = if p.dry {
            log!(out, "presence: dry, would send {command}");
            Ok(0)
        } else {
            self.send_monitors(command, i, out)
        };
        let p = &mut self.presence;
        match sent {
            Ok(_) => {
                p.windows_off = p.desk_off;
                p.windows_tried = None;
            }
            Err(why) => {
                p.windows_tried = Some(now);
                log!(out, "presence: {command}: {why}, again in 30 s");
            }
        }
    }

    fn follow_displays(&mut self, i: &Inputs, out: &mut Actions) {
        let now = i.clock.ms;
        let afk = self.presence.desk_off || self.presence.displays_off();
        if afk != self.presence.afk {
            self.presence.afk = afk;
            out.push(Action::Redraw);
        }
        let idle = i.pc.idle_s();
        let input_since = |t: u64| idle.is_some_and(|s| s + FEED_LAG_S < (now - t) as f64 / 1000.0);
        if self.presence.off_ms.is_some_and(input_since) {
            self.presence.off_ms = None;
            self.desk_back("with input on the PC", i, out);
            if self.presence.away {
                self.presence.away_input = true;
                log!(out, "presence: input on the PC while away, displays on until {} min without input", PRESENCE_AWAY_IDLE_S / 60);
            }
        }
        if idle.is_some_and(|s| s >= f64::from(PRESENCE_AWAY_IDLE_S)) {
            self.presence.away_input = false;
            self.presence.unconfirmed_fix = None;
        }
        self.follow_windows_displays(i, out);
        if !self.presence.displays_off() {
            if core::mem::take(&mut self.presence.away_off_sent) {
                self.presence.off_ms = None;
                if self.presence.dry {
                    log!(out, "presence: dry, would turn the displays on");
                } else {
                    self.displays_on_now(i, out);
                }
            }
            return;
        }
        if !i.pc.reachable() {
            self.presence.away_off_sent = false;
            return;
        }
        if self.presence.away_off_sent || !elapsed(now, self.presence.off_tried, RETRY_MS) {
            return;
        }
        self.presence.off_tried = Some(now);
        if self.presence.dry {
            log!(out, "presence: dry, would turn the displays off");
        } else {
            match self.displays_off(i, out) {
                Ok(id) => self.presence.away_off_id = Some(id),
                Err(why) => return log!(out, "presence: displays off: {why}, again in 30 s"),
            }
        }
        self.presence.away_off_sent = true;
        self.presence.off_ms.get_or_insert(now);
    }

    pub(crate) fn display_line_failed(&mut self, id: Option<u32>, command: &str, now: u64, out: &mut Actions) {
        let p = &mut self.presence;
        match command {
            "power all sleep" | "power all wake" => {
                p.windows_off = command == "power all wake";
                p.windows_tried = Some(now);
            }
            "power all off" if id.is_some() && id == p.away_off_id => {
                p.away_off_sent = false;
                p.off_ms.take_if(|t| Some(*t) == p.off_tried);
            }
            _ => return,
        }
        log!(out, "presence: {command}: USB send failed, again in 30 s");
    }

    pub(crate) fn presence_line_failed(&mut self) {
        self.presence.sent_every = None;
    }

    pub(crate) fn poll_presence(&mut self, i: &Inputs, out: &mut Actions) {
        let now = i.clock.ms;
        if !elapsed(now, self.presence.polled_ms, 1000) {
            return;
        }
        self.presence.polled_ms = Some(now);
        self.follow_phone(i, out);
        self.follow_alert(i, out);
        if i.pc.state != PcState::On || !i.pc.fresh {
            self.presence.sent_every = None;
            self.presence.nobody_run = 0;
            self.presence.someone_run = 0;
            if i.pc.state != PcState::On {
                self.desk_back("with the PC off", i, out);
            }
            self.follow_displays(i, out);
            return;
        }
        if self.presence.enabled {
            self.read_report(i, out);
        }
        self.follow_displays(i, out);
        let p = &mut self.presence;
        let every = if !p.enabled {
            0
        } else if p.away || p.watching {
            PRESENCE_FAST_S
        } else if p.desk_off {
            PRESENCE_BACK_S
        } else {
            PRESENCE_DAY_S
        };
        if p.sent_every != Some(every) || elapsed(now, p.sent_ms, RETRY_MS) {
            p.sent_every = Some(every);
            p.sent_ms = Some(now);
            out.push(Action::PcLine(format!("!pres {every}\n")));
        }
    }

    pub fn enable_presence(&mut self, on: bool, i: &Inputs, out: &mut Actions) {
        if on == self.presence.enabled {
            return;
        }
        save(out, "presence", "on", Value::U8(on.into()));
        let p = &mut self.presence;
        p.enabled = on;
        p.last = Seen::Unknown;
        p.nobody_run = 0;
        p.someone_run = 0;
        p.alert_waiting = None;
        p.sent_every = None;
        if !on {
            self.desk_back("with presence detection off", i, out);
        }
        log!(out, "presence: detection {}", if on { "on" } else { "off" });
    }

    pub fn presence_enabled(&self) -> bool {
        self.presence.enabled
    }

    pub fn is_away(&self) -> bool {
        self.presence.away
    }

    pub fn is_desk_empty(&self, now: u64) -> bool {
        self.presence.nobody(now)
    }

    pub fn is_afk(&self) -> bool {
        self.presence.afk
    }

    pub fn presence_status(&self, i: &Inputs) -> String {
        let p = &self.presence;
        if !p.enabled {
            return "off".into();
        }
        if i.pc.state != PcState::On {
            return "PC not on".into();
        }
        let Some(checked) = p.checked_ms else { return "no check yet".into() };
        let what = match p.last {
            Seen::Someone => format!("someone at the desk ({} %)", p.confidence),
            Seen::Nobody if p.in_room => format!("someone in the room, not at the desk ({} %)", p.confidence),
            Seen::Nobody => "nobody at the desk".into(),
            Seen::Unknown => format!("can't tell ({})", if p.why.is_empty() { "-" } else { &p.why }),
        };
        let age = match (i.clock.ms - checked) / 1000 {
            s @ ..120 => format!("{s} s"),
            s => format!("{} min", s / 60),
        };
        format!("{what} | {age} ago{}", if p.away { " | you are away" } else { "" })
    }

    pub fn presence_command(&mut self, args: &str, i: &Inputs, out: &mut Actions) {
        let mut words = args.split_whitespace();
        match (words.next(), words.next()) {
            (Some("on"), None) => return self.enable_presence(true, i, out),
            (Some("off"), None) => return self.enable_presence(false, i, out),
            (Some("away"), Some(how)) => {
                self.presence.pretend_away = match how {
                    "on" => Some(true),
                    "off" => Some(false),
                    _ => None,
                }
            }
            (Some("seen"), Some(answer)) => {
                let seen = match answer {
                    "yes" => Seen::Someone,
                    "no" | "room" => Seen::Nobody,
                    _ => Seen::Unknown,
                };
                self.follow_report(&Report { seen, confidence: 50, why: "test", in_room: answer == "room" }, i, out);
            }
            (Some("dry"), Some(how)) => self.presence.dry = how == "on",
            (None, _) => {}
            _ => {
                log!(out, "presence: usage presence [on | off | away on|off|auto | seen yes|no|room|unknown | dry on|off]");
                return;
            }
        }
        let p = &self.presence;
        log!(
            out,
            "presence: {} | checks {}, every {} s{}{}, displays off {}",
            self.presence_status(i),
            p.checks,
            p.sent_every.unwrap_or(-1),
            if p.pretend_away.is_some() { ", phone simulated" } else { "" },
            if p.dry { ", dry" } else { "" },
            if p.displays_off() { "wanted" } else { "no" }
        );
    }
}

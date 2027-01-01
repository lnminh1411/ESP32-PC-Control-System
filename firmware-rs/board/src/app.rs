//! The main loop on core 1: owns every state, feeds it, and carries out what the parts decide.

use alloc::{boxed::Box, format, string::String, vec::Vec};
use core::sync::atomic::Ordering::Relaxed;

use embassy_executor::Spawner;
use embassy_futures::yield_now;
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use embassy_time::{Duration, Instant, with_timeout};
use esp_hal::{rng::Rng, system::software_reset};
use faces::{Face, View, diag};
use link::{
    Received,
    console::{self, Light},
    lines::Lines,
    log::clean,
    pc_state::{LedMode, Pc, PcState},
    pcwarn::{Level, Save, Warnings},
    receive,
    relay::Relay,
    shot,
    stats::Stats,
};
use logic::{Action, Actions, Deed, Inputs, Line, Rules, Saved as _, SystemKey, Value, Weather};
use net::{
    assistant::{NOTES_FILE, SONGS_FILE, WINDOWS_FILE},
    bot::Bot,
    clock::Clock,
    owntracks::{Now as Moment, Tracker},
    pushover::{self, Push},
    wol::{Mac, Wol, show_mac},
};

use crate::{
    LINES, LINES_LOST, NETWORK_CORE_S,
    bench::{self, Host, Perf},
    bot::{Asked, Errands},
    display::{Display, Now},
    files::SharedFlash,
    http,
    io::{ChipTemp, EccWatch, Lights, Pulses, Reset, Watchdog, heap},
    panels::{COUNT, H, W},
    store::Store,
    uart::Console,
    usb::{Port, Usb},
    wifi,
};

const PASS: Duration = Duration::from_millis(4);
const PORT_BYTES: usize = 4096;
const RULES_EVERY_MS: u64 = 20;
const SHOW_EVERY_MS: u64 = 8;
const SLOW_EVERY_MS: u64 = 1000;
const REBOOT_MS: u64 = 300;
const TO_PC_LIFE: Duration = Duration::from_secs(1);
const WAKE_WAIT_MS: u64 = 8000;
const NETWORK_CORE_HANG_S: u32 = 40;
const SHOT_WAIT: Duration = Duration::from_secs(1);
const UNASKED: [&str; 5] = ["!auth", "!night", "!pres", "!art", "!txt"];
const LOG_LINES_A_PASS: usize = 16;

pub enum ToPc {
    Line { text: String, purpose: Purpose },
    Key(SystemKey),
    Wake { id: u32 },
    Probe,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Rules,
    Ask(u32),
    Other,
}

pub enum Told {
    Line { purpose: Purpose, text: String, sent: bool },
    Key { key: SystemKey, sent: bool },
    Wake { id: u32, sent: bool },
    Probe { took: Option<bool> },
}

static TO_PC: Channel<CriticalSectionRawMutex, (ToPc, Instant), 16> = Channel::new();
static TOLD: Channel<CriticalSectionRawMutex, Told, 16> = Channel::new();
static SHOTS: Channel<CriticalSectionRawMutex, (u8, Vec<u16>), 1> = Channel::new();

#[embassy_executor::task]
pub async fn send_to_pc(usb: Usb) -> ! {
    loop {
        let (order, asked) = TO_PC.receive().await;
        let in_time = asked.elapsed() < TO_PC_LIFE;
        TOLD.send(match order {
            ToPc::Line { text, purpose } => {
                let sent = in_time && usb.send_line(&text).await;
                Told::Line { purpose, text, sent }
            }
            ToPc::Key(key) => Told::Key { key, sent: in_time && usb.system_control(key as u8).await },
            ToPc::Probe if in_time => Told::Probe { took: Some(usb.system_control(0).await) },
            ToPc::Probe => Told::Probe { took: None },
            ToPc::Wake { id } => Told::Wake { id, sent: in_time && usb.remote_wakeup().await },
        })
        .await;
    }
}

#[embassy_executor::task]
pub async fn feed_music(usb: Usb, music: crate::music::Music) -> ! {
    loop {
        let heard = usb.levels().await;
        music.put(heard.seq, &heard.levels);
    }
}

#[embassy_executor::task]
async fn print_shots(usb: Usb) -> ! {
    loop {
        let (panel, pixels) = SHOTS.receive().await;
        for line in shot::lines(panel.into(), W, H, &pixels) {
            if !usb.print_all(&line).await {
                break;
            }
        }
    }
}

pub struct Parts {
    pub pulses: Pulses,
    pub watchdog: Watchdog,
    pub reset: Reset,
    pub crash: Vec<String>,
    pub lights: Lights,
    pub store: Store,
    pub rules: Rules,
    pub display: Display,
    pub flash: Option<&'static SharedFlash>,
    pub chip: ChipTemp,
    pub usb: Usb,
    pub uart: Option<Console>,
}

pub struct Facts {
    pub stats: Stats,
    pub pc: PcState,
    pub phone: Tracker,
    pub clock: Clock,
    pub wol: Wol,
    pub usb: Usb,
}

pub struct Values<'a> {
    stats: &'a Stats,
    view: link::stats::View<'a>,
}

impl faces::Stats for Values<'_> {
    fn num(&self, key: &str) -> f64 {
        self.view.num(key)
    }

    fn text(&self, key: &str) -> &str {
        self.view.text(key)
    }
}

impl logic::Stats for Values<'_> {
    fn num(&self, key: &str) -> f64 {
        self.view.num(key)
    }

    fn text(&self, key: &str) -> &str {
        self.view.text(key)
    }
}

impl net::Stats for Values<'_> {
    fn num(&self, key: &str) -> f64 {
        self.view.num(key)
    }

    fn text(&self, key: &str) -> &str {
        self.view.text(key)
    }
}

impl diag::Listing for Values<'_> {
    fn numbers(&self) -> usize {
        self.stats.counts().0
    }

    fn number_at(&self, i: usize) -> (&str, f64) {
        self.stats.number_at(i)
    }

    fn texts(&self) -> usize {
        self.stats.counts().1
    }

    fn text_at(&self, i: usize) -> (&str, &str) {
        self.stats.text_at(i)
    }

    fn fresh(&self) -> bool {
        self.view.fresh()
    }
}

pub fn now_ms() -> u64 {
    Instant::now().as_millis()
}

impl Facts {
    pub fn values(&self, now: u64) -> Values<'_> {
        Values { stats: &self.stats, view: self.stats.at(now) }
    }

    pub fn moment(&self, now: u64) -> Moment {
        let mut nonce = [0; 24];
        Rng::new().read(&mut nonce);
        Moment { ms: now, unix_s: self.clock.unix_s(now), nonce }
    }

    pub fn logic_clock(&self, now: u64) -> logic::Clock {
        logic::Clock { ms: now, unix: self.clock.unix_s(now).unwrap_or(0) as u32, utc_offset_s: self.clock.zone_min() * 60 }
    }

    pub fn phone(&self, now: u64) -> logic::Phone {
        let at = self.phone.position(Moment { ms: now, unix_s: self.clock.unix_s(now), nonce: [0; 24] });
        logic::Phone {
            enabled: net::owntracks::enabled(),
            valid: at.is_some_and(|p| p.valid),
            fix: at.map(|p| logic::Fix {
                lat: p.lat,
                lon: p.lon,
                accuracy_m: p.accuracy_m,
                taken_unix: p.taken_s,
                replay: p.replay,
                age_s: p.age_s.clamp(0, u32::MAX.into()) as u32,
            }),
        }
    }

    fn logic_pc(&self) -> logic::PcState {
        match self.pc.get() {
            Pc::Unknown => logic::PcState::Unknown,
            Pc::On => logic::PcState::On,
            Pc::Off => logic::PcState::Off,
        }
    }

    fn inputs<'a>(&self, values: &'a Values<'a>, home: Option<(f64, f64)>, now: u64) -> Inputs<'a> {
        Inputs {
            clock: self.logic_clock(now),
            pc: logic::Pc { stats: values, state: self.logic_pc(), fresh: values.view.fresh(), samples: self.stats.seq() },
            phone: self.phone(now),
            home,
            usb_suspended: self.usb.suspended(),
            net_up: wifi::ip().is_some(),
            mac_known: self.wol.mac().is_some(),
            random: Rng::new().random(),
        }
    }
}

struct Waking {
    id: u32,
    until_ms: u64,
    usb: Option<Option<bool>>,
    lan: Option<Option<Result<(), String>>>,
    answer_to: Option<u32>,
}

struct Desk<'a> {
    usb: Usb,
    uart: Option<Console>,
    watchdog: &'a mut Watchdog,
    chip: &'a mut ChipTemp,
    said: Vec<String>,
}

impl Host for Desk<'_> {
    fn log(&mut self, line: &str) {
        let line = clean(line.into());
        let text = format!("{line}\n");
        self.usb.print(&text);
        self.uart.inspect(|uart| {
            uart.print(&text);
        });
        self.said.push(line);
    }

    fn feed(&mut self) {
        self.watchdog.feed();
    }

    async fn print(&mut self, text: &str) -> bool {
        self.usb.print_all(text).await
    }

    fn chip_temp(&mut self) -> f32 {
        self.chip.celsius().unwrap_or(f32::NAN)
    }
}

pub struct Sending {
    line: String,
    pub said: String,
    pub bot_id: Option<u32>,
}

enum Slow {
    Shot(u8),
    Bench(String),
}

pub struct App {
    pub facts: Facts,
    pub rules: Rules,
    pub weather: Weather,
    pub bot: Bot,
    pub errands: Errands,
    pub asked: Option<Asked>,
    pub relays: [Relay; 3],
    pub display: Display,
    pub store: Store,
    pub reset: Reset,
    crash: Vec<String>,
    pub captured: Option<Vec<String>>,
    pub sending: Option<Sending>,
    unsent: Vec<String>,
    views_before_hold: Option<[View; COUNT]>,
    warnings: Warnings,
    pulses: Pulses,
    lights: Lights,
    lit: [Option<u32>; COUNT + 1],
    watchdog: Watchdog,
    chip: ChipTemp,
    ecc: EccWatch,
    uart: Option<Console>,
    ports: [Lines; 4],
    waking: Option<Waking>,
    wakes: u32,
    slow: Vec<Slow>,
    reboot_ms: Option<u64>,
    rules_ms: u64,
    slow_ms: u64,
    chip_temp: f32,
    perf: Perf,
    flash: Option<&'static SharedFlash>,
}

impl App {
    pub fn new(parts: Parts) -> Box<App> {
        let Parts { pulses, watchdog, reset, crash, lights, mut store, rules, display, flash, chip, usb, uart } = parts;
        let now = now_ms();
        let mut found = Actions::new();
        let weather = Weather::load(&mut store, &mut found);
        let saved_mac = store.blob("wol", "mac").and_then(|mac| Mac::try_from(mac).ok());
        let warnings = {
            let store = core::cell::RefCell::new(&mut store);
            Warnings::new(|key| store.borrow_mut().i32("pcwarn", key))
        };
        let facts = Facts {
            stats: Stats::default(),
            pc: PcState::default(),
            phone: Tracker::new(net::owntracks::RULES),
            clock: Clock::new(store.i32("time", "tz_min")),
            wol: Wol::new(saved_mac),
            usb,
        };
        let mut app = Box::new(App {
            facts,
            rules,
            weather,
            bot: crate::bot::load(&mut store),
            errands: Errands::default(),
            asked: None,
            relays: [Relay::hw(), Relay::ai(), Relay::mon()],
            display,
            store,
            reset,
            crash: Vec::new(),
            captured: None,
            sending: None,
            unsent: Vec::new(),
            views_before_hold: None,
            warnings,
            pulses,
            lights,
            lit: [None; COUNT + 1],
            watchdog,
            chip,
            ecc: EccWatch::start(now),
            uart,
            ports: Default::default(),
            waking: None,
            wakes: 0,
            slow: Vec::new(),
            reboot_ms: None,
            rules_ms: 0,
            slow_ms: 0,
            chip_temp: f32::NAN,
            perf: Perf::default(),
            flash,
        });
        app.carry_out(found);
        app.log(format!("board rev 3.1, Rust | {COUNT} panels, SPI {} Hz | PSRAM free {}", settings::SPI_HZ, heap().psram_free));
        if !app.bot.enabled() {
            app.log("discord: off (no DISCORD_TOKEN in settings.h)");
        }
        let [songs, windows, notes] = [SONGS_FILE, WINDOWS_FILE, NOTES_FILE].map(|name| app.display.read_text(name));
        app.bot.assistant.load_files(&songs, &windows, notes);
        app.log(format!("discord: #act relay {}", if net::gateway::IDS.act_on() { "on" } else { "off" }));
        app.log(format!("boot: last reset: {}", reset.text()));
        net::guard_net::score(""); // the first run also loads the weights from flash
        let started = Instant::now();
        let score = net::guard_net::score(net::guard_net::SAMPLE.0);
        let verdict = if score == net::guard_net::SAMPLE.1 { "ok" } else { "WRONG" };
        app.bot.assistant.title_check = format!("self-test {verdict}, {} us a title", started.elapsed().as_micros());
        app.crash = crash.clone();
        for line in crash {
            app.log(line);
        }
        if !matches!(reset, Reset::PowerOn | Reset::Restart | Reset::Usb) {
            let lines = app.crash.clone();
            app.with_bot(|bot, world| bot.assistant.crashed(format!("The board restarted after {}", reset.text()), &lines, world));
        }
        app.rules.light.started(now);
        app
    }

    fn print(&mut self, text: &str) {
        if let Some(uart) = &self.uart {
            uart.print(text);
        }
        self.facts.usb.print(text);
    }

    pub fn print_line(&mut self, line: &str) {
        self.print(&format!("{line}\n"));
    }

    pub fn note_line(&mut self, line: String) -> Option<String> {
        let line = Some(clean(line)).filter(|l| !l.is_empty())?;
        self.bot.log_line(&line, self.facts.clock.local(now_ms()));
        self.print_line(&line);
        Some(line)
    }

    pub fn log(&mut self, line: impl Into<String>) {
        let line = self.note_line(line.into());
        if let Some((captured, line)) = self.captured.as_mut().zip(line) {
            captured.push(line);
        }
    }

    fn log_all(&mut self, lines: impl IntoIterator<Item = String>) {
        lines.into_iter().for_each(|line| self.log(line));
    }

    pub fn rule<R>(&mut self, act: impl FnOnce(&mut Rules, &Inputs, &mut Actions) -> R) -> R {
        let now = now_ms();
        let mut out = Actions::new();
        let values = self.facts.values(now);
        let result = act(&mut self.rules, &self.facts.inputs(&values, self.weather.home(), now), &mut out);
        self.carry_out(out);
        result
    }

    pub fn tell_pc(&mut self, order: ToPc) -> bool {
        TO_PC.try_send((order, Instant::now())).is_ok()
    }

    pub fn save(&mut self, space: &str, key: &str, value: &Value) {
        if !self.store.save(space, key, value) {
            self.log(format!("saved settings: {space}/{key} not saved"));
        }
    }

    pub fn carry_out(&mut self, actions: Actions) {
        for action in actions {
            match action {
                Action::Pulse { line, ms } => {
                    if !self.pulses.pulse(line, ms) {
                        let what = if line == Line::PcReset { "reset" } else { "door" };
                        return self.log(format!("{what}: refused, the last pulse is still running"));
                    }
                }
                Action::PcLine(text) => {
                    if self.captured.is_some() && (text.starts_with("!power ") || text.starts_with("!shot ")) {
                        self.sending = Some(Sending { line: text.clone(), said: String::new(), bot_id: None });
                    }
                    if !self.tell_pc(ToPc::Line { text: text.clone(), purpose: Purpose::Rules }) {
                        self.unsent.push(text);
                    }
                }
                Action::PressSystemKey(key) => {
                    let name = if key == SystemKey::Sleep { "sleep" } else { "power down" };
                    self.log(format!("power: sending {name} key (Windows applies power/sleep button settings)"));
                    if !self.tell_pc(ToPc::Key(key)) {
                        self.key_told(key, false);
                    }
                }
                Action::ApplyLight => self.light(now_ms()),
                Action::Wake { usb, lan } => self.wake(usb, lan),
                Action::AskPhone => {
                    let out = self.facts.phone.ask(self.facts.moment(now_ms()));
                    self.phone_said(out);
                }
                Action::StatusScreens(on) => self.hold_screens(on),
                Action::Redraw => self.display.views.mark_dirty(None),
                Action::Post { channel, title, text, color, priority } => {
                    let channel = match channel {
                        logic::Channel::Pc => net::bot::Channel::Pc,
                        logic::Channel::Weather => net::bot::Channel::Weather,
                    };
                    self.bot.post(channel, &title, &text, color, priority.clamp(-2, 2) as i8);
                }
                Action::Notify(what) => self.bot.notify(&what),
                Action::Note(what) => self.display.views.note_action(&what, now_ms()),
                Action::Log(line) => self.log(line),
                Action::Save { space, key, value } => self.save(space, key, &value),
                Action::UtcOffset(offset_s) => {
                    if self.facts.clock.set_zone_from_forecast(offset_s) {
                        self.log(format!("time: tz set from forecast (UTC{:+} min)", self.facts.clock.zone_min()));
                    }
                }
            }
        }
    }

    fn hold_screens(&mut self, on: bool) {
        let before = self.views_before_hold.take().unwrap_or_else(|| self.display.views.views());
        for (panel, view) in before.into_iter().enumerate().filter(|(_, view)| !view.is_auto()) {
            self.display.set_view(panel, if on { View::Status } else { view });
        }
        self.views_before_hold = on.then_some(before);
        self.display.views.mark_dirty(None);
    }

    fn line_told(&mut self, purpose: Purpose, line: &str, sent: bool) {
        let what = line.split(' ').next().unwrap_or("").trim_end();
        if !sent && !UNASKED.contains(&what) {
            self.log(format!("usb: {what} not sent to the PC"));
        }
        match purpose {
            Purpose::Rules => {
                let mut out = Actions::new();
                self.rules.pc_line_told(line, sent, now_ms(), &mut out);
                self.carry_out(out);
                self.answer_sending(line, sent);
            }
            Purpose::Ask(id) if !sent => self.ask_answered(id, "err USB send failed"),
            Purpose::Ask(_) | Purpose::Other => {}
        }
    }

    fn answer_sending(&mut self, line: &str, sent: bool) {
        let Some(Sending { said, bot_id: Some(id), .. }) = self.sending.take_if(|sending| sending.line == line) else { return };
        let said = match sent {
            true => &said,
            false if line.starts_with("!shot ") => "screenshot: USB send failed",
            false => "power: refused, USB send failed",
        };
        self.answer_bot(id, said);
    }

    fn key_told(&mut self, key: SystemKey, sent: bool) {
        let mut out = Actions::new();
        self.rules.system_key_done(key, sent, &mut out);
        self.carry_out(out);
    }

    fn hear_results(&mut self) {
        for line in core::mem::take(&mut self.unsent) {
            self.line_told(Purpose::Rules, &line, false);
        }
        while let Ok(told) = TOLD.try_receive() {
            match told {
                Told::Line { purpose, text, sent } => self.line_told(purpose, &text, sent),
                Told::Key { key, sent } => self.key_told(key, sent),
                Told::Probe { took } => self.bot.assistant.probed(took, now_ms()),
                Told::Wake { id, sent } => {
                    self.log(format!("wake: usb remote wakeup {}", if sent { "sent" } else { "failed" }));
                    if let Some(waking) = self.waking.as_mut().filter(|w| w.id == id) {
                        waking.usb = Some(Some(sent));
                    }
                }
            }
        }
        while let Ok((id, sent)) = http::WOKEN.try_receive() {
            if let Some(waking) = self.waking.as_mut().filter(|w| w.id == id) {
                waking.lan = Some(Some(sent.map_err(|e| format!("{e}"))));
            }
        }
        self.finish_wake();
    }

    fn wake(&mut self, usb: bool, lan: bool) {
        if self.waking.is_some() {
            return self.log("wake: one is already going out");
        }
        self.wakes = self.wakes.wrapping_add(1);
        let id = self.wakes;
        self.log("wake: backlights off for the wake");
        let usb = usb.then(|| if self.tell_pc(ToPc::Wake { id }) { None } else { Some(false) });
        let lan = lan.then(|| match self.facts.wol.mac() {
            None => Some(Err("no MAC known".into())),
            Some(mac) if http::WAKES.try_send(http::WakeCall { id, mac, asked: Instant::now() }).is_ok() => None,
            Some(_) => Some(Err("the last one is still going out".into())),
        });
        self.waking = Some(Waking { id, until_ms: now_ms() + WAKE_WAIT_MS, usb, lan, answer_to: None });
    }

    pub fn wake_answers_to(&mut self, bot_id: u32) -> bool {
        self.waking.as_mut().map(|w| w.answer_to = Some(bot_id)).is_some()
    }

    pub fn is_waking(&self) -> bool {
        self.waking.is_some()
    }

    fn finish_wake(&mut self) {
        let now = now_ms();
        let open = |w: &Waking| w.usb == Some(None) || w.lan == Some(None);
        let Some(waking) = self.waking.take_if(|w| !open(w) || now >= w.until_ms) else { return };
        let usb = waking.usb.map(|sent| sent.unwrap_or(false));
        let lan = waking.lan.map(|sent| sent.unwrap_or_else(|| Err("no answer".into())));
        let lan = lan.as_ref().map(|sent| sent.as_ref().map(|_| ()).map_err(String::as_str));
        let mut out = Actions::new();
        let result = self.rules.wake_done(usb, lan, now, &mut out);
        self.carry_out(out);
        if let Some(id) = waking.answer_to {
            let said = result.map_or_else(|why| format!("wake: refused, {why}"), |()| "wake: wake initiated".into());
            self.answer_bot(id, &said);
        }
    }

    pub fn phone_said(&mut self, out: net::owntracks::Out) {
        self.log_all(out.log);
        if let Some(message) = out.publish
            && http::MQTT_OUT.try_send(message).is_err()
        {
            self.log("owntracks: request not sent (queue full)");
        }
    }

    fn light(&mut self, now: u64) {
        let light = &self.rules.light;
        let fresh = self.facts.stats.at(now).fresh();
        for panel in 0..COUNT {
            let duty = light.panel_duty(panel, now);
            if self.lit[panel].replace(duty) != Some(duty) {
                self.lights.panel(panel, duty);
            }
        }
        let duty = light.led_duty(now, self.rules.going(), self.facts.logic_pc(), fresh);
        if self.lit[COUNT].replace(duty) != Some(duty) {
            self.lights.led(duty);
        }
    }

    fn sample(&mut self) {
        let now = now_ms();
        self.rule(|rules, i, out| rules.new_sample(i, out));
        let values = self.facts.values(now);
        let busy = faces::screens::ai_busy(&values);
        self.warnings.sample(&values.view, self.facts.stats.seq(), busy, now);
        let Facts { stats, clock, .. } = &mut self.facts;
        if clock.on_sample(&Values { stats, view: stats.at(now) }, now) {
            self.log(format!("time: set from PC (UTC{:+} min)", self.facts.clock.zone_min()));
        }
    }

    fn heard(&mut self, line: &str, port: Option<Port>) {
        match receive(line, &mut self.facts.stats, settings::LINK_KEY, now_ms()) {
            None => {}
            Some(Received::Answer(answer)) => match port {
                None => {
                    self.uart.inspect(|uart| {
                        uart.print(&answer);
                    });
                }
                Some(Port::Cdc) => {
                    self.facts.usb.print(&answer);
                }
                Some(Port::Bulk | Port::Hid) => {
                    if !self.tell_pc(ToPc::Line { text: answer, purpose: Purpose::Other }) {
                        self.line_told(Purpose::Other, "!auth", false);
                    }
                }
            },
            Some(Received::Sample) => self.sample(),
            Some(Received::Cover(line)) => {
                let fault = self.display.faces.cover.line(line);
                self.log_all(fault);
            }
            Some(Received::TextImage(line)) => {
                let fault = self.display.faces.images.line(line, now_ms());
                self.log_all(fault);
            }
            Some(Received::Command(line)) => self.command(line),
        }
    }

    fn read_ports(&mut self) {
        let mut buffer = [0; 256];
        for (i, port) in [None, Some(Port::Cdc), Some(Port::Bulk), Some(Port::Hid)].into_iter().enumerate() {
            let mut lines = core::mem::take(&mut self.ports[i]);
            let mut read = 0;
            while read < PORT_BYTES {
                let count = match port {
                    None => self.uart.map_or(0, |uart| uart.read(&mut buffer)),
                    Some(port) => self.facts.usb.read(port, &mut buffer),
                };
                if count == 0 {
                    break;
                }
                read += count;
                let mut bytes = &buffer[..count];
                while let Some(line) = lines.next(&mut bytes) {
                    self.heard(&line, port);
                }
            }
            self.ports[i] = lines;
        }
    }

    pub fn command(&mut self, line: &str) {
        match console::parse(line) {
            None => {}
            Some(Err(why)) => self.log(why),
            Some(Ok(action)) => self.run_command(action),
        }
    }

    fn run_command(&mut self, action: console::Action) {
        use console::Action as Do;
        let now = now_ms();
        match action {
            Do::Help => self.log_all(console::help()),
            Do::Status => self.status(),
            Do::View { panel, view: name } => {
                let panel = usize::from(panel) - 1;
                let Some(view) = View::parse(name) else { return self.log(format!("view: no view {name}")) };
                self.display.set_view(panel, view);
                self.display.views.boost(Some(panel), now);
                self.rules.light.store_view(panel, view as u8);
                self.log(format!("view: panel {} -> {name}", panel + 1));
            }
            Do::Door { button, ms } => {
                if let Err(why) = self.rule(|rules, _, out| rules.press_door(button, Some(ms), now, out)) {
                    self.log(format!("door: refused, {why}"));
                }
            }
            Do::ResetPc => {
                if let Err(why) = self.rule(|rules, _, out| rules.reset_pc(now, out)) {
                    self.log(format!("reset: refused, {why}"));
                }
            }
            Do::WakePc { .. } if self.waking.is_some() => self.log("wake: refused, one is already going out"),
            Do::WakePc { force } => {
                if let Err(why) = self.rule(|rules, i, out| rules.wake_pc(force, i, out)) {
                    self.log(format!("wake: refused, {why}"));
                }
            }
            Do::SetWakeMac(text) => match self.facts.wol.set(text) {
                Some(mac) => {
                    self.save("wol", "mac", &Value::Blob(mac.to_vec()));
                    self.log(format!("wol: MAC set to {}", show_mac(&mac)));
                }
                None => self.log("wake: usage wake mac <AA:BB:CC:DD:EE:FF>"),
            },
            Do::Going(kind) => {
                if let Err(why) = self.rule(|rules, i, out| rules.inject_going(kind, i, out)) {
                    self.log(format!("going: {why}"));
                }
            }
            Do::PowerPc(name) => {
                let asked = match Deed::parse(name) {
                    Some(deed) => self.rule(|rules, i, out| rules.request_power(deed, i, out)),
                    None => Err("unknown action (must be sleep, hibernate, restart, shutdown, lock)"),
                };
                if let Err(why) = asked {
                    self.log(format!("power: refused, {why}"));
                }
            }
            Do::Backlight { panel, light } => {
                for i in (0..COUNT).filter(|i| panel.is_none_or(|only| usize::from(only) == i + 1)) {
                    match light {
                        Light::On => self.rules.light.switch_on(i),
                        Light::Off => self.rules.light.set_level(i, 0),
                        Light::Percent(percent) => self.rules.light.set_level(i, percent),
                    }
                    self.display.views.boost(Some(i), now);
                }
                let level = |i| self.rules.light.level(i);
                self.log(format!("bl: {}/{}/{}%", level(0), level(1), level(2)));
            }
            Do::Display { on } => {
                self.rules.light.force_off(!on);
                self.log(format!("display: panels {}", if on { "on" } else { "off" }));
            }
            Do::RebootBoard => {
                self.log("reboot: restarting the board");
                self.reboot_ms.get_or_insert(now + REBOOT_MS);
            }
            Do::Hw(command) => self.relay_command(0, command),
            Do::Ai(command) => self.relay_command(1, command),
            Do::Mon(command) => self.relay_command(2, command),
            Do::Night(args) => self.rule(|rules, i, out| rules.night_command(args, i, out)),
            Do::Presence(args) => self.rule(|rules, i, out| rules.presence_command(args, i, out)),
            Do::Screenshot => match self.rule(|rules, i, out| rules.request_screenshot(i, out)) {
                Ok(()) => self.log("screenshot: requested (posts to #logging for 5 min)"),
                Err(why) => self.log(format!("screenshot: {why}")),
            },
            Do::Push { .. } if !pushover::configured() => self.log("push: Pushover not set (PUSHOVER_TOKEN, PUSHOVER_USER)"),
            Do::Push { title, body, priority } => match self.errands.pushes.add(Push::new(&title, &body, priority)) {
                Some(full) => self.log(full),
                None => self.log(format!("push: queued \"{title}\" (priority {priority})")),
            },
            Do::LedMode(mode) => {
                let (mode, name) = match mode {
                    LedMode::Auto => (logic::LedMode::Auto, "auto"),
                    LedMode::On => (logic::LedMode::On, "on"),
                    LedMode::Off => (logic::LedMode::Off, "off"),
                    LedMode::Sweep => (logic::LedMode::Sweep, "sweep"),
                };
                self.rules.light.led_mode = mode;
                self.log(format!("led: {name} (brightness {}%)", self.rules.light.led_level()));
            }
            Do::LedBrightness(percent) => {
                self.rules.light.set_led_level(percent);
                self.log(format!("led: {percent} (brightness {percent}%)"));
            }
            Do::SimulatePc(pc) => {
                self.facts.pc.simulated = pc;
                self.log(format!("pcsim: PC {}", self.facts.pc.get().name()));
            }
            Do::Perf => {
                let lines = self.perf.report(&self.display);
                self.log_all(lines);
            }
            Do::Socks => {
                let heap = heap();
                self.log(format!("socks: this firmware keeps no socket list (14 at most) | internal RAM free {}, PSRAM free {}", heap.internal_free, heap.psram_free));
            }
            Do::WifiInfo => self.wifi_order(wifi::Order::Info),
            Do::WifiScan => self.wifi_order(wifi::Order::Scan),
            Do::WifiTx(dbm) => match u8::try_from(dbm) {
                Ok(dbm) => self.wifi_order(wifi::Order::TxPower(dbm)),
                Err(_) => self.log("wifi: tx usage wifi tx <2-20>"),
            },
            Do::Bench(args) => self.slow_command(Slow::Bench(args.into())),
            Do::PcStats(filter) => {
                let lines = self.facts.stats.list(filter, now);
                self.log_all(lines);
            }
            Do::PcWarn(args) => {
                let (lines, save) = self.warnings.command(args, self.facts.stats.at(now).fresh(), now);
                self.log_all(lines);
                self.save_warning(save);
            }
            Do::FpsShow => self.log_all(self.display.fps()),
            Do::FpsBudget(percent) => {
                self.display.views.set_budget(percent);
                self.log(format!("fps: budget set to {percent}%"));
            }
            Do::FpsCap { panel, fps } => {
                self.display.views.set_cap(usize::from(panel) - 1, fps.unwrap_or(0));
                self.log(fps.map_or(format!("fps: panel {panel} cap off"), |fps| format!("fps: panel {panel} cap {fps} fps")));
            }
            Do::Vis(args) => {
                let lines = self.display.vis(args);
                self.log_all(lines);
            }
            Do::Layout(args) => {
                let lines = self.display.layout(args);
                self.log_all(lines);
            }
            Do::Face { panel, face: name } => {
                let face = crate::bot::FACES.iter().position(|f| *f == name).and_then(|at| Face::from_byte(at as u8));
                self.display.pin(usize::from(panel) - 1, face);
                self.log(format!("face: panel {panel} -> {name}"));
            }
            Do::Shot { panel } => self.slow_command(Slow::Shot(panel)),
            Do::Weather(args) => {
                let mut out = Actions::new();
                self.weather.command(args, &self.surroundings(now), &mut out);
                self.carry_out(out);
            }
            Do::Claude(what) => {
                // private: to this console only, not to the log and Discord
                let shown = self.with_bot(|bot, world| match what.split_once(' ').map_or((what, ""), |(a, b)| (a, b.trim())) {
                    ("songs" | "windows", _) => Some(bot.assistant.diary(what == "songs", world)),
                    ("notes", _) => Some(bot.assistant.notes().lines().map(Into::into).collect()),
                    ("note", line) => {
                        let (kind, text) = line.split_once(' ').unwrap_or((line, ""));
                        let done = !text.is_empty() && bot.assistant.note(kind, text, world);
                        Some(Vec::from([if done { "noted" } else { "not changed (claude note <fact|log|owner|pc|system|remove> <text>)" }.into()]))
                    }
                    _ => None,
                });
                if let Some(shown) = shown {
                    return shown.iter().for_each(|line| self.print_line(line));
                }
                let lines = self.with_bot(|bot, world| {
                    match what {
                        "now" => bot.assistant.look_now(),
                        "chat" => bot.assistant.chat_now(),
                        "allow" | "watch" => bot.assistant.arm(what == "allow", world),
                        _ => {}
                    }
                    bot.assistant.report(world)
                });
                self.log_all(lines);
            }
            Do::Discord => {
                if self.bot.gateway.ready() {
                    let _ = http::GATEWAY_FRAMES.try_send(net::gateway::Frame::Close);
                }
                http::GATEWAY_AGAIN.signal(());
                self.log(if self.bot.enabled() { "discord: connecting again" } else { "discord: off (no DISCORD_TOKEN in settings.h)" });
            }
        }
    }

    fn slow_command(&mut self, command: Slow) {
        if self.slow.is_empty() {
            self.slow.push(command);
        } else {
            self.log("busy with the last shot or bench, try again");
        }
    }

    fn wifi_order(&mut self, order: wifi::Order) {
        if wifi::ORDERS.try_send(order).is_err() {
            self.log("wifi: busy, or off");
        }
    }

    fn relay_command(&mut self, which: usize, command: &str) {
        let now = now_ms();
        let (line, said) = self.relays[which].console(command, &self.facts.stats.at(now), now);
        self.log(said);
        if let Some(text) = line
            && !self.tell_pc(ToPc::Line { text, purpose: Purpose::Other })
        {
            self.line_told(Purpose::Other, ["!hw", "!ai", "!mon"][which], false);
        }
    }

    fn save_warning(&mut self, save: Option<Save>) {
        let saved = match save {
            None => true,
            Some(Save::Set(key, value)) => self.store.save_i32("pcwarn", &key, value),
            Some(Save::Erase(key)) => self.store.erase("pcwarn", &key),
            Some(Save::EraseAll) => self.warnings.saved_keys().filter(|key| !self.store.erase("pcwarn", key)).count() == 0,
        };
        if !saved {
            self.log("pcwarn: not saved");
        }
    }

    pub fn warning_words(&self, now: u64) -> String {
        let fresh = self.facts.stats.at(now).fresh();
        self.warnings.list(fresh, now).iter().map(|w| w.words()).collect::<Vec<_>>().join(", ")
    }

    fn status(&mut self) {
        let now = now_ms();
        let light = &self.rules.light;
        let meters = crate::display::meters();
        let going = match self.rules.going() {
            logic::Going::None => String::new(),
            kind => format!(" | going {} {}s", kind.label(), self.rules.going_age_ms(now) / 1000),
        };
        let mut lines = Vec::from([format!(
            "pc {}{} | bus {:.0}% | bl {}/{}/{}% {} | door {} | led {}{going}",
            self.facts.pc.get().name(),
            if self.facts.pc.guard_left_ms(now) > 0 { " (guard)" } else { "" },
            meters.bus_percent,
            light.level(0),
            light.level(1),
            light.level(2),
            if light.is_idle() { "(idle: off)" } else { "" },
            if self.rules.door_pressed(now).is_some() { "pressing" } else { "idle" },
            match light.led_mode {
                logic::LedMode::Auto => "auto",
                logic::LedMode::On => "on",
                logic::LedMode::Off => "off",
                logic::LedMode::Sweep => "sweep",
            },
        )]);
        for (i, view) in self.display.views.views().into_iter().enumerate() {
            lines.push(format!("  panel {}: {:<6} {:5.1} fps {:6.1} KB/s", i + 1, view.name(), meters.fps[i], meters.kbps[i]));
        }
        lines.push(format!("  up {} s, last reset: {}", now / 1000, self.reset.text()));
        lines.extend(self.crash.iter().map(|line| format!("  {line}")));
        let ip = crate::bot::ip_text();
        let discord = if self.bot.gateway.ready() { "online" } else { "offline" };
        lines.push(format!("  wifi {} {} dBm | discord {discord}", if ip.is_empty() { "down" } else { &ip }, wifi::rssi()));
        let (numbers, texts) = self.facts.stats.counts();
        lines.push(format!("  pc stats: {numbers} numbers, {texts} texts, {}", self.facts.stats.at(now).state()));
        let mac = self.facts.wol.mac().map_or("unknown".into(), |mac| show_mac(&mac));
        lines.push(format!("  wol mac {mac} | usb {}", if self.facts.usb.suspended() { "suspended" } else { "active" }));
        self.log_all(lines);
    }

    fn follow_usb(&mut self) {
        while let Some((event, at_ms)) = self.facts.usb.event() {
            let (_, line) = self.facts.pc.usb(event, at_ms);
            self.log(line);
        }
    }

    fn forward_log(&mut self) {
        for _ in 0..LOG_LINES_A_PASS {
            let Ok(line) = LINES.try_receive() else { break };
            self.note_line(line);
        }
        let lost = LINES_LOST.swap(0, Relaxed);
        if lost > 0 {
            self.note_line(format!("log: {lost} lines lost"));
        }
    }

    fn once_a_second(&mut self, now: u64) {
        self.perf.stop_if_unused();
        self.chip_temp = self.chip.celsius().unwrap_or(f32::NAN);
        if let Some(line) = self.ecc.poll(now, self.facts.pc.get().name()) {
            self.log(line);
        }
        let Facts { stats, wol, .. } = &mut self.facts;
        let learned = wol.learn(&Values { stats, view: stats.at(now) }, now);
        self.log_all(learned);
        if let Some(mac) = self.facts.wol.mac_to_save(now) {
            self.save("wol", "mac", &Value::Blob(mac.to_vec()));
        }
        if let Some(minutes) = self.facts.clock.zone_to_save(now)
            && !self.store.save_i32("time", "tz_min", minutes)
        {
            self.log("time: zone not saved");
        }
        if wifi::ip().is_some() && self.weather.may_ask_phone(&self.facts.phone(now)) {
            let out = self.facts.phone.ask_if_stale(self.facts.moment(now));
            self.phone_said(out);
        }
    }

    fn pass(&mut self) {
        self.read_ports();
        self.follow_usb();
        self.hear_results();
        self.forward_log();
        let now = now_ms();
        if now >= self.rules_ms {
            self.rules_ms = now + RULES_EVERY_MS;
            self.rule(|rules, i, out| rules.poll(i, out));
            for i in 0..self.relays.len() {
                let reply = self.relays[i].new_reply(&self.facts.stats.at(now));
                self.log_all(reply);
            }
            self.follow_ask(now);
            self.network(now);
        }
        if now >= self.slow_ms {
            self.slow_ms = now + SLOW_EVERY_MS;
            self.once_a_second(now);
        }
        if self.reboot_ms.is_some_and(|at| now >= at) {
            self.pulses.release_all();
            software_reset();
        }
    }

    fn feed_watchdog(&mut self) {
        let silent_s = (Instant::now().as_secs() as u32).saturating_sub(NETWORK_CORE_S.load(Relaxed));
        if Instant::now().as_secs() >= u64::from(crate::io::SETTLED_S) {
            crate::io::settled();
        }
        if silent_s < NETWORK_CORE_HANG_S {
            self.watchdog.feed();
        }
    }

    async fn show<R>(&mut self, act: impl AsyncFnOnce(&mut Display, &mut Desk, &Now<Values>) -> R) -> R {
        let now = now_ms();
        let values = self.facts.values(now);
        let (fresh, clock) = (values.view.fresh(), self.facts.logic_clock(now));
        let warnings: Vec<_> = self
            .warnings
            .list(fresh, now)
            .iter()
            .map(|w| faces::PcWarn { label: w.label, value: w.value, limit: w.limit, temp: w.temp, level: shown_level(w.level) })
            .collect();
        let level = |load: &str, heat: &str| shown_level(self.warnings.level(load, fresh, now).max(self.warnings.level(heat, fresh, now)));
        let levels = faces::pc::Warnings {
            cpu: level("cpu_load", "cpu_temp"),
            ram: shown_level(self.warnings.level("ram_load", fresh, now)),
            gpu1: level("gpu1_load", "gpu1_temp").max(shown_level(self.warnings.level("gpu1_vram_pct", fresh, now))),
            gpu2: level("gpu2_load", "gpu2_temp"),
        };
        let weather = self.weather.conditions().map(shown_weather);
        let rain = self.weather.home_rain();
        let rain = faces::Rain {
            active: rain.active,
            raining: rain.raining,
            watch: rain.watch,
            eta_min: rain.minutes_to_start(&clock).unwrap_or(0) as i32,
            left_min: rain.minutes_left(&clock).map(|m| m as i32),
            start_unix: rain.start.into(),
            end_unix: rain.end.into(),
            mmh: rain.mmh,
            from: rain.from,
            dry_km: rain.dry_km as u16,
            tier: rain.tier.name(),
            source: rain.seen_by_short(),
            usual_min: rain.kind.usual_minutes().map(|(low, high)| (low as i32, high as i32)),
        };
        let storm = self.weather.cyclone();
        let cyclone = faces::Cyclone {
            tracked: storm.tracked,
            active: storm.active,
            super_typhoon: storm.super_typhoon,
            tropical_storm: storm.tropical_storm,
            name: &storm.name,
            arrive_unix: storm.arrives.into(),
            dist_km: storm.km as u16,
            closest_km: storm.closest_km as u16,
            wind_kmh: storm.wind_kmh as u16,
        };
        let pc = self.facts.pc.get();
        let going = shown_going(self.rules.going());
        let presence = faces::screens::Presence {
            pc_on: pc == Pc::On,
            going,
            night: self.rules.night_engaged(),
            afk: self.rules.is_afk(),
            ai_busy: faces::screens::ai_busy(&values),
        };
        let going_age_ms = self.rules.going_age_ms(now) as u32;
        let (last_down, last_down_at) = self.rules.last_down();
        let status = diag::Status {
            uptime_s: now / 1000,
            power: match pc {
                Pc::Unknown => diag::Power::Unknown,
                Pc::On => diag::Power::On,
                Pc::Off => diag::Power::Off,
            },
            going,
            going_label: self.rules.going().label(),
            going_by: self.rules.going_by(),
            going_left_ms: self.rules.going_left_ms(now) as u32,
            going_age_ms,
            guard_ms: self.facts.pc.guard_left_ms(now) as u32,
            last_down,
            last_down_at,
            door: self.rules.door_pressed(now).unwrap_or(0),
            resetting: self.rules.reset_active(now),
        };
        let scene = faces::Scene {
            now_ms: now,
            stats: &values,
            seq: self.facts.stats.seq(),
            clock: clock.is_set().then(|| faces::Clock { unix: clock.unix.into(), offset_s: clock.utc_offset_s }),
            presence,
            going_age_ms,
            warnings: &warnings,
            warn_average_ms: self.warnings.average_ms() as u32,
            levels,
            weather: weather.as_ref(),
            rain: &rain,
            cyclone: &cyclone,
        };
        let going_holds_screens = self.rules.holds_status_screens();
        let mut desk = Desk { usb: self.facts.usb, uart: self.uart, watchdog: &mut self.watchdog, chip: &mut self.chip, said: Vec::new() };
        let shown = Now { scene, status, pc_off: pc == Pc::Off, going_holds_screens, chip_temp: self.chip_temp };
        let result = act(&mut self.display, &mut desk, &shown).await;
        for line in desk.said {
            self.bot.log_line(&line, self.facts.clock.local(now));
        }
        result
    }

    async fn run_slow(&mut self) {
        match self.slow.pop() {
            None => {}
            Some(Slow::Shot(panel)) => match with_timeout(SHOT_WAIT, self.display.shot(usize::from(panel) - 1)).await {
                Ok(pixels) => {
                    if SHOTS.try_send((panel, pixels)).is_err() {
                        self.log("shot: the last one is still being sent");
                    }
                }
                Err(_) => self.log("shot: the panel does not answer"),
            },
            Some(Slow::Bench(args)) => {
                let flash = self.flash;
                self.show(async |display, desk, now| bench::run(&args, desk, display, flash, now).await).await;
            }
        }
    }
}

fn shown_level(level: Level) -> faces::Warn {
    match level {
        Level::None => faces::Warn::None,
        Level::High => faces::Warn::High,
        Level::Critical => faces::Warn::Critical,
    }
}

fn shown_going(going: logic::Going) -> faces::Going {
    match going {
        logic::Going::None => faces::Going::None,
        logic::Going::Restart => faces::Going::Restart,
        logic::Going::Shutdown => faces::Going::Shutdown,
        logic::Going::UpdateRestart => faces::Going::UpdateRestart,
        logic::Going::UpdateShutdown => faces::Going::UpdateShutdown,
        logic::Going::Sleep => faces::Going::Sleep,
        logic::Going::Hibernate => faces::Going::Hibernate,
    }
}

fn shown_icon(icon: logic::Icon) -> faces::Icon {
    match icon {
        logic::Icon::Clear => faces::Icon::Clear,
        logic::Icon::Partly => faces::Icon::Partly,
        logic::Icon::Cloudy => faces::Icon::Cloudy,
        logic::Icon::Fog => faces::Icon::Fog,
        logic::Icon::Drizzle => faces::Icon::Drizzle,
        logic::Icon::Rain => faces::Icon::Rain,
        logic::Icon::Showers => faces::Icon::Showers,
        logic::Icon::Snow => faces::Icon::Snow,
        logic::Icon::Storm => faces::Icon::Storm,
    }
}

fn shown_weather(now: &logic::Conditions) -> faces::Weather<'_> {
    faces::Weather {
        place: &now.place,
        updated: &now.updated,
        temp: now.temp,
        tmax: now.high,
        tmin: now.low,
        icon: shown_icon(now.icon),
        is_day: now.is_day,
        wind_kmh: now.wind_kmh,
        wind_from_deg: now.wind_from_deg as u16,
        aqi: now.aqi,
        days: now.days.map(|day| faces::Day { name: day.name, icon: shown_icon(day.icon), tmax: day.high, tmin: day.low }),
    }
}

#[embassy_executor::task]
pub async fn run(spawner: Spawner, mut app: Box<App>) -> ! {
    let usb = app.facts.usb;
    spawner.spawn(print_shots(usb).unwrap());
    app.watchdog.follow_cores();
    let (mut soon, mut show_ms) = (false, 0);
    loop {
        app.feed_watchdog();
        app.pass();
        let now = now_ms();
        if soon || now >= show_ms {
            show_ms = now + SHOW_EVERY_MS;
            let shown = app.show(async |display, _, now| display.service(now)).await;
            app.rules.light.set_screens_idle(shown.idle);
            app.carry_out(shown.actions);
            app.light(now_ms());
            soon = shown.soon;
        }
        app.run_slow().await;
        if soon {
            yield_now().await;
        } else {
            let _ = with_timeout(PASS, usb.arrived()).await;
        }
    }
}

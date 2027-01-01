//! The network side of the main loop: Discord, phone notifications, weather requests, phone location and uploads.

use alloc::{
    format,
    string::{String, ToString},
};

use embassy_time::Duration;
use esp_hal::rng::Rng;
use logic::{Actions, Saved as _, Surroundings, Value};
use net::{
    assistant::{Around, Assistant},
    bot::{Action, Bot, Command, Peer, Saved},
    gateway::IDS,
    http::Request,
    owntracks,
    panel::{Night, Pc, World},
    pushover::{self, Push, Queue},
};

use crate::{
    app::{App, Purpose, ToPc, now_ms},
    http::{self, GatewayNews, MqttNews},
    io::heap,
    panels::COUNT,
    store::Store,
    wifi,
};

const PUSH_BODY: usize = 1024;
const PUSH_WAIT: Duration = Duration::from_secs(10);
pub const FACES: [&str; 10] = ["auto", "pc", "gif", "restart", "update", "media", "weather", "ai", "localai", "clock"];

pub struct Asked {
    id: u32,
    relay: usize,
    request: u32,
}

enum Errand {
    Weather,
    Push(Push),
}

#[derive(Default)]
pub struct Errands {
    pub pushes: Queue,
    out: Option<Errand>,
}

pub fn load(store: &mut Store) -> Bot {
    Bot::new(
        IDS,
        Saved {
            control_channel: store.str("discord", "ctl_ch").unwrap_or_default(),
            control_message: store.str("discord", "ctl_msg").unwrap_or_default(),
            tune_alerted: store.u8("tune", "alerted").is_some_and(|v| v != 0),
            assistant: Assistant::load(settings::ANTHROPIC_API_KEY, &store.str("assist", "state").unwrap_or_default()),
        },
    )
}

pub fn ip_text() -> String {
    wifi::ip().map_or_else(String::new, |ip| core::net::Ipv4Addr::from(ip).to_string())
}

impl App {
    pub fn surroundings(&self, now: u64) -> Surroundings {
        Surroundings {
            clock: self.facts.logic_clock(now),
            phone: self.facts.phone(now),
            net_up: wifi::ip().is_some(),
            discord_up: self.bot.gateway.ready(),
        }
    }

    pub fn with_bot<R>(&mut self, act: impl FnOnce(&mut Bot, &World) -> R) -> R {
        let now = now_ms();
        let (night_status, presence_status, blocks_sleep) =
            self.rule(|rules, i, _| (rules.night_status(i), rules.presence_status(i), rules.sleep_hold(&i.pc)));
        let weather = self.weather.brief(&self.facts.logic_clock(now));
        let city = match self.facts.phone(now).fix.map_or(0, |fix| fix.age_s / 3600) {
            _ if self.weather.city().is_empty() => String::new(),
            0 => self.weather.city().into(),
            hours => format!("{} (phone last heard {hours} h ago)", self.weather.city()),
        };
        let warnings = self.warning_words(now);
        let values = self.facts.values(now);
        let (rules, heap, ip) = (&self.rules, heap(), ip_text());
        let (low_status, window) = (rules.low_power_status(), logic::night_window());
        let night = Night {
            status: &night_status,
            low_status: &low_status,
            window: &window,
            enabled: rules.night_enabled(),
            engaged: rules.night_engaged(),
            low_on: rules.low_power(),
            low_pc_only: rules.low_power_pc_only(),
            power_quiet: rules.night_power_quiet(now),
        };
        let world = World {
            now_ms: now,
            unix_ms: self.facts.clock.unix_ms(now),
            local: self.facts.clock.local(now),
            stats: &values,
            stats_fresh: self.facts.stats.at(now).fresh(),
            pc: match self.facts.pc.get() {
                link::pc_state::Pc::Unknown => Pc::Unknown,
                link::pc_state::Pc::On => Pc::On,
                link::pc_state::Pc::Off => Pc::Off,
            },
            ip: &ip,
            rssi: wifi::rssi(),
            door_pressed: rules.door_pressed(now).unwrap_or(0),
            night,
            presence_on: rules.presence_enabled(),
            presence_status: &presence_status,
            hibernate_on: rules.hibernation(),
            led_on: rules.light.led_mode != logic::LedMode::Off,
            led_max: rules.light.led_level(),
            backlight: core::array::from_fn(|i| rules.light.level(i)),
            displays_off: rules.light.is_forced_off(),
            displays_idle: rules.light.is_idle(),
            faces: self.display.views.pinned().map(|face| FACES[face.map_or(0, |f| f as usize)]),
            internal_free: heap.internal_free,
            psram_free: heap.psram_free,
            reset_reason: self.reset.text(),
            around: Around {
                away: rules.is_away(),
                desk_empty: rules.is_desk_empty(now),
                ai_busy: faces::screens::ai_busy(&values),
                going: rules.going() != logic::Going::None,
                suspended: self.facts.usb.suspended(),
                pc_since_ms: self.facts.pc.up_since_ms(),
                blocks_sleep: &blocks_sleep,
                warnings: &warnings,
                weather: &weather,
                city: &city,
                random: Rng::new().random(),
            },
        };
        act(&mut self.bot, &world)
    }

    pub fn answer_bot(&mut self, id: u32, said: &str) {
        self.with_bot(|bot, world| bot.answer(id, Some(said), world));
    }

    pub fn ask_answered(&mut self, id: u32, said: &str) {
        self.asked.take_if(|asked| asked.id == id);
        self.answer_bot(id, said);
    }

    pub fn follow_ask(&mut self, now: u64) {
        let Some(Asked { id, relay, request }) = self.asked else { return };
        let reply = self.relays[relay].reply(&self.facts.stats.at(now), request);
        if let Some(reply) = reply.map(String::from) {
            self.ask_answered(id, &reply);
        }
    }

    fn ask(&mut self, id: u32, peer: Peer, command: &str) {
        let relay = match peer {
            Peer::Hardware => 0,
            Peer::LocalAi => 1,
            Peer::Monitors => 2,
        };
        let now = now_ms();
        match self.relays[relay].request(command, &self.facts.stats.at(now), now) {
            Ok((request, text)) => {
                self.asked = Some(Asked { id, relay, request });
                if !self.tell_pc(ToPc::Line { text, purpose: Purpose::Ask(id) }) {
                    self.ask_answered(id, "err USB send failed");
                }
            }
            Err(why) => self.answer_bot(id, &format!("err {why}")),
        }
    }

    fn run_for_bot(&mut self, id: u32, command: Command) {
        let waking = command == Command::Wake && !self.is_waking();
        (self.captured, self.sending) = (Some(Default::default()), None);
        self.command(&command.line());
        let said = self.captured.take().unwrap_or_default();
        if let Some(sending) = &mut self.sending {
            sending.said = said.into_iter().next().unwrap_or_default();
            sending.bot_id = Some(id);
            return;
        }
        if matches!(command, Command::LedOn(_) | Command::LedMax(_)) {
            let mut out = Actions::new();
            self.rules.light.save_led(&mut out);
            self.carry_out(out);
        }
        if !(waking && self.wake_answers_to(id)) {
            self.answer_bot(id, said.first().map_or("", String::as_str));
        }
    }

    fn follow_bot(&mut self) {
        while let Some(action) = self.bot.next_action() {
            match action {
                Action::Run { id, command } => self.run_for_bot(id, command),
                Action::Ask { id, peer, line } => self.ask(id, peer, &line),
                Action::Push(push) => {
                    let full = self.errands.pushes.add(push);
                    full.into_iter().for_each(|line| self.log(line));
                }
                Action::SaveControlPanel { channel, message } => {
                    self.save("discord", "ctl_ch", &Value::Str(channel.into()));
                    self.save("discord", "ctl_msg", &Value::Str(message));
                }
                Action::SaveTuneAlerted(on) => self.save("tune", "alerted", &Value::U8(on.into())),
                Action::SaveAssistant(text) => self.save("assist", "state", &Value::Str(text)),
                Action::SaveFile { name, text } => {
                    if !self.display.save_file(name, text.as_bytes()) {
                        self.log(format!("assistant: {name} not saved"));
                    }
                }
                Action::Probe => {
                    if !self.tell_pc(ToPc::Probe) {
                        self.bot.assistant.probed(None, now_ms());
                    }
                }
                Action::ShowLine(line) => self.display.views.note_action(&line, now_ms()),
                Action::Log(line) => self.log(line),
                Action::LogToConsole(line) => self.print_line(&link::log::clean(line)),
            }
        }
    }

    pub fn network(&mut self, now: u64) {
        self.hear_discord();
        self.hear_claude();
        let free = !http::CLAUDE_JOBS.is_full();
        let question = self.with_bot(|bot, world| {
            bot.poll(world);
            if free { bot.ask_claude(world) } else { None }
        });
        if let Some(question) = question {
            let _ = http::CLAUDE_JOBS.try_send(question);
        }
        self.follow_bot();
        self.feed_discord(now);
        self.hear_phone(now);
        self.run_errands(now);
        if let Some(time) = http::TIME.try_take() {
            self.facts.clock.set_from_network(time.unix_ms, time.at_ms);
        }
        if let Ok(layout) = http::LAYOUTS.try_receive() {
            let applied = self.display.apply_layout(&layout).map(|lines| lines.into_iter().for_each(|line| self.log(line)));
            let _ = http::LAYOUT_ANSWERS.try_send(applied);
        }
    }

    fn hear_claude(&mut self) {
        if let Ok(reply) = http::CLAUDE_REPLIES.try_receive() {
            match reply {
                Ok(reply) => self.with_bot(|bot, world| bot.claude_answered(Ok(&reply), world)),
                Err(e) => self.with_bot(|bot, world| bot.claude_answered(Err(&e.to_string()), world)),
            }
        }
    }

    fn hear_discord(&mut self) {
        while let Ok(news) = http::GATEWAY_NEWS.try_receive() {
            match news {
                GatewayNews::Open => {}
                GatewayNews::Text(text) => {
                    if self.with_bot(|bot, world| bot.gateway_text(&text, Rng::new().random(), world)) {
                        wifi::note_traffic();
                    }
                }
                GatewayNews::Closed => self.bot.gateway_closed(),
            }
        }
        if let Ok(reply) = http::REST_REPLIES.try_receive() {
            match reply {
                Ok(reply) => self.with_bot(|bot, world| bot.request_done(Ok(&reply), world)),
                Err(e) => self.with_bot(|bot, world| bot.request_done(Err(&e.to_string()), world)),
            }
        }
    }

    fn feed_discord(&mut self, now: u64) {
        while !http::GATEWAY_FRAMES.is_full()
            && let Some(frame) = self.bot.next_frame()
        {
            let _ = http::GATEWAY_FRAMES.try_send(frame);
        }
        if !http::REST_JOBS.is_full()
            && let Some(request) = self.bot.next_request(now)
        {
            let _ = http::REST_JOBS.try_send(request);
        }
    }

    fn hear_phone(&mut self, now: u64) {
        while let Ok(news) = http::MQTT_NEWS.try_receive() {
            match news {
                MqttNews::Open => self.facts.phone.set_connected(true),
                MqttNews::Closed => self.facts.phone.set_connected(false),
                MqttNews::Message { topic, payload } => {
                    let moment = self.facts.moment(now);
                    let out = self.facts.phone.message(&topic, &payload, moment);
                    self.phone_said(out);
                }
            }
        }
        let moment = self.facts.moment(now);
        let out: owntracks::Out = self.facts.phone.poll(self.weather.home(), moment);
        self.phone_said(out);
    }

    fn run_errands(&mut self, now: u64) {
        if let Ok(reply) = http::ERRAND_REPLIES.try_receive() {
            match self.errands.out.take() {
                None => {}
                Some(Errand::Weather) => match &reply {
                    Ok(reply) => self.weather_answer(reply.status, &reply.body, "", now),
                    Err(e) => self.weather_answer(0, &[], &e.to_string(), now),
                },
                Some(Errand::Push(push)) => {
                    let why = reply.as_ref().err().map(ToString::to_string).unwrap_or_default();
                    let said = self.errands.pushes.sent(&push, reply.as_ref().map_err(|_| why.as_str()));
                    said.into_iter().for_each(|line| self.log(line));
                }
            }
        }
        if self.errands.out.is_some() {
            return;
        }
        if wifi::ip().is_some()
            && let Some(push) = self.errands.pushes.take()
        {
            let request = pushover::request(&push);
            return self.send_errand(Errand::Push(push), request, PUSH_BODY, PUSH_WAIT);
        }
        let mut out = Actions::new();
        let wanted = self.weather.next_request(&self.surroundings(now), &mut out);
        self.carry_out(out);
        if let Some(wanted) = wanted {
            match Request::from_url(&wanted.url) {
                Some(request) => self.send_errand(Errand::Weather, request, wanted.max_bytes, Duration::from_millis(wanted.timeout_ms.into())),
                None => self.weather_answer(0, &[], "not an https address", now),
            }
        }
    }

    fn send_errand(&mut self, errand: Errand, request: Request, max_body: usize, wait: Duration) {
        if http::ERRANDS.try_send(http::Errand { request, max_body, wait }).is_ok() {
            self.errands.out = Some(errand);
        }
    }

    fn weather_answer(&mut self, status: u16, body: &[u8], error: &str, now: u64) {
        let mut out = Actions::new();
        self.weather.answer(&logic::Reply { status, body, error }, &self.surroundings(now), &mut out);
        self.carry_out(out);
    }
}

const _: () = assert!(COUNT == net::panel::PANELS);

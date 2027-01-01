//! The Discord bot: button clicks, watch buttons, posts, the log channel and the standing panel, as requests and actions.

use crate::{
    assistant::{Assistant, Message, Out},
    clip,
    gateway::{BRIDGE_NAMES, Event, Frame, Gateway, Ids},
    http::{Method, Reply, Request},
    panel::{self, Confirm, Panel, Pc, Tab, World},
    pushover::Push,
    same_secret,
};
use alloc::{
    collections::VecDeque,
    format,
    string::{String, ToString},
    vec::Vec,
};
use serde_json::{Value, json};

const HOST: &str = "discord.com";
const RUN_MS: u64 = 2500;
const CLICKS_MAX: usize = 6;
const NOTES_MAX: usize = 8;
const UNSAID_MAX: usize = 12;
const WORDS_WAIT_MS: u64 = 15_000;
const WATCH_MAX: usize = 4;
const WAITED_MAX_MS: u64 = 15_000;
const AGE_MAX_MS: i64 = 60_000;
const SLOTS_MAX: usize = 4;
const LOG_MAX: usize = 8 * 1024;
const LOG_LINE_MAX: usize = 240;
const LOG_POST_MAX: usize = 1900;
const LOG_EVERY_MS: u64 = 10_000;
const LOG_BEHIND_MS: u64 = 2000;
const PANEL_IDLE_MS: u64 = 120_000;
const PANEL_TOKEN_MS: u64 = 14 * 60_000;
const REDRAW_MS: u64 = 3000;
const CONTROL_SLOW_MS: u64 = 10 * 60_000;
const CONTROL_RETRY_MS: u64 = 30_000;
const BRIDGE_WAIT_MS: u64 = 20_000;
const BRIDGE_GAP_MS: u64 = 60_000;
const NOTICE_LIFE_S: u64 = 300;
const SIGNIN_HOLD_MS: u64 = 60_000;
const SIGNIN_REPEAT_MS: u64 = 3_600_000;
const DISCORD_START_MS: i64 = 1_420_070_400_000;

const GREEN: u32 = 0x57F287;
const RED: u32 = 0xED4245;
const YELLOW: u32 = 0xFEE75C;
const BLURPLE: u32 = 0x5865F2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Channel {
    Pc,
    Weather,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Peer {
    Hardware,
    LocalAi,
    Monitors,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    Door(u8),
    Wake,
    Lock,
    Sleep,
    Hibernate,
    Restart,
    Shutdown,
    Reset,
    Screenshot,
    RebootBoard,
    WeatherRefresh,
    AutoNight(bool),
    NightNow(bool),
    LowPower(bool),
    Presence(bool),
    LedOn(bool),
    LedMax(u8),
    Displays(bool),
    Brightness(u8),
    Face { panel: u8, name: &'static str },
}

impl Command {
    pub fn line(self) -> String {
        let on_off = |on: bool| if on { "on" } else { "off" };
        match self {
            Command::Door(n) => format!("door {n}"),
            Command::Wake => "wake".into(),
            Command::Lock => "power lock".into(),
            Command::Sleep => "power sleep".into(),
            Command::Hibernate => "power hibernate".into(),
            Command::Restart => "power restart".into(),
            Command::Shutdown => "power shutdown".into(),
            Command::Reset => "reset".into(),
            Command::Screenshot => "screenshot".into(),
            Command::RebootBoard => "reboot".into(),
            Command::WeatherRefresh => "weather refresh".into(),
            Command::AutoNight(on) => format!("night {}", on_off(on)),
            Command::NightNow(start) => format!("night {}", if start { "start" } else { "end" }),
            Command::LowPower(on) => format!("night low {}", on_off(on)),
            Command::Presence(on) => format!("presence {}", on_off(on)),
            Command::LedOn(on) => format!("led {}", if on { "auto" } else { "off" }),
            Command::LedMax(percent) => format!("led {percent}"),
            Command::Displays(on) => format!("display {}", on_off(on)),
            Command::Brightness(percent) => format!("bl all {percent}"),
            Command::Face { panel, name } => format!("face {panel} {name}"),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Action {
    Run { id: u32, command: Command },
    Ask { id: u32, peer: Peer, line: String },
    Push(Push),
    SaveControlPanel { channel: &'static str, message: String },
    SaveTuneAlerted(bool),
    SaveAssistant(String),
    SaveFile { name: &'static str, text: String },
    Probe,
    ShowLine(String),
    Log(String),
    LogToConsole(String),
}

const WATCH_BUTTONS: [(&str, Command); 9] = [
    ("wake", Command::Wake),
    ("sleep", Command::Sleep),
    ("lock", Command::Lock),
    ("shot", Command::Screenshot),
    ("display_off", Command::Displays(false)),
    ("display_on", Command::Displays(true)),
    ("hibernate", Command::Hibernate),
    ("restart", Command::Restart),
    ("shutdown", Command::Shutdown),
];

#[derive(Default)]
pub struct Saved {
    pub control_channel: String,
    pub control_message: String,
    pub tune_alerted: bool,
    pub assistant: Assistant,
}

#[derive(Clone)]
struct Click {
    id: String,
    token: String,
    standing: bool,
    opens: bool,
}

struct Relay {
    peer: Peer,
    what: String,
    title: &'static str,
    color: u32,
}

enum Step {
    Run(Command),
    Ask { peer: Peer, line: String, wait_ms: u64 },
}

enum Finish {
    ShowAnswer(Click),
    Show(Click, String),
    ShowNight(Click),
    Relay(Click, Relay),
    AiStatus(Click, String),
    WatchButton { name: &'static str, message: String },
    Assistant { card: u32 },
    Nothing,
}

struct Job {
    steps: VecDeque<Step>,
    finish: Finish,
    waiting: Option<(u32, u64)>,
}

struct Note {
    channel: Channel,
    title: String,
    text: String,
    color: u32,
    priority: i8,
    id: u32,
    at_ms: Option<u64>,
    line: Option<String>,
    wordable: bool,
    push_first: bool,
}

impl Note {
    fn ready(&self, now: u64) -> bool {
        !self.wordable || self.line.is_some() || self.at_ms.is_some_and(|t| now - t >= WORDS_WAIT_MS)
    }

    fn push(&self) -> Push {
        match self.line.as_deref().filter(|l| !l.is_empty()) {
            None => Push::new(&self.title, &self.text, self.priority),
            Some(line) if self.text.is_empty() => Push::new(&self.title, line, self.priority),
            Some(line) => Push::new(&self.title, &format!("{line}\n\n{}", self.text), self.priority),
        }
    }
}

enum Tag {
    Plain,
    Commands,
    Log,
    Ack { late_ms: Option<i64> },
    EditControl { plain: String, body: String },
    PostControl { plain: String, old: String },
    DropControl,
    Notice(usize),
    DropWatchMessage,
    Card(u32),
    AsOther { body: Value },
}

struct Call {
    request: Request,
    tag: Tag,
}

struct Sent {
    tag: Tag,
    what: String,
    at_ms: u64,
}

struct Slot {
    message: String,
    channel: usize,
    at_ms: u64,
}

fn add_slot(slots: &mut VecDeque<Slot>, slot: Slot) {
    if slots.len() >= SLOTS_MAX {
        slots.pop_front();
    }
    slots.push_back(slot);
}

#[derive(Default)]
struct SignIn {
    since_ms: Option<u64>,
    posted_ms: Option<u64>,
}

pub struct Bot {
    ids: Ids,
    pub gateway: Gateway,
    panel: Panel,
    frames: VecDeque<Frame>,
    actions: VecDeque<Action>,
    urgent: VecDeque<Call>,
    calls: VecDeque<Call>,
    sent: Option<Sent>,
    clicks: VecDeque<(Value, u64)>,
    watch: VecDeque<(String, String, u64)>,
    job: Option<Job>,
    last_id: u32,
    registered: bool,
    announced: bool,
    last_pc: Option<Pc>,
    notes: VecDeque<Note>,
    log: String,
    log_dropped: bool,
    log_posted_ms: Option<u64>,
    control_message: String,
    control_shown: String,
    control_synced_ms: Option<u64>,
    control_retry_ms: u64,
    confirm_until_ms: Option<u64>,
    clicked_ms: Option<u64>,
    redraw: Option<(Click, u64)>,
    own: Option<(String, u64, u64)>,
    waits: VecDeque<Slot>,
    notices: VecDeque<Slot>,
    noticed_ms: [Option<u64>; 2],
    tune_alerted: bool,
    sign_ins: [SignIn; 2],
    pub assistant: Assistant,
    last_note: u32,
    runs: VecDeque<(Command, u32)>,
    unsaid: VecDeque<Out>,
    other_refused: bool,
}

const SIGN_INS: [(&str, &str); 2] = [
    ("Claude not logged in", "The Claude card and agent runs need it. Run: claude auth login"),
    ("Antigravity not logged in", "agy has no sign-in, so its /usage read is paused. Sign in to agy (Google) on the PC."),
];

fn shown_path(path: &str) -> String {
    let secret = path.starts_with("/interactions/") || path.starts_with("/webhooks/");
    match path.match_indices('/').nth(2).filter(|_| secret) {
        Some((at, _)) => format!("{}/...", &path[..at]),
        None => clip(path, 63).into(),
    }
}

fn made_ms(id: &str) -> Option<i64> {
    id.parse::<u64>().ok().map(|id| (id >> 22) as i64 + DISCORD_START_MS)
}

fn is_too_old(id: &str, arrived_ms: u64, world: &World) -> bool {
    let age = world.unix_ms.zip(made_ms(id)).map(|(now, made)| now - made);
    world.now_ms - arrived_ms >= WAITED_MAX_MS || age.is_some_and(|ms| ms >= AGE_MAX_MS)
}

fn reply_id(reply: &Reply) -> Option<String> {
    let body: Value = serde_json::from_slice(&reply.body).ok()?;
    body["id"].as_str().map(String::from)
}

impl Bot {
    pub fn new(ids: Ids, saved: Saved) -> Self {
        let control_message = if saved.control_channel == ids.control { saved.control_message } else { String::new() };
        Self {
            ids,
            gateway: Gateway::default(),
            panel: Panel::default(),
            frames: VecDeque::new(),
            actions: VecDeque::new(),
            urgent: VecDeque::new(),
            calls: VecDeque::new(),
            sent: None,
            clicks: VecDeque::new(),
            watch: VecDeque::new(),
            job: None,
            last_id: 0,
            registered: false,
            announced: false,
            last_pc: None,
            notes: VecDeque::new(),
            log: String::new(),
            log_dropped: false,
            log_posted_ms: None,
            control_message,
            control_shown: String::new(),
            control_synced_ms: None,
            control_retry_ms: 0,
            confirm_until_ms: None,
            clicked_ms: None,
            redraw: None,
            own: None,
            waits: VecDeque::new(),
            notices: VecDeque::new(),
            noticed_ms: [None; 2],
            tune_alerted: saved.tune_alerted,
            sign_ins: Default::default(),
            assistant: saved.assistant,
            last_note: 0,
            runs: VecDeque::new(),
            unsaid: VecDeque::new(),
            other_refused: false,
        }
    }

    pub fn enabled(&self) -> bool {
        !self.ids.token.is_empty()
    }

    pub fn next_action(&mut self) -> Option<Action> {
        self.actions.pop_front()
    }

    pub fn next_frame(&mut self) -> Option<Frame> {
        self.frames.pop_front()
    }

    pub fn next_request(&mut self, now_ms: u64) -> Option<Request> {
        if self.sent.is_some() {
            return None;
        }
        let Call { request, tag } = self.urgent.pop_front().or_else(|| self.calls.pop_front())?;
        let what = format!("{} {}", request.method.name(), shown_path(request.path.strip_prefix("/api/v10").unwrap_or(&request.path)));
        self.sent = Some(Sent { tag, what, at_ms: now_ms });
        Some(request)
    }

    pub fn log_line(&mut self, line: &str, world_local: Option<crate::clock::Local>) {
        if self.ids.log.is_empty() || !self.enabled() || line.is_empty() {
            return;
        }
        let time = world_local.map_or(String::new(), |t| format!("{:02}:{:02}:{:02} ", t.hour, t.minute, t.second));
        let line = clip(line, LOG_LINE_MAX);
        if self.log.len() + time.len() + line.len() + 1 < LOG_MAX {
            self.log.extend([&time, line, "\n"]);
        } else {
            self.log_dropped = true;
        }
    }

    pub fn post(&mut self, channel: Channel, title: &str, text: &str, color: u32, priority: i8) {
        self.add_note(channel, title, text, color, priority, true);
    }

    fn add_note(&mut self, channel: Channel, title: &str, text: &str, color: u32, priority: i8, may_word: bool) {
        self.last_note = self.last_note.wrapping_add(1);
        let wordable = may_word && priority < 1 && self.enabled() && self.assistant.enabled();
        let mut note = Note {
            channel,
            title: clip(title, 127).into(),
            text: clip(text, 479).into(),
            color,
            priority,
            id: self.last_note,
            at_ms: None,
            line: None,
            wordable,
            push_first: channel == Channel::Weather || priority == 2,
        };
        if note.push_first && !wordable {
            note.push_first = false;
            self.actions.push_back(Action::Push(Push::new(title, text, priority)));
        }
        if !self.enabled() {
            return;
        }
        if self.notes.len() >= NOTES_MAX {
            return self.say(format!("discord: queue full, dropped \"{}\"", clip(title, 60)));
        }
        self.notes.push_back(note);
    }

    pub fn notify(&mut self, what: &str) {
        if !self.enabled() {
            return;
        }
        match what.strip_prefix("door B") {
            Some(button) => self.post(Channel::Pc, &format!("Door button {} pressed", clip(button, 4)), "", BLURPLE, 0),
            None => self.post(Channel::Pc, what, "", if what == "PC reset" { RED } else { BLURPLE }, 0),
        }
    }

    pub fn gateway_text(&mut self, text: &str, random: u32, world: &World) -> bool {
        let outcome = self.gateway.text(&self.ids, text, world.now_ms, random);
        if let Some(line) = outcome.log {
            self.say(line);
        }
        self.frames.extend(outcome.frame);
        match outcome.event {
            Some(Event::Online { name }) => {
                self.say(format!("discord: online as {name}"));
                if !core::mem::replace(&mut self.announced, true) {
                    let place = if world.ip.is_empty() { "Wi-Fi down" } else { world.ip };
                    self.add_note(Channel::Pc, "ESP32 PC Control is online", place, GREEN, 0, false);
                }
            }
            Some(Event::Interaction(interaction)) => self.take_click(interaction, world),
            Some(Event::BridgeMessage { channel, .. }) if world.pc != Pc::On => self.notice(channel, true, world.now_ms),
            Some(Event::BridgeMessage { channel, message }) => add_slot(&mut self.waits, Slot { message, channel, at_ms: world.now_ms }),
            Some(Event::BridgeReaction { message }) => self.waits.retain(|w| w.message != message),
            Some(Event::ActMessage { .. }) if self.watch.len() >= WATCH_MAX => self.say("discord: #act queue full, button not run"),
            Some(Event::ActMessage { message, text }) => self.watch.push_back((message, text, world.now_ms)),
            None => {}
        }
        outcome.alive
    }

    pub fn gateway_closed(&mut self) {
        self.frames.clear();
        if let Some(line) = self.gateway.closed() {
            self.say(line);
        }
    }

    fn say(&mut self, line: impl Into<String>) {
        self.actions.push_back(Action::Log(line.into()));
    }

    fn call(&self, method: Method, path: &str, body: Option<&Value>, tag: Tag) -> Call {
        let headers = Vec::from([
            ("Authorization", format!("Bot {}", self.ids.token)),
            ("Content-Type", "application/json".into()),
            ("User-Agent", "DiscordBot (https://github.com/lnminh1411/ESP32-PC-Control-System, 1.0)".into()),
        ]);
        let body = body.map_or(String::new(), Value::to_string);
        Call { request: Request { method, host: HOST.into(), path: format!("/api/v10{path}"), headers, body }, tag }
    }

    fn send(&mut self, method: Method, path: &str, body: Option<&Value>, tag: Tag) {
        let call = self.call(method, path, body, tag);
        self.calls.push_back(call);
    }

    fn quiet(&self) -> bool {
        self.job.is_none() && self.calls.is_empty() && self.urgent.is_empty() && self.sent.is_none()
    }

    fn take_click(&mut self, interaction: Value, world: &World) {
        self.clicked_ms = Some(world.now_ms);
        let text = |key: &str| interaction[key].as_str().unwrap_or("");
        let (id, token) = (text("id"), text("token"));
        let path = format!("/interactions/{id}/{token}/callback");
        let late_ms = world.unix_ms.zip(made_ms(id)).map(|(now, made)| now - made);
        let busy = self.clicks.len() >= CLICKS_MAX;
        let answer = match interaction["type"].as_i64() {
            _ if busy => json!({"type": 4, "data": {"content": "Busy, try again in a few seconds.", "flags": 64}}),
            Some(2) => json!({"type": 5, "data": {"flags": 64}}),
            Some(3) => json!({"type": 6}),
            _ => return,
        };
        if busy || !self.ids.app.is_empty() {
            let call = self.call(Method::Post, &path, Some(&answer), Tag::Ack { late_ms });
            self.urgent.push_back(call);
        }
        if !busy {
            self.clicks.push_back((interaction, world.now_ms));
        }
    }

    fn original(&self, token: &str) -> String {
        format!("/webhooks/{}/{token}/messages/@original", self.ids.app)
    }

    fn draw(&mut self, click: &Click, ask: Option<Confirm>, footer: &str, world: &World) {
        if click.standing {
            self.confirm_until_ms = ask.map(|_| world.now_ms + settings::CONTROL_PANEL_CONFIRM_MS as u64);
        }
        let message = self.panel.message(world, ask, footer, click.standing);
        if !self.ids.app.is_empty() {
            let path = self.original(&click.token);
            return self.send(Method::Patch, &path, Some(&message), Tag::Plain);
        }
        let mut body = json!({"type": if click.opens { 4 } else { 7 }, "data": message});
        if click.opens {
            body["data"]["flags"] = 64.into();
        }
        self.send(Method::Post, &format!("/interactions/{}/{}/callback", click.id, click.token), Some(&body), Tag::Plain);
    }

    fn show(&mut self, click: &Click, result: String, world: &World) {
        self.panel.result = result;
        self.draw(click, None, "", world);
    }

    fn drop_own_panel(&mut self) {
        if let Some((token, ..)) = self.own.take().filter(|_| !self.ids.app.is_empty()) {
            let path = self.original(&token);
            self.send(Method::Delete, &path, None, Tag::Plain);
        }
    }

    fn start(&mut self, steps: impl IntoIterator<Item = Step>, finish: Finish) {
        self.job = Some(Job { steps: steps.into_iter().collect(), finish, waiting: None });
    }

    fn redraw_later(&mut self, click: &Click, now_ms: u64) {
        if !self.ids.app.is_empty() && !click.token.is_empty() {
            self.redraw = Some((click.clone(), now_ms + REDRAW_MS));
        }
    }

    fn refresh_ai(&mut self, click: Click, footer: &str) {
        let status = Step::Ask { peer: Peer::LocalAi, line: "status".into(), wait_ms: 8000 };
        self.start([status], Finish::AiStatus(click, footer.into()));
    }

    fn open_tab(&mut self, click: Click, footer: &str, world: &World) {
        if *self.panel.tab(click.standing) == Tab::Ai {
            return self.refresh_ai(click, footer);
        }
        self.show(&click, footer.into(), world);
    }

    fn handle(&mut self, interaction: &Value, arrived_ms: u64, world: &World) {
        let text = |path: &str| interaction.pointer(path).and_then(Value::as_str).unwrap_or("");
        let standing = !self.control_message.is_empty() && text("/message/id") == self.control_message;
        let mut click = Click { id: text("/id").into(), token: text("/token").into(), standing, opens: false };
        if interaction["type"] == 2 {
            click.opens = true;
            self.drop_own_panel();
            self.own = Some((click.token.clone(), world.now_ms, world.now_ms));
            return self.show(&click, String::new(), world);
        }
        if is_too_old(&click.id, arrived_ms, world) {
            self.say("discord: button reached the board too late, not run");
            if text("/data/custom_id").starts_with("as_") {
                return;
            }
            return self.show(&click, "That click came too late and was not run. Press again.".into(), world);
        }
        let (id, value) = (text("/data/custom_id"), text("/data/values/0"));
        if !standing && !id.starts_with("as_") {
            if id == "close" || (id, value) == ("cat", "close") {
                self.own = Some((click.token, world.now_ms, world.now_ms));
                self.panel.result.clear();
                return self.drop_own_panel();
            }
            if let Some((_, _, touched)) = &mut self.own {
                *touched = world.now_ms;
            }
        }
        let family = id.split_once('_').map_or(id, |(family, _)| family);
        match family {
            "fan" => self.fan(click, id, value, world),
            "tune" => self.tune(click, id, value, world),
            "mon" => self.monitor(click, id, value, world),
            "rgb" => self.rgb(click, id, value, world),
            "ai" => self.local_ai(click, id, world),
            "as" => self.assistant.clicked(id, text("/message/id"), world),
            _ => self.board(click, id, value, world),
        }
    }

    fn board(&mut self, click: Click, id: &str, value: &str, world: &World) {
        let night = &world.night;
        let ask = match id {
            "reset" => Some(Confirm::Reset),
            "sleep" => Some(Confirm::Sleep),
            "restart" => Some(Confirm::Restart),
            "shutdown" => Some(Confirm::Shutdown),
            "hibernate" => Some(Confirm::Hibernate),
            "reboot" => Some(Confirm::Reboot),
            _ => None,
        };
        if let Some(ask) = ask {
            return self.draw(&click, Some(ask), ask.question(), world);
        }
        let plain = match id {
            "wake" => Some(Command::Wake),
            "lock" => Some(Command::Lock),
            "shot" => Some(Command::Screenshot),
            "wx_refresh" => Some(Command::WeatherRefresh),
            "reset_confirm" => Some(Command::Reset),
            "sleep_confirm" => Some(Command::Sleep),
            "restart_confirm" => Some(Command::Restart),
            "shutdown_confirm" => Some(Command::Shutdown),
            "hibernate_confirm" => Some(Command::Hibernate),
            "bright" if value == "0" => Some(Command::Displays(false)),
            _ => id.strip_prefix("door_").and_then(|n| n.parse().ok()).filter(|n| (1..=4).contains(n)).map(Command::Door),
        };
        if let Some(command) = plain {
            return self.start([Step::Run(command)], Finish::ShowAnswer(click));
        }
        let number = value.parse::<u8>().unwrap_or(0).min(100);
        match id {
            "cat" | "refresh" if id == "refresh" || value == "refresh" => self.open_tab(click, "Refreshed", world),
            "cat" => {
                if let Some(tab) = Tab::from_id(value) {
                    *self.panel.tab(click.standing) = tab;
                    self.open_tab(click, "", world);
                }
            }
            "led_bright" => {
                let max = number.max(10);
                self.start([Step::Run(Command::LedMax(max))], Finish::Show(click, format!("Status LED max {max} %")));
            }
            "led_toggle" => {
                let on = !world.led_on;
                let said = format!("Status LED {}", if on { "on" } else { "off" });
                self.start([Step::Run(Command::LedOn(on))], Finish::Show(click, said));
            }
            "bright" => {
                let steps = [Step::Run(Command::Displays(true)), Step::Run(Command::Brightness(number))];
                self.start(steps, Finish::Show(click, format!("Brightness {number} % on every panel")));
            }
            "night" => self.start([Step::Run(Command::AutoNight(!night.enabled))], Finish::ShowNight(click)),
            "night_now" => {
                let said = if night.engaged { "Night mode ended" } else { "Night mode started: input on the PC or End ends it" };
                self.start([Step::Run(Command::NightNow(!night.engaged))], Finish::Show(click, said.into()));
            }
            "lowpower" => {
                let on = !night.low_on || night.low_pc_only;
                let said = if on { "Low power mode on: Lasso night config, LEDs, panels and status LED dimmed" } else { "Low power mode off" };
                self.start([Step::Run(Command::LowPower(on))], Finish::Show(click, said.into()));
            }
            "presence" => {
                let on = !world.presence_on;
                let said = if on {
                    "Presence detection on: desk checks by the camera again"
                } else {
                    "Presence detection off: no camera checks; night mode goes by input alone"
                };
                self.start([Step::Run(Command::Presence(on))], Finish::Show(click, said.into()));
            }
            "reboot_confirm" => {
                self.show(&click, "Board restarting, back in ~30 s".into(), world);
                self.say("discord: board restart requested");
                self.start([Step::Run(Command::RebootBoard)], Finish::Nothing);
            }
            "dc_reconnect" => {
                self.show(&click, "Reconnecting to Discord".into(), world);
                self.frames.push_back(Frame::Close);
            }
            _ => {
                if let Some(group) = id.strip_prefix("rgbg_") {
                    self.panel.rgb_group = settings::HW_RGB_GROUPS.iter().position(|g| g[0] == group).unwrap_or(self.panel.rgb_group);
                    let said = format!("RGB picks now go to {}", self.panel.rgb_group()[1]);
                    return self.show(&click, said, world);
                }
                let panel = id.strip_prefix("face_").and_then(|n| n.parse().ok()).filter(|n| (1..=panel::PANELS as u8).contains(n));
                let face = panel::FACES.iter().find(|f| f[0] == value);
                if let Some((panel, [name, _])) = panel.zip(face) {
                    self.start([Step::Run(Command::Face { panel, name })], Finish::ShowAnswer(click));
                }
            }
        }
    }

    fn relay(&mut self, click: Click, relay: Relay, lines: Vec<String>, wait_ms: u64) {
        let peer = relay.peer;
        let steps: Vec<_> = lines.into_iter().map(|line| Step::Ask { peer, line, wait_ms }).collect();
        self.start(steps, Finish::Relay(click, relay));
    }

    fn rgb(&mut self, click: Click, id: &str, value: &str, world: &World) {
        let [group, _] = self.panel.rgb_group();
        let hex = value.len() == 7 && value.starts_with('#') && value[1..].bytes().all(|b| b.is_ascii_hexdigit());
        let (line, what) = match (id, value) {
            ("rgb_mode", "auto") => (format!("rgb release {group}"), format!("RGB {group} back to PcHwCtl rules")),
            ("rgb_mode", "static" | "breathing") => {
                let color = &self.panel.rgb_color;
                (format!("rgb mode {group} {value} {color}"), format!("RGB {group}: {value} {}", panel::color_label(color)))
            }
            ("rgb_mode", "off" | "rainbow" | "gradient") => (format!("rgb mode {group} {value}"), format!("RGB {group}: {value}")),
            ("rgb_color", _) if hex => {
                self.panel.rgb_color = value.into();
                let mode = if self.panel.rgb_breathing { "breathing" } else { "static" };
                (format!("rgb mode {group} {mode} {value}"), format!("RGB {group}: {mode} {}", panel::color_label(value)))
            }
            ("rgb_bright", _) => {
                let bright = value.parse::<u8>().unwrap_or(0).min(100);
                (format!("rgb brightness {bright}"), format!("RGB brightness {bright} %"))
            }
            _ => return self.draw(&click, None, "", world),
        };
        if id == "rgb_mode" {
            self.panel.rgb_breathing = value == "breathing";
        }
        self.relay(click, Relay { peer: Peer::Hardware, what, title: "PC Case RGB LEDs", color: 0x9B59B6 }, [line].into(), 3000);
    }

    fn fan(&mut self, click: Click, id: &str, value: &str, world: &World) {
        let [target, label] = self.panel.fan_target();
        let hold = self.panel.fan_hold_min();
        let known = |from: &[[&str; 2]]| from.iter().any(|c| c[0] == value);
        let (verb, rest, what) = match id {
            "fan_target" => {
                let at = settings::HW_FAN_TARGETS.iter().position(|t| t[0] == value);
                self.panel.fan_target = at.unwrap_or(self.panel.fan_target);
                let said = format!("Fan picks now go to {}", self.panel.fan_target()[1]);
                return self.show(&click, said, world);
            }
            "fan_hold" => {
                self.panel.fan_hold = (self.panel.fan_hold + 1) % settings::HW_FAN_HOLD_MIN.len();
                let said = format!("Speed picks now hold {} min", self.panel.fan_hold_min());
                return self.show(&click, said, world);
            }
            "fan_pct" => {
                let percent = value.parse::<u8>().unwrap_or(0).clamp(20, 100);
                ("set", format!(" {percent} {}", hold * 60), format!("{label}: {percent} % for {hold} min"))
            }
            "fan_curve" if known(&panel::FAN_CURVES) => ("curve", format!(" {value}"), format!("{label}: curve {value}")),
            "fan_zr" if target.starts_with("gpu-") && known(&panel::FAN_ZERO_RPM) => {
                ("zerorpm", format!(" {value}"), format!("{label}: Zero RPM {value}"))
            }
            "fan_release" => ("release", String::new(), format!("{label} back to PcHwCtl curves")),
            _ => return self.draw(&click, None, "", world),
        };
        let keys: &[&str] = if target == "case" { &settings::HW_FAN_CASE_KEYS } else { &[target] };
        let lines = keys.iter().map(|key| format!("fan {verb} {key}{rest}")).collect();
        self.relay(click, Relay { peer: Peer::Hardware, what, title: "PC Fan Control", color: 0x1ABC9C }, lines, 3000);
    }

    fn tune(&mut self, click: Click, id: &str, value: &str, world: &World) {
        let (line, what) = match id {
            "tune_stable" => ("tune stable".into(), "GPU stability guard reset, profile reapplied".into()),
            "tune_p" if panel::tune_profiles(world.stats).iter().any(|name| name == value) => {
                (format!("tune set {}", clip(value, 100)), format!("GPU profile: {}", clip(value, 100)))
            }
            _ => return self.show(&click, "Unknown profile, refresh the panel".into(), world),
        };
        self.relay(click, Relay { peer: Peer::Hardware, what, title: "PC GPU Tuning", color: 0xED7D31 }, [line].into(), 8000);
    }

    fn monitor(&mut self, click: Click, id: &str, value: &str, world: &World) {
        let on_off = |on: bool| if on { "on" } else { "off" };
        let name = self.panel.monitor_name(world.stats);
        let target = self.panel.monitor(world.stats).map_or("all".into(), |n| n.to_string());
        let (line, what) = match id {
            "mon_target" => {
                self.panel.monitor = value.parse().unwrap_or(0);
                let said = format!("Monitor picks now go to {}", self.panel.monitor_name(world.stats));
                return self.show(&click, said, world);
            }
            "mon_bright" => {
                let percent = value.parse::<u8>().unwrap_or(0).min(100);
                (format!("bright {target} {percent}"), format!("{name}: brightness {percent} %"))
            }
            "mon_on" | "mon_off" => {
                let state = on_off(id == "mon_on");
                (format!("power all {state}"), format!("All screens {state}"))
            }
            "mon_ton" | "mon_toff" => {
                let state = on_off(id == "mon_ton");
                (format!("power {target} {state}"), format!("{name}: {state}"))
            }
            _ => {
                let n = id.strip_prefix("mon_pw_").and_then(|n| n.parse().ok()).unwrap_or(0);
                if !(1..=panel::monitor_count(world.stats)).contains(&n) {
                    return self.show(&click, format!("Monitor {n} is gone, refreshed"), world);
                }
                let state = on_off(panel::monitor_power(world.stats, n) != Some(true));
                (format!("power {n} {state}"), format!("{}: {state}", panel::monitor_label(world.stats, n)))
            }
        };
        self.relay(click, Relay { peer: Peer::Monitors, what, title: "PC Monitor Control", color: 0x3498DB }, [line].into(), 5000);
    }

    fn local_ai(&mut self, click: Click, id: &str, world: &World) {
        let ask = match id {
            "ai_force" => Some(Confirm::AiForce),
            "ai_reload" => Some(Confirm::AiReload),
            "ai_gw_sleep" if world.stats.num("ai.agent") >= 1.0 => Some(Confirm::AiGateway),
            _ => None,
        };
        if let Some(ask) = ask {
            return self.draw(&click, Some(ask), ask.question(), world);
        }
        let idle_off = self.panel.ai_field("idle").parse() == Ok(0);
        let minutes = self.panel.ai_idle_min;
        let awake = self.panel.ai_field("keep") == "on";
        let (line, what): (String, String) = match id {
            "ai_load" => ("model load".into(), "Model load".into()),
            "ai_unload" => ("model unload".into(), "Model unload".into()),
            "ai_force_confirm" => ("model unload force".into(), "Model force unload".into()),
            "ai_reload_confirm" => ("model reload".into(), "Model reload".into()),
            "ai_warm" => ("gateway warm".into(), "Gateway cache warm-up".into()),
            "ai_ctx_default" => ("model ctx default".into(), "Context 128K".into()),
            "ai_ctx_heavy" => ("model ctx heavy".into(), "Context 256K".into()),
            "ai_gw_confirm" | "ai_gw_sleep" => ("stop gateway".into(), "Gateway asleep (a bot message wakes it)".into()),
            "ai_gw_wake" => ("start gateway".into(), "Gateway waking (~2 min to Discord-ready)".into()),
            "ai_webui" => ("restart webui".into(), "Web UI restart".into()),
            "ai_proxy" => ("restart wake-proxy".into(), "Wake proxy restart".into()),
            "ai_guard" => ("guard check".into(), "Guard check".into()),
            "ai_idle" if idle_off => (format!("model idle {minutes}"), format!("Auto-unload after {minutes} min")),
            "ai_idle" => ("model idle 0".into(), "Auto-unload off".into()),
            "ai_keep" => {
                let state = if awake { "off" } else { "on" };
                (format!("model keepawake {state}"), format!("Keep awake {state}"))
            }
            _ => return self.show(&click, "Unknown button".into(), world),
        };
        self.relay(click, Relay { peer: Peer::LocalAi, what, title: "Local Agent Control", color: BLURPLE }, [line].into(), 12_000);
    }

    fn step(&mut self, world: &World) {
        let Some(job) = &mut self.job else { return };
        if let Some((id, deadline)) = job.waiting {
            if world.now_ms >= deadline {
                self.answer(id, None, world);
            }
            return;
        }
        let reboot_waits = matches!(job.steps.front(), Some(Step::Run(Command::RebootBoard)));
        if reboot_waits && (self.sent.is_some() || !self.calls.is_empty() || !self.urgent.is_empty()) {
            return;
        }
        let Some(step) = job.steps.front() else {
            self.job = None;
            return;
        };
        self.last_id = self.last_id.wrapping_add(1);
        let id = self.last_id;
        let (action, wait_ms) = match step {
            Step::Run(command) => (Action::Run { id, command: *command }, RUN_MS),
            Step::Ask { peer, line, wait_ms } => (Action::Ask { id, peer: *peer, line: line.clone() }, *wait_ms),
        };
        job.waiting = Some((id, world.now_ms + wait_ms));
        self.actions.push_back(action);
    }

    pub fn answer(&mut self, id: u32, answer: Option<&str>, world: &World) {
        let Some(mut job) = self.job.take_if(|job| job.waiting.is_some_and(|w| w.0 == id)) else { return };
        job.waiting = None;
        let (heard, failed) = match job.steps.pop_front() {
            Some(Step::Run(command)) => {
                let first = answer.map(|a| a.lines().next().unwrap_or("").trim_end());
                let heard = match first {
                    None => format!("{}: no answer from the board", command.line()),
                    Some("") => "(done)".into(),
                    Some(line) => clip(line, 127).into(),
                };
                (heard, false)
            }
            Some(Step::Ask { peer, line, .. }) => {
                let reply = clip(answer.unwrap_or("err no answer from the PC"), 120);
                let name = match peer {
                    Peer::Hardware => "",
                    Peer::LocalAi => "ai ",
                    Peer::Monitors => "mon ",
                };
                if line != "status" {
                    self.say(format!("discord: {name}{line} -> {reply}"));
                }
                let ok = if peer == Peer::Hardware { reply == "ok" } else { reply.starts_with("ok") };
                (reply.strip_prefix("err ").unwrap_or(reply).into(), !ok)
            }
            None => return,
        };
        if !failed && !job.steps.is_empty() {
            self.job = Some(job);
            return;
        }
        self.finish(job.finish, &heard, failed, world);
    }

    fn finish(&mut self, finish: Finish, heard: &str, failed: bool, world: &World) {
        match finish {
            Finish::ShowAnswer(click) => self.show(&click, heard.into(), world),
            Finish::Show(click, said) => self.show(&click, said, world),
            Finish::ShowNight(click) => {
                let night = &world.night;
                let said = if night.enabled { format!("Night mode on: {} without input", night.window) } else { "Night mode off".into() };
                self.show(&click, said, world);
            }
            Finish::AiStatus(click, footer) => {
                self.panel.set_ai_status(if failed { Err(heard) } else { Ok(heard) });
                self.show(&click, footer, world);
            }
            Finish::Relay(click, Relay { peer, what, title, color }) => {
                let started = peer == Peer::LocalAi && heard.contains("started");
                let said = if failed {
                    format!("{} failed: {}", clip(&what, 56), clip(heard, 60))
                } else {
                    format!("{}{}", clip(&what, 110), if started { " (started)" } else { "" })
                };
                if !failed {
                    self.post(Channel::Pc, title, &said, color, 0);
                }
                if !failed || peer == Peer::LocalAi {
                    self.redraw_later(&click, world.now_ms);
                }
                self.show(&click, said, world);
            }
            Finish::WatchButton { name, message } => {
                self.say(format!("discord: #act {name} -> {heard}"));
                self.drop_watch_message(&message);
            }
            Finish::Assistant { card } => self.assistant.ran(card, heard, world),
            Finish::Nothing => {}
        }
    }

    fn drop_watch_message(&mut self, message: &str) {
        let path = format!("/channels/{}/messages/{message}", self.ids.act);
        self.send(Method::Delete, &path, None, Tag::DropWatchMessage);
    }

    fn watch_button(&mut self, message: String, text: &str, arrived_ms: u64, world: &World) {
        if text.is_empty() {
            self.say("discord: #act message with no content (Message Content intent off?)");
        }
        if let Some((name, rest)) = text.strip_prefix("!act ").and_then(|t| t.split_once(' ')) {
            let key = rest.split([' ', '\r', '\n']).next().unwrap_or("");
            let known = WATCH_BUTTONS.iter().find(|b| b.0 == name);
            if self.ids.act_key.is_empty() || !same_secret(key.as_bytes(), self.ids.act_key.as_bytes()) {
                self.say("discord: #act wrong key, message deleted unrun");
            } else if is_too_old(&message, arrived_ms, world) {
                self.say(format!("discord: #act {} came too late, not run", clip(name, 20)));
            } else if let Some((name, command)) = known {
                return self.start([Step::Run(*command)], Finish::WatchButton { name, message });
            } else {
                self.say(format!("discord: #act unknown action \"{}\"", clip(name, 20)));
            }
        }
        self.drop_watch_message(&message);
    }

    fn notice(&mut self, channel: usize, pc_off: bool, now_ms: u64) {
        let (title, text) = if pc_off {
            ("PC is off", "Your message was not delivered. Wake the PC from #control.")
        } else {
            ("Agent bridge unreachable", "PC is on but the bridge service is not answering.")
        };
        if self.noticed_ms[channel].is_some_and(|t| now_ms - t < BRIDGE_GAP_MS) {
            return self.say(format!("discord: #{} notice \"{title}\" held back (one a minute)", BRIDGE_NAMES[channel]));
        }
        self.noticed_ms[channel] = Some(now_ms);
        let footer = format!("auto-delete {NOTICE_LIFE_S}s");
        let body = json!({"embeds": [{"title": title, "description": text, "color": RED, "footer": {"text": footer}}]});
        self.send(Method::Post, &format!("/channels/{}/messages", self.ids.bridge[channel]), Some(&body), Tag::Notice(channel));
    }

    pub fn poll(&mut self, world: &World) {
        self.watch_tuning(world);
        self.watch_sign_ins(world);
        self.assistant.poll(world);
        self.follow_assistant();
        self.age_notes(world);
        if !self.enabled() {
            self.step(world);
            return self.run_for_assistant();
        }
        let beat = self.gateway.poll(world.now_ms);
        if let Some(line) = beat.log {
            self.say(line);
        }
        self.frames.extend(beat.frame);
        if !self.registered && !world.ip.is_empty() {
            self.registered = true;
            self.last_pc = Some(world.pc);
            let body = json!([{"name": "actions", "description": "Open the ESP32 PC Control panel (only you see it)"}]);
            self.send(Method::Put, &format!("/applications/{}/guilds/{}/commands", self.ids.app, self.ids.guild), Some(&body), Tag::Commands);
        }
        self.step(world);
        if self.job.is_none() && let Some((interaction, arrived_ms)) = self.clicks.pop_front() {
            self.handle(&interaction, arrived_ms, world);
            self.step(world);
        }
        self.run_for_assistant();
        if self.quiet() {
            self.serve(world);
            self.step(world);
        }
    }

    fn serve(&mut self, world: &World) {
        let now = world.now_ms;
        if let Some((click, _)) = self.redraw.take_if(|r| now >= r.1).filter(|r| !r.0.standing || self.confirm_until_ms.is_none()) {
            let footer = self.panel.result.clone();
            return self.open_tab(click, &footer, world);
        }
        if let Some(slot) = self.waits.pop_front_if(|w| now - w.at_ms >= BRIDGE_WAIT_MS) {
            return self.notice(slot.channel, world.pc != Pc::On, now);
        }
        if let Some(slot) = self.notices.pop_front_if(|n| now - n.at_ms >= NOTICE_LIFE_S * 1000) {
            let path = format!("/channels/{}/messages/{}", self.ids.bridge[slot.channel], slot.message);
            return self.send(Method::Delete, &path, None, Tag::Plain);
        }
        if let Some((message, text, arrived_ms)) = self.watch.pop_front() {
            return self.watch_button(message, &text, arrived_ms, world);
        }
        if self.gateway.ready() {
            if self.last_pc != Some(world.pc) {
                self.last_pc = Some(world.pc);
                return self.pc_changed(world);
            }
            if let Some(at) = self.notes.iter().position(|n| n.ready(now))
                && let Some(note) = self.notes.remove(at)
            {
                return self.post_note(&note, world);
            }
            let wait = if self.log.len() > LOG_POST_MAX { LOG_BEHIND_MS } else { LOG_EVERY_MS };
            if !self.log.is_empty() && self.log_posted_ms.is_none_or(|t| now - t >= wait) {
                self.log_posted_ms = Some(now);
                return self.post_log();
            }
            let live = self.clicked_ms.is_some_and(|t| now - t < settings::CONTROL_PANEL_LIVE_MS as u64);
            let every = if live { settings::CONTROL_PANEL_REFRESH_MS as u64 } else { CONTROL_SLOW_MS };
            if !self.ids.control.is_empty() && self.control_synced_ms.is_none_or(|t| now - t >= every) {
                let force = !live || self.control_synced_ms.is_none();
                self.control_synced_ms = Some(now);
                return self.sync_control(force, world);
            }
        }
        if self.own.as_ref().is_some_and(|(_, opened, touched)| now - touched >= PANEL_IDLE_MS || now - opened >= PANEL_TOKEN_MS) {
            self.drop_own_panel();
        }
    }

    fn pc_changed(&mut self, world: &World) {
        self.control_synced_ms = None;
        if world.night.power_quiet {
            return self.say("discord: PC state change not posted, night mode's own post covers it");
        }
        let (title, color) = match world.pc {
            Pc::On => ("PC is on", GREEN),
            Pc::Off => ("PC is asleep or off", 0xE67E22),
            Pc::Unknown => ("PC state unknown", 0x99AAB5),
        };
        self.post(Channel::Pc, title, "", color, 0);
    }

    fn post_note(&mut self, note: &Note, world: &World) {
        if note.channel == Channel::Pc && note.priority != 2 {
            self.actions.push_back(Action::Push(note.push()));
        }
        self.assistant.remember(&note.title, true, world);
        let channel = if note.channel == Channel::Weather { self.ids.weather } else { self.ids.pc };
        if channel.is_empty() {
            return;
        }
        let mut embed = json!({"title": note.title, "color": note.color});
        if let Some(line) = note.line.as_deref().filter(|l| !l.is_empty()) {
            embed["title"] = line.into();
            embed["footer"] = json!({"text": note.title});
        }
        if !note.text.is_empty() {
            embed["description"] = note.text.as_str().into();
        }
        self.send(Method::Post, &format!("/channels/{channel}/messages"), Some(&json!({"embeds": [embed]})), Tag::Plain);
    }

    fn age_notes(&mut self, world: &World) {
        let (now, can_word) = (world.now_ms, self.assistant.can_word(world.now_ms) && world.local.is_some());
        for note in &mut self.notes {
            note.at_ms.get_or_insert(now);
            note.wordable &= can_word || note.line.is_some();
            if note.push_first && note.ready(now) {
                note.push_first = false;
                self.actions.push_back(Action::Push(note.push()));
            }
        }
    }

    pub fn ask_claude(&mut self, world: &World) -> Option<Request> {
        let waiting = self.notes.iter().filter(|n| !n.ready(world.now_ms));
        let posts: Vec<_> = waiting.map(|n| (n.id, n.title.split(" | ").next().unwrap_or(""), n.text.as_str())).collect();
        self.assistant.next_request(&posts, world)
    }

    pub fn claude_answered(&mut self, outcome: Result<&Reply, &str>, world: &World) {
        for (id, line) in self.assistant.answered(outcome, world) {
            if let Some(note) = self.notes.iter_mut().find(|n| n.id == id) {
                note.line = Some(line);
            }
        }
    }

    fn checkins(&self) -> &'static str {
        if self.ids.checkins.is_empty() { self.ids.pc } else { self.ids.checkins }
    }

    fn message(said: &Message) -> Value {
        let mut embed = json!({"title": clip(&said.headline, 250), "color": said.color});
        if said.headline.len() > 250 {
            embed = json!({"description": said.headline, "color": said.color});
        }
        if !said.facts.is_empty() {
            let before = embed["description"].as_str().map_or(String::new(), |d| format!("{d}\n\n"));
            embed["description"] = format!("{before}{}", clip(&said.facts, 3000)).into();
        }
        let buttons: Vec<Value> = said.buttons.iter().map(|b| json!({"type": 2, "style": b.style, "label": b.label, "custom_id": b.id})).collect();
        let rows = if buttons.is_empty() { json!([]) } else { json!([{"type": 1, "components": buttons}]) };
        json!({"embeds": [embed], "components": rows, "allowed_mentions": {"parse": []}})
    }

    fn follow_assistant(&mut self) {
        while let Some(out) = self.assistant.next_out() {
            match out {
                Out::Say(_) | Out::Edit { .. } if !self.enabled() || self.checkins().is_empty() => {}
                Out::Say(_) | Out::Edit { .. } => {
                    if self.unsaid.len() >= UNSAID_MAX {
                        self.unsaid.pop_front();
                    }
                    self.unsaid.push_back(out);
                }
                Out::Run { command, card } => self.runs.push_back((command, card)),
                Out::Push { title, text, priority } => self.actions.push_back(Action::Push(Push::new(&title, &text, priority))),
                Out::Probe => self.actions.push_back(Action::Probe),
                Out::Show(line) => self.actions.push_back(Action::ShowLine(line)),
                Out::SaveFile { name, text } => self.actions.push_back(Action::SaveFile { name, text }),
                Out::Save(text) => self.actions.push_back(Action::SaveAssistant(text)),
                Out::Log(line) => self.say(line),
            }
        }
        while self.gateway.ready()
            && let Some(out) = self.unsaid.pop_front()
        {
            let messages = format!("/channels/{}/messages", self.checkins());
            match out {
                // a click on a button goes to the bot that posted it, so those stay with the board's own
                Out::Say(said) if said.buttons.is_empty() && !self.ids.checkins_token.is_empty() && !self.other_refused => {
                    let body = Self::message(&said);
                    let mut call = self.call(Method::Post, &messages, Some(&body), Tag::AsOther { body: body.clone() });
                    call.request.headers[0].1 = format!("Bot {}", self.ids.checkins_token);
                    self.calls.push_back(call);
                }
                Out::Say(said) => self.send(Method::Post, &messages, Some(&Self::message(&said)), said.card.map_or(Tag::Plain, Tag::Card)),
                Out::Edit { message, said } => self.send(Method::Patch, &format!("{messages}/{message}"), Some(&Self::message(&said)), Tag::Plain),
                _ => {}
            }
        }
    }

    fn run_for_assistant(&mut self) {
        if self.job.is_none()
            && let Some((command, card)) = self.runs.pop_front()
        {
            self.start([Step::Run(command)], Finish::Assistant { card });
        }
    }

    fn post_log(&mut self) {
        let most = clip(&self.log, LOG_POST_MAX);
        let end = if most.len() == self.log.len() { most.len() } else { most.rfind('\n').map_or(most.len(), |at| at + 1) };
        let lines: String = self.log.drain(..end).collect();
        let note = if core::mem::take(&mut self.log_dropped) { "(some lines dropped)" } else { "" };
        let content = format!("```\n{}\n```{note}", lines.trim_end_matches('\n').replace('`', "'"));
        let body = json!({"content": content, "allowed_mentions": {"parse": []}});
        self.send(Method::Post, &format!("/channels/{}/messages", self.ids.log), Some(&body), Tag::Log);
    }

    fn sync_control(&mut self, mut force: bool, world: &World) {
        if let Some(until) = self.confirm_until_ms {
            if world.now_ms < until {
                return;
            }
            self.confirm_until_ms = None;
            force = true;
        }
        if !force && world.now_ms < self.control_retry_ms {
            return;
        }
        let mut message = self.panel.message(world, None, "Owner only", true);
        let plain = message.to_string();
        if !force && !self.control_message.is_empty() && plain == self.control_shown {
            return;
        }
        if let Some(t) = world.local {
            message["embeds"][0]["footer"]["text"] = format!("Owner only | updated {:02}:{:02}:{:02}", t.hour, t.minute, t.second).into();
        }
        if self.control_message.is_empty() {
            return self.post_control(message.to_string(), plain, String::new());
        }
        let path = format!("/channels/{}/messages/{}", self.ids.control, self.control_message);
        let body = message.to_string();
        self.send(Method::Patch, &path, Some(&message), Tag::EditControl { plain, body });
    }

    fn post_control(&mut self, body: String, plain: String, old: String) {
        let path = format!("/channels/{}/messages", self.ids.control);
        let mut call = self.call(Method::Post, &path, None, Tag::PostControl { plain, old });
        call.request.body = body;
        self.calls.push_front(call);
    }

    pub fn request_done(&mut self, outcome: Result<&Reply, &str>, world: &World) {
        let Some(Sent { tag, what, at_ms }) = self.sent.take() else { return };
        let status = outcome.map_or(0, |r| r.status);
        let ok = outcome.is_ok_and(Reply::ok);
        let failure = match outcome {
            Ok(_) if ok => None,
            Ok(reply) => Some(format!("discord: {what} -> {status} {}", clip(reply.text(), 160))),
            Err(why) => Some(format!("discord: {what} -> err {why}")),
        };
        if let Some(line) = failure {
            self.actions.push_back(if matches!(tag, Tag::Log) { Action::LogToConsole(line) } else { Action::Log(line) });
        }
        let new_id = outcome.ok().filter(|_| ok).and_then(reply_id);
        match tag {
            Tag::Plain | Tag::Log => {}
            Tag::AsOther { body } => {
                if matches!(status, 401 | 403 | 404) {
                    self.other_refused = true;
                    self.say(format!("discord: the check-in bot may not post there ({status}), using the board's own bot until a restart"));
                    let messages = format!("/channels/{}/messages", self.checkins());
                    self.send(Method::Post, &messages, Some(&body), Tag::Plain);
                }
            }
            Tag::Card(card) => {
                if let Some(id) = new_id {
                    self.assistant.posted(card, &id);
                }
            }
            Tag::Commands if ok => self.say("discord: slash commands registered"),
            Tag::Commands => {}
            Tag::Ack { late_ms } => {
                let late = late_ms.map_or("? ms".into(), |ms| format!("{ms} ms"));
                self.say(format!("discord: button reached the board {late} after the click, answered in {} ms ({status})", world.now_ms - at_ms));
            }
            Tag::EditControl { plain, body } => {
                self.control_retry_ms = 0;
                match status {
                    404 => {
                        self.control_message.clear();
                        self.post_control(body, plain, String::new());
                    }
                    400 | 403 | 429 => {
                        self.say(format!("discord: control panel edit refused ({status}), posting a new one"));
                        let old = core::mem::take(&mut self.control_message);
                        self.post_control(body, plain, old);
                    }
                    _ if ok => self.control_shown = plain,
                    _ => {}
                }
            }
            Tag::PostControl { plain, old } => match new_id {
                Some(id) => {
                    self.actions.push_back(Action::SaveControlPanel { channel: self.ids.control, message: id.clone() });
                    self.control_message = id;
                    self.control_shown = plain;
                    self.say("discord: control panel posted");
                    if !old.is_empty() {
                        let path = format!("/channels/{}/messages/{old}", self.ids.control);
                        self.send(Method::Delete, &path, None, Tag::DropControl);
                    }
                }
                None if !old.is_empty() => {
                    self.control_message = old;
                    self.control_retry_ms = world.now_ms + CONTROL_RETRY_MS;
                    self.say(format!("discord: new control panel not posted ({status}), the old one stays"));
                }
                None => {}
            },
            Tag::DropControl => self.say(format!("discord: old control panel {}", if ok { "deleted" } else { "not deleted" })),
            Tag::Notice(channel) => {
                self.say(format!("discord: #{} notice -> {status}", BRIDGE_NAMES[channel]));
                if let Some(message) = new_id {
                    add_slot(&mut self.notices, Slot { message, channel, at_ms: world.now_ms });
                }
            }
            Tag::DropWatchMessage if status == 403 => {
                self.say("discord: #act can't delete messages: give the bot Manage Messages in that channel");
            }
            Tag::DropWatchMessage => {}
        }
    }

    fn watch_tuning(&mut self, world: &World) {
        let unstable = world.stats.num("pc.tune_unstable");
        if !world.stats_fresh || unstable.is_nan() || unstable < 0.0 {
            return;
        }
        let tripped = unstable >= 1.0;
        if tripped == self.tune_alerted {
            return;
        }
        self.tune_alerted = tripped;
        self.actions.push_back(Action::SaveTuneAlerted(tripped));
        if tripped {
            let why = Some(world.stats.text("pc.tune_why")).filter(|w| !w.is_empty() && *w != "-").unwrap_or("The display driver crashed");
            let why = clip(why, 63);
            let text = format!("{why}. The RX 6600 is back on stock clocks until the guard is reset (PC GPU Tuning tab).");
            self.post(Channel::Pc, "GPU tuning tripped", &text, RED, 1);
            self.say(format!("tune: stability guard tripped ({why})"));
        }
    }

    fn watch_sign_ins(&mut self, world: &World) {
        if !world.stats_fresh {
            return;
        }
        let claude = matches!(world.stats.text("claude.err"), "signed_out" | "not_logged_in" | "no_credentials");
        let agy = world.stats.text("agy.err") == "signed_out";
        for (i, out) in [claude, agy].into_iter().enumerate() {
            let (title, text) = SIGN_INS[i];
            let state = &mut self.sign_ins[i];
            if !out {
                if core::mem::take(state).posted_ms.is_some() {
                    self.say(format!("signin: {title} cleared"));
                }
                continue;
            }
            let held = world.now_ms - *state.since_ms.get_or_insert(world.now_ms) >= SIGNIN_HOLD_MS;
            if held && state.posted_ms.is_none_or(|t| world.now_ms - t >= SIGNIN_REPEAT_MS) {
                state.posted_ms = Some(world.now_ms);
                self.post(Channel::Pc, title, text, YELLOW, -1);
                self.say(format!("signin: posted \"{title}\""));
            }
        }
    }
}

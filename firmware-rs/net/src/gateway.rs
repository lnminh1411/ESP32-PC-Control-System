//! Discord's gateway conversation: hello, heartbeats, identify, and what each event means for the bot.

use crate::clip;
use alloc::{
    format,
    string::{String, ToString},
};
use serde_json::{Value, json};

pub const HOST: &str = "gateway.discord.gg";
pub const PATH: &str = "/?v=10&encoding=json";
const RETRY_MS: u64 = 5000;
const RETRY_MAX_MS: u64 = 30_000;
const STEADY_MS: u64 = 60_000;
const BEAT_DEFAULT_MS: u64 = 41_250;
const EYES: &str = "\u{1F440}";

pub struct Ids {
    pub token: &'static str,
    pub app: &'static str,
    pub guild: &'static str,
    pub owner: &'static str,
    pub pc: &'static str,
    pub weather: &'static str,
    pub checkins: &'static str,
    /// Another bot's token: the assistant's messages without buttons are posted by it. Empty = by the board's bot.
    pub checkins_token: &'static str,
    pub log: &'static str,
    pub control: &'static str,
    pub bridge: [&'static str; 2],
    pub act: &'static str,
    pub act_key: &'static str,
}

pub const IDS: Ids = Ids {
    token: settings::DISCORD_TOKEN,
    app: settings::DISCORD_APP_ID,
    guild: settings::DISCORD_GUILD_ID,
    owner: settings::DISCORD_OWNER_ID,
    pc: settings::DISCORD_CH_PC,
    weather: settings::DISCORD_CH_WEATHER,
    checkins: settings::DISCORD_CH_CHECKINS,
    checkins_token: settings::DISCORD_CHECKINS_TOKEN,
    log: settings::DISCORD_CH_LOG,
    control: settings::DISCORD_CH_CONTROL,
    bridge: [settings::DISCORD_CH_CLAUDE, settings::DISCORD_CH_AGY],
    act: settings::DISCORD_CH_ACT,
    act_key: settings::ACT_KEY,
};

impl Ids {
    pub fn act_on(&self) -> bool {
        !self.act.is_empty() && !self.act_key.is_empty()
    }

    pub fn bridge_on(&self) -> bool {
        self.bridge.iter().any(|c| !c.is_empty())
    }

    pub fn bridge_channel(&self, id: &str) -> Option<usize> {
        self.bridge.iter().position(|c| !c.is_empty() && *c == id)
    }

    fn intents(&self) -> u32 {
        let messages = if self.bridge_on() || self.act_on() { 1 << 9 | 1 << 10 } else { 0 };
        messages | if self.act_on() { 1 << 15 } else { 0 }
    }
}

pub enum Frame {
    Text(String),
    Close,
}

pub enum Event {
    Online { name: String },
    Interaction(Value),
    BridgeMessage { channel: usize, message: String },
    BridgeReaction { message: String },
    ActMessage { message: String, text: String },
}

#[derive(Default)]
pub struct Outcome {
    pub event: Option<Event>,
    pub frame: Option<Frame>,
    pub log: Option<String>,
    pub alive: bool,
}

#[derive(Default)]
pub struct Gateway {
    sequence: Option<i64>,
    beat_every_ms: Option<u64>,
    beat_due_ms: u64,
    unanswered: bool,
    ready: bool,
    self_id: String,
    told_bridge: bool,
    told_stranger_ms: Option<u64>,
}

fn id_of<'a>(value: &'a Value, path: &str) -> &'a str {
    value.pointer(path).and_then(Value::as_str).unwrap_or("")
}

pub fn user_of(interaction: &Value) -> &str {
    let member = id_of(interaction, "/member/user/id");
    if member.is_empty() { id_of(interaction, "/user/id") } else { member }
}

fn belongs_to_bridge(interaction: &Value) -> bool {
    match interaction["type"].as_i64() {
        Some(4) => true,
        Some(2) => interaction["data"]["name"] != "actions",
        Some(3 | 5) => id_of(interaction, "/data/custom_id").starts_with("ab:"),
        _ => false,
    }
}

impl Gateway {
    pub fn ready(&self) -> bool {
        self.ready
    }

    pub fn closed(&mut self) -> Option<String> {
        self.beat_every_ms = None;
        self.unanswered = false;
        self.sequence = None;
        core::mem::take(&mut self.ready).then(|| "discord: gateway disconnected, reconnecting".into())
    }

    pub fn poll(&mut self, now_ms: u64) -> Outcome {
        let Some(every) = self.beat_every_ms.filter(|_| now_ms >= self.beat_due_ms) else { return Outcome::default() };
        self.beat_due_ms = now_ms + every;
        if self.unanswered {
            self.beat_every_ms = None;
            return Outcome { frame: Some(Frame::Close), log: Some("discord: no heartbeat ACK, reconnecting".into()), ..Outcome::default() };
        }
        Outcome { frame: Some(self.beat()), ..Outcome::default() }
    }

    fn beat(&mut self) -> Frame {
        self.unanswered = true;
        Frame::Text(json!({"op": 1, "d": self.sequence}).to_string())
    }

    fn skipped(&mut self, ids: &Ids, text: &str) -> bool {
        if !text.contains("\"t\":\"MESSAGE_") {
            return false;
        }
        let wanted = |id: &&str| !id.is_empty() && text.contains(&format!("\"{id}\""));
        if ids.bridge.iter().chain([&ids.act]).any(wanted) {
            return false;
        }
        let Some(at) = text.find("\"s\":") else { return false };
        if text.find("\"d\":").is_some_and(|d| d < at) {
            return false;
        }
        let digits = &text[at + 4..];
        let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
        let sequence = digits[..end].parse().ok();
        self.sequence = sequence.or(self.sequence);
        sequence.is_some()
    }

    pub fn text(&mut self, ids: &Ids, text: &str, now_ms: u64, random: u32) -> Outcome {
        let mut out = Outcome::default();
        if self.skipped(ids, text) {
            return out;
        }
        let Ok(mut message) = serde_json::from_str::<Value>(text) else { return out };
        if let Some(sequence) = message["s"].as_i64() {
            self.sequence = Some(sequence);
        }
        match message["op"].as_i64() {
            Some(10) => {
                let every = message["d"]["heartbeat_interval"].as_u64().filter(|ms| *ms > 0).unwrap_or(BEAT_DEFAULT_MS);
                self.beat_every_ms = Some(every);
                self.beat_due_ms = now_ms + every - random as u64 % every;
                self.unanswered = false;
                out.frame = Some(Self::identify(ids));
            }
            Some(11) => {
                self.unanswered = false;
                out.alive = true;
            }
            Some(1) => {
                self.beat_due_ms = now_ms + self.beat_every_ms.unwrap_or(BEAT_DEFAULT_MS);
                out.frame = Some(self.beat());
            }
            Some(op @ (7 | 9)) => {
                let what = if op == 7 { "reconnect" } else { "start over (invalid session)" };
                out.log = Some(format!("discord: gateway asks to {what}"));
                out.frame = Some(Frame::Close);
            }
            Some(0) => {
                let data = message["d"].take();
                self.dispatch(ids, message["t"].as_str().unwrap_or(""), data, now_ms, &mut out);
            }
            _ => {}
        }
        out
    }

    fn identify(ids: &Ids) -> Frame {
        let name = settings::NET_HOSTNAME;
        let properties = json!({"os": "esp32", "browser": name, "device": name});
        Frame::Text(json!({"op": 2, "d": {"token": ids.token, "intents": ids.intents(), "properties": properties}}).to_string())
    }

    fn dispatch(&mut self, ids: &Ids, kind: &str, data: Value, now_ms: u64, out: &mut Outcome) {
        match kind {
            "READY" => {
                self.ready = true;
                self.self_id = id_of(&data, "/user/id").into();
                out.event = Some(Event::Online { name: id_of(&data, "/user/username").into() });
            }
            "MESSAGE_CREATE" => self.message(ids, &data, out),
            "MESSAGE_REACTION_ADD" => self.reaction(ids, &data, out),
            "INTERACTION_CREATE" if belongs_to_bridge(&data) => {
                if !core::mem::replace(&mut self.told_bridge, true) {
                    out.log = Some("discord: interaction for the Agent Bridge, left to it (logged once)".into());
                }
            }
            "INTERACTION_CREATE" if ids.owner.is_empty() || user_of(&data) != ids.owner => {
                if self.told_stranger_ms.is_none_or(|t| now_ms - t > 60_000) {
                    self.told_stranger_ms = Some(now_ms);
                    out.log = Some("discord: interaction from someone else, ignored".into());
                }
            }
            "INTERACTION_CREATE" => out.event = Some(Event::Interaction(data)),
            _ => {}
        }
    }

    fn message(&self, ids: &Ids, data: &Value, out: &mut Outcome) {
        let (channel, author, message) = (id_of(data, "/channel_id"), id_of(data, "/author/id"), id_of(data, "/id"));
        if message.is_empty() {
            return;
        }
        if let Some(channel) = ids.bridge_channel(channel) {
            if !ids.owner.is_empty() && author == ids.owner {
                out.log = Some(format!("discord: #{} owner message {message}", BRIDGE_NAMES[channel]));
                out.event = Some(Event::BridgeMessage { channel, message: message.into() });
            }
        } else if ids.act_on() && channel == ids.act && (self.self_id.is_empty() || author != self.self_id) {
            out.event = Some(Event::ActMessage { message: message.into(), text: id_of(data, "/content").into() });
        }
    }

    fn reaction(&self, ids: &Ids, data: &Value, out: &mut Outcome) {
        let Some(channel) = ids.bridge_channel(id_of(data, "/channel_id")) else { return };
        let name = BRIDGE_NAMES[channel];
        let ours = !self.self_id.is_empty() && id_of(data, "/user_id") == self.self_id;
        let eyes = id_of(data, "/emoji/name") == EYES;
        if ours && eyes {
            let message = clip(id_of(data, "/message_id"), 23);
            out.log = Some(format!("discord: #{name} bridge reacted to {message}"));
            out.event = Some(Event::BridgeReaction { message: message.into() });
        } else {
            let whose = if self.self_id.is_empty() { "own id unknown" } else if ours { "ours" } else { "someone else's" };
            out.log = Some(format!("discord: #{name} reaction ignored ({whose}, emoji {})", if eyes { "eyes" } else { "other" }));
        }
    }
}

pub const BRIDGE_NAMES: [&str; 2] = ["claude", "agy"];

#[derive(Default)]
pub struct Retry {
    failures: u32,
}

impl Retry {
    pub fn wait_ms(&mut self, close: Option<u16>, open_ms: u64) -> Option<u64> {
        if !close_reason(close).is_empty() {
            return None;
        }
        if open_ms >= STEADY_MS {
            self.failures = 0;
        }
        let wait = (RETRY_MS << self.failures).min(RETRY_MAX_MS);
        self.failures = (self.failures + 1).min(6);
        Some(wait)
    }
}

pub fn close_reason(code: Option<u16>) -> &'static str {
    match code {
        Some(4004) => " (Discord refused the token)",
        Some(4013 | 4014) => " (Discord refused the intents)",
        _ => "",
    }
}

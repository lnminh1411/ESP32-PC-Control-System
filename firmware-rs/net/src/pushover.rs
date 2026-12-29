//! Phone notifications through Pushover.

use crate::{
    clip,
    http::{Method, Reply, Request},
};
use alloc::{collections::VecDeque, format, string::String, vec::Vec};
use core::fmt::Write;

const QUEUE_MAX: usize = 6;
const TITLE_MAX: usize = 95;
const MESSAGE_MAX: usize = 479;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Push {
    pub title: String,
    pub message: String,
    pub priority: i8,
}

impl Push {
    pub fn new(title: &str, message: &str, priority: i8) -> Self {
        let message = if message.is_empty() { title } else { message };
        Self { title: clip(title, TITLE_MAX).into(), message: clip(message, MESSAGE_MAX).into(), priority }
    }
}

fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            b' ' => out.push('+'),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

pub fn configured() -> bool {
    !settings::PUSHOVER_TOKEN.is_empty() && !settings::PUSHOVER_USER.is_empty()
}

pub fn request(push: &Push) -> Request {
    let mut body = format!(
        "token={}&user={}&title={}&message={}&priority={}",
        settings::PUSHOVER_TOKEN,
        settings::PUSHOVER_USER,
        encode(&push.title),
        encode(&push.message),
        push.priority
    );
    if push.priority == 2 {
        let _ = write!(body, "&retry={}&expire={}", settings::PUSHOVER_EMERGENCY_RETRY_S, settings::PUSHOVER_EMERGENCY_EXPIRE_S);
    }
    Request {
        method: Method::Post,
        host: "api.pushover.net".into(),
        path: "/1/messages.json".into(),
        headers: Vec::from([("Content-Type", "application/x-www-form-urlencoded".into())]),
        body,
    }
}

#[derive(Default)]
pub struct Queue {
    waiting: VecDeque<Push>,
    failing: bool,
}

impl Queue {
    pub fn add(&mut self, push: Push) -> Option<String> {
        if !configured() {
            return None;
        }
        if self.waiting.len() >= QUEUE_MAX {
            return Some(format!("pushover: queue full, dropped \"{}\"", push.title));
        }
        self.waiting.push_back(push);
        None
    }

    pub fn take(&mut self) -> Option<Push> {
        self.waiting.pop_front()
    }

    pub fn sent(&mut self, push: &Push, outcome: Result<&Reply, &str>) -> Option<String> {
        let why = match outcome {
            Ok(reply) if reply.ok() => {
                self.failing = false;
                return Some(format!("pushover: message sent (priority {})", push.priority));
            }
            Ok(reply) => format!("code {}", reply.status),
            Err(why) => why.into(),
        };
        (!core::mem::replace(&mut self.failing, true)).then(|| format!("pushover: send failed ({why})"))
    }
}

//! The Claude API: one request, its answer, what it cost, and when the next one may go out.

use crate::{
    clip,
    http::{Method, Reply, Request},
};
use alloc::{
    collections::VecDeque,
    format,
    string::{String, ToString},
    vec::Vec,
};
use serde_json::{Value, json};

pub const MODEL: &str = "claude-haiku-5-5";
const VERSION: &str = "2026-10-21";
const MAX_TOKENS: u32 = 3000;
const CALLS_AN_HOUR: usize = 60;
const HOUR_MS: u64 = 3_600_000;
const BACKOFF_MS: u64 = 60_000;
const BACKOFF_MAX_MS: u64 = 30 * 60_000;
const REFUSED_KEY_MS: u64 = 6 * HOUR_MS;
const BAD_REQUEST_MS: u64 = HOUR_MS;

const INPUT_NANO: u64 = 100;
const CACHE_WRITE_NANO: u64 = 200;
const CACHE_READ_NANO: u64 = 10;
const OUTPUT_NANO: u64 = 500;

/// `system` goes from the steadiest part to the one that changes most: each of the last two, and the first, ends a cached stretch.
pub fn request(key: &str, effort: &str, system: &[&str], schema: &Value, input: &Value) -> Request {
    let cached = |i: usize| i == 0 || i + 2 >= system.len();
    let blocks = system.iter().enumerate().map(|(i, text)| {
        let mut block = json!({"type": "text", "text": text});
        if cached(i) {
            block["cache_control"] = json!({"type": "ephemeral", "ttl": "1h"});
        }
        block
    });
    let body = json!({
        "model": MODEL,
        "max_tokens": MAX_TOKENS,
        "system": blocks.collect::<Vec<_>>(),
        "output_config": {"effort": effort, "format": {"type": "json_schema", "schema": schema}},
        "messages": [{"role": "user", "content": input.to_string()}],
    });
    Request {
        method: Method::Post,
        host: "api.anthropic.com".into(),
        path: "/v1/messages".into(),
        headers: Vec::from([
            ("x-api-key", key.into()),
            ("anthropic-version", VERSION.into()),
            ("Content-Type", "application/json".into()),
        ]),
        body: body.to_string(),
    }
}

fn cost_nano(usage: &Value) -> u64 {
    let tokens = |key: &str| usage[key].as_u64().unwrap_or(0);
    tokens("input_tokens") * INPUT_NANO
        + tokens("cache_creation_input_tokens") * CACHE_WRITE_NANO
        + tokens("cache_read_input_tokens") * CACHE_READ_NANO
        + tokens("output_tokens") * OUTPUT_NANO
}

fn answer(body: &Value) -> Result<Value, String> {
    let stop = body["stop_reason"].as_str().unwrap_or("none");
    if stop != "end_turn" {
        return Err(format!("stopped early ({stop})"));
    }
    let blocks = body["content"].as_array().map_or(&[][..], Vec::as_slice);
    let text: String = blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
    serde_json::from_str(&text).map_err(|e| format!("answer is not JSON ({e})"))
}

#[derive(Default)]
pub struct Meter {
    pub day: u32,
    pub spent_nano: u64,
    fails: u32,
    wait_until_ms: u64,
    calls: VecDeque<u64>,
}

impl Meter {
    pub fn new(day: u32, spent_nano: u64) -> Self {
        Self { day, spent_nano, ..Self::default() }
    }

    pub fn new_day(&mut self, day: u32) {
        if self.day != 0 && self.day != day {
            self.spent_nano = 0;
        }
        self.day = day;
    }

    pub fn blocked(&self, now_ms: u64) -> Option<&'static str> {
        if self.spent_nano as f64 >= f64::from(settings::ASSIST_USD_PER_DAY) * 1e9 {
            Some("today's spending cap is reached")
        } else if now_ms < self.wait_until_ms {
            Some("waiting after an error")
        } else if self.calls.iter().filter(|&&t| now_ms - t < HOUR_MS).count() >= CALLS_AN_HOUR {
            Some("too many requests this hour")
        } else {
            None
        }
    }

    pub fn sent(&mut self, now_ms: u64) {
        self.calls.retain(|&t| now_ms - t < HOUR_MS);
        self.calls.push_back(now_ms);
    }

    pub fn calls_this_hour(&self, now_ms: u64) -> usize {
        self.calls.iter().filter(|&&t| now_ms - t < HOUR_MS).count()
    }

    pub fn answered(&mut self, outcome: Result<&Reply, &str>, now_ms: u64) -> Result<Value, String> {
        let (why, wait_ms) = match outcome {
            Ok(reply) if reply.ok() => match serde_json::from_slice::<Value>(&reply.body) {
                Ok(body) => {
                    self.spent_nano += cost_nano(&body["usage"]);
                    match answer(&body) {
                        Ok(answer) => {
                            self.fails = 0;
                            return Ok(answer);
                        }
                        Err(why) => (why, None),
                    }
                }
                Err(e) => (format!("unreadable reply ({e})"), None),
            },
            Ok(reply) => {
                let body: Value = serde_json::from_slice(&reply.body).unwrap_or_default();
                let wait_ms = match reply.status {
                    401 | 403 => Some(REFUSED_KEY_MS),
                    400 | 404 | 413 => Some(BAD_REQUEST_MS),
                    _ => None,
                };
                (format!("{} {}", reply.status, clip(body["error"]["message"].as_str().unwrap_or(""), 160)), wait_ms)
            }
            Err(why) => (why.to_string(), None),
        };
        let backoff = (BACKOFF_MS << self.fails.min(5)).min(BACKOFF_MAX_MS);
        self.fails += 1;
        self.wait_until_ms = now_ms + wait_ms.unwrap_or(backoff);
        Err(why)
    }
}

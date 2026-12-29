//! Commands the helper passes on: `!hw` to PcHwCtl, `!ai` to LocalAIHost, `!mon` to the monitors.

use alloc::{format, string::String};

use crate::stats::View;

pub struct Relay {
    name: &'static str,
    reply_key: &'static str,
    command_max: usize,
    usage: &'static str,
    exact_ok: bool,
    last_id: u32,
    logged: String,
}

impl Relay {
    const fn new(name: &'static str, reply_key: &'static str, command_max: usize, exact_ok: bool, usage: &'static str) -> Self {
        Relay { name, reply_key, command_max, usage, exact_ok, last_id: 0, logged: String::new() }
    }

    pub const fn hw() -> Self {
        Self::new("hw", "hw.reply", 96, true, "<ping | rgb ...>")
    }

    pub const fn ai() -> Self {
        Self::new("ai", "aictl.reply", 96, false, "<status | model load|unload|... | restart <name> | ...>")
    }

    pub const fn mon() -> Self {
        Self::new("mon", "monctl.reply", 64, false, "<bright <n|all> <0-100> | power all on|off>")
    }

    pub fn request(&mut self, command: &str, stats: &View, now_ms: u64) -> Result<(u32, String), &'static str> {
        if command.is_empty() {
            return Err("command required");
        }
        if !stats.fresh() {
            return Err("PC service not connected");
        }
        if command.len() > self.command_max {
            return Err("command too long");
        }
        if self.last_id == 0 {
            self.last_id = now_ms as u32 & 0xffff;
        }
        self.last_id = self.last_id.wrapping_add(1);
        Ok((self.last_id, format!("!{} {:x} {command}\n", self.name, self.last_id)))
    }

    pub fn reply<'a>(&self, stats: &View<'a>, id: u32) -> Option<&'a str> {
        let (got, reply) = stats.text(self.reply_key).split_once(' ')?;
        (u32::from_str_radix(got, 16) == Ok(id)).then_some(reply)
    }

    pub fn succeeded(&self, reply: &str) -> bool {
        if self.exact_ok { reply == "ok" } else { reply.starts_with("ok") }
    }

    pub fn new_reply(&mut self, stats: &View) -> Option<String> {
        let reply = stats.text(self.reply_key);
        if reply.is_empty() || reply == self.logged {
            return None;
        }
        self.logged = reply.into();
        Some(format!("{}: #{reply}", self.name))
    }

    pub fn console(&mut self, command: &str, stats: &View, now_ms: u64) -> (Option<String>, String) {
        let (name, command) = (self.name, command.trim_start_matches([' ', '\t']));
        if command.is_empty() {
            return (None, format!("{name}: usage {name} {}", self.usage));
        }
        match self.request(command, stats, now_ms) {
            Ok((id, line)) => (Some(line), format!("{name}: sent #{id:x} {command}")),
            Err(why) => (None, format!("{name}: {why}")),
        }
    }
}

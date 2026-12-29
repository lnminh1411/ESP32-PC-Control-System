//! The PC side of the board: feed values, messages, commands and warnings.

#![no_std]

extern crate alloc;

pub mod auth;
pub mod console;
pub mod lines;
pub mod log;
pub mod pc_state;
pub mod pcwarn;
pub mod relay;
pub mod shot;
pub mod stats;
pub mod usb;

use alloc::string::String;

use stats::Stats;

#[derive(Debug, PartialEq)]
pub enum Received<'a> {
    Answer(String),
    Sample,
    Cover(&'a str),
    TextImage(&'a str),
    Command(&'a str),
}

pub fn receive<'a>(line: &'a str, stats: &mut Stats, link_key: &str, now_ms: u64) -> Option<Received<'a>> {
    if let Some(nonce) = line.strip_prefix("@auth ") {
        auth::answer(link_key, nonce).map(Received::Answer)
    } else if !line.starts_with('@') {
        Some(Received::Command(line))
    } else if line.starts_with("@a ") {
        Some(Received::Cover(line))
    } else if line.starts_with("@x ") {
        Some(Received::TextImage(line))
    } else {
        stats.line(line, now_ms).then_some(Received::Sample)
    }
}

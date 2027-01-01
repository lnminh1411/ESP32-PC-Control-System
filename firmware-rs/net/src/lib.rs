//! Discord, notifications, wake-on-LAN and phone location, without the sockets.

#![no_std]
#![cfg_attr(target_arch = "xtensa", feature(asm_experimental_arch, optimize_attribute))]

extern crate alloc;

pub mod assistant;
pub mod bot;
pub mod claude;
pub mod clock;
pub mod diary;
pub mod freeze;
pub mod gateway;
pub mod guard;
pub mod guard_net;
pub mod http;
pub mod join;
pub mod mqtt;
pub mod notebook;
pub mod owntracks;
pub mod panel;
pub mod pushover;
pub mod taste;
pub mod trend;
pub mod web;
pub mod wol;
pub mod ws;

pub trait Stats {
    fn num(&self, key: &str) -> f64;
    fn text(&self, key: &str) -> &str;
}

pub fn clip(text: &str, max_bytes: usize) -> &str {
    &text[..text.floor_char_boundary(max_bytes)]
}

pub(crate) fn same_secret(given: &[u8], wanted: &[u8]) -> bool {
    let differ = wanted.iter().enumerate().fold(0, |d, (i, w)| d | (w ^ given.get(i).copied().unwrap_or(0)));
    core::hint::black_box(differ) == 0 && given.len() == wanted.len()
}

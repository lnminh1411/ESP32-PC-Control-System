//! Discord, notifications, wake-on-LAN and phone location, without the sockets.

#![no_std]

extern crate alloc;

pub mod bot;
pub mod clock;
pub mod gateway;
pub mod http;
pub mod join;
pub mod mqtt;
pub mod owntracks;
pub mod panel;
pub mod pushover;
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

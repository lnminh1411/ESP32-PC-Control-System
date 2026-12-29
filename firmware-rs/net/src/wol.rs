//! Wake-on-LAN: which network card to wake, the magic packet and where it goes.

use crate::Stats;
use alloc::{format, string::String, vec::Vec};

const CHECK_EVERY_MS: u64 = 1000;
const SAVE_EVERY_MS: u64 = 60_000;

pub type Mac = [u8; 6];

pub fn parse_mac(text: &str) -> Option<Mac> {
    let mut mac = [0; 6];
    let mut parts = text.trim().split(if text.contains(':') { ':' } else { '-' });
    for byte in &mut mac {
        *byte = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    (parts.next().is_none() && mac != [0; 6] && mac != [0xFF; 6]).then_some(mac)
}

pub fn show_mac(mac: &Mac) -> String {
    let [a, b, c, d, e, f] = mac;
    format!("{a:02X}:{b:02X}:{c:02X}:{d:02X}:{e:02X}:{f:02X}")
}

pub fn packet(mac: &Mac) -> [u8; 102] {
    core::array::from_fn(|i| if i < 6 { 0xFF } else { mac[i % 6] })
}

pub fn targets(ip: [u8; 4], prefix: u8) -> Vec<([u8; 4], u16)> {
    let (port, other) = (settings::WOL_PORT as u16, settings::WOL_PORT_ALT as u16);
    let host_bits = u32::MAX.checked_shr(prefix as u32).unwrap_or(0);
    let subnet = (u32::from_be_bytes(ip) | host_bits).to_be_bytes();
    let mut out = Vec::from([([255; 4], port), (subnet, port), (subnet, other)]);
    if let Ok(target) = settings::WOL_TARGET.parse::<core::net::Ipv4Addr>() {
        out.push((target.octets(), port));
    }
    out
}

#[derive(Default)]
pub struct Wol {
    mac: Option<Mac>,
    unsaved: bool,
    checked_ms: Option<u64>,
    saved_ms: Option<u64>,
}

impl Wol {
    pub fn new(saved: Option<Mac>) -> Self {
        Self { mac: saved.or_else(|| parse_mac(settings::WOL_MAC)), ..Self::default() }
    }

    pub fn mac(&self) -> Option<Mac> {
        self.mac
    }

    pub fn set(&mut self, text: &str) -> Option<Mac> {
        let mac = parse_mac(text)?;
        self.mac = Some(mac);
        self.unsaved = false;
        Some(mac)
    }

    pub fn learn(&mut self, stats: &dyn Stats, now_ms: u64) -> Option<String> {
        if self.checked_ms.is_some_and(|t| now_ms - t < CHECK_EVERY_MS) {
            return None;
        }
        self.checked_ms = Some(now_ms);
        let mac = parse_mac(stats.text("pc.mac")).filter(|mac| self.mac != Some(*mac))?;
        self.mac = Some(mac);
        self.unsaved = true;
        let card = Some(stats.text("pc.mac_if")).filter(|c| !c.is_empty()).unwrap_or("unknown");
        Some(format!("wol: PC MAC {} (from {card})", show_mac(&mac)))
    }

    pub fn mac_to_save(&mut self, now_ms: u64) -> Option<Mac> {
        if !self.unsaved || self.saved_ms.is_some_and(|t| now_ms - t < SAVE_EVERY_MS) {
            return None;
        }
        self.unsaved = false;
        self.saved_ms = Some(now_ms);
        self.mac
    }
}

//! The helper's link challenge: the first 16 bytes of HMAC-SHA256(LINK_KEY, "esp32-link <nonce>") in hex.

use alloc::string::String;
use core::fmt::Write;

use hmac::{Hmac, Mac};
use sha2::Sha256;

pub fn answer(link_key: &str, nonce: &str) -> Option<String> {
    if link_key.is_empty() || nonce.len() > 64 {
        return None;
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(link_key.as_bytes()).ok()?;
    mac.update(b"esp32-link ");
    mac.update(nonce.as_bytes());
    let mut line = String::from("!auth ");
    for byte in &mac.finalize().into_bytes()[..16] {
        let _ = write!(line, "{byte:02x}");
    }
    line.push('\n');
    Some(line)
}

//! Websocket opening handshake and frames, client side.

use alloc::{format, string::String, vec::Vec};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha1::{Digest, Sha1};

pub const MESSAGE_MAX: usize = 64 * 1024;
const TEXT: u8 = 1;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

pub struct Opening {
    pub request: String,
    accept: String,
}

pub fn open(host: &str, path: &str, nonce: [u8; 16]) -> Opening {
    let key = STANDARD.encode(nonce);
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    let mut sha = Sha1::new();
    sha.update(key.as_bytes());
    sha.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    Opening { request, accept: STANDARD.encode(sha.finalize()) }
}

impl Opening {
    pub fn accepted(&self, head: &str) -> bool {
        let mut lines = head.split("\r\n");
        let switched = lines.next().and_then(|l| l.split(' ').nth(1)) == Some("101");
        switched && lines.filter_map(|l| l.split_once(':')).any(|(name, value)| name.eq_ignore_ascii_case("sec-websocket-accept") && value.trim() == self.accept)
    }
}

fn frame(kind: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | kind);
    match payload.len() {
        n @ 0..126 => out.push(0x80 | n as u8),
        n @ 126..0x1_0000 => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().zip(mask.iter().cycle()).map(|(b, m)| b ^ m));
    out
}

pub fn text(message: &str, mask: [u8; 4]) -> Vec<u8> {
    frame(TEXT, message.as_bytes(), mask)
}

pub fn pong(payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    frame(PONG, payload, mask)
}

pub fn close(mask: [u8; 4]) -> Vec<u8> {
    frame(CLOSE, &1000_u16.to_be_bytes(), mask)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Text(String),
    Ping(Vec<u8>),
    Close(Option<u16>),
    TooBig(u64),
    Broken,
}

#[derive(Default)]
pub struct Reader {
    raw: Vec<u8>,
    message: Vec<u8>,
    is_text: bool,
    dropping: bool,
    skip: u64,
}

impl Reader {
    pub fn feed(&mut self, data: &[u8]) {
        let skipped = self.skip.min(data.len() as u64);
        self.skip -= skipped;
        self.raw.extend_from_slice(&data[skipped as usize..]);
    }

    pub fn event(&mut self) -> Option<Event> {
        loop {
            let [first, second, rest @ ..] = &self.raw[..] else { return None };
            let (last, kind) = (first & 0x80 != 0, first & 0x0F);
            let (length, used) = match second & 0x7F {
                126 => (u16::from_be_bytes(*rest.first_chunk()?) as u64, 4),
                127 => (u64::from_be_bytes(*rest.first_chunk()?), 10),
                n => (n as u64, 2),
            };
            if second & 0x80 != 0 || first & 0x70 != 0 || (kind >= CLOSE && (length > 125 || !last)) {
                return Some(Event::Broken);
            }
            if kind < CLOSE && (self.dropping && kind == 0 || self.message.len() as u64 + length >= MESSAGE_MAX as u64) {
                let here = length.min((self.raw.len() - used) as u64);
                self.skip = length - here;
                self.raw.drain(..used + here as usize);
                let first_piece = !self.dropping;
                self.dropping = !last;
                self.message.clear();
                if first_piece {
                    return Some(Event::TooBig(length));
                }
                continue;
            }
            let end = used + length as usize;
            let payload = self.raw.get(used..end)?;
            let event = match kind {
                0..CLOSE => {
                    if kind != 0 {
                        self.is_text = kind == TEXT;
                        self.message.clear();
                    }
                    self.message.extend_from_slice(payload);
                    (last && self.is_text).then(|| String::from_utf8(core::mem::take(&mut self.message)).map_or(Event::Broken, Event::Text))
                }
                CLOSE => Some(Event::Close(payload.first_chunk().map(|c| u16::from_be_bytes(*c)))),
                PING => Some(Event::Ping(payload.into())),
                _ => None,
            };
            self.raw.drain(..end);
            if event.is_some() {
                return event;
            }
        }
    }
}

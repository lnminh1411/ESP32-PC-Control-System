//! The board's own small web server and its `.local` name, as decisions on received bytes.

use crate::same_secret;
use alloc::{format, string::String, vec::Vec};

pub const LAYOUT_MAX: usize = 16 * 1024;
const LOCK_MS: u64 = 30_000;
const TRIES: u8 = 5;
const NAME_TTL_S: u32 = 120;

#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    Hello,
    Layout { length: usize },
    BenchSend { kb: usize },
    BenchReceive { length: usize },
    Refuse { status: &'static str, text: &'static str, log: Option<&'static str> },
}

fn refuse(status: &'static str, text: &'static str) -> Route {
    Route::Refuse { status, text, log: None }
}

#[derive(Default)]
pub struct Guard {
    wrong: u8,
    locked_until_ms: Option<u64>,
}

impl Guard {
    pub fn route(&mut self, head: &str, password: &str, now_ms: u64) -> Route {
        let mut lines = head.split("\r\n");
        let mut first = lines.next().unwrap_or("").split(' ');
        let (method, target) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let (mut given, mut length) = ("", None);
        for (name, value) in lines.filter_map(|l| l.split_once(':')) {
            if name.eq_ignore_ascii_case("x-ota-pass") {
                given = value.trim();
            } else if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse::<usize>().ok();
            }
        }
        match (method, path) {
            ("GET", "/") => return Route::Hello,
            ("PUT", "/layout") | ("GET" | "POST", "/bench") => {}
            (_, "/" | "/layout" | "/bench") => return refuse("405 Method Not Allowed", "Method not allowed"),
            _ => return refuse("404 Not Found", "Nothing here"),
        }
        if let Err(refused) = self.check(given, password, now_ms) {
            return refused;
        }
        match (path, method) {
            ("/layout", _) => match length {
                None | Some(0) => refuse("400 Bad Request", "Content-Length required"),
                Some(length) if length > LAYOUT_MAX => refuse("400 Bad Request", "Payload too large (>16KB)"),
                Some(length) => Route::Layout { length },
            },
            (_, "GET") => {
                let kb = query.split('&').find_map(|p| p.strip_prefix("kb=")?.parse().ok());
                Route::BenchSend { kb: kb.filter(|kb| (1..=65_536).contains(kb)).unwrap_or(4096) }
            }
            _ => Route::BenchReceive { length: length.unwrap_or(0) },
        }
    }

    fn check(&mut self, given: &str, password: &str, now_ms: u64) -> Result<(), Route> {
        if self.locked_until_ms.is_some_and(|t| now_ms < t) {
            return Err(refuse("429 Too Many Requests", "Too many wrong passwords, wait 30 s"));
        }
        if !password.is_empty() && same_secret(given.as_bytes(), password.as_bytes()) {
            self.wrong = 0;
            return Ok(());
        }
        self.wrong += 1;
        let locked = self.wrong >= TRIES;
        if locked {
            self.wrong = 0;
            self.locked_until_ms = Some(now_ms + LOCK_MS);
        }
        let log = locked.then_some("http: 5 wrong passwords, locked for 30 s");
        Err(Route::Refuse { status: "403 Forbidden", text: "Forbidden", log })
    }
}

pub fn answer(status: &str, text: &str) -> String {
    format!("HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len())
}

pub fn name_answer(query: &[u8], hostname: &str, ip: [u8; 4]) -> Option<Vec<u8>> {
    let counts: &[u8; 12] = query.first_chunk()?;
    let mut rest = &query[12..];
    if counts[2] & 0x80 != 0 {
        return None;
    }
    let ours = |labels: &[&[u8]]| labels.len() == 2 && labels[0].eq_ignore_ascii_case(hostname.as_bytes()) && labels[1].eq_ignore_ascii_case(b"local");
    for _ in 0..u16::from_be_bytes([counts[4], counts[5]]) {
        let mut labels = Vec::new();
        loop {
            let (length, after) = rest.split_first()?;
            if *length == 0 {
                rest = after;
                break;
            }
            if *length > 63 {
                return None;
            }
            let (label, after) = after.split_at_checked(*length as usize)?;
            labels.push(label);
            rest = after;
        }
        let (kind, after) = rest.split_at_checked(4)?;
        rest = after;
        if ours(&labels) && matches!(kind[..2], [0, 1 | 255]) {
            let mut out = Vec::from([0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, hostname.len() as u8]);
            out.extend_from_slice(hostname.as_bytes());
            out.extend_from_slice(b"\x05local\x00\x00\x01\x80\x01");
            out.extend_from_slice(&NAME_TTL_S.to_be_bytes());
            out.extend_from_slice(&[0, 4]);
            out.extend_from_slice(&ip);
            return Some(out);
        }
    }
    None
}

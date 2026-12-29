//! The part of MQTT 3.1.1 that listens to one topic and sends retained commands.

use alloc::{string::String, vec::Vec};

pub const KEEP_ALIVE_S: u16 = 120;
pub const MESSAGE_MAX: usize = 4096;
pub const PING: [u8; 2] = [0xC0, 0];

#[derive(Debug, PartialEq, Eq)]
pub struct Broker<'a> {
    pub host: &'a str,
    pub port: u16,
    pub tls: bool,
}

pub fn broker(uri: &str) -> Option<Broker<'_>> {
    let (tls, rest) = match uri.split_once("://") {
        None => return (!uri.is_empty()).then_some(Broker { host: uri, port: 8883, tls: true }),
        Some(("mqtts", rest)) => (true, rest),
        Some(("mqtt", rest)) => (false, rest),
        Some(_) => return None,
    };
    let rest = rest.split('/').next().unwrap_or(rest);
    let (host, port) = match rest.split_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (rest, if tls { 8883 } else { 1883 }),
    };
    (!host.is_empty()).then_some(Broker { host, port, tls })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Publish {
    pub topic: String,
    pub payload: String,
}

fn packet(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 5);
    out.push(kind);
    let mut left = body.len();
    loop {
        let more = if left > 127 { 0x80 } else { 0 };
        out.push((left & 0x7F) as u8 | more);
        left >>= 7;
        if left == 0 {
            break;
        }
    }
    out.extend_from_slice(body);
    out
}

fn text(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

pub fn connect(client: &str, user: &str, pass: &str) -> Vec<u8> {
    let mut body = Vec::new();
    text(&mut body, "MQTT");
    let user_flag = if user.is_empty() { 0 } else { 0x80 };
    let pass_flag = if user.is_empty() || pass.is_empty() { 0 } else { 0x40 };
    body.extend_from_slice(&[4, 0x02 | user_flag | pass_flag]);
    body.extend_from_slice(&KEEP_ALIVE_S.to_be_bytes());
    text(&mut body, client);
    if user_flag != 0 {
        text(&mut body, user);
    }
    if pass_flag != 0 {
        text(&mut body, pass);
    }
    packet(0x10, &body)
}

pub fn subscribe(id: u16, topic: &str) -> Vec<u8> {
    let mut body = Vec::from(id.to_be_bytes());
    text(&mut body, topic);
    body.push(0);
    packet(0x82, &body)
}

pub fn publish_retained(id: u16, message: &Publish, again: bool) -> Vec<u8> {
    let mut body = Vec::new();
    text(&mut body, &message.topic);
    body.extend_from_slice(&id.to_be_bytes());
    body.extend_from_slice(message.payload.as_bytes());
    packet(if again { 0x3B } else { 0x33 }, &body)
}

pub fn acknowledge(id: u16) -> Vec<u8> {
    packet(0x40, &id.to_be_bytes())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Connected,
    Refused(u8),
    Message { topic: String, payload: Vec<u8>, acknowledge: Option<u16> },
    Acknowledged(u16),
    Pong,
    Broken,
}

#[derive(Default)]
pub struct Outage {
    told: bool,
}

impl Outage {
    pub fn hear(&mut self, event: &Event) -> Result<(), u8> {
        match event {
            Event::Connected => self.told = false,
            Event::Refused(code) => return Err(*code),
            _ => {}
        }
        Ok(())
    }

    pub fn is_news(&mut self) -> bool {
        !core::mem::replace(&mut self.told, true)
    }
}

#[derive(Default)]
pub struct Reader {
    raw: Vec<u8>,
    skip: usize,
}

impl Reader {
    pub fn feed(&mut self, data: &[u8]) {
        let skipped = self.skip.min(data.len());
        self.skip -= skipped;
        self.raw.extend_from_slice(&data[skipped..]);
    }

    pub fn event(&mut self) -> Option<Event> {
        loop {
            let kind = *self.raw.first()?;
            let (mut length, mut used) = (0, 1);
            loop {
                let byte = *self.raw.get(used)?;
                length |= ((byte & 0x7F) as usize) << (7 * (used - 1));
                used += 1;
                if byte & 0x80 == 0 {
                    break;
                }
                if used > 4 {
                    return Some(Event::Broken);
                }
            }
            if length > MESSAGE_MAX + 256 {
                let here = length.min(self.raw.len() - used);
                self.skip = length - here;
                self.raw.drain(..used + here);
                continue;
            }
            let body = self.raw.get(used..used + length)?;
            let event = parse(kind, body);
            self.raw.drain(..used + length);
            if event.is_some() {
                return event;
            }
        }
    }
}

fn parse(kind: u8, body: &[u8]) -> Option<Event> {
    let id = |at: usize| body.get(at..)?.first_chunk().map(|b| u16::from_be_bytes(*b));
    match kind >> 4 {
        2 => Some(match body {
            [_, 0] => Event::Connected,
            [_, code] => Event::Refused(*code),
            _ => Event::Broken,
        }),
        3 => {
            let topic_end = 2 + id(0)? as usize;
            let topic = core::str::from_utf8(body.get(2..topic_end)?).ok()?;
            let acknowledge = if kind & 0x06 != 0 { Some(id(topic_end)?) } else { None };
            let payload = &body[topic_end + if acknowledge.is_some() { 2 } else { 0 }..];
            Some(Event::Message { topic: topic.into(), payload: payload.into(), acknowledge })
        }
        4 => Some(Event::Acknowledged(id(0)?)),
        13 => Some(Event::Pong),
        _ => None,
    }
}

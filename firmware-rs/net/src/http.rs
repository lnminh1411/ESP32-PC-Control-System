//! HTTP/1.1 requests as bytes, and replies read piece by piece.

use alloc::{string::String, vec::Vec};
use core::fmt::Write;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    pub fn name(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }
}

pub struct Request {
    pub method: Method,
    pub host: String,
    pub path: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
}

impl Request {
    pub fn get(host: &str, path: &str) -> Self {
        Self { method: Method::Get, host: host.into(), path: path.into(), headers: Vec::new(), body: String::new() }
    }

    pub fn from_url(url: &str) -> Option<Self> {
        let rest = url.strip_prefix("https://")?;
        let at = rest.find(['/', '?']).unwrap_or(rest.len());
        let (host, path) = rest.split_at(at);
        let mut request = Self::get(host, path);
        if !path.starts_with('/') {
            request.path.insert(0, '/');
        }
        (!host.is_empty() && !url.contains(|c: char| c.is_control() || c == ' ')).then_some(request)
    }

    pub fn head(&self) -> String {
        let mut out = String::new();
        let _ = write!(out, "{} {} HTTP/1.1\r\nHost: {}\r\n", self.method.name(), self.path, self.host);
        for (name, value) in &self.headers {
            let _ = write!(out, "{name}: {value}\r\n");
        }
        if self.method != Method::Get {
            let _ = write!(out, "Content-Length: {}\r\n", self.body.len());
        }
        out.push_str("\r\n");
        out
    }
}

pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
    pub cut: bool,
    pub reusable: bool,
    pub location: Option<String>,
}

impl Reply {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn is_proxy_failure(&self) -> bool {
        (502..=504).contains(&self.status) && self.body.first() != Some(&b'{')
    }

    pub fn text(&self) -> &str {
        match core::str::from_utf8(&self.body) {
            Ok(text) => text,
            Err(e) => core::str::from_utf8(&self.body[..e.valid_up_to()]).unwrap_or(""),
        }
    }
}

enum Stage {
    Head,
    Length(usize),
    UntilClose,
    ChunkSize,
    Chunk(usize),
    ChunkEnd,
    Trailer,
    Done,
}

const HEAD_MAX: usize = 16 * 1024;

pub struct Reader {
    stage: Stage,
    line: Vec<u8>,
    max_body: usize,
    reply: Reply,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Malformed;

impl Reader {
    pub fn new(max_body: usize) -> Self {
        let reply = Reply { status: 0, body: Vec::new(), cut: false, reusable: true, location: None };
        Self { stage: Stage::Head, line: Vec::new(), max_body, reply }
    }

    pub fn feed(&mut self, mut data: &[u8]) -> Result<bool, Malformed> {
        while !data.is_empty() {
            match &mut self.stage {
                Stage::Head => {
                    self.line.push(data[0]);
                    data = &data[1..];
                    if self.line.ends_with(b"\r\n\r\n") {
                        self.read_head()?;
                    } else if self.line.len() > HEAD_MAX {
                        return Err(Malformed);
                    }
                }
                Stage::Length(left) | Stage::Chunk(left) => {
                    let (now, later) = data.split_at(data.len().min(*left));
                    *left -= now.len();
                    let finished = *left == 0;
                    data = later;
                    self.keep(now);
                    if finished {
                        self.stage = if matches!(self.stage, Stage::Chunk(_)) { Stage::ChunkEnd } else { Stage::Done };
                    }
                }
                Stage::UntilClose => {
                    self.keep(data);
                    data = &[];
                }
                Stage::ChunkSize | Stage::ChunkEnd | Stage::Trailer => {
                    self.line.push(data[0]);
                    data = &data[1..];
                    if self.line.ends_with(b"\n") {
                        self.read_line()?;
                    } else if self.line.len() > HEAD_MAX {
                        return Err(Malformed);
                    }
                }
                Stage::Done => {
                    self.reply.reusable = false;
                    break;
                }
            }
        }
        Ok(matches!(self.stage, Stage::Done))
    }

    pub fn finish(self) -> Reply {
        self.reply
    }

    pub fn closed(mut self) -> Option<Reply> {
        self.reply.reusable = false;
        matches!(self.stage, Stage::UntilClose | Stage::Done).then_some(self.reply)
    }

    fn keep(&mut self, data: &[u8]) {
        let room = self.max_body - self.reply.body.len();
        self.reply.cut |= data.len() > room;
        self.reply.body.extend_from_slice(&data[..data.len().min(room)]);
    }

    fn read_line(&mut self) -> Result<(), Malformed> {
        let line = core::mem::take(&mut self.line);
        let line = line.trim_ascii();
        self.stage = match self.stage {
            Stage::ChunkSize => {
                let digits = line.split(|b| *b == b';').next().unwrap_or(line).trim_ascii();
                let digits = core::str::from_utf8(digits).map_err(|_| Malformed)?;
                match usize::from_str_radix(digits, 16).map_err(|_| Malformed)? {
                    0 => Stage::Trailer,
                    size => Stage::Chunk(size),
                }
            }
            Stage::ChunkEnd if line.is_empty() => Stage::ChunkSize,
            Stage::ChunkEnd => return Err(Malformed),
            _ if line.is_empty() => Stage::Done,
            _ => Stage::Trailer,
        };
        Ok(())
    }

    fn read_head(&mut self) -> Result<(), Malformed> {
        let head = core::mem::take(&mut self.line);
        let head = String::from_utf8_lossy(&head);
        let mut lines = head.split("\r\n");
        let first = lines.next().ok_or(Malformed)?;
        let version = first.strip_prefix("HTTP/1.").ok_or(Malformed)?;
        self.reply.status = version.get(2..5).and_then(|s| s.parse().ok()).ok_or(Malformed)?;
        if self.reply.status < 200 {
            return Ok(());
        }
        self.reply.reusable = version.starts_with('1');
        let (mut length, mut chunked) = (None, false);
        for (name, value) in lines.filter_map(|l| l.split_once(':')) {
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                length = Some(value.parse::<usize>().map_err(|_| Malformed)?);
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                chunked = value.to_ascii_lowercase().contains("chunked");
            } else if name.eq_ignore_ascii_case("connection") {
                self.reply.reusable &= !value.eq_ignore_ascii_case("close");
            } else if name.eq_ignore_ascii_case("location") {
                self.reply.location = Some(value.into());
            }
        }
        self.stage = match (self.reply.status, chunked, length) {
            (204 | 304, ..) | (_, false, Some(0)) => Stage::Done,
            (_, true, _) => Stage::ChunkSize,
            (_, _, Some(length)) => Stage::Length(length),
            _ => Stage::UntilClose,
        };
        Ok(())
    }
}

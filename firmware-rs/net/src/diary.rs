//! What the owner listened to and which windows were in front: two small text files in the board's flash.

use crate::{clip, clock::Local};
use alloc::{
    collections::VecDeque,
    format,
    string::{String, ToString},
    vec::Vec,
};
use serde_json::{Value, json};

const SONGS: usize = 300;
const HOURS: i64 = 24;
const TITLES_AN_HOUR: usize = 12;
const LATEST: usize = 12;
const SAME_PLAY_S: i64 = 600;

struct Song {
    name: String,
    count: u32,
    last_s: i64,
    list: String,
}

/// Oldest play first. One line each: `song | 16x | unix time of the last play | playlist`.
#[derive(Default)]
pub struct Songs(Vec<Song>);

fn ago(s: i64) -> String {
    match s.max(0) / 60 {
        m @ 0..60 => format!("{m} min ago"),
        m @ 60..2880 => format!("{} h ago", m / 60),
        m => format!("{} days ago", m / 1440),
    }
}

impl Songs {
    pub fn load(text: &str) -> Self {
        let song = |line: &str| {
            let mut parts = line.split(" | ");
            let (name, count, last, list) = (parts.next()?, parts.next()?, parts.next()?, parts.next().unwrap_or(""));
            Some(Song { name: name.into(), count: count.strip_suffix('x')?.parse().ok()?, last_s: last.parse().ok()?, list: list.into() })
        };
        Self(text.lines().filter_map(song).collect())
    }

    pub fn save(&self) -> String {
        self.0.iter().map(|s| format!("{} | {}x | {} | {}\n", s.name, s.count, s.last_s, s.list)).collect()
    }

    /// One more play, and how many that makes. `resumed`: the board just started, so the last song may still be the same play.
    pub fn played(&mut self, name: &str, list: &str, unix_s: i64, resumed: bool) -> u32 {
        let (name, list) = (name.replace(" | ", " / "), list.replace(" | ", " / "));
        let old = self.0.iter().position(|s| s.name == name).map(|at| self.0.remove(at));
        let mut song = old.unwrap_or(Song { name, count: 0, last_s: 0, list: String::new() });
        if !resumed || unix_s - song.last_s > SAME_PLAY_S {
            song.count += 1;
        }
        song.last_s = unix_s;
        if !list.is_empty() {
            song.list = list;
        }
        let count = song.count;
        if self.0.len() >= SONGS {
            let once = self.0.iter().position(|s| s.count == 1).unwrap_or(0);
            self.0.remove(once);
        }
        self.0.push(song);
        count
    }

    fn line(song: &Song, now_s: i64) -> String {
        let list = if song.list.is_empty() { String::new() } else { format!(", from \"{}\"", song.list) };
        format!("{} | {}x | {}{list}", song.name, song.count, ago(now_s - song.last_s))
    }

    /// Every song and playlist name.
    pub fn titles(&self) -> impl Iterator<Item = &str> {
        self.0.iter().flat_map(|s| [s.name.as_str(), s.list.as_str()])
    }

    pub fn recent(&self, most: usize, now_s: i64) -> Vec<String> {
        self.0.iter().rev().take(most).map(|s| Self::line(s, now_s)).collect()
    }

    pub fn favourites(&self, most: usize) -> Vec<String> {
        let mut songs: Vec<&Song> = self.0.iter().filter(|s| s.count > 1).collect();
        songs.sort_by_key(|s| core::cmp::Reverse(s.count));
        songs.into_iter().take(most).map(|s| format!("{} | {}x", s.name, s.count)).collect()
    }
}

struct Hour {
    id: i64,
    titles: Vec<(String, u32)>,
}

/// Seconds in front per window title and hour, one line each: `hour | seconds | title`.
#[derive(Default)]
pub struct Windows {
    hours: VecDeque<Hour>,
    latest: VecDeque<(String, String)>,
    now: String,
    since_s: i64,
}

impl Windows {
    pub fn load(text: &str) -> Self {
        let mut windows = Self::default();
        for line in text.lines() {
            let mut parts = line.splitn(3, " | ");
            if let (Some(Ok(id)), Some(Ok(seconds)), Some(title)) = (parts.next().map(str::parse), parts.next().map(str::parse), parts.next()) {
                windows.add(id, title, seconds);
            }
        }
        windows
    }

    pub fn save(&self) -> String {
        self.hours.iter().flat_map(|h| h.titles.iter().map(|(title, s)| format!("{} | {s} | {title}\n", h.id))).collect()
    }

    fn add(&mut self, id: i64, title: &str, seconds: u32) {
        if self.hours.back().is_some_and(|h| h.id > id) {
            self.hours.clear(); // the clock went back
        }
        if self.hours.back().is_none_or(|h| h.id != id) {
            self.hours.push_back(Hour { id, titles: Vec::new() });
        }
        self.forget(id);
        let Some(hour) = self.hours.back_mut() else { return };
        if let Some(seen) = hour.titles.iter_mut().find(|t| t.0 == title) {
            seen.1 += seconds;
            return;
        }
        if hour.titles.len() >= TITLES_AN_HOUR
            && let Some(least) = hour.titles.iter().enumerate().min_by_key(|t| t.1.1).map(|t| t.0)
        {
            hour.titles.remove(least);
        }
        hour.titles.push((title.into(), seconds));
    }

    fn forget(&mut self, now_id: i64) {
        while self.hours.front().is_some_and(|h| h.id <= now_id - HOURS) {
            self.hours.pop_front();
        }
    }

    /// The window in front now; "" is one that must not be known. `seconds` since the last call, 0 when nobody uses the PC.
    pub fn front(&mut self, title: &str, seconds: u32, unix_s: i64, clock: &str) {
        if title != self.now {
            (self.now, self.since_s) = (title.into(), unix_s);
            if !title.is_empty() {
                if self.latest.len() >= LATEST {
                    self.latest.pop_front();
                }
                self.latest.push_back((clock.into(), title.into()));
            }
        }
        if !title.is_empty() && seconds > 0 {
            self.add(unix_s / 3600, title, seconds);
        }
    }

    pub fn titles(&self) -> impl Iterator<Item = &str> {
        let hours = self.hours.iter().flat_map(|h| h.titles.iter().map(|t| t.0.as_str()));
        hours.chain(self.latest.iter().map(|t| t.1.as_str())).chain([self.now.as_str()])
    }

    fn hours(&self, most: usize, unix_s: i64, local: &Local) -> Vec<String> {
        let now_id = unix_s / 3600;
        let hour = |h: &Hour| {
            let mut titles: Vec<&(String, u32)> = h.titles.iter().filter(|t| t.1 >= 60).collect();
            titles.sort_by_key(|t| core::cmp::Reverse(t.1));
            let list: Vec<String> = titles.iter().take(most).map(|(title, s)| format!("{} ({} min)", clip(title, 80), s / 60)).collect();
            let at = (i64::from(local.hour) - (now_id - h.id)).rem_euclid(24);
            (!list.is_empty()).then(|| format!("{at:02}:00 {}", list.join("; ")))
        };
        self.hours.iter().filter(|h| h.id > now_id - HOURS).filter_map(hour).collect()
    }

    pub fn told(&self, unix_s: i64, local: &Local) -> Value {
        json!({
            "now": if self.now.is_empty() { "not shown to you".to_string() } else { format!("{} (for {} min)", self.now, (unix_s - self.since_s) / 60) },
            "last_changes": self.latest.iter().map(|(at, title)| format!("{at} {}", clip(title, 80))).collect::<Vec<_>>(),
            "last_24_hours": self.hours(4, unix_s, local),
        })
    }

    pub fn lines(&self, unix_s: i64, local: &Local) -> Vec<String> {
        let now = format!("in front: {}", if self.now.is_empty() { "(private or unknown)" } else { &self.now });
        core::iter::once(now).chain(self.hours(TITLES_AN_HOUR, unix_s, local)).collect()
    }
}

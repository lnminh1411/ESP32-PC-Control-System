//! What each panel shows and which panel draws next, within the SPI bus budget.

use alloc::string::String;

use gfx::Rect;

use crate::{
    Face, H, PANELS, W,
    diag::{Status, StatusKey},
    gif::{Pack, Playlist},
    screens::Presence,
};

const FULL_FRAME: f64 = (W * H * 3 / 2) as f64;
const BUCKET_US: f64 = 100_000.0;
const BOOST_MS: u64 = 2000;
const HEARTBEAT_MS: u64 = 1000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum View {
    Gif,
    #[default]
    Status,
    Stats,
    Metrics,
    Dash,
    Pc,
    Media,
    Ai,
}

impl View {
    pub const ALL: [View; 8] = [View::Gif, View::Status, View::Stats, View::Metrics, View::Dash, View::Pc, View::Media, View::Ai];

    pub fn name(self) -> &'static str {
        ["gif", "status", "stats", "metrics", "dash", "pc", "media", "ai"][self as usize]
    }

    pub fn parse(name: &str) -> Option<View> {
        Self::ALL.into_iter().find(|v| v.name() == name)
    }

    pub fn from_byte(byte: u8) -> Option<View> {
        Self::ALL.get(byte as usize).copied()
    }

    pub fn is_auto(self) -> bool {
        matches!(self, View::Pc | View::Media | View::Ai)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    Low,
    Normal,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Resend { panel: usize },
    Enter { panel: usize, face: Face, blank: bool },
    Band { panel: usize, face: Face },
    Gif { panel: usize, frame: usize },
    Canvas { panel: usize, view: View, face: Option<Face>, full: bool },
}

pub type Jobs = heapless::Vec<Job, 12>;

pub struct Tick<'a> {
    pub now_us: u64,
    pub seq: u32,
    pub idle: bool,
    pub presence: Presence,
    pub status: Status<'a>,
    pub busy: [bool; PANELS],
    pub average_bytes: [f32; PANELS],
    pub pack: Option<&'a Pack<'a>>,
}

#[derive(Default)]
struct Panel {
    view: View,
    face: Option<Face>,
    gif: bool,
    frame: usize,
    due_ms: u64,
    drawn_ms: Option<u64>,
    face_ms: u64,
    dash_beat_ms: u64,
    dirty: bool,
    first: bool,
    gif_sent: bool,
    boost_until_ms: u64,
    cap_fps: u8,
    waiting: bool,
    deferred: u32,
    gif_ms: u32,
    shown_deferred: u32,
    shown_stretch: f32,
}

impl Panel {
    fn min_ms(&self) -> u64 {
        match self.cap_fps {
            0 if self.gif => settings::VIEW_GIF_MIN_FRAME_MS as u64,
            0 => settings::VIEW_MIN_FRAME_MS as u64,
            cap => 1000 / cap as u64,
        }
    }

    fn priority(&self, now_ms: u64) -> Priority {
        match () {
            _ if self.boost_until_ms > now_ms => Priority::High,
            _ if self.gif => Priority::Low,
            _ => Priority::Normal,
        }
    }
}

pub struct Views {
    panels: [Panel; PANELS],
    pinned: [Option<Face>; PANELS],
    playlist: Playlist,
    budget_percent: u8,
    bucket: f64,
    filled_us: Option<u64>,
    seq: u32,
    status: StatusKey,
    second: u64,
    beat_ms: u64,
    window_ms: u64,
    was_idle: bool,
    action: String,
    action_ms: Option<u64>,
}

impl Default for Views {
    fn default() -> Self {
        Views {
            panels: Default::default(),
            pinned: [None; PANELS],
            playlist: Playlist::default(),
            budget_percent: settings::VIEW_BUS_BUDGET_PCT as u8,
            bucket: 0.0,
            filled_us: None,
            seq: 0,
            status: StatusKey::default(),
            second: 0,
            beat_ms: 0,
            window_ms: 0,
            was_idle: false,
            action: "none".into(),
            action_ms: None,
        }
    }
}

impl Views {
    pub fn view(&self, panel: usize) -> View {
        self.panels[panel].view
    }

    pub fn views(&self) -> [View; PANELS] {
        core::array::from_fn(|i| self.panels[i].view)
    }

    pub fn face(&self, panel: usize) -> Option<Face> {
        self.panels[panel].face
    }

    pub fn shows_gif(&self, panel: usize) -> bool {
        self.panels[panel].gif
    }

    pub fn next_frame(&self, panel: usize) -> Option<usize> {
        self.panels[panel].gif.then_some(self.panels[panel].frame)
    }

    pub fn band(&self, panel: usize) -> Option<Rect> {
        let band = crate::screens::BAND;
        self.panels[panel].face.filter(|f| f.has_band()).map(|_| Rect { x: 0, y: band.start, w: W, h: band.end - band.start })
    }

    pub fn enter(&mut self, panel: usize, view: View, pack: Option<&Pack>, now_ms: u64, random: &mut dyn FnMut() -> u32) {
        let frame = pack.map_or(0, |p| self.playlist.start(p, panel, PANELS, now_ms, random));
        let p = &mut self.panels[panel];
        let gif = view == View::Gif;
        *p = Panel {
            view,
            gif,
            frame,
            due_ms: now_ms,
            dirty: true,
            first: true,
            gif_sent: p.gif_sent && !gif,
            boost_until_ms: p.boost_until_ms,
            cap_fps: p.cap_fps,
            waiting: p.waiting,
            dash_beat_ms: p.dash_beat_ms,
            ..Default::default()
        };
    }

    pub fn wants_dark(&self, pc_off: bool, going_holds_screens: bool) -> bool {
        pc_off && !going_holds_screens && !self.panels.iter().any(|p| p.view.is_auto())
    }

    pub fn pin(&mut self, panel: usize, face: Option<Face>) {
        self.pinned[panel] = face;
    }

    pub fn pinned(&self) -> [Option<Face>; PANELS] {
        self.pinned
    }

    pub fn mark_dirty(&mut self, panel: Option<usize>) {
        self.each(panel, |p| p.dirty = true);
    }

    pub fn boost(&mut self, panel: Option<usize>, now_ms: u64) {
        self.each(panel, |p| p.boost_until_ms = now_ms + BOOST_MS);
    }

    fn each(&mut self, panel: Option<usize>, mut change: impl FnMut(&mut Panel)) {
        for (i, p) in self.panels.iter_mut().enumerate() {
            if panel.is_none_or(|only| only == i) {
                change(p);
            }
        }
    }

    pub fn note_action(&mut self, what: &str, now_ms: u64) {
        self.action = crate::parts::clip(what, 39).into();
        self.action_ms = Some(now_ms);
        for p in self.panels.iter_mut().filter(|p| p.view == View::Status) {
            p.dirty = true;
            p.boost_until_ms = now_ms + BOOST_MS;
        }
    }

    pub fn last_action(&self, now_ms: u64) -> (&str, Option<u64>) {
        (&self.action, self.action_ms.map(|at| now_ms.saturating_sub(at) / 1000))
    }

    pub fn rank(&self, panel: usize) -> (usize, usize) {
        let same = |p: &&Panel| p.view == self.panels[panel].view;
        (self.panels[..panel].iter().filter(same).count(), self.panels.iter().filter(same).count())
    }

    pub fn budget(&self) -> u8 {
        self.budget_percent
    }

    pub fn set_budget(&mut self, percent: u8) {
        if (20..=95).contains(&percent) {
            self.budget_percent = percent;
        }
    }

    pub fn cap(&self, panel: usize) -> u8 {
        self.panels[panel].cap_fps
    }

    pub fn set_cap(&mut self, panel: usize, fps: u8) {
        self.panels[panel].cap_fps = fps.min(60);
    }

    pub fn priority(&self, panel: usize, now_ms: u64) -> Priority {
        self.panels[panel].priority(now_ms)
    }

    pub fn deferred(&self, panel: usize) -> u32 {
        self.panels[panel].shown_deferred
    }

    pub fn gif_stretch(&self, panel: usize) -> f32 {
        self.panels[panel].shown_stretch
    }

    pub fn bucket(&self) -> (f64, f64) {
        (self.bucket, self.bytes_per_us() * BUCKET_US)
    }

    fn bytes_per_us(&self) -> f64 {
        settings::SPI_HZ as f64 / 8.0 * self.budget_percent as f64 / 100.0 / 1e6
    }

    pub fn service(&mut self, t: &Tick, period_ms: impl Fn(Face) -> Option<u64>, random: &mut dyn FnMut() -> u32) -> Jobs {
        let now = t.now_us / 1000;
        let mut jobs = Jobs::new();
        if t.idle {
            self.was_idle = true;
            return jobs;
        }
        let mut busy = t.busy;
        if core::mem::take(&mut self.was_idle) {
            busy = [false; PANELS];
            for (i, p) in self.panels.iter_mut().enumerate() {
                (p.dirty, p.first, p.gif_sent, p.due_ms, p.boost_until_ms) = (true, true, false, now, now + BOOST_MS);
                let _ = jobs.push(Job::Resend { panel: i });
            }
        }
        let full = self.bytes_per_us() * BUCKET_US;
        let passed = self.filled_us.map_or(BUCKET_US, |at| t.now_us.saturating_sub(at) as f64);
        self.bucket = (self.bucket + passed * self.bytes_per_us()).min(full);
        self.filled_us = Some(t.now_us);

        self.roll_window(now);
        self.note_events(t, now);
        self.follow_faces(t, busy, now, period_ms, &mut jobs);
        self.schedule(t, busy, now, random, &mut jobs);
        jobs
    }

    fn roll_window(&mut self, now: u64) {
        let window = now.saturating_sub(self.window_ms);
        if window < 1000 {
            return;
        }
        self.window_ms = now;
        for p in &mut self.panels {
            p.shown_deferred = core::mem::take(&mut p.deferred);
            let nominal = core::mem::take(&mut p.gif_ms);
            p.shown_stretch = if p.gif && nominal > 0 { window as f32 / nominal as f32 } else { 1.0 };
        }
    }

    fn note_events(&mut self, t: &Tick, now: u64) {
        let sample = core::mem::replace(&mut self.seq, t.seq) != t.seq;
        let key = t.status.key();
        let second = core::mem::replace(&mut self.second, now / 1000) != now / 1000;
        let status = core::mem::replace(&mut self.status, key) != key || second;
        let beat = now.saturating_sub(self.beat_ms) >= HEARTBEAT_MS;
        if beat {
            self.beat_ms = now;
        }
        for p in &mut self.panels {
            let dash_beat = p.view == View::Dash && now.saturating_sub(p.dash_beat_ms) >= HEARTBEAT_MS;
            if dash_beat {
                p.dash_beat_ms = now;
            }
            p.dirty |= match p.view {
                View::Status => status,
                View::Stats | View::Metrics => beat || sample,
                View::Dash => dash_beat || sample,
                View::Gif => false,
                View::Pc | View::Media | View::Ai => sample && !p.gif,
            };
        }
    }

    fn follow_faces(&mut self, t: &Tick, busy: [bool; PANELS], now: u64, period_ms: impl Fn(Face) -> Option<u64>, jobs: &mut Jobs) {
        for (i, p) in self.panels.iter_mut().enumerate() {
            if busy[i] {
                continue;
            }
            let pinned = self.pinned[i].filter(|_| p.view.is_auto() && !t.presence.night && !t.presence.afk);
            let Some(face) = pinned.or_else(|| Face::of(p.view, t.presence)) else { continue };
            let waited = now.saturating_sub(p.face_ms);
            if p.face != Some(face) {
                let blank = face.is_gif() && !p.gif;
                (p.face, p.gif, p.face_ms, p.dirty, p.first, p.gif_sent) = (Some(face), face.is_gif(), now, true, true, false);
                let _ = jobs.push(Job::Enter { panel: i, face, blank });
            } else if face.is_gif() {
                if face.has_band() && waited >= 1000 {
                    p.face_ms = now;
                    let _ = jobs.push(Job::Band { panel: i, face });
                }
            } else if period_ms(face).is_some_and(|period| waited >= period) {
                p.dirty = true;
            }
        }
    }

    fn schedule(&mut self, t: &Tick, mut busy: [bool; PANELS], now: u64, random: &mut dyn FnMut() -> u32, jobs: &mut Jobs) {
        let capacity = self.bytes_per_us() * BUCKET_US;
        let mut drew = false;
        loop {
            let ready = |(i, p): &(usize, &Panel)| {
                let rested = p.drawn_ms.is_none_or(|at| now.saturating_sub(at) >= p.min_ms());
                let due = if p.gif { t.pack.is_some() && now >= p.due_ms } else { p.dirty && !drew };
                !busy[*i] && rested && due
            };
            let overdue = |p: &Panel| (p.priority(now), now as i64 - p.due_ms as i64);
            let best = self.panels.iter().enumerate().filter(ready).reduce(|a, b| if overdue(b.1) > overdue(a.1) { b } else { a });
            let Some(i) = best.map(|b| b.0) else { return };

            let p = &mut self.panels[i];
            let bytes = if p.gif_sent && !p.first { t.average_bytes[i].max(1000.0) as f64 } else { FULL_FRAME };
            if p.priority(now) != Priority::High && self.bucket < bytes.min(capacity) {
                if !p.waiting {
                    p.deferred += 1;
                    p.waiting = true;
                }
                return;
            }
            self.bucket -= bytes;
            p.waiting = false;
            p.drawn_ms = Some(now);
            busy[i] = true;
            let full = core::mem::take(&mut p.first);
            if let Some(pack) = t.pack.filter(|_| p.gif) {
                let frame = if p.frame < pack.frames.len() { p.frame } else { 0 };
                let ms = pack.frames[frame].ms as u64;
                p.gif_sent = true;
                p.gif_ms += ms as u32;
                p.due_ms += ms;
                if now > p.due_ms + ms {
                    p.due_ms = now;
                }
                p.frame = self.playlist.next(pack, frame, now, random);
                let _ = jobs.push(Job::Gif { panel: i, frame });
            } else {
                p.dirty = false;
                p.face_ms = now;
                p.due_ms = now + p.min_ms();
                drew = true;
                let _ = jobs.push(Job::Canvas { panel: i, view: p.view, face: p.face, full });
            }
        }
    }
}

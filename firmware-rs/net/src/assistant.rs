//! The assistant: watches the PC and the desk, asks Claude what to say and do, and decides what it may really do.

use crate::{
    Stats,
    bot::Command,
    claude::{self, Meter},
    clip,
    clock::Local,
    diary::{Songs, Windows},
    freeze::{Finding, Freeze, Link},
    guard::Guard,
    http::{Reply, Request},
    notebook::Notebook,
    panel::{Pc, World},
    taste,
    trend::Trend,
};
use alloc::{
    collections::VecDeque,
    format,
    string::{String, ToString},
    vec::Vec,
};
use serde_json::{Value, json};

const PERSONA: &str = include_str!("persona.txt");
const MINUTE_MS: u64 = 60_000;
const DAY_S: i64 = 86_400;
const HISTORY: usize = 24;
const SAID: usize = 6;
const CARDS: usize = 6;
const DAYS: usize = 14;
const SONG_STABLE_MS: u64 = 10_000;
const GONE_S: f64 = 1800.0;
const BACK_S: f64 = 60.0;
const DESK_EMPTY_S: f64 = 600.0;
const IN_USE_S: f64 = 300.0;
const SIT_MS: u64 = 3 * 3_600_000;
const AI_JOB_MS: u64 = 3 * MINUTE_MS;
const HEAVY_JOB_MS: u64 = 10 * MINUTE_MS;
const JOB_OVER_MS: u64 = 20_000;
const TITLED_PROGRAMS: usize = 24;
const TITLE_STABLE_MS: u64 = 3000;
const WARN_HOLD_MS: u64 = MINUTE_MS;
const WARN_GAP_MS: u64 = 30 * MINUTE_MS;
/// Small talk keeps this distance from the last message, and from a restart of the board.
const CHATTER_GAP_MS: u64 = 15 * MINUTE_MS;
const LOOK_SAY_GAP_MS: u64 = 10 * MINUTE_MS;
const DEED_GAP_MS: u64 = 60 * MINUTE_MS;
const REFUSED_GAP_MS: u64 = 3 * 60 * MINUTE_MS;
const CARD_LIFE_MS: u64 = 120 * MINUTE_MS;
const SAVE_GAP_MS: u64 = MINUTE_MS;
const SAVE_SLOW_MS: u64 = 30 * MINUTE_MS;
const YES_TO_PROMOTE: u8 = 5;
const NO_TO_DEMOTE: u8 = 2;
const RECAP_HOUR: u8 = 9;
const MONDAY: u8 = 1;
const GPU_BUSY: f64 = 80.0;
const NOTES_PIECE: usize = 16 * 1024;
const NOTES_AT_ONCE: usize = 3;
const NOTE_MAX: usize = 160;
const DIARY_SAVE_MS: u64 = 15 * MINUTE_MS;
const NOTE_FIRST_MS: u64 = 10 * MINUTE_MS;
const NOTE_GAP_MS: u64 = 3 * 60 * MINUTE_MS;
/// The files in the board's flash.
pub const NOTES_FILE: &str = "notes.md";
pub const SONGS_FILE: &str = "songs.txt";
pub const WINDOWS_FILE: &str = "windows.txt";
const RECENT: (i64, i64) = (600, 12);
const HOURLY: (i64, i64) = (3600, 24);
/// One of these goes with each check-in, so that they do not all become a list of readings.
/// With the subject that has to be fresh for it.
const ANGLES: [(&str, &str); 9] = [
    ("compare now with earlier today or yesterday, from the trends", taste::LOAD),
    ("speak for the PC: how it feels about its day", taste::LOAD),
    ("tease the owner about a habit from the notes or the trends", ""),
    ("the song, or the silence", taste::MUSIC),
    ("the weather outside against sitting inside", taste::WEATHER),
    ("what the owner is busy with, and what you think of it", ""),
    ("the program that works the graphics cards, and what it is for", taste::CARDS),
    ("something from your notes or from days ago that fits today", ""),
    ("yourself: stuck watching all this from behind three small screens", ""),
];

const GREY: u32 = 0x99AAB5;
const BLURPLE: u32 = 0x5865F2;
const ORANGE: u32 = 0xE67E22;
const RED: u32 = 0xED4245;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Free,
    Trial,
    Ask,
    Never,
}

struct Deed {
    name: &'static str,
    command: Command,
    label: &'static str,
    level: Level,
}

const fn deed(name: &'static str, command: Command, label: &'static str, level: Level) -> Deed {
    Deed { name, command, label, level }
}

const DEEDS: [Deed; 11] = [
    deed("lock", Command::Lock, "Lock the PC", Level::Free),
    deed("screens_off", Command::Displays(false), "Turn the board's screens off", Level::Free),
    deed("screens_on", Command::Displays(true), "Turn the board's screens on", Level::Free),
    deed("low_power_on", Command::LowPower(true), "Low power mode on", Level::Free),
    deed("low_power_off", Command::LowPower(false), "Low power mode off", Level::Free),
    deed("sleep", Command::Sleep, "Put the PC to sleep", Level::Trial),
    deed("hibernate", Command::Hibernate, "Hibernate the PC", Level::Trial),
    deed("night", Command::NightNow(true), "Start night mode", Level::Ask),
    deed("restart", Command::Restart, "Restart the PC", Level::Never),
    deed("screenshot", Command::Screenshot, "Take a screenshot", Level::Ask),
    deed("reset", Command::Reset, "Reset the PC", Level::Trial),
];
const RESET: usize = DEEDS.len() - 1;

/// What the board knows beyond the control panel's own facts.
#[derive(Clone, Copy, Default)]
pub struct Around<'a> {
    pub away: bool,
    pub desk_empty: bool,
    pub ai_busy: bool,
    pub going: bool,
    pub suspended: bool,
    pub pc_since_ms: Option<u64>,
    pub blocks_sleep: &'a str,
    pub warnings: &'a str,
    pub weather: &'a str,
    /// Where the owner's phone is, city only.
    pub city: &'a str,
    pub random: u32,
}

pub struct Button {
    pub id: String,
    pub label: &'static str,
    pub style: u8,
}

pub struct Message {
    pub headline: String,
    pub facts: String,
    pub color: u32,
    pub card: Option<u32>,
    pub buttons: Vec<Button>,
}

pub enum Out {
    Say(Message),
    Edit { message: String, said: Message },
    Run { command: Command, card: u32 },
    Push { title: String, text: String, priority: i8 },
    Probe,
    Show(String),
    Save(String),
    SaveFile { name: &'static str, text: String },
    Log(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Weight {
    Maybe,
    Must,
    Always,
}

struct Event {
    at_ms: u64,
    text: String,
    facts: String,
    weight: Weight,
}

struct Past {
    at_ms: u64,
    time: String,
    text: String,
    told: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Ask,
    Warn { until_ms: u64 },
    Done,
    Running,
    Promote,
    Arm,
}

struct Card {
    id: u32,
    kind: Kind,
    deed: usize,
    message: String,
    made_ms: u64,
    headline: String,
    facts: String,
}

#[derive(Clone, Copy, Default)]
struct Habit {
    yes: u8,
    no: u8,
    auto: Option<bool>,
    last_ms: Option<u64>,
    wait_ms: u64,
}

#[derive(Clone, Copy, Default)]
struct Day {
    day: u32,
    on_min: u32,
    used_min: u32,
    busy_min: u32,
    busy_heat: u32,
    gpu_max: u32,
    cpu_max: u32,
    faults: u32,
}

#[derive(Default)]
struct Seen {
    pc: Option<Pc>,
    away: Option<bool>,
    song: String,
    song_ms: u64,
    song_told: bool,
    song_pos: f64,
    gone_ms: Option<u64>,
    sat_ms: Option<u64>,
    sat_told: u64,
    ai_ms: Option<u64>,
    ai_last: u64,
    heavy_ms: Option<u64>,
    heavy_last: u64,
    heavy_by: String,
    front: (String, String),
    front_since_ms: u64,
    /// Program in front and its last window title, newest last: "javaw.exe" alone says nothing.
    titles: Vec<(String, String)>,
    warn: String,
    warn_ms: u64,
    warn_told_ms: Option<u64>,
}

struct Asking {
    posts: Vec<u32>,
    events: Vec<Event>,
    chat: bool,
    /// The second try, after a message was turned down.
    again: bool,
}

#[derive(Default)]
struct Kept {
    since_s: i64,
    armed: bool,
    would: [u32; 3],
    recap_day: u32,
    down_at: String,
    fault_at: String,
    reset_s: i64,
}

#[derive(Default)]
pub struct Assistant {
    key: &'static str,
    meter: Meter,
    freeze: Freeze,
    guard: Guard,
    /// Texts the guard kept out of the last question.
    hidden: usize,
    /// How the title network did at start, for the report.
    pub title_check: String,
    kept: Kept,
    habits: [Habit; DEEDS.len()],
    days: VecDeque<Day>,
    seen: Seen,
    events: VecDeque<Event>,
    history: VecDeque<Past>,
    recent: Option<Trend>,
    hourly: Option<Trend>,
    notebook: Notebook,
    noted_ms: u64,
    songs: Songs,
    song_known: bool,
    windows: Windows,
    front_ms: u64,
    diary_changed: [bool; 2],
    diary_saved_ms: u64,
    said: VecDeque<String>,
    said_ms: Option<u64>,
    verdict: String,
    asking: Option<Asking>,
    look_ms: u64,
    chat_ms: u64,
    look_now: bool,
    must_chat: bool,
    /// A check-in that was turned down and why, until Claude is asked once more.
    turned_down: Option<(String, String)>,
    cards: Vec<Card>,
    last_card: u32,
    last_closed: u32,
    out: VecDeque<Out>,
    second_ms: u64,
    minute_ms: u64,
    dirty: bool,
    saved_ms: u64,
    slow_saved_ms: u64,
}

fn schema() -> Value {
    let names: Vec<&str> = core::iter::once("none").chain(DEEDS[..RESET].iter().map(|d| d.name)).collect();
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["lines", "say", "deed", "deed_mode", "why", "pc", "notes"],
        "properties": {
            "lines": {"type": "array", "items": {
                "type": "object",
                "additionalProperties": false,
                "required": ["n", "line"],
                "properties": {"n": {"type": "integer"}, "line": {"type": "string"}},
            }},
            "say": {"type": "string"},
            "notes": {"type": "array", "items": {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "text"],
                "properties": {"kind": {"type": "string", "enum": ["fact", "log", "drop"]}, "text": {"type": "string"}},
            }},
            "deed": {"type": "string", "enum": names},
            "deed_mode": {"type": "string", "enum": ["none", "suggest", "do"]},
            "why": {"type": "string"},
            "pc": {"type": "string", "enum": ["fine", "busy", "trouble", "helper_down", "unsure"]},
        },
    })
}

fn day_id(t: &Local) -> u32 {
    t.year as u32 * 1000 + u32::from(t.yearday)
}

fn hhmm(local: Option<Local>) -> String {
    local.map_or("--:--".into(), |t| format!("{:02}:{:02}", t.hour, t.minute))
}

fn known(stats: &dyn Stats, key: &str) -> Option<f64> {
    Some(stats.num(key)).filter(|v| v.is_finite() && *v >= 0.0)
}

fn at_least_one(stats: &dyn Stats, key: &str) -> bool {
    stats.num(key) >= 1.0
}

fn hours(min: u32) -> String {
    format!("{} h {:02} min", min / 60, min % 60)
}

fn between(low_s: i32, high_s: i32, random: u32) -> u64 {
    let (low, high) = (low_s.max(30) as u64, high_s.max(low_s.max(30)) as u64);
    (low + u64::from(random) % (high - low + 1)) * 1000
}

fn idle_s(world: &World) -> Option<f64> {
    (world.stats_fresh && at_least_one(world.stats, "idle.ok")).then(|| known(world.stats, "pc.idle_s")).flatten()
}

fn is_playing(world: &World) -> bool {
    at_least_one(world.stats, "media.ok") && at_least_one(world.stats, "media.playing")
}

/// The one gate before anything is suggested (`alone` false) or done without a click (`alone` true).
fn may(deed: usize, alone: bool, world: &World) -> Result<(), &'static str> {
    let around = &world.around;
    if world.pc != Pc::On || around.going {
        return Err("the PC is off or going down");
    }
    if !world.stats_fresh {
        return Err("no fresh data from the PC");
    }
    let done = match DEEDS[deed].name {
        "screens_on" => !world.displays_off,
        "screens_off" => world.displays_off,
        "low_power_on" => world.night.low_on,
        "low_power_off" => !world.night.low_on,
        _ => false,
    };
    if done {
        return Err("it is so already");
    }
    if matches!(DEEDS[deed].name, "screens_on" | "low_power_off") {
        return Ok(());
    }
    if world.night.engaged {
        return Err("night mode is in charge");
    }
    let name = DEEDS[deed].name;
    if name == "restart" {
        return if alone { Err("never without a click") } else { Ok(()) };
    }
    if name == "night" {
        let late = world.local.is_some_and(|t| t.hour >= 21 || t.hour < 5);
        return if late { Ok(()) } else { Err("not evening") };
    }
    if name == "hibernate" && world.hibernate_on == Some(false) {
        return Err("hibernation is off in Windows");
    }
    let sleeps = matches!(name, "sleep" | "hibernate");
    let Some(idle) = idle_s(world) else { return Err("input idle time unknown") };
    let wanted = if sleeps && alone { f64::from(settings::ASSIST_SLEEP_IDLE_S) } else { DESK_EMPTY_S };
    if idle < wanted {
        return Err("the PC was used a moment ago");
    }
    if name == "screenshot" {
        return Ok(());
    }
    if !around.blocks_sleep.is_empty() {
        return Err("something is running");
    }
    if is_playing(world) {
        return Err("media is playing");
    }
    if sleeps && around.ai_busy {
        return Err("an AI job is running");
    }
    if sleeps && alone && !around.away && !around.desk_empty {
        return Err("nobody checked that the desk is empty");
    }
    Ok(())
}

impl Kept {
    fn would(&mut self, deed: usize) -> Option<&mut u32> {
        let at = ["sleep", "hibernate", "reset"].iter().position(|n| *n == DEEDS[deed].name)?;
        Some(&mut self.would[at])
    }
}

impl Day {
    fn pack(&self) -> Value {
        json!([self.day, self.on_min, self.used_min, self.busy_min, self.busy_heat, self.gpu_max, self.cpu_max, self.faults])
    }

    fn unpack(v: &Value) -> Self {
        let n = |i: usize| v[i].as_u64().unwrap_or(0) as u32;
        Self { day: n(0), on_min: n(1), used_min: n(2), busy_min: n(3), busy_heat: n(4), gpu_max: n(5), cpu_max: n(6), faults: n(7) }
    }
}

impl Assistant {
    pub fn load(key: &'static str, saved: &str) -> Self {
        let v: Value = serde_json::from_str(saved).unwrap_or_default();
        let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let mut habits = [Habit::default(); DEEDS.len()];
        for (habit, h) in habits.iter_mut().zip(v["h"].as_array().into_iter().flatten()) {
            (habit.yes, habit.no) = (h[0].as_u64().unwrap_or(0) as u8, h[1].as_u64().unwrap_or(0) as u8);
            habit.auto = h[2].as_bool();
        }
        let mut hourly = Trend::new(HOURLY.0, HOURLY.1);
        hourly.load(&v["t"]);
        Self {
            key,
            meter: Meter::new(v["m"][0].as_u64().unwrap_or(0) as u32, v["m"][1].as_u64().unwrap_or(0)),
            kept: Kept {
                since_s: v["s"].as_i64().unwrap_or(0),
                armed: v["a"].as_bool().unwrap_or(false),
                would: core::array::from_fn(|i| v["w"][i].as_u64().unwrap_or(0) as u32),
                recap_day: v["r"].as_u64().unwrap_or(0) as u32,
                down_at: text("x"),
                fault_at: text("f"),
                reset_s: v["z"].as_i64().unwrap_or(0),
            },
            habits,
            recent: Some(Trend::new(RECENT.0, RECENT.1)),
            hourly: Some(hourly),
            days: v["d"].as_array().into_iter().flatten().map(Day::unpack).collect(),
            ..Self::default()
        }
    }

    /// The files as they were before the board restarted.
    pub fn load_files(&mut self, songs: &str, windows: &str, notes: String) {
        (self.songs, self.windows, self.notebook) = (Songs::load(songs), Windows::load(windows), Notebook::load(notes));
    }

    fn save_diary(&mut self, now: u64) {
        self.diary_saved_ms = now;
        let [songs, windows] = core::mem::take(&mut self.diary_changed);
        if songs {
            self.out.push_back(Out::SaveFile { name: SONGS_FILE, text: self.songs.save() });
        }
        if windows {
            self.out.push_back(Out::SaveFile { name: WINDOWS_FILE, text: self.windows.save() });
        }
    }

    fn saved(&self) -> String {
        let habits: Vec<Value> = self.habits.iter().map(|h| json!([h.yes, h.no, h.auto])).collect();
        let days: Vec<Value> = self.days.iter().map(Day::pack).collect();
        let k = &self.kept;
        json!({
            "s": k.since_s, "a": k.armed, "w": k.would, "r": k.recap_day, "x": k.down_at, "f": k.fault_at, "z": k.reset_s,
            "h": habits, "d": days, "m": [self.meter.day, self.meter.spent_nano], "t": self.hourly.as_ref().map(Trend::save),
        })
        .to_string()
    }

    pub fn enabled(&self) -> bool {
        !self.key.is_empty()
    }

    pub fn can_word(&self, now: u64) -> bool {
        self.enabled() && self.meter.blocked(now).is_none()
    }

    /// Everything that leaves the board comes through here: messages, pushes and the log, which Discord gets too.
    pub fn next_out(&mut self) -> Option<Out> {
        let mut out = self.out.pop_front()?;
        let titles = self.bad_titles(&[]);
        let tidy = |text: &mut String| self.guard.tidy(text, &titles);
        match &mut out {
            Out::Say(said) | Out::Edit { said, .. } => {
                tidy(&mut said.headline);
                tidy(&mut said.facts);
            }
            Out::Push { title, text, .. } => {
                tidy(title);
                tidy(text);
            }
            Out::Show(text) | Out::Log(text) => tidy(text),
            Out::Run { .. } | Out::Probe | Out::Save(_) | Out::SaveFile { .. } => {}
        }
        Some(out)
    }

    /// The adult ones of all titles the board knows and of `more`, the longest first: one may contain another.
    fn bad_titles<'a>(&'a self, more: &[&'a str]) -> Vec<&'a str> {
        let shown = self.seen.titles.iter().map(|t| t.1.as_str()).chain([self.seen.song.as_str()]);
        let mut titles: Vec<&str> = self.songs.titles().chain(self.windows.titles()).chain(shown).chain(more.iter().copied()).collect();
        titles.retain(|title| !title.is_empty() && self.guard.is_bad_title(title));
        titles.sort_unstable_by_key(|t| (core::cmp::Reverse(t.len()), *t));
        titles.dedup();
        titles
    }

    fn log(&mut self, line: impl Into<String>) {
        self.out.push_back(Out::Log(line.into()));
    }

    pub fn remember(&mut self, text: &str, told: bool, world: &World) {
        if self.history.len() >= HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(Past { at_ms: world.now_ms, time: hhmm(world.local), text: clip(text, 160).into(), told });
    }

    fn happened(&mut self, text: String, facts: String, weight: Weight, world: &World) {
        self.remember(&text, weight != Weight::Maybe, world);
        if self.events.len() < HISTORY {
            self.events.push_back(Event { at_ms: world.now_ms, text, facts, weight });
        }
    }

    pub fn crashed(&mut self, what: String, lines: &[String], world: &World) {
        let facts = lines.iter().take(8).map(|l| clip(l, 200)).collect::<Vec<_>>().join("\n");
        if let Some(day) = self.days.back_mut() {
            day.faults += 1;
        }
        self.out.push_back(Out::Push { title: what.clone(), text: facts.clone(), priority: 0 });
        self.happened(what, facts, Weight::Always, world);
    }

    pub fn probed(&mut self, took: Option<bool>, now: u64) {
        if self.freeze.probed(took, now).is_some() {
            self.log("assistant: Windows answers again, not frozen");
        }
    }

    pub fn poll(&mut self, world: &World) {
        let now = world.now_ms;
        if now < self.second_ms {
            return;
        }
        self.second_ms = now + 1000;
        if self.enabled() {
            self.guard.learn(self.songs.titles().chain(self.windows.titles()));
        }
        self.watch_freeze(world);
        self.watch(world);
        if now >= self.minute_ms {
            self.minute_ms = now + MINUTE_MS;
            self.every_minute(world);
        }
        self.follow_cards(world);
        if self.dirty && now - self.saved_ms >= SAVE_GAP_MS || now - self.slow_saved_ms >= SAVE_SLOW_MS {
            (self.dirty, self.saved_ms, self.slow_saved_ms) = (false, now, now);
            let text = self.saved();
            self.out.push_back(Out::Save(text));
        }
        if now - self.diary_saved_ms >= DIARY_SAVE_MS {
            self.save_diary(now);
        }
    }

    fn watch_freeze(&mut self, world: &World) {
        let a = &world.around;
        let link = Link { on: world.pc == Pc::On, fresh: world.stats_fresh, going: a.going, suspended: a.suspended, since_ms: a.pc_since_ms };
        match self.freeze.poll(link, world.now_ms) {
            None => {}
            Some(Finding::Probe) => self.out.push_back(Out::Probe),
            Some(Finding::HelperDown) => {
                let text = "The PC's statistics stopped, but Windows still answers over USB: the helper service is down".to_string();
                self.happened(text, String::new(), Weight::Always, world);
            }
            Some(Finding::Recovered) => self.log("assistant: the PC answers again, not frozen"),
            Some(Finding::Frozen) => self.frozen(world),
        }
    }

    fn frozen(&mut self, world: &World) {
        let unix = world.unix_ms.map_or(0, |ms| ms / 1000);
        let text = format!("Statistics silent and Windows takes no USB input for {} min.", settings::FREEZE_AFTER_S / 60);
        self.log("assistant: the PC looks frozen");
        self.remember("the PC froze", true, world);
        let recent = self.kept.reset_s > 0 && unix - self.kept.reset_s < i64::from(settings::FREEZE_RESET_GAP_S);
        let alone = self.is_auto(RESET) && !recent;
        let (title, facts) = if alone {
            ("The PC is frozen, resetting it", format!("{text} Reset in {} s unless you cancel.", settings::ASSIST_WARN_S))
        } else if recent {
            ("The PC is frozen again", format!("{text} It was reset a short while ago, so this one is up to you."))
        } else {
            *self.kept.would(RESET).unwrap() += 1;
            self.dirty = true;
            ("The PC looks frozen", format!("{text} I would have reset it, but automatic resets are not allowed yet."))
        };
        self.out.push_back(Out::Push { title: title.into(), text: facts.clone(), priority: 1 });
        let kind = if alone { Kind::Warn { until_ms: world.now_ms + settings::ASSIST_WARN_S as u64 * 1000 } } else { Kind::Ask };
        self.card(kind, RESET, title.into(), facts, world);
    }

    fn watch(&mut self, world: &World) {
        let now = world.now_ms;
        let fresh = world.stats_fresh && world.pc == Pc::On;
        let before = self.seen.pc.replace(world.pc);
        if before.is_some_and(|b| b != world.pc) && world.pc != Pc::On {
            self.seen.gone_ms.get_or_insert(now);
            (self.seen.sat_ms, self.seen.ai_ms, self.seen.heavy_ms) = (None, None, None);
            self.save_diary(now);
        }
        let away = world.around.away;
        if self.seen.away.replace(away) == Some(false) && away && world.pc == Pc::On && !world.around.going {
            self.happened("The owner left home and the PC is still on".into(), String::new(), Weight::Must, world);
        }
        if !fresh {
            return;
        }
        self.watch_desk(world);
        self.watch_song(world);
        self.watch_window(world);
        self.watch_jobs(world);
        self.watch_warnings(world);
        self.watch_faults(world);
    }

    fn watch_desk(&mut self, world: &World) {
        let now = world.now_ms;
        let Some(idle) = idle_s(world) else { return };
        if idle >= GONE_S {
            self.seen.gone_ms.get_or_insert(now.saturating_sub((idle * 1000.0) as u64));
        } else if idle < BACK_S
            && let Some(gone) = self.seen.gone_ms.take()
            && now - gone >= GONE_S as u64 * 1000
        {
            let lines: Vec<String> = self.history.iter().filter(|p| p.told && p.at_ms >= gone).map(|p| format!("{} {}", p.time, p.text)).collect();
            let facts = if lines.is_empty() { String::new() } else { format!("While you were away:\n{}", lines.join("\n")) };
            let text = format!("The owner is back at the PC after {}", hours(((now - gone) / MINUTE_MS) as u32));
            self.happened(text, facts, Weight::Must, world);
        }
        if idle >= DESK_EMPTY_S {
            self.seen.sat_ms = None;
            return;
        }
        let sat = now - *self.seen.sat_ms.get_or_insert_with(|| {
            self.seen.sat_told = 0;
            now
        });
        if sat / SIT_MS > self.seen.sat_told {
            self.seen.sat_told = sat / SIT_MS;
            let text = format!("The owner has been at the PC for {} h without a break", sat / 3_600_000);
            self.happened(text, String::new(), Weight::Must, world);
        }
    }

    fn song(world: &World) -> Option<String> {
        let s = world.stats;
        let shared = is_playing(world) && at_least_one(s, "media.share");
        let title = s.text("media.title");
        (shared && !title.is_empty()).then(|| format!("{} - {} ({})", clip(title, 80), clip(s.text("media.artist"), 60), clip(s.text("media.source"), 20)))
    }

    fn watch_song(&mut self, world: &World) {
        let Some(song) = Self::song(world) else { return };
        if song != self.seen.song {
            (self.seen.song, self.seen.song_ms, self.seen.song_told) = (song, world.now_ms, false);
        } else if self.played_again(world) {
            (self.seen.song_ms, self.seen.song_told) = (world.now_ms, false);
        } else if !self.seen.song_told && world.now_ms - self.seen.song_ms >= SONG_STABLE_MS {
            self.seen.song_told = true;
            let Some(unix) = world.unix_ms.map(|ms| ms / 1000) else { return };
            let list = world.stats.text("media.list");
            let times = self.songs.played(&song, list, unix, !core::mem::replace(&mut self.song_known, true));
            self.diary_changed[0] = true;
            let list = if list.is_empty() { String::new() } else { format!(", from the playlist \"{}\"", clip(list, 60)) };
            let text = format!("Now playing {song}, play number {times}{list}");
            self.remember(&text, false, world); // no reason to speak by itself: that was a message per song
        }
    }

    /// The same song began anew: its position fell from the second half to the start.
    fn played_again(&mut self, world: &World) -> bool {
        let (Some(at), Some(length)) = (known(world.stats, "media.pos_s"), known(world.stats, "media.len_s")) else { return false };
        let before = core::mem::replace(&mut self.seen.song_pos, at);
        length > 30.0 && at < 10.0 && before > length / 2.0
    }

    fn watch_titles(&mut self, world: &World) {
        let now = world.now_ms;
        let front = (world.stats.text("pc.fg_exe"), world.stats.text("pc.win"));
        if front != (self.seen.front.0.as_str(), self.seen.front.1.as_str()) {
            self.seen.front = (front.0.into(), front.1.into());
            self.seen.front_since_ms = now;
        } else if !front.0.is_empty() && !front.1.is_empty() && now - self.seen.front_since_ms >= TITLE_STABLE_MS {
            let titles = &mut self.seen.titles;
            if titles.last().is_some_and(|(exe, title)| (exe.as_str(), title.as_str()) == front) {
                return;
            }
            titles.retain(|(exe, _)| exe != front.0);
            if titles.len() >= TITLED_PROGRAMS {
                titles.remove(0);
            }
            titles.push((front.0.into(), clip(front.1, 60).into()));
        }
    }

    /// The text with the last window title after every program that had one.
    fn with_titles(&self, text: &str) -> String {
        let words = text.split(' ').map(|word| {
            let exe = word.trim_end_matches([',', ';', ':', ')']);
            match self.seen.titles.iter().find(|(known, _)| known.eq_ignore_ascii_case(exe)) {
                Some((_, title)) => format!("{exe} (last window \"{title}\"){}", &word[exe.len()..]),
                None => word.into(),
            }
        });
        words.collect::<Vec<String>>().join(" ")
    }

    fn watch_window(&mut self, world: &World) {
        let Some(unix) = world.unix_ms.map(|ms| ms / 1000) else { return };
        let passed = (world.now_ms - self.front_ms).min(5000) / 1000;
        self.front_ms = world.now_ms;
        let used = idle_s(world).is_some_and(|s| s < IN_USE_S);
        self.watch_titles(world);
        self.windows.front(world.stats.text("pc.win"), if used { passed as u32 } else { 0 }, unix, &hhmm(world.local));
        self.diary_changed[1] |= used;
    }

    fn listening(&self, unix: i64) -> Value {
        json!({ "last_played": self.songs.recent(15, unix), "most_played": self.songs.favourites(15) })
    }

    pub fn diary(&self, songs: bool, world: &World) -> Vec<String> {
        let (Some(unix), Some(local)) = (world.unix_ms.map(|ms| ms / 1000), world.local) else { return Vec::from(["the time is not known yet".into()]) };
        if songs {
            return self.songs.recent(40, unix);
        }
        let mut lines = self.windows.lines(unix, &local);
        lines.extend(self.seen.titles.iter().map(|(exe, title)| format!("{exe}: {title}")));
        lines
    }

    pub fn notes(&self) -> &str {
        self.notebook.text()
    }

    /// One line of the notes, from Claude or typed by the owner. False: nothing changed.
    pub fn note(&mut self, kind: &str, text: &str, world: &World) -> bool {
        let when = world.local.map_or_else(String::new, |t| format!("{}-{:02}-{:02} {:02}:{:02}", t.year, t.month, t.day, t.hour, t.minute));
        let changed = self.notebook.change(kind, text, &when, settings::ASSIST_NOTES_MAX_TOKENS as usize * 3);
        if changed {
            self.out.push_back(Out::SaveFile { name: NOTES_FILE, text: self.notebook.text().into() });
        }
        changed
    }

    fn write_notes(&mut self, wanted: &Value, world: &World) {
        for note in wanted.as_array().into_iter().flatten().take(NOTES_AT_ONCE) {
            let kind = note["kind"].as_str().unwrap_or("log");
            let text = note["text"].as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
            let text = clip(text.trim_start_matches("- "), NOTE_MAX);
            if !text.is_empty() {
                self.noted_ms = world.now_ms;
                self.log(format!("assistant: notes {kind}: {text}"));
                self.note(kind, text, world);
            }
        }
    }

    /// The persona, then the notes cut at fixed places, so that a new line at the end leaves the pieces before it cached.
    fn system(notes: &str) -> Vec<&str> {
        let mut parts = Vec::from([PERSONA]);
        let mut rest = notes;
        while !rest.is_empty() {
            let (piece, left) = rest.split_at(clip(rest, NOTES_PIECE).len());
            parts.push(piece);
            rest = left;
        }
        parts
    }

    fn watch_jobs(&mut self, world: &World) {
        let now = world.now_ms;
        if world.around.ai_busy {
            self.seen.ai_ms.get_or_insert(now);
            self.seen.ai_last = now;
        } else if let Some(from) = self.seen.ai_ms.take_if(|_| now - self.seen.ai_last >= JOB_OVER_MS)
            && self.seen.ai_last - from >= AI_JOB_MS
        {
            let text = format!("An AI agent job finished after {} min", (self.seen.ai_last - from) / MINUTE_MS);
            self.happened(text, String::new(), Weight::Maybe, world);
        }
        if at_least_one(world.stats, "pc.heavy") {
            self.seen.heavy_ms.get_or_insert(now);
            self.seen.heavy_last = now;
            self.seen.heavy_by = clip(world.stats.text("pc.heavy_by"), 40).into();
        } else if let Some(from) = self.seen.heavy_ms.take_if(|_| now - self.seen.heavy_last >= JOB_OVER_MS)
            && self.seen.heavy_last - from >= HEAVY_JOB_MS
        {
            let by = self.seen.heavy_by.split(' ').next().unwrap_or_default();
            let text = format!(
                "{} used a lot of CPU for {} min and has calmed down. This is about CPU only: it may still be open and keep its RAM",
                self.with_titles(by),
                (self.seen.heavy_last - from) / MINUTE_MS
            );
            self.happened(text, String::new(), Weight::Must, world);
        }
    }

    fn watch_warnings(&mut self, world: &World) {
        let now = world.now_ms;
        let warn = world.around.warnings;
        if warn.is_empty() {
            self.seen.warn.clear();
        } else if self.seen.warn.is_empty() {
            (self.seen.warn, self.seen.warn_ms) = (warn.into(), now);
        } else if now - self.seen.warn_ms >= WARN_HOLD_MS && self.seen.warn_told_ms.is_none_or(|t| now - t >= WARN_GAP_MS) {
            self.seen.warn_told_ms = Some(now);
            // full load is what a game or a job looks like; only heat must be told
            let weight = if warn.contains("temperature") { Weight::Must } else { Weight::Maybe };
            self.happened(format!("Over its limit for a minute: {warn}"), String::new(), weight, world);
        }
    }

    fn watch_faults(&mut self, world: &World) {
        let text = |key: &str| world.stats.text(key);
        let (down, at) = (text("pc.last_down"), text("pc.last_down_at"));
        if !at.is_empty() && at != self.kept.down_at {
            let known_before = !self.kept.down_at.is_empty();
            self.kept.down_at = at.into();
            self.dirty = true;
            if known_before && matches!(down, "bluescreen" | "unexpected") {
                let what = if down == "bluescreen" { "Windows had a bluescreen" } else { "The PC went down without a proper shutdown" };
                let facts = [at, text("pc.last_down_why")].into_iter().filter(|t| !t.is_empty() && *t != "-");
                self.crashed(what.into(), &[facts.collect::<Vec<_>>().join(" | ")], world);
            }
        }
        let (fault, at) = (text("pc.fault"), text("pc.fault_at"));
        if !at.is_empty() && !fault.is_empty() && at != self.kept.fault_at {
            self.kept.fault_at = at.into();
            self.dirty = true;
            self.crashed("New entry in the Windows crash log".into(), &[format!("{at} | {}", self.with_titles(fault))], world);
        }
    }

    fn every_minute(&mut self, world: &World) {
        let Some(t) = world.local else { return };
        let today = day_id(&t);
        self.meter.new_day(today);
        if self.days.back().is_none_or(|d| d.day != today) {
            if self.days.len() >= DAYS {
                self.days.pop_front();
            }
            self.days.push_back(Day { day: today, ..Day::default() });
        }
        if world.pc == Pc::On
            && let Some(day) = self.days.back_mut()
        {
            day.on_min += 1;
            if world.stats_fresh {
                let n = |key: &str| known(world.stats, key).unwrap_or(0.0);
                day.used_min += u32::from(idle_s(world).is_some_and(|s| s < IN_USE_S));
                day.gpu_max = day.gpu_max.max(n("gpu1_temp") as u32);
                day.cpu_max = day.cpu_max.max(n("cpu_temp") as u32);
                if n("gpu1_load") >= GPU_BUSY {
                    day.busy_min += 1;
                    day.busy_heat += n("gpu1_temp") as u32;
                }
            }
        }
        if world.pc == Pc::On
            && world.stats_fresh
            && let Some(ms) = world.unix_ms
        {
            let n = |key: &str| world.stats.num(key) as f32;
            let in_use = if idle_s(world).is_some_and(|s| s < IN_USE_S) { 100.0 } else { 0.0 };
            let sample = [n("cpu_load"), n("cpu_temp"), n("gpu1_load"), n("gpu1_temp"), n("gpu2_load"), n("ram_load"), in_use];
            for trend in [&mut self.recent, &mut self.hourly].into_iter().flatten() {
                trend.add(ms / 1000, sample);
            }
        }
        if t.weekday == MONDAY && t.hour >= RECAP_HOUR && self.kept.recap_day != today && self.days.len() > 1 {
            self.kept.recap_day = today;
            self.dirty = true;
            let facts = self.recap();
            self.happened("It is Monday: the weekly recap is below".into(), facts, Weight::Must, world);
        }
        self.follow_trial(world);
    }

    fn recap(&self) -> String {
        let done = self.days.len() - 1;
        let days: Vec<&Day> = self.days.iter().take(done).collect();
        let (before, week) = days.split_at(done.saturating_sub(7));
        let sum = |days: &[&Day], of: fn(&Day) -> u32| days.iter().map(|d| of(d)).sum::<u32>();
        let most = |of: fn(&Day) -> u32| week.iter().map(|d| of(d)).max().unwrap_or(0);
        let heat = |days: &[&Day]| sum(days, |d| d.busy_heat).checked_div(sum(days, |d| d.busy_min));
        let mut lines = Vec::from([
            format!("Last {} days: PC on {}, used {}", week.len(), hours(sum(week, |d| d.on_min)), hours(sum(week, |d| d.used_min))),
            format!("Hottest: CPU {} C, GPU {} C", most(|d| d.cpu_max), most(|d| d.gpu_max)),
            format!("Crashes: {}", sum(week, |d| d.faults)),
        ]);
        if let Some(now) = heat(week) {
            let trend = heat(before).map_or(String::new(), |old| format!(", the week before {old} C"));
            lines.push(format!("GPU under load: {now} C on average{trend}"));
            if heat(before).is_some_and(|old| now >= old + 5) {
                lines.push("That is clearly warmer at the same kind of load: dust or a fan is worth a look".into());
            }
        }
        lines.join("\n")
    }

    fn follow_trial(&mut self, world: &World) {
        let Some(unix) = world.unix_ms.map(|ms| ms / 1000) else { return };
        if self.kept.since_s == 0 {
            (self.kept.since_s, self.dirty) = (unix, true);
        }
        let over = unix - self.kept.since_s >= i64::from(settings::ASSIST_TRIAL_DAYS) * DAY_S;
        if self.kept.armed || !over || world.night.engaged || self.cards.iter().any(|c| c.kind == Kind::Arm) {
            return;
        }
        let [sleep, hibernate, reset] = self.kept.would;
        let facts = format!(
            "While only watching I would have put the PC to sleep {sleep}x, hibernated it {hibernate}x and reset it {reset}x.\n\
             Allowed, I still warn you {} s before and you can cancel.",
            settings::ASSIST_WARN_S
        );
        self.card(Kind::Arm, RESET, "May I sleep, hibernate and reset the PC on my own?".into(), facts, world);
    }

    fn is_auto(&self, deed: usize) -> bool {
        let start = match DEEDS[deed].level {
            Level::Free => true,
            Level::Trial => self.kept.armed,
            Level::Ask => false,
            Level::Never => return false,
        };
        match self.habits[deed].auto {
            Some(auto) => auto && (DEEDS[deed].level != Level::Trial || self.kept.armed),
            None => start,
        }
    }

    fn buttons(card: &Card) -> Vec<Button> {
        let button = |choice: &str, label, style| Button { id: format!("as_{}_{choice}", card.id), label, style };
        match card.kind {
            Kind::Ask => Vec::from([button("y", "Do it", if card.deed == RESET { 4 } else { 1 }), button("n", "No", 2)]),
            Kind::Warn { .. } => Vec::from([button("n", "Cancel", 4)]),
            Kind::Done => Vec::from([button("n", "Stop doing this", 2)]),
            Kind::Running => Vec::new(),
            Kind::Promote => Vec::from([button("y", "Yes, always", 3), button("n", "Keep asking", 2)]),
            Kind::Arm => Vec::from([button("y", "Allow", 3), button("n", "Not yet", 2)]),
        }
    }

    fn card(&mut self, kind: Kind, deed: usize, headline: String, facts: String, world: &World) -> u32 {
        if self.cards.len() >= CARDS {
            let old = self.cards.remove(0);
            self.close(old, "No longer active", GREY);
        }
        self.last_card = if self.last_card == 0 { world.around.random | 1 } else { self.last_card.wrapping_add(1).max(1) };
        let card = Card { id: self.last_card, kind, deed, message: String::new(), made_ms: world.now_ms, headline, facts };
        let color = if deed == RESET && kind != Kind::Arm { RED } else { ORANGE };
        let said = Message { headline: card.headline.clone(), facts: card.facts.clone(), color, card: Some(card.id), buttons: Self::buttons(&card) };
        self.out.push_back(Out::Say(said));
        self.cards.push(card);
        self.last_card
    }

    pub fn posted(&mut self, card: u32, message: &str) {
        if let Some(card) = self.cards.iter_mut().find(|c| c.id == card) {
            card.message = message.into();
        }
    }

    fn close(&mut self, card: Card, result: &str, color: u32) {
        self.last_closed = card.id;
        if card.message.is_empty() {
            return;
        }
        let facts = if card.facts.is_empty() { result.to_string() } else { format!("{}\n\n{result}", card.facts) };
        let said = Message { headline: card.headline, facts, color, card: None, buttons: Vec::new() };
        self.out.push_back(Out::Edit { message: card.message, said });
    }

    /// The command's own answer, shown on the card that started it.
    pub fn ran(&mut self, card: u32, answer: &str, world: &World) {
        self.log(format!("assistant: {answer}"));
        if let Some(at) = self.cards.iter().position(|c| c.id == card && c.kind == Kind::Running) {
            let card = self.cards.remove(at);
            self.close(card, &format!("Done: {answer}"), BLURPLE);
        }
        self.remember(&format!("assistant ran: {answer}"), true, world);
    }

    fn follow_cards(&mut self, world: &World) {
        let now = world.now_ms;
        while let Some(at) = self.cards.iter().position(|c| matches!(c.kind, Kind::Warn { until_ms } if now >= until_ms)) {
            let deed = self.cards[at].deed;
            let verdict = if deed == RESET {
                if self.freeze.is_frozen() { Ok(()) } else { Err("the PC answers again") }
            } else {
                may(deed, true, world)
            };
            if let Err(why) = verdict {
                let card = self.cards.remove(at);
                self.log(format!("assistant: {} called off, {why}", DEEDS[deed].name));
                self.close(card, &format!("Called off: {why}"), GREY);
                continue;
            }
            self.run(at, world);
        }
        while let Some(at) = self.cards.iter().position(|c| now - c.made_ms >= CARD_LIFE_MS && c.kind != Kind::Arm) {
            let card = self.cards.remove(at);
            self.close(card, "No longer active", GREY);
        }
    }

    fn run(&mut self, at: usize, world: &World) {
        let card = &mut self.cards[at];
        (card.kind, card.made_ms) = (Kind::Running, world.now_ms);
        let (deed, card) = (card.deed, card.id);
        if deed == RESET {
            (self.kept.reset_s, self.dirty) = (world.unix_ms.map_or(0, |ms| ms / 1000), true);
        }
        self.out.push_back(Out::Run { command: DEEDS[deed].command, card });
    }

    /// A button under one of the assistant's messages; `id` is `as_<card>_<y|n>`.
    pub fn clicked(&mut self, id: &str, message: &str, world: &World) {
        let (card, yes) = match id.strip_prefix("as_").and_then(|r| r.split_once('_')) {
            Some((card, choice)) => (card.parse().unwrap_or(0), choice == "y"),
            None => return,
        };
        if card == self.last_closed {
            return;
        }
        let Some(at) = self.cards.iter().position(|c| c.id == card) else {
            let said = Message { headline: "Too old".into(), facts: "This question is out of date.".into(), color: GREY, card: None, buttons: Vec::new() };
            return self.out.push_back(Out::Edit { message: message.into(), said });
        };
        if self.cards[at].kind == Kind::Running {
            return;
        }
        self.cards[at].message = message.into();
        self.dirty = true;
        let (kind, deed) = (self.cards[at].kind, self.cards[at].deed);
        let label = DEEDS[deed].label;
        match kind {
            Kind::Ask if yes => {
                if world.pc != Pc::On {
                    let card = self.cards.remove(at);
                    return self.close(card, "Not done: the PC is off", GREY);
                }
                self.run(at, world);
                let habit = &mut self.habits[deed];
                (habit.yes, habit.no) = (habit.yes.saturating_add(1), 0);
                let may_learn = match DEEDS[deed].level {
                    Level::Never => false,
                    Level::Trial => self.kept.armed && deed != RESET,
                    Level::Free | Level::Ask => true,
                };
                if habit.yes >= YES_TO_PROMOTE && may_learn && !self.is_auto(deed) {
                    self.habits[deed].yes = 0;
                    let facts = format!("You said yes {YES_TO_PROMOTE} times in a row. I would still warn you first.");
                    self.card(Kind::Promote, deed, format!("{label}: should I do this on my own from now on?"), facts, world);
                }
            }
            Kind::Running => {}
            Kind::Ask | Kind::Warn { .. } | Kind::Done => {
                let card = self.cards.remove(at);
                self.close(card, if kind == Kind::Done { "Fine, I will ask first from now on" } else { "Not done" }, GREY);
                let habit = &mut self.habits[deed];
                (habit.no, habit.yes, habit.wait_ms) = (habit.no.saturating_add(1), 0, REFUSED_GAP_MS);
                habit.last_ms = Some(world.now_ms);
                if deed != RESET && (kind == Kind::Done || habit.no >= NO_TO_DEMOTE) {
                    (habit.auto, habit.no) = (Some(false), 0);
                }
            }
            Kind::Promote => {
                self.habits[deed].auto = Some(yes);
                let card = self.cards.remove(at);
                self.close(card, if yes { "Yes, with a warning first" } else { "I will keep asking" }, BLURPLE);
            }
            Kind::Arm => {
                self.arm(yes, world);
                let card = self.cards.remove(at);
                self.close(card, if yes { "Allowed" } else { "Only watching for another while" }, BLURPLE);
            }
        }
    }

    pub fn arm(&mut self, on: bool, world: &World) {
        self.kept.armed = on;
        self.kept.would = [0; 3];
        self.kept.since_s = world.unix_ms.map_or(0, |ms| ms / 1000);
        self.dirty = true;
    }

    pub fn chat_now(&mut self) {
        (self.chat_ms, self.must_chat) = (1, true);
    }

    pub fn look_now(&mut self) {
        self.look_now = true;
    }

    fn state(&self, world: &World) -> Value {
        let (now, s, a) = (world.now_ms, world.stats, &world.around);
        let mut state = json!({
            "pc": match world.pc { Pc::On => "on", Pc::Off => "asleep or off", Pc::Unknown => "unknown" },
            "owner_home": !a.away,
            "desk_checked_empty": a.desk_empty,
            "night_mode": world.night.engaged,
            "low_power_mode": world.night.low_on,
            "board_screens_off": world.displays_off,
            "weather_at_home": a.weather,
            "owner_city": a.city,
            "board_up_h": now / 3_600_000,
        });
        if let Some(min) = self.freeze.silent_min(now) {
            state["statistics_silent_min"] = min.into();
            state["windows_answers_usb"] = json!(self.freeze.answers_usb());
        }
        if let Some(at) = self.said_ms {
            state["minutes_since_you_spoke"] = ((now - at) / MINUTE_MS).into();
        }
        if world.pc != Pc::On || !world.stats_fresh {
            return state;
        }
        let whole = |key: &str| known(s, key).map(|v| v as u64);
        for (name, key) in [
            ("cpu_load_pct", "cpu_load"),
            ("cpu_c", "cpu_temp"),
            ("ram_pct", "ram_load"),
        ] {
            if let Some(value) = whole(key) {
                state[name] = value.into();
            }
        }
        state["gpus"] = [(settings::PC_GPU1_LABEL, "gpu1_load", "gpu1_temp"), (settings::PC_GPU2_LABEL, "gpu2_load", "gpu2_temp")]
            .map(|(name, load, heat)| json!({ "name": name, "load_pct": whole(load), "temperature_c": whole(heat) }))
            .into();
        let users = (1..=4).map(|i| s.text(&format!("pc.gpu_by{i}"))).filter(|t| !t.is_empty());
        state["gpu_programs"] = users.map(|t| self.with_titles(t)).collect::<Vec<_>>().into();
        if let Some(idle) = idle_s(world) {
            state["no_input_min"] = (idle as u64 / 60).into();
        }
        if let Some(up) = whole("uptime") {
            state["pc_up_h"] = (up / 3600).into();
        }
        if let (Some(used), Some(total)) = (known(s, "c_used"), known(s, "c_total").filter(|t| *t > 0.0)) {
            state["disk_c_full_pct"] = ((used / total * 100.0) as u64).into();
        }
        state["windows_update_waits"] = at_least_one(s, "pc.update").into();
        state["ai_job_running"] = a.ai_busy.into();
        state["blocks_sleep"] = self.with_titles(a.blocks_sleep).into();
        state["over_limit"] = a.warnings.into();
        state["media_playing"] = is_playing(world).into();
        if let Some(song) = Self::song(world) {
            state["song"] = song.into();
            state["playlist"] = s.text("media.list").into();
        }
        state
    }

    fn trends(&self, world: &World) -> Value {
        let Some(unix) = world.unix_ms.map(|ms| ms / 1000) else { return Value::Null };
        let (gpu1, gpu2) = (settings::PC_GPU1_LABEL, settings::PC_GPU2_LABEL);
        let names = [
            "CPU load %".to_string(),
            "CPU C".to_string(),
            format!("{gpu1} load %"),
            format!("{gpu1} C"),
            format!("{gpu2} load %"),
            "RAM %".to_string(),
            "owner using it, % of the time".to_string(),
        ];
        let rows = |trend: &Option<Trend>| -> Value {
            let Some(trend) = trend else { return Value::Null };
            names.iter().enumerate().map(|(i, name)| (name.clone(), Value::from(trend.row(i, unix)))).collect::<serde_json::Map<_, _>>().into()
        };
        let days: Vec<String> = self.days.iter().rev().enumerate().map(|(i, d)| {
            let when = if i == 0 { "today so far".into() } else { format!("{i} days ago") };
            format!("{when}: on {}, used {}, {gpu1} busy {}, hottest {gpu1} {} C, CPU {} C", hours(d.on_min), hours(d.used_min), hours(d.busy_min), d.gpu_max, d.cpu_max)
        }).collect();
        json!({ "last_2_hours_by_10_min": rows(&self.recent), "last_24_hours_by_hour": rows(&self.hourly), "days": days })
    }

    /// The next question for Claude, if one is due. `posts` are notes that wait for a headline: id, title, text.
    pub fn next_request(&mut self, posts: &[(u32, &str, &str)], world: &World) -> Option<Request> {
        let now = world.now_ms;
        if !self.enabled() {
            let events = self.events.drain(..).filter(|e| e.weight == Weight::Always).collect();
            self.say_plainly(events, world);
            return None;
        }
        if self.asking.is_some() || world.ip.is_empty() || world.local.is_none() {
            return None;
        }
        let r = world.around.random;
        if self.chat_ms == 0 {
            self.look_ms = now + between(settings::ASSIST_LOOK_MIN_S, settings::ASSIST_LOOK_MAX_S, r);
            self.chat_ms = now + between(settings::ASSIST_CHAT_MIN_S, settings::ASSIST_CHAT_MAX_S, r >> 8);
        }
        let gap = settings::ASSIST_EVENT_GAP_S as u64 * 1000;
        let rested = self.said_ms.is_none_or(|t| now - t >= gap);
        if world.night.engaged {
            self.events.retain(|e| e.weight != Weight::Maybe);
        }
        let quiet = now - self.said_ms.unwrap_or(0) >= CHATTER_GAP_MS;
        let event = (quiet || self.events.iter().any(|e| e.weight != Weight::Maybe)) && !self.events.is_empty() && (rested || self.events.iter().any(|e| e.weight == Weight::Always));
        let awake = world.pc == Pc::On && !world.night.engaged;
        let chat = self.must_chat || self.turned_down.is_some() || awake && quiet && now >= self.chat_ms;
        let look = world.pc == Pc::On && now >= self.look_ms || self.look_now;
        if posts.is_empty() && !event && !chat && !look {
            return None;
        }
        if self.meter.blocked(now).is_some() {
            if event {
                let events = self.events.drain(..).collect();
                self.say_plainly(events, world);
            }
            return None;
        }
        self.look_now = false;
        self.look_ms = now + between(settings::ASSIST_LOOK_MIN_S, settings::ASSIST_LOOK_MAX_S, r);
        let events: Vec<Event> = if event { self.events.drain(..).collect() } else { Vec::new() };
        let turned_down = self.turned_down.take();
        let must = chat && core::mem::take(&mut self.must_chat) || events.iter().any(|e| e.weight != Weight::Maybe);
        let ask: Vec<&str> = [(!posts.is_empty(), "word"), (event, "event"), (chat, "checkin"), (true, "look")].iter().filter(|a| a.0).map(|a| a.1).collect();
        let t = world.local?;
        let unix = world.unix_ms.map(|ms| ms / 1000);
        let note_due = if self.noted_ms == 0 { NOTE_FIRST_MS } else { self.noted_ms + NOTE_GAP_MS };
        let must_note = now >= note_due && world.stats_fresh;
        let weekday = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"][usize::from(t.weekday) % 7];
        let history: Vec<String> = self.history.iter().map(|p| format!("{} {}", p.time, p.text)).collect();
        let worn = taste::worn(self.said.iter());
        let mut input = json!({
            "now": format!("{weekday} {}", hhmm(world.local)),
            "ask": ask,
            "must_speak": must,
            "state": self.state(world),
            "new_events": events.iter().map(|e| json!({"what": e.text, "details": e.facts})).collect::<Vec<_>>(),
            "trends": self.trends(world),
            "music": unix.map(|u| self.listening(u)),
            "windows": unix.map(|u| self.windows.told(u, &t)),
            "must_note": must_note,
            "history": history,
            "your_last_messages": self.said,
            "worn_topics": worn,
            "nya": taste::nya_due(self.said.iter(), r),
            "posts": posts.iter().map(|(n, title, text)| json!({"n": n, "title": title, "text": text})).collect::<Vec<_>>(),
        });
        if chat {
            let fresh: Vec<&str> = ANGLES.iter().filter(|a| worn.iter().all(|w| w != a.1)).map(|a| a.0).collect();
            input["angle"] = fresh[(r >> 16) as usize % fresh.len()].into();
        }
        let effort = if chat || event { "medium" } else { "low" };
        self.meter.sent(now);
        self.asking = Some(Asking { posts: posts.iter().map(|p| p.0).collect(), events, chat, again: turned_down.is_some() });
        if let Some((text, why)) = turned_down {
            input["turned_down"] = json!({ "text": text, "why": why });
        }
        let (notes, bad_lines) = self.guard.lines(self.notebook.text());
        let song = Self::song(world).unwrap_or_default();
        let titles = self.bad_titles(&[&song, world.stats.text("media.title"), world.stats.text("media.list")]);
        // a post that was hidden keeps its own title
        if let Some(posts) = input["posts"].as_array_mut() {
            posts.retain_mut(|post| self.guard.filter(post, &titles) == 0);
        }
        self.hidden = bad_lines + self.guard.filter(&mut input, &titles);
        Some(claude::request(self.key, effort, &Self::system(&notes), &schema(), &input, self.meter.may_search()))
    }

    /// Claude's answer. Returns a headline for each post it was asked about; an empty one means keep the original.
    pub fn answered(&mut self, outcome: Result<&Reply, &str>, world: &World) -> Vec<(u32, String)> {
        let Some(asking) = self.asking.take() else { return Vec::new() };
        let now = world.now_ms;
        if asking.chat {
            self.chat_ms = now + between(settings::ASSIST_CHAT_MIN_S, settings::ASSIST_CHAT_MAX_S, world.around.random);
        }
        let verdict = match self.meter.answered(outcome, now) {
            Ok(verdict) => verdict,
            Err(why) => {
                self.log(format!("assistant: Claude: {why}"));
                self.say_plainly(asking.events, world);
                return asking.posts.into_iter().map(|n| (n, String::new())).collect();
            }
        };
        for query in core::mem::take(&mut self.meter.searched) {
            self.log(format!("assistant: searched the web for \"{}\"", clip(&query, 120)));
        }
        let text = |key: &str, most: usize| clip(verdict[key].as_str().unwrap_or("").trim(), most).to_string();
        let line = |n: u32| {
            let found = verdict["lines"].as_array().into_iter().flatten().find(|l| l["n"].as_u64() == Some(n.into()));
            found.and_then(|l| l["line"].as_str()).map_or(String::new(), |l| taste::plain(clip(l.trim(), 250)))
        };
        let lines: Vec<(u32, String)> = asking.posts.iter().map(|&n| (n, line(n))).collect();
        for (_, line) in lines.iter().filter(|l| !l.1.is_empty()) {
            self.log(format!("assistant: headline {line}"));
        }
        self.write_notes(&verdict["notes"], world);
        let pc = text("pc", 20);
        if pc != self.verdict {
            self.log(format!("assistant: PC looks {pc} {}", text("why", 120)));
            self.verdict = pc;
        }
        let must = asking.events.iter().any(|e| e.weight != Weight::Maybe);
        let mut say = text("say", 400);
        if !taste::nya_due(self.said.iter(), 0) {
            say = taste::without_nya(&say);
        }
        let deed = DEEDS[..RESET].iter().position(|d| verdict["deed"] == d.name).filter(|_| verdict["deed_mode"] != "none");
        let plain = |e: &Event| match e.weight {
            Weight::Always => format!("{}\n{}", e.text, e.facts),
            _ => e.facts.clone(),
        };
        let facts = asking.events.iter().map(plain).filter(|f| !f.is_empty()).collect::<Vec<_>>().join("\n\n");
        if let Some(deed) = deed {
            let say = taste::plain(&say); // the board's own bot posts it, for the buttons
            // refused: the text talks about an action that will not happen, so it goes too
            if !self.propose(deed, verdict["deed_mode"] == "do", &say, &text("why", 120), &facts, world) {
                self.say_plainly(asking.events, world);
            }
            return lines;
        }
        if say.is_empty() {
            if asking.chat {
                self.log("assistant: nothing to say this time");
            }
            if must {
                self.say_plainly(asking.events, world);
            }
            return lines;
        }
        let only_look = !asking.chat && asking.events.is_empty();
        if only_look && self.said_ms.is_some_and(|t| now - t < LOOK_SAY_GAP_MS) {
            return lines;
        }
        // trouble and things the owner waits for go out as they are
        if !must
            && self.verdict != "trouble"
            && let Some(why) = taste::fault(&say, self.said.iter(), !asking.events.is_empty())
        {
            self.log(format!("assistant: turned down \"{say}\": {why}"));
            if asking.chat && !asking.again {
                self.turned_down = Some((say, why));
            }
            return lines;
        }
        self.say(say, facts, world);
        lines
    }

    fn note_said(&mut self, text: &str, now: u64) {
        if self.said.len() >= SAID {
            self.said.pop_front();
        }
        self.said.push_back(text.into());
        self.said_ms = Some(now);
        self.out.push_back(Out::Show(text.into()));
    }

    fn say(&mut self, headline: String, facts: String, world: &World) {
        self.note_said(&headline, world.now_ms);
        self.log(format!("assistant: says {headline}"));
        self.out.push_back(Out::Say(Message { headline, facts, color: BLURPLE, card: None, buttons: Vec::new() }));
    }

    fn say_plainly(&mut self, events: Vec<Event>, world: &World) {
        for event in events.into_iter().filter(|e| e.weight != Weight::Maybe && world.now_ms - e.at_ms < CARD_LIFE_MS) {
            self.say(event.text, event.facts, world);
        }
    }

    fn propose(&mut self, deed: usize, sure: bool, say: &str, why: &str, facts: &str, world: &World) -> bool {
        let now = world.now_ms;
        let Deed { name, command, label, level } = DEEDS[deed];
        let habit = self.habits[deed];
        let soon = habit.last_ms.is_some_and(|t| now - t < habit.wait_ms.max(DEED_GAP_MS));
        if soon || self.cards.iter().any(|c| c.deed == deed && c.kind != Kind::Arm) {
            return false;
        }
        if let Err(no) = may(deed, false, world) {
            self.log(format!("assistant: {name} not offered, {no}"));
            return false;
        }
        (self.habits[deed].last_ms, self.habits[deed].wait_ms) = (Some(now), DEED_GAP_MS);
        let headline = if say.is_empty() { format!("{label}?") } else { say.to_string() };
        let wants = (sure || habit.auto == Some(true)) && may(deed, true, world).is_ok();
        let alone = wants && self.is_auto(deed);
        let facts = |last: String| [facts, why, &last].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
        self.log(format!("assistant: {name} {} ({why})", if alone { "on its own" } else { "suggested" }));
        self.note_said(&headline, now);
        if alone && level == Level::Free {
            let card = self.card(Kind::Done, deed, headline, facts(format!("I did this: {label}")), world);
            self.out.push_back(Out::Run { command, card });
        } else if alone {
            let until_ms = now + settings::ASSIST_WARN_S as u64 * 1000;
            self.card(Kind::Warn { until_ms }, deed, headline, facts(format!("{label} in {} s", settings::ASSIST_WARN_S)), world);
        } else if wants && level == Level::Trial && !self.kept.armed {
            *self.kept.would(deed).unwrap() += 1;
            self.dirty = true;
            self.card(Kind::Ask, deed, headline, facts(format!("I would have done this on my own: {label}")), world);
        } else {
            self.card(Kind::Ask, deed, headline, facts(label.into()), world);
        }
        true
    }

    pub fn report(&self, world: &World) -> Vec<String> {
        let now = world.now_ms;
        let state = match (self.enabled(), self.meter.blocked(now)) {
            (false, _) => "off (no ANTHROPIC_API_KEY in settings.h)",
            (true, Some(why)) => why,
            (true, None) => "on",
        };
        let left = |at: u64| at.saturating_sub(now) / MINUTE_MS;
        let auto: Vec<&str> = (0..DEEDS.len()).filter(|&d| self.is_auto(d)).map(|d| DEEDS[d].name).collect();
        Vec::from([
            format!("claude: {state} | {} | {} requests this hour, {} searches and ${:.4} today", claude::MODEL, self.meter.calls_this_hour(now), self.meter.searches_today(), self.meter.spent_nano as f64 / 1e9),
            format!("  next look in {} min, next check-in in {} min | PC {}", left(self.look_ms), left(self.chat_ms), if self.verdict.is_empty() { "not judged yet" } else { &self.verdict }),
            format!("  notes: {} bytes | content guard: {} texts kept out of the last question, {}", self.notes().len(), self.hidden, self.title_check),
            format!("  on its own: {} | would have: sleep {}, hibernate {}, reset {}", auto.join(" "), self.kept.would[0], self.kept.would[1], self.kept.would[2]),
        ])
    }
}

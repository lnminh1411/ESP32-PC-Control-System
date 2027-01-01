//! The Discord control panel: every tab's status fields, dropdowns and buttons as message JSON.

use crate::{Stats, clip, clock::Local};
use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pc {
    Unknown,
    On,
    Off,
}

pub struct Night<'a> {
    pub status: &'a str,
    pub low_status: &'a str,
    pub window: &'a str,
    pub enabled: bool,
    pub engaged: bool,
    pub low_on: bool,
    pub low_pc_only: bool,
    pub power_quiet: bool,
}

pub struct World<'a> {
    pub now_ms: u64,
    pub unix_ms: Option<i64>,
    pub local: Option<Local>,
    pub stats: &'a dyn Stats,
    pub stats_fresh: bool,
    pub pc: Pc,
    pub ip: &'a str,
    pub rssi: i32,
    pub door_pressed: u8,
    pub night: Night<'a>,
    pub presence_on: bool,
    pub presence_status: &'a str,
    pub hibernate_on: Option<bool>,
    pub led_on: bool,
    pub led_max: u8,
    pub backlight: [u8; PANELS],
    pub displays_off: bool,
    pub displays_idle: bool,
    pub faces: [&'a str; PANELS],
    pub internal_free: usize,
    pub psram_free: usize,
    pub reset_reason: &'a str,
    pub around: crate::assistant::Around<'a>,
}

pub const PANELS: usize = settings::N_PANELS as usize;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Door,
    Pc,
    Rgb,
    Fan,
    Gpu,
    Monitor,
    Ai,
    Board,
    Display,
}

const TABS: [(Tab, &str, &str); 9] = [
    (Tab::Door, "tab_door", "Door"),
    (Tab::Pc, "tab_pc", "PC Control"),
    (Tab::Rgb, "tab_rgb", "PC Case RGB LEDs"),
    (Tab::Fan, "tab_fan", "PC Fan Control"),
    (Tab::Gpu, "tab_gpu", "PC GPU Tuning"),
    (Tab::Monitor, "tab_mon", "PC Monitor Control"),
    (Tab::Ai, "tab_ai", "Local Agent Control"),
    (Tab::Board, "tab_board", "ESP32 Board Control"),
    (Tab::Display, "tab_display", "ESP32 Display Control"),
];

impl Tab {
    pub fn from_id(id: &str) -> Option<Tab> {
        TABS.iter().find(|t| t.1 == id).map(|t| t.0)
    }

    fn label(self) -> &'static str {
        TABS.iter().find(|t| t.0 == self).map_or("", |t| t.2)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Confirm {
    Reset,
    Sleep,
    Restart,
    Shutdown,
    Hibernate,
    Reboot,
    AiForce,
    AiReload,
    AiGateway,
}

impl Confirm {
    pub fn question(self) -> &'static str {
        match self {
            Confirm::Reset => "Reset the PC?",
            Confirm::Sleep => "Put PC to sleep?",
            Confirm::Restart => "Restart the PC?",
            Confirm::Shutdown => "Shut down the PC?",
            Confirm::Hibernate => "Hibernate the PC?",
            Confirm::Reboot => "Restart the board? (the PC is not touched)",
            Confirm::AiForce => "Force unload the model? A running request is cut off.",
            Confirm::AiReload => "Reload the model? A running request is cut off.",
            Confirm::AiGateway => "Put the gateway to sleep? An agent run is active and gets cut off.",
        }
    }

    fn button(self) -> (&'static str, &'static str, Style) {
        match self {
            Confirm::Reset => ("Yes, reset", "reset_confirm", Style::Red),
            Confirm::Sleep => ("Yes, sleep", "sleep_confirm", Style::Grey),
            Confirm::Restart => ("Yes, restart", "restart_confirm", Style::Red),
            Confirm::Shutdown => ("Yes, shut down", "shutdown_confirm", Style::Red),
            Confirm::Hibernate => ("Yes, hibernate", "hibernate_confirm", Style::Grey),
            Confirm::Reboot => ("Yes, restart board", "reboot_confirm", Style::Red),
            Confirm::AiForce => ("Yes, force unload", "ai_force_confirm", Style::Red),
            Confirm::AiReload => ("Yes, reload", "ai_reload_confirm", Style::Red),
            Confirm::AiGateway => ("Yes, sleep gateway", "ai_gw_confirm", Style::Red),
        }
    }
}

#[derive(Clone, Copy)]
enum Style {
    Blurple = 1,
    Grey = 2,
    Green = 3,
    Red = 4,
}

fn lit(on: bool) -> Style {
    if on { Style::Blurple } else { Style::Grey }
}

const PER_ROW: usize = 3;
const CHECK: &str = "\u{2713} ";
const BLANK: &str = "\u{2800}";
const MONITORS_MAX: usize = 24;
const OPTIONS_MAX: usize = 25;

type Choice = [&'static str; 2];

pub const FACES: [Choice; 8] = [
    ["auto", "Auto (follows the PC)"],
    ["pc", "PC stats"],
    ["gif", "GIF"],
    ["media", "Media"],
    ["weather", "Weather"],
    ["ai", "AI usage"],
    ["localai", "Local AI"],
    ["clock", "Clock"],
];
const RGB_MODES: [Choice; 6] = [
    ["auto", "Auto (PcHwCtl rules)"],
    ["off", "Off"],
    ["static", "Static color"],
    ["breathing", "Breathing"],
    ["rainbow", "Rainbow"],
    ["gradient", "Gradient"],
];
const RGB_COLORS: [Choice; 10] = [
    ["#ff0000", "Red"],
    ["#ff6000", "Orange"],
    ["#ffd000", "Yellow"],
    ["#00ff00", "Green"],
    ["#00ffd0", "Cyan"],
    ["#0040ff", "Blue"],
    ["#8000ff", "Purple"],
    ["#ff00a0", "Pink"],
    ["#ffffff", "White"],
    ["#ffb070", "Warm white"],
];
pub const FAN_ZERO_RPM: [Choice; 3] =
    [["on", "Zero RPM: on (stops when cool)"], ["off", "Zero RPM: off (always spins)"], ["default", "Zero RPM: config default"]];
pub const FAN_CURVES: [Choice; 3] = [["graph", "Curve: graph"], ["flat", "Curve: flat"], ["auto", "Curve: auto"]];

pub struct Panel {
    pub standing_tab: Tab,
    pub own_tab: Tab,
    pub rgb_group: usize,
    pub rgb_color: String,
    pub rgb_breathing: bool,
    pub fan_target: usize,
    pub fan_hold: usize,
    pub monitor: usize,
    pub ai_status: String,
    pub ai_error: String,
    pub ai_idle_min: u32,
    pub result: String,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            standing_tab: Tab::Pc,
            own_tab: Tab::Pc,
            rgb_group: 0,
            rgb_color: "#ffffff".into(),
            rgb_breathing: false,
            fan_target: 0,
            fan_hold: 1,
            monitor: 0,
            ai_status: String::new(),
            ai_error: String::new(),
            ai_idle_min: settings::LOCAL_AI_IDLE_MIN as u32,
            result: String::new(),
        }
    }
}

fn button(label: &str, id: &str, style: Style) -> Value {
    json!({"type": 2, "label": label, "custom_id": id, "style": style as u8})
}

fn row(components: Vec<Value>) -> Value {
    json!({"type": 1, "components": components})
}

fn option(label: &str, value: &str, chosen: bool) -> Value {
    let mut option = json!({"label": clip(label, 100), "value": clip(value, 100)});
    if chosen {
        option["default"] = true.into();
    }
    option
}

fn select(id: &str, hint: Option<&str>, options: Vec<Value>) -> Value {
    let mut select = json!({"type": 3, "custom_id": id, "options": options});
    if let Some(hint) = hint {
        select["placeholder"] = clip(hint, 150).into();
    }
    row([select].into())
}

fn choices(id: &str, hint: &str, from: &[Choice]) -> Value {
    select(id, Some(hint), from.iter().map(|[value, label]| option(label, value, false)).collect())
}

fn percents(id: &str, hint: &str, word: &str, from: u32) -> Value {
    let options = (from..=100).step_by(10).map(|p| option(&format!("{word} {p} %"), &p.to_string(), false));
    select(id, Some(hint), options.collect())
}

type Buttons = Vec<(String, String, Style)>;

fn grid(rows: &mut Vec<Value>, buttons: Buttons, per_row: usize) {
    let widest = buttons.iter().map(|b| b.0.chars().count()).max().unwrap_or(0);
    for chunk in buttons.chunks(per_row) {
        let padded = chunk.iter().map(|(label, id, style)| {
            let pad = widest - label.chars().count();
            button(&format!("{}{label}{}", BLANK.repeat(pad / 2), BLANK.repeat(pad - pad / 2)), id, *style)
        });
        rows.push(row(padded.collect()));
    }
}

fn tick(on: bool, label: &str) -> String {
    format!("{}{label}", if on { CHECK } else { "" })
}

fn or_dash(value: f64, show: impl Fn(f64) -> String) -> String {
    if value.is_nan() { "--".into() } else { show(value) }
}

fn rate(bytes: f64) -> String {
    or_dash(bytes, |b| {
        let (value, unit) = if b >= 1_048_576.0 { (b / 1_048_576.0, "MB/s") } else { (b / 1024.0, "KB/s") };
        if value >= 100.0 { format!("{value:.0} {unit}") } else { format!("{value:.1} {unit}") }
    })
}

fn or_mark<'a>(text: &'a str, mark: &'a str) -> &'a str {
    if text.is_empty() { mark } else { text }
}

fn zero_nan(value: f64) -> f64 {
    if value.is_nan() { 0.0 } else { value }
}

pub fn choice_label(from: &[Choice], value: &str) -> Option<&'static str> {
    from.iter().find(|c| c[0] == value).map(|c| c[1])
}

pub fn color_label(hex: &str) -> &str {
    choice_label(&RGB_COLORS, hex).unwrap_or(hex)
}

pub fn monitor_count(stats: &dyn Stats) -> usize {
    (zero_nan(stats.num("mon.count")).max(0.0) as usize).min(MONITORS_MAX)
}

pub fn monitor_label(stats: &dyn Stats, n: usize) -> String {
    let name = or_mark(clip(stats.text(&format!("mon.{n}.name")), 40), "Monitor");
    format!("{n} {name}{}", if stats.num(&format!("mon.{n}.main")) >= 1.0 { " (main)" } else { "" })
}

pub fn monitor_power(stats: &dyn Stats, n: usize) -> Option<bool> {
    let power = stats.num(&format!("mon.{n}.power"));
    (power >= 0.0).then_some(power >= 1.0)
}

pub fn tune_profiles(stats: &dyn Stats) -> Vec<String> {
    let pieces = (zero_nan(stats.num("pc.tune_list_n")).max(0.0) as usize).min(4);
    let mut names = Vec::new();
    for piece in 0..pieces {
        names.extend(stats.text(&format!("pc.tune_list{piece}")).split('|').filter(|n| !n.is_empty()).map(String::from));
    }
    names.truncate(OPTIONS_MAX);
    names
}

struct Fields(Vec<Value>);

impl Fields {
    fn add(&mut self, name: &str, value: impl AsRef<str>) {
        self.0.push(json!({"name": name, "value": clip(or_mark(value.as_ref(), "?"), 1024), "inline": true}));
    }
}

impl Panel {
    pub fn tab(&mut self, standing: bool) -> &mut Tab {
        if standing { &mut self.standing_tab } else { &mut self.own_tab }
    }

    fn shown_tab(&self, standing: bool) -> Tab {
        if standing { self.standing_tab } else { self.own_tab }
    }

    pub fn ai_field(&self, key: &str) -> &str {
        self.ai_status.split(' ').find_map(|w| w.strip_prefix(key)?.strip_prefix('=')).unwrap_or("")
    }

    pub fn set_ai_status(&mut self, answer: Result<&str, &str>) {
        self.ai_status = answer.map_or("", |a| a.strip_prefix("ok ").unwrap_or("")).into();
        self.ai_error = answer.err().map_or("", |e| clip(e, 60)).into();
        if let Some(minutes) = self.ai_field("idle").parse().ok().filter(|m| *m > 0) {
            self.ai_idle_min = minutes;
        }
    }

    pub fn rgb_group(&self) -> Choice {
        settings::HW_RGB_GROUPS[self.rgb_group]
    }

    pub fn fan_target(&self) -> Choice {
        settings::HW_FAN_TARGETS[self.fan_target]
    }

    pub fn fan_hold_min(&self) -> i32 {
        settings::HW_FAN_HOLD_MIN[self.fan_hold]
    }

    pub fn monitor(&self, stats: &dyn Stats) -> Option<usize> {
        Some(self.monitor).filter(|n| (1..=monitor_count(stats)).contains(n))
    }

    pub fn monitor_name(&self, stats: &dyn Stats) -> String {
        self.monitor(stats).map_or("All monitors".into(), |n| monitor_label(stats, n))
    }

    pub fn message(&self, world: &World, ask: Option<Confirm>, footer: &str, standing: bool) -> Value {
        let default = if standing { "Owner only" } else { "Panel closes by itself after 2 minutes" };
        let footer = or_mark(footer, or_mark(&self.result, default));
        let tab = self.shown_tab(standing);
        json!({
            "embeds": [{
                "title": format!("ESP32 PC Control | {}", tab.label()),
                "color": 0x5865F2,
                "fields": self.fields(world, tab),
                "footer": {"text": footer},
            }],
            "components": self.components(world, ask, standing),
        })
    }

    fn fields(&self, world: &World, tab: Tab) -> Vec<Value> {
        let mut fields = Fields(Vec::new());
        let state = match world.pc {
            Pc::On => "on",
            Pc::Off => "asleep",
            Pc::Unknown => "no host",
        };
        fields.add("PC", state);
        match tab {
            Tab::Door if world.door_pressed > 0 => fields.add("Door remote", format!("B{} pressed", world.door_pressed)),
            Tab::Door => fields.add("Door remote", "idle"),
            Tab::Pc => {
                fields.add("Board Wi-Fi", wifi(world));
                fields.add("Night mode", world.night.status);
                fields.add("Low power mode", world.night.low_status);
                fields.add("Power plan", or_mark(world.stats.text("hw.plan"), "--"));
                pc_fields(&mut fields, world);
                fields.add("Presence", world.presence_status);
            }
            Tab::Rgb => {
                fields.add("PcHwCtl", hw_state(world));
                fields.add("Motherboard + ARGB", world.stats.text("hw.rgb.main"));
                fields.add("RAM", world.stats.text("hw.rgb.ram"));
                let bright = world.stats.num("hw.rgb.bright");
                fields.add("Brightness", if bright.is_nan() { "?".into() } else { format!("{bright:.0} %") });
                fields.add("Panel targets", self.rgb_group()[1]);
            }
            Tab::Fan => self.fan_fields(&mut fields, world),
            Tab::Gpu => gpu_fields(&mut fields, world),
            Tab::Monitor => self.monitor_fields(&mut fields, world.stats),
            Tab::Ai => self.ai_fields(&mut fields, world.stats),
            Tab::Board => board_fields(&mut fields, world),
            Tab::Display => display_fields(&mut fields, world),
        }
        fields.0
    }

    fn fan_fields(&self, fields: &mut Fields, world: &World) {
        fields.add("PcHwCtl", hw_state(world));
        for [key, label] in settings::HW_FAN_SHOWN {
            let value = |what: &str| world.stats.num(&format!("hw.{key}.{what}"));
            let (percent, temp, zero_rpm) = (value("pct"), zero_nan(value("temp")), value("zr"));
            let text = if percent.is_nan() {
                "?".into()
            } else if value("park") >= 1.0 {
                format!("stopped (Zero RPM), {temp:.0} C")
            } else {
                let held = if value("ovr") >= 1.0 { " (held)" } else { "" };
                let zero_rpm = if zero_rpm.is_nan() { "" } else if zero_rpm >= 1.0 { ", ZR on" } else { ", ZR off" };
                format!("{percent:.0} %{held}, {:.0} rpm, {temp:.0} C{zero_rpm}", zero_nan(value("rpm")))
            };
            fields.add(label, text);
        }
        let mix = world.stats.num("hw.mix");
        if !mix.is_nan() {
            fields.add("Mix temp", format!("{mix:.0} C"));
        }
        fields.add("Panel targets", format!("{}, hold {} min", self.fan_target()[1], self.fan_hold_min()));
    }

    fn monitor_fields(&self, fields: &mut Fields, stats: &dyn Stats) {
        let count = monitor_count(stats);
        if count == 0 {
            fields.add("Monitors", if stats.num("mon.count") == 0.0 { "none answer DDC/CI" } else { "no data (nobody signed in?)" });
        }
        for n in 1..=count {
            let bright = stats.num(&format!("mon.{n}.bright"));
            let text = match monitor_power(stats, n) {
                None => "no DDC answer".into(),
                Some(false) => "off".into(),
                Some(true) if bright >= 0.0 => format!("on, {bright:.0} %"),
                Some(true) => "on".into(),
            };
            fields.add(&monitor_label(stats, n), text);
        }
        fields.add("Panel targets", self.monitor_name(stats));
    }

    fn ai_fields(&self, fields: &mut Fields, stats: &dyn Stats) {
        let known = |key: &str| Some(self.ai_field(key)).filter(|v| !v.is_empty() && *v != "-");
        fields.add("Model", or_mark(stats.text("ai.model_name"), self.ai_field("model")));
        fields.add("Phase", stats.text("ai.phase_name"));
        let context = match (self.ai_field("ctx"), self.ai_field("want")) {
            (_, "") => "?".into(),
            ("-", want) => format!("next load {want}"),
            (now, want) => format!("{} (next load {})", clip(now, 12), clip(want, 12)),
        };
        fields.add("Context", context);
        let left = stats.num("ai.unload_in_s");
        let unload = match known("idle") {
            None => "?".into(),
            Some("0") => "off".into(),
            Some(idle) if left > 0.0 => format!("after {idle} min (in {}:{:02})", left as u32 / 60, left as u32 % 60),
            Some(idle) => format!("after {idle} min idle"),
        };
        fields.add("Auto-unload", unload);
        fields.add("Keep awake", self.ai_field("keep"));
        let services = match self.ai_field("down") {
            _ if self.ai_status.is_empty() => format!("unknown: {}", clip(or_mark(&self.ai_error, "no status yet"), 50)),
            "none" => "all running".into(),
            down => format!("down: {down}"),
        };
        fields.add("Services", services);
        if let Some(gateway) = known("gw") {
            fields.add("Gateway", if gateway == "asleep" { "asleep (on demand)" } else { gateway });
        }
        if let Some(last) = known("last") {
            fields.add("Last action", last);
        }
        let (vram, temp) = (stats.num("ai.vram_mb"), stats.num("ai.gpu_temp"));
        if !vram.is_nan() {
            fields.add("VRAM", if temp.is_nan() { format!("{vram:.0} MB") } else { format!("{vram:.0} MB, {temp:.0} C") });
        }
    }

    fn components(&self, world: &World, ask: Option<Confirm>, standing: bool) -> Vec<Value> {
        let mut rows = Vec::new();
        if let Some(ask) = ask {
            let (label, id, style) = ask.button();
            grid(&mut rows, Vec::from([(label.into(), id.into(), style), ("Cancel".into(), "refresh".into(), Style::Grey)]), PER_ROW);
            return rows;
        }
        let tab = self.shown_tab(standing);
        let mut options: Vec<_> = TABS.iter().map(|(t, id, label)| option(label, id, *t == tab)).collect();
        options.push(option("Refresh", "refresh", false));
        if !standing {
            options.push(option("Close", "close", false));
        }
        rows.push(select("cat", None, options));

        let mut buttons = Buttons::new();
        let mut per_row = PER_ROW;
        let mut add = |label: &str, id: &str, style: Style| buttons.push((label.into(), id.into(), style));
        match tab {
            Tab::Door => {
                (1..=4).for_each(|n| add(&format!("Door {n}"), &format!("door_{n}"), Style::Blurple));
                per_row = 2;
            }
            Tab::Pc => {
                let night = &world.night;
                add("Wake PC", "wake", Style::Green);
                add("Lock", "lock", Style::Blurple);
                add("Sleep", "sleep", Style::Grey);
                if world.hibernate_on != Some(false) {
                    add("Hibernate", "hibernate", Style::Grey);
                }
                add("Restart", "restart", Style::Red);
                add("Shut down", "shutdown", Style::Red);
                add("PC reset", "reset", Style::Red);
                add("Screenshot", "shot", Style::Grey);
                add(&tick(world.presence_on, "Presence"), "presence", lit(world.presence_on));
                add(&tick(night.enabled, "Auto night"), "night", lit(night.enabled));
                let (label, style) = if night.engaged { ("End night", Style::Green) } else { ("Night now", Style::Grey) };
                add(label, "night_now", style);
                add(&tick(night.low_on, if night.low_pc_only { "Low: PC" } else { "Low power" }), "lowpower", lit(night.low_on));
            }
            Tab::Rgb => {
                let group = self.rgb_group()[1];
                rows.push(choices("rgb_mode", &format!("Mode for {group}"), &RGB_MODES));
                rows.push(choices("rgb_color", &format!("Color for {group} (last: {})", color_label(&self.rgb_color)), &RGB_COLORS));
                let bright = world.stats.num("hw.rgb.bright");
                let hint = if bright.is_nan() { "Brightness (all groups)".into() } else { format!("Brightness: {bright:.0} % (all groups)") };
                rows.push(percents("rgb_bright", &hint, "Brightness", 0));
                for (i, [value, label]) in settings::HW_RGB_GROUPS.iter().enumerate() {
                    let picked = i == self.rgb_group;
                    add(&tick(picked, label), &format!("rgbg_{value}"), lit(picked));
                }
                per_row = settings::HW_RGB_GROUPS.len().clamp(PER_ROW, 5);
            }
            Tab::Fan => {
                let [target, label] = self.fan_target();
                let targets = settings::HW_FAN_TARGETS.iter().enumerate();
                let targets = targets.map(|(i, [value, label])| option(&format!("Target: {label}"), value, i == self.fan_target));
                rows.push(select("fan_target", None, targets.collect()));
                rows.push(percents("fan_pct", &format!("Speed for {label} (hold {} min)", self.fan_hold_min()), "Speed", 20));
                rows.push(if target.starts_with("gpu-") {
                    choices("fan_zr", &format!("Zero RPM for {label}"), &FAN_ZERO_RPM)
                } else {
                    choices("fan_curve", &format!("Curve for {label}"), &FAN_CURVES)
                });
                add(&format!("Hold: {} min", self.fan_hold_min()), "fan_hold", Style::Grey);
                add("Fans: auto", "fan_release", Style::Blurple);
            }
            Tab::Gpu => {
                rows.push(tune_select(world.stats));
                let tripped = world.stats.num("pc.tune_unstable") >= 1.0;
                add("Reset stability", "tune_stable", if tripped { Style::Red } else { Style::Grey });
            }
            Tab::Monitor => {
                let count = monitor_count(world.stats);
                let picked = self.monitor(world.stats).unwrap_or(0);
                let mut targets = Vec::from([option("Target: All monitors", "all", picked == 0)]);
                targets.extend((1..=count).map(|n| option(&format!("Target: {}", monitor_label(world.stats, n)), &n.to_string(), n == picked)));
                rows.push(select("mon_target", None, targets));
                rows.push(percents("mon_bright", &format!("Brightness for {}", self.monitor_name(world.stats)), "Brightness", 0));
                if count + 2 <= 2 * PER_ROW {
                    for n in 1..=count {
                        let power = monitor_power(world.stats, n);
                        let state = power.map_or("?", |on| if on { "on" } else { "off" });
                        let style = if power == Some(true) { Style::Green } else { Style::Grey };
                        add(&format!("Mon {n}: {state}"), &format!("mon_pw_{n}"), style);
                    }
                    add("All on", "mon_on", Style::Green);
                    add("All off", "mon_off", Style::Red);
                } else {
                    add("Target on", "mon_ton", Style::Green);
                    add("Target off", "mon_toff", Style::Red);
                }
            }
            Tab::Ai => self.ai_buttons(&mut add),
            Tab::Board => {
                let max = world.led_max;
                let options = (10..=100).step_by(10).map(|p| option(&format!("Status LED max {p} %"), &p.to_string(), p == max as u32));
                rows.push(select("led_bright", Some(&format!("Status LED max: {max} %")), options.collect()));
                add(&tick(world.led_on, "Status LED"), "led_toggle", lit(world.led_on));
                add("Reboot board", "reboot", Style::Red);
                add("Weather \u{21BB}", "wx_refresh", Style::Grey);
                add("Discord \u{21BB}", "dc_reconnect", Style::Grey);
            }
            Tab::Display => {
                for (panel, now) in world.faces.iter().enumerate() {
                    let options = FACES.iter().map(|[name, label]| option(&format!("Panel {}: {label}", panel + 1), name, name == now));
                    rows.push(select(&format!("face_{}", panel + 1), None, options.collect()));
                }
                rows.push(display_brightness(world));
            }
        }
        grid(&mut rows, buttons, per_row);
        rows
    }

    fn ai_buttons(&self, add: &mut impl FnMut(&str, &str, Style)) {
        add("Load", "ai_load", Style::Green);
        add("Unload", "ai_unload", Style::Grey);
        add("Reload", "ai_reload", Style::Red);
        add("Force off", "ai_force", Style::Red);
        add("Warm cache", "ai_warm", Style::Grey);
        add("Guard test", "ai_guard", Style::Grey);
        let (label, id) = match self.ai_field("want") {
            "256k" => ("Ctx 256K", "ai_ctx_default"),
            "128k" => ("Ctx 128K", "ai_ctx_heavy"),
            _ => ("Ctx ?", "ai_ctx_default"),
        };
        add(label, id, Style::Blurple);
        let idle = match self.ai_field("idle") {
            "" | "-" => "Unload ?".into(),
            "0" => "Unload off".into(),
            minutes => format!("Unload {}m", clip(minutes, 3)),
        };
        add(&idle, "ai_idle", Style::Grey);
        let (label, style) = match self.ai_field("keep") {
            "on" => ("\u{2713} Awake", Style::Blurple),
            "" | "-" => ("Awake ?", Style::Grey),
            _ => ("Keep awake", Style::Grey),
        };
        add(label, "ai_keep", style);
        match self.ai_field("gw") {
            "awake" => add("Sleep GW", "ai_gw_sleep", Style::Grey),
            "" | "-" => add("Wake GW ?", "ai_gw_wake", Style::Green),
            _ => add("Wake GW", "ai_gw_wake", Style::Green),
        }
        add("Web UI \u{21BB}", "ai_webui", Style::Grey);
        add("Proxy \u{21BB}", "ai_proxy", Style::Grey);
    }
}

fn wifi(world: &World) -> String {
    if world.ip.is_empty() { "down".into() } else { format!("{} ({} dBm)", world.ip, world.rssi) }
}

fn hw_state(world: &World) -> &'static str {
    if world.stats.num("hw.ok") >= 1.0 { "state feed live" } else { "no state (not running?)" }
}

fn pc_fields(fields: &mut Fields, world: &World) {
    if !world.stats_fresh {
        let why = if world.pc == Pc::On { "no data (stats service not running?)" } else { "no data (PC asleep or off)" };
        return fields.add("Components", why);
    }
    let value = |key: &str| world.stats.num(key);
    let percent = |v: f64| or_dash(v, |v| format!("{v:.0} %"));
    let degrees = |v: f64| or_dash(v, |v| format!("{v:.0} \u{B0}C"));
    let clock = or_dash(value("cpu_clock"), |v| format!("{:.2} GHz", v / 1000.0));
    let power = or_dash(value("cpu_power"), |v| format!("{v:.0} W"));
    fields.add("CPU", format!("{} | {clock} | {} | {power}", percent(value("cpu_load")), degrees(value("cpu_temp"))));
    let used = value("ram_used");
    let ram = or_dash(used + value("ram_free"), |total| format!("{used:.1} / {total:.1} GB"));
    fields.add("RAM", format!("{} | {ram}", percent(value("ram_load"))));
    for (gpu, label) in [("gpu1", settings::PC_GPU1_LABEL), ("gpu2", settings::PC_GPU2_LABEL)] {
        let value = |what: &str| world.stats.num(&format!("{gpu}_{what}"));
        let (used, total) = (value("vram"), value("vramt"));
        let vram = or_dash(used + total, |_| format!("{:.1} / {:.0} GB", used / 1024.0, total / 1024.0));
        fields.add(label, format!("{} | {} | {vram}", percent(value("load")), degrees(value("temp"))));
    }
    let (used, total) = (value("c_used"), value("c_total"));
    let drive = if used >= 0.0 && total > 0.0 { format!("{:.0} % | {:.0} GB free", used / total * 100.0, total - used) } else { "--".into() };
    fields.add(&format!("Drive {}", settings::PC_DRIVE_LABEL), drive);
    let rpm = |key: &str| or_dash(value(key), |v| format!("{v:.0} rpm"));
    fields.add("Fans", format!("CPU {} | SYS {}", rpm("cpu_fan"), rpm("sys_fan")));
    fields.add("Network", format!("\u{2193} {} | \u{2191} {}", rate(value("net_down")), rate(value("net_up"))));
}

fn gpu_fields(fields: &mut Fields, world: &World) {
    let stats = world.stats;
    fields.add("PcHwCtl", hw_state(world));
    fields.add("Profile", stats.text("pc.tune_profile"));
    let active = match stats.text("pc.tune_active") {
        "-" => "nothing yet (stock for 20 s after start)",
        "stock" => "stock (driver defaults)",
        other => other,
    };
    fields.add("On the GPU now", active);
    let unstable = stats.num("pc.tune_unstable");
    let guard = if unstable >= 1.0 {
        let why = Some(stats.text("pc.tune_why")).filter(|w| !w.is_empty() && *w != "-").unwrap_or("driver crashes");
        format!("TRIPPED: {}. Stock until reset", clip(why, 60))
    } else if unstable >= 0.0 {
        "ok".into()
    } else {
        "?".into()
    };
    fields.add("Stability guard", guard);
    let clock = stats.num("gpu1_clock");
    if !clock.is_nan() {
        let (load, temp) = (zero_nan(stats.num("gpu1_load")), zero_nan(stats.num("gpu1_temp")));
        fields.add(settings::PC_GPU1_LABEL, format!("{clock:.0} MHz, {load:.0} %, {temp:.0} C"));
    }
}

fn board_fields(fields: &mut Fields, world: &World) {
    let up = world.now_ms / 1000;
    fields.add("Uptime", format!("{}:{:02}:{:02}", up / 3600, up / 60 % 60, up % 60));
    fields.add("Wi-Fi", wifi(world));
    fields.add("Internal RAM", format!("{} KB free", world.internal_free / 1024));
    fields.add("PSRAM", format!("{} KB free", world.psram_free / 1024));
    fields.add("Last restart", world.reset_reason);
    let night = &world.night;
    let led = if !world.led_on {
        "off".into()
    } else if night.engaged || (night.low_on && !night.low_pc_only) {
        let mode = if night.engaged { "night" } else { "low power" };
        format!("on, max {} % ({mode}: {} %)", world.led_max, settings::NIGHT_STATUS_LED_PCT)
    } else {
        format!("on, max {} %", world.led_max)
    };
    fields.add("Status LED", led);
}

fn display_fields(fields: &mut Fields, world: &World) {
    for (panel, (face, percent)) in world.faces.iter().zip(world.backlight).enumerate() {
        let label = if *face == "auto" { "auto" } else { choice_label(&FACES, face).unwrap_or("other") };
        fields.add(&format!("Panel {}", panel + 1), format!("{label}, {percent} %"));
    }
    let night = &world.night;
    let state = if world.displays_off {
        "off".into()
    } else if world.displays_idle {
        "dark (PC asleep)".into()
    } else if night.engaged {
        format!("night mode ({} %, PC-off screens)", settings::NIGHT_PANEL_PCT)
    } else if night.low_on && !night.low_pc_only {
        format!("low power mode ({} %)", settings::NIGHT_PANEL_PCT)
    } else {
        "on".to_string()
    };
    fields.add("Displays", state);
}

fn display_brightness(world: &World) -> Value {
    let first = world.backlight[0];
    let now = if world.displays_off { Some(0) } else { world.backlight.iter().all(|p| *p == first).then_some(first) };
    let hint = now.map_or("Brightness: mixed".into(), |p| format!("Brightness: {p} %"));
    let options = (0..=100_u8).step_by(5).map(|p| {
        let label = if p == 0 { "Displays off".into() } else { format!("Brightness {p} %") };
        option(&label, &p.to_string(), now == Some(p))
    });
    select("bright", Some(&hint), options.collect())
}

fn tune_select(stats: &dyn Stats) -> Value {
    let (names, now) = (tune_profiles(stats), stats.text("pc.tune_profile"));
    if names.is_empty() {
        let mut row = select("tune_p", Some("No profile list from the PC yet"), Vec::from([option("(waiting for the PC)", "-", false)]));
        row["components"][0]["disabled"] = true.into();
        return row;
    }
    let hint = format!("Profile: {}", clip(or_mark(now, "?"), 80));
    select("tune_p", Some(&hint), names.iter().map(|n| option(n, n, n == now)).collect())
}

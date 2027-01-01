//! Console commands, from any port or Discord, parsed into actions; nothing here touches the PC or the board.

use alloc::{format, string::String, vec::Vec};

use crate::pc_state::{LedMode, Pc};

const PANELS: u8 = 3;
const HELP_LINE_MAX: usize = 239;
const TITLE_MAX: usize = 95;
const BODY_MAX: usize = 479;
const VIEWS: [&str; 8] = ["pc", "media", "ai", "gif", "status", "stats", "metrics", "dash"];
const FACES: [&str; 10] = ["auto", "pc", "gif", "restart", "update", "media", "weather", "ai", "localai", "clock"];
const GOINGS: [&str; 6] = ["restart", "shutdown", "update_restart", "update_shutdown", "sleep", "clear"];

const COMMANDS: [(&str, &str); 34] = [
    ("help", ""),
    ("status", ""),
    ("view", "<1|2|3> <pc|media|ai|gif|status|stats|metrics|dash>"),
    ("door", "<1-4> [ms]"),
    ("reset", ""),
    ("wake", "[force | mac <AA:BB:..>]"),
    ("going", "<restart|shutdown|update_restart|update_shutdown|sleep|clear>"),
    ("power", "<sleep|hibernate|restart|shutdown|lock>"),
    ("bl", "<1|2|3|all> <0-100|on|off>"),
    ("display", "<on|off>  (all panels, not saved)"),
    ("reboot", "  (restart the board)"),
    ("hw", "<ping | rgb ...>  (PcHwCtl via the PC)"),
    ("ai", "<status | model ... | restart <name> | ...>  (LocalAIHost via the PC)"),
    ("mon", "<bright <n|all> <0-100> | power all on|off>  (PC monitors: DDC/CI brightness, Windows display off)"),
    ("night", "[on|off|start|end|low on|low off|status]  (night mode: on/off = the automatic one; start/end = now; low = low power mode)"),
    ("presence", "[on | off | away on|off|auto | seen yes|no|unknown | dry on|off]  (desk presence on/off, saved; the rest are tests, dry logs instead of acting)"),
    ("screenshot", "  (secret PC screenshot to #logging, 5 min)"),
    ("push", "\"<title>\" \"<content>\"  [-2..2]  (Pushover; 2 = emergency)"),
    ("led", "<auto|on|off|sweep|0-100>"),
    ("pcsim", "<on|off|auto>  (test: pretend the PC is on/off)"),
    ("perf", ""),
    ("socks", ""),
    ("wifi", "[scan | tx <2-20>]  (link; networks heard; TX power cap until restart)"),
    ("bench", "[all|usage|cpu|mem|flash|spi|usb <KB>]"),
    ("pcstats", "[text]"),
    ("pcwarn", "[set <metric> <high|crit> <v|off|default> | avg <ms> | reset | demo [one] | off]"),
    ("fps", "[budget <20-95> | cap <1|2|3> <1-60|off>]"),
    ("vis", "[on|off|stats|reset]  (music border around the cover: on/off saved; stats = HID level stream + ring push counters)"),
    ("layout", "<show|reload|default|begin|data <b64>|end>"),
    ("face", "<1|2|3> <auto|pc|gif|restart|update|media|weather|ai|localai|clock>"),
    ("shot", "<1|2|3>  (panel screenshot, base64 on CDC)"),
    ("weather", "<show|refresh|demo [rain|typhoon]|clear|storms>"),
    ("discord", "  (connect to Discord again now)"),
    ("claude", "[now | chat | allow | watch | songs | windows | notes | note <fact|log|owner|pc|system|remove> <text>]  (the assistant: state; look at the PC now; may it act on its own; what it knows)"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Light {
    On,
    Off,
    Percent(u8),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action<'a> {
    Help,
    Status,
    View { panel: u8, view: &'static str },
    Door { button: u8, ms: u32 },
    ResetPc,
    WakePc { force: bool },
    SetWakeMac(&'a str),
    Going(&'static str),
    PowerPc(&'a str),
    Backlight { panel: Option<u8>, light: Light },
    Display { on: bool },
    RebootBoard,
    Hw(&'a str),
    Ai(&'a str),
    Mon(&'a str),
    Night(&'a str),
    Presence(&'a str),
    Screenshot,
    Push { title: String, body: String, priority: i8 },
    LedMode(LedMode),
    LedBrightness(u8),
    SimulatePc(Option<Pc>),
    Perf,
    Socks,
    WifiInfo,
    WifiScan,
    WifiTx(i32),
    Bench(&'a str),
    PcStats(&'a str),
    PcWarn(&'a str),
    FpsShow,
    FpsBudget(u8),
    FpsCap { panel: u8, fps: Option<u8> },
    Vis(&'a str),
    Layout(&'a str),
    Face { panel: u8, face: &'static str },
    Shot { panel: u8 },
    Weather(&'a str),
    Discord,
    Claude(&'a str),
}

fn within<T: core::str::FromStr + PartialOrd>(text: Option<&str>, low: T, high: T) -> Option<T> {
    text?.parse().ok().filter(|n| *n >= low && *n <= high)
}

fn one_of(names: &[&'static str], text: Option<&str>) -> Option<&'static str> {
    names.iter().copied().find(|name| Some(*name) == text)
}

fn quoted(text: &str, max: usize) -> Option<(String, &str)> {
    let text = text.trim_start_matches([' ', '\t']).strip_prefix('"')?;
    let (mut out, mut chars) = (String::new(), text.char_indices());
    while let Some((at, c)) = chars.next() {
        let c = match c {
            '"' => return Some((out, &text[at + 1..])),
            '\\' => match chars.next()?.1 {
                'n' => '\n',
                escaped => escaped,
            },
            _ => c,
        };
        if out.len() + c.len_utf8() <= max {
            out.push(c);
        }
    }
    None
}

fn push(text: &str) -> Option<Action<'_>> {
    let (title, rest) = quoted(text, TITLE_MAX)?;
    let (body, rest) = quoted(rest, BODY_MAX)?;
    let priority = match rest.trim() {
        "" => 0,
        number => within(Some(number), -2, 2)?,
    };
    (!title.is_empty() && !body.is_empty()).then_some(Action::Push { title, body, priority })
}

pub fn parse(line: &str) -> Option<Result<Action<'_>, String>> {
    let line = line.trim_matches([' ', '\t']);
    let (name, rest) = line.split_once([' ', '\t']).unwrap_or((line, ""));
    let rest = rest.trim_start_matches([' ', '\t']);
    if name.is_empty() {
        return None;
    }
    let mut words = rest.split([' ', '\t']).filter(|w| !w.is_empty());
    let (a1, a2, a3) = (words.next(), words.next(), words.next());
    let panel = within(a1, 1, PANELS);
    let (action, usage) = match name {
        "help" => (Some(Action::Help), ""),
        "status" => (Some(Action::Status), ""),
        "view" => (panel.zip(one_of(&VIEWS, a2)).map(|(panel, view)| Action::View { panel, view }), "<1|2|3> <pc|media|ai|gif|status|stats|metrics|dash>"),
        "door" => {
            let ms = if a2.is_some() { within(a2, 50, 5000) } else { Some(settings::DOOR_PRESS_MS as u32) };
            (within(a1, 1, 4).zip(ms).map(|(button, ms)| Action::Door { button, ms }), "<1-4> [50-5000 ms]")
        }
        "reset" => (Some(Action::ResetPc), ""),
        "wake" => (
            match (a1, a2) {
                (None, _) => Some(Action::WakePc { force: false }),
                (Some("force"), _) => Some(Action::WakePc { force: true }),
                (Some("mac"), Some(mac)) => Some(Action::SetWakeMac(mac)),
                _ => None,
            },
            "[force | mac <AA:BB:CC:DD:EE:FF>]",
        ),
        "going" => (one_of(&GOINGS, a1).map(Action::Going), "<restart|shutdown|update_restart|update_shutdown|sleep|clear>"),
        "power" => (a1.map(Action::PowerPc), "<sleep|hibernate|restart|shutdown|lock>"),
        "bl" => {
            let light = match a2 {
                Some("on") => Some(Light::On),
                Some("off") => Some(Light::Off),
                _ => within(a2, 0, 100).map(Light::Percent),
            };
            let panel = if a1 == Some("all") { Some(None) } else { panel.map(Some) };
            (panel.zip(light).map(|(panel, light)| Action::Backlight { panel, light }), "<1|2|3|all> <0-100|on|off>")
        }
        "display" => (one_of(&["on", "off"], a1).map(|word| Action::Display { on: word == "on" }), "<on|off>"),
        "reboot" => (Some(Action::RebootBoard), ""),
        "hw" => (Some(Action::Hw(rest)), ""),
        "ai" => (Some(Action::Ai(rest)), ""),
        "mon" => (Some(Action::Mon(rest)), ""),
        "night" => (Some(Action::Night(rest)), ""),
        "presence" => (Some(Action::Presence(rest)), ""),
        "screenshot" => (Some(Action::Screenshot), ""),
        "push" => (push(rest), "\"<title>\" \"<content>\" [-2..2]"),
        "led" => (
            match a1 {
                Some("auto") => Some(Action::LedMode(LedMode::Auto)),
                Some("on") => Some(Action::LedMode(LedMode::On)),
                Some("off") => Some(Action::LedMode(LedMode::Off)),
                Some("sweep") => Some(Action::LedMode(LedMode::Sweep)),
                _ => within(a1, 0, 100).map(Action::LedBrightness),
            },
            "<auto|on|off|sweep|0-100>",
        ),
        "pcsim" => (
            match a1 {
                Some("on") => Some(Action::SimulatePc(Some(Pc::On))),
                Some("off") => Some(Action::SimulatePc(Some(Pc::Off))),
                Some("auto") => Some(Action::SimulatePc(None)),
                _ => None,
            },
            "<on|off|auto>",
        ),
        "perf" => (Some(Action::Perf), ""),
        "socks" => (Some(Action::Socks), ""),
        "wifi" => (
            match (a1, a2) {
                (None, _) => Some(Action::WifiInfo),
                (Some("scan"), _) => Some(Action::WifiScan),
                (Some("tx"), Some(dbm)) => dbm.parse().ok().map(Action::WifiTx),
                _ => None,
            },
            "[scan | tx <2-20 dBm>]",
        ),
        "bench" => (Some(Action::Bench(rest)), ""),
        "pcstats" => (Some(Action::PcStats(a1.unwrap_or(""))), ""),
        "pcwarn" => (Some(Action::PcWarn(rest)), ""),
        "fps" => (
            match (a1, a2, a3) {
                (None, ..) => Some(Action::FpsShow),
                (Some("budget"), percent, _) => within(percent, 20, 95).map(Action::FpsBudget),
                (Some("cap"), panel, fps) => {
                    let fps = if fps == Some("off") { Some(None) } else { within(fps, 1, 60).map(Some) };
                    within(panel, 1, PANELS).zip(fps).map(|(panel, fps)| Action::FpsCap { panel, fps })
                }
                _ => None,
            },
            "[budget <20-95> | cap <1|2|3> <1-60|off>]",
        ),
        "vis" => (Some(Action::Vis(a1.unwrap_or(""))), ""),
        "layout" => (Some(Action::Layout(rest)), ""),
        "face" => (panel.zip(one_of(&FACES, a2)).map(|(panel, face)| Action::Face { panel, face }), "<1|2|3> <auto|pc|gif|restart|update|media|weather|ai|localai|clock>"),
        "shot" => (panel.map(|panel| Action::Shot { panel }), "<1|2|3>"),
        "weather" => (Some(Action::Weather(rest)), ""),
        "discord" => (Some(Action::Discord), ""),
        "claude" => (one_of(&["", "now", "chat", "allow", "watch", "songs", "windows", "notes", "note"], Some(a1.unwrap_or(""))).map(|_| Action::Claude(rest)), "[now | chat | allow | watch | songs | windows | notes | note <kind> <text>]"),
        _ => return Some(Err(format!("unknown command '{name}' (try help)"))),
    };
    Some(action.ok_or_else(|| format!("{name}: usage {name} {usage}")))
}

pub fn help() -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::from("commands:");
    for (i, (name, usage)) in COMMANDS.iter().enumerate() {
        let item = format!(" {}{name}{}{usage}", if i == 0 { "" } else { "| " }, if usage.is_empty() { "" } else { " " });
        if line.len() + item.len() > HELP_LINE_MAX {
            lines.push(core::mem::take(&mut line));
        }
        line += &item;
    }
    lines.push(line);
    lines
}

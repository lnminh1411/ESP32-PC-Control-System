//! Screen 3 while the PC is on: Claude and Antigravity quotas, or the local model at work.

use alloc::{format, string::String};

use gfx::{Canvas, Datum::*, fonts::*};

use crate::{
    Clock, Stats, Warn, palette as c,
    parts::{bar, card, chip, or_dashes, severity},
};

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

pub fn busy(st: &impl Stats) -> bool {
    st.num("ai.ok") == 1.0 && (st.num("ai.active") == 1.0 || matches!(st.num("ai.phase") as i32, 1 | 3..=6))
}

struct Quota {
    label: &'static str,
    used: f64,
    left: f64,
    reset: f64,
    weekly: bool,
}

impl Quota {
    fn draw(&self, cv: &mut Canvas, y: i32, accent: u16, clock: Option<Clock>) {
        let (warn, bad) = if self.weekly {
            (settings::QUOTA_WEEKLY_WARN_PCT, settings::QUOTA_WEEKLY_BAD_PCT)
        } else {
            (settings::QUOTA_SESSION_WARN_PCT, settings::QUOTA_SESSION_BAD_PCT)
        };
        cv.text(&SMALL, self.label, 12, y, TopLeft, c::DIM);
        let left = or_dashes(self.left, |s, v| core::fmt::Write::write_fmt(s, format_args!("{v:.0}%")));
        cv.text(&BODY, &left, 228, y - 2, TopRight, severity(self.used, warn as f64, bad as f64));
        bar(cv, 12, y + 20, 216, 6, self.left / 100.0, accent);
        let line = self.reset_text(clock);
        let full = format!("Resets in {line}");
        cv.text(&SMALL, if SMALL.width(&full) <= 216 { &full } else { &line }, 12, y + 30, TopLeft, c::FAINT);
    }

    fn reset_text(&self, clock: Option<Clock>) -> String {
        let Some(clock) = clock.filter(|_| self.reset > 0.0) else { return "--".into() };
        let at = clock.at(self.reset as i64);
        let left = ((self.reset - clock.unix as f64) as i64).max(0);
        let (d, h, m, s) = (left / 86400, left / 3600 % 24, left / 60 % 60, left % 60);
        if self.weekly {
            format!("{d:02}:{h:02}:{m:02}:{s:02} | {} {}", MONTHS[at.month], at.day)
        } else {
            format!("{:02}:{m:02}:{s:02} | {:02}:{:02}", d * 24 + h, at.hour, at.minute)
        }
    }
}

fn or<'a>(text: &'a str, other: &'a str) -> &'a str {
    if text.is_empty() { other } else { text }
}

fn agy_account(st: &impl Stats) -> usize {
    let active = st.text("agy.active");
    let email = |n: &usize| st.text(&format!("agy{n}.email"));
    (1..=4)
        .find(|n| active.contains('@') && email(n) == active)
        .or_else(|| (1..=4).find(|n| !email(n).is_empty()))
        .unwrap_or(1)
}

pub fn draw_usage(cv: &mut Canvas, st: &impl Stats, clock: Option<Clock>) {
    cv.clear(c::BG);

    card(cv, 4, 4, 232, 130, Warn::None);
    cv.text(&SMALL, "CLAUDE", 12, 10, TopLeft, c::CLAUDE);
    let plan = st.text("claude.plan");
    chip(cv, 228, 8, or(plan.strip_prefix("Claude ").unwrap_or(plan), "Pro"), c::CLAUDE, c::BG, true);
    let signed_out = match st.text("claude.err") {
        "signed_out" => Some("Sign-in expired"),
        "not_logged_in" => Some("Signed out"),
        "no_credentials" => Some("Not signed in"),
        _ => None,
    };
    if let Some(message) = signed_out {
        cv.text(&BODY, message, 120, 62, MiddleCenter, c::WARN);
        cv.text(&SMALL, "Run: claude auth login", 120, 92, MiddleCenter, c::FAINT);
    } else {
        for (label, key, weekly, y) in [("Session Remaining", "s", false, 32), ("Weekly Remaining", "w", true, 84)] {
            let used = st.num(&format!("claude.{key}_pct"));
            let reset = st.num(&format!("claude.{key}_reset_ts"));
            Quota { label, used, left: 100.0 - used, reset, weekly }.draw(cv, y, c::CLAUDE, clock);
        }
    }

    card(cv, 4, 138, 232, 130, Warn::None);
    cv.text(&SMALL, "ANTIGRAVITY", 12, 144, TopLeft, c::AGY);
    let n = agy_account(st);
    chip(cv, 228, 142, or(st.text(&format!("agy{n}.plan")), "Pro"), c::AGY, c::BG, true);
    let mut session = st.num(&format!("agy{n}.flash_5h_pct"));
    if session.is_nan() {
        session = st.num(&format!("agy{n}.flash_pct"));
    }
    let week = st.num(&format!("agy{n}.flash_wk_pct"));
    for (label, key, left, weekly, y) in [("Session Remaining", "5h", session, false, 166), ("Weekly Remaining", "wk", week, true, 218)] {
        let reset = st.num(&format!("agy{n}.flash_{key}_reset_ts"));
        Quota { label, used: 100.0 - left, left, reset, weekly }.draw(cv, y, c::AGY, clock);
    }

    card(cv, 4, 272, 232, 44, Warn::None);
    cv.text(&SMALL, "LOCAL AI", 12, 278, TopLeft, c::PURPLE);
    let phase = st.text("ai.phase_name");
    chip(cv, 228, 276, if matches!(phase, "" | "asleep") { "Not Active" } else { phase }, c::TRACK, c::DIM, true);
    cv.text(&SMALL, settings::LOCAL_AI_LABEL, 12, 298, TopLeft, c::DIM);
    let count = |key| Some(st.num(key)).filter(|v| !v.is_nan()).unwrap_or(0.0);
    let requests = format!("{:.0} req, {:.0} err", count("ai.requests"), count("ai.errors"));
    cv.text(&SMALL, &requests, 228, 298, TopRight, c::FAINT);
}

fn tokens(n: f64) -> String {
    match n {
        ..1000.0 => format!("{n:.0}"),
        ..10000.0 => format!("{:.1}k", n / 1000.0),
        _ => format!("{:.0}k", n / 1000.0),
    }
}

fn draw_prompt(cv: &mut Canvas, st: &impl Stats, new: f64) {
    let known = |key| Some(st.num(key)).filter(|v| !v.is_nan()).unwrap_or(0.0);
    let (percent, done, cached) = (known("ai.pp_pct"), known("ai.pp_done"), known("ai.pp_cached").max(0.0));
    let (speed, eta) = (known("ai.pp_tok_s"), known("ai.pp_eta_s"));
    cv.text(&DIGITS, &format!("{percent:.0}%"), 12, 70, TopLeft, c::TEXT);

    let speed = if speed <= 0.0 { "-- tok/s".into() } else { format!("{speed:.0} tok/s") };
    cv.text(&BODY, &speed, 228, 72, TopRight, c::TEXT);
    cv.text(&SMALL, &format!("{} / {}", tokens(done), tokens(new)), 228, 92, TopRight, c::DIM);
    let left = match libm::round(eta.max(0.0)) as u32 {
        0 if percent >= 100.0 => "almost done".into(),
        0 => "-- left".into(),
        s @ 1..60 => format!("{s} s left"),
        s => format!("{}:{:02} left", s / 60, s % 60),
    };
    cv.text(&SMALL, &left, 228, 106, TopRight, c::DIM);

    let total = cached + new;
    bar(cv, 12, 124, 216, 6, (cached + done.min(new)) / total, c::PURPLE);
    let cached = libm::round(216.0 * cached / total) as i32;
    if cached >= 6 {
        cv.fill_round_rect(12, 124, cached, 6, 3, c::AI_DIM);
    }
}

pub fn draw_working(cv: &mut Canvas, st: &impl Stats, now_ms: u64) {
    cv.clear(c::AI_BG);
    cv.text(&SMALL, "LOCAL AI", 12, 8, TopLeft, c::PURPLE);
    cv.fill_circle(220, 16, 5, if now_ms / 500 % 2 == 0 { c::PURPLE } else { c::AI_DIM });
    cv.text(&BODY, settings::LOCAL_AI_LABEL_FULL, 12, 26, TopLeft, c::TEXT);
    let phase = match st.text("ai.phase_name") {
        "asleep" => "Not Active",
        "" => "generating",
        name => name,
    };
    chip(cv, 12, 50, phase, c::PURPLE, c::BG, false);
    let elapsed = st.num("ai.elapsed_s") as u32;
    cv.text(&SMALL, &format!("{}:{:02}", elapsed / 60, elapsed % 60), 228, 51, TopRight, c::DIM);

    let phase = st.num("ai.phase");
    let (generating, prompting) = (phase == 4.0, phase == 3.0);
    let new = st.num("ai.pp_new");
    if prompting && new > 0.0 {
        draw_prompt(cv, st, new);
    } else {
        let speed = Some(st.num("ai.gen_tok_s")).filter(|v| generating && !v.is_nan()).unwrap_or(0.0);
        cv.text(&DIGITS, &format!("{speed:.1}"), 12, 70, TopLeft, if generating { c::TEXT } else { c::DIM });
        cv.text(&BODY, if prompting { "reading prompt" } else { "tok/s" }, 228, 110, TopRight, c::DIM);
    }

    let (step, steps) = (st.num("ai.step"), st.num("ai.step_max"));
    let has_steps = !step.is_nan() && steps > 0.0;
    let text = if has_steps { format!("Step {step:.0} / {steps:.0}") } else { "no agent job".into() };
    cv.text(&SMALL, &text, 12, 142, TopLeft, c::DIM);
    let tool = format!("tool: {}", or(st.text("ai.tool"), "--"));
    cv.text(&SMALL, crate::parts::clip(&tool, 47), 228, 142, TopRight, c::DIM);
    bar(cv, 12, 160, 216, 6, if has_steps { step / steps } else { 0.0 }, c::PURPLE);

    let ram = st.num("llm_ram_mb");
    let watts = match (st.num("ai.gpu_power_w"), st.num("cpu_power")) {
        (gpu, cpu) if gpu.is_nan() => cpu,
        (gpu, cpu) if cpu.is_nan() => gpu,
        (gpu, cpu) => gpu + cpu,
    };
    let cells: [(&str, f64, usize, &str); 6] = [
        ("GPU", st.num("ai.gpu_util"), 0, "%"),
        ("CPU E-CORES", st.num("cpu_ecore_load"), 0, "%"),
        ("VRAM (AI)", st.num("ai.vram_mb") / 1024.0, 1, " GB"),
        ("RAM (AI)", if ram >= 100.0 { ram / 1024.0 } else { ram }, 1, " GB"),
        ("GPU TEMP", st.num("ai.gpu_temp"), 0, "\u{b0}C"),
        ("GPU+CPU", watts, 0, " W"),
    ];
    for (i, (label, value, decimals, unit)) in cells.into_iter().enumerate() {
        let (x, y) = (4 + 118 * (i as i32 % 2), 174 + 48 * (i as i32 / 2));
        cv.fill_round_rect(x, y, 114, 44, 6, c::AI_CELL);
        cv.text(&SMALL, label, x + 8, y + 4, TopLeft, c::FAINT);
        let value = or_dashes(value, |s, v| core::fmt::Write::write_fmt(s, format_args!("{v:.decimals$}{unit}")));
        cv.text(&BODY, &value, x + 8, y + 20, TopLeft, c::TEXT);
    }
}

//! Screen 1: the PC's CPU, RAM, GPUs, fans and system drive.

use core::fmt::Write;

use gfx::{Canvas, Datum::*, fonts::*};

use crate::{
    Stats, Warn, palette as c,
    parts::{Text, bar, card, or_dashes, severity, temp_color, uptime},
};

pub struct Config {
    pub gpu1_label: &'static str,
    pub gpu2_label: &'static str,
    pub drive_label: &'static str,
    pub drive_warn_pct: f64,
    pub drive_bad_pct: f64,
}

#[derive(Clone, Copy, Default)]
pub struct Warnings {
    pub cpu: Warn,
    pub ram: Warn,
    pub gpu1: Warn,
    pub gpu2: Warn,
}

struct Gpu {
    label: &'static str,
    accent: u16,
    temp: f64,
    load: f64,
    mhz: f64,
    vram_gb: f64,
    vram_total_gb: f64,
    warn: Warn,
}

fn percent(v: f64) -> Text {
    or_dashes(v, |s, v| write!(s, "{v:.0}%"))
}

fn gpu_card(cv: &mut Canvas, x: i32, y: i32, g: &Gpu) {
    card(cv, x, y, 114, 98, g.warn);
    cv.text(&SMALL, g.label, x + 8, y + 6, TopLeft, g.accent);
    let temp = or_dashes(g.temp, |s, v| write!(s, "{v:.0}\u{b0}C"));
    cv.text(&SMALL, &temp, x + 106, y + 6, TopRight, temp_color(g.temp, g.warn));

    cv.text(&HEAD, &percent(g.load), x + 8, y + 23, TopLeft, c::TEXT);
    let clock = or_dashes(g.mhz, |s, v| write!(s, "{v:.0}MHz"));
    cv.text(&SMALL, &clock, x + 106, y + 28, TopRight, c::DIM);
    bar(cv, x + 8, y + 52, 98, 6, g.load / 100.0, g.accent);

    cv.text(&SMALL, "VRAM", x + 8, y + 62, TopLeft, c::FAINT);
    let vram = or_dashes(g.vram_gb + g.vram_total_gb, |s, _| {
        let (used, total) = (g.vram_gb, g.vram_total_gb);
        let whole = (total - libm::round(total)).abs() < 0.05;
        if whole { write!(s, "{used:.1}/{total:.0}G") } else { write!(s, "{used:.1}/{total:.1}G") }
    });
    cv.text(&SMALL, &vram, x + 106, y + 62, TopRight, c::DIM);
    let frac = if g.vram_total_gb > 0.0 { g.vram_gb / g.vram_total_gb } else { 0.0 };
    bar(cv, x + 8, y + 82, 98, 6, frac, g.accent);
}

pub fn draw(cv: &mut Canvas, st: &impl Stats, cfg: &Config, warn: Warnings, gpu_load: [f64; 2]) {
    cv.clear(c::BG);

    card(cv, 4, 4, 232, 66, warn.cpu);
    cv.text(&SMALL, "CPU", 12, 9, TopLeft, c::CPU);
    let up = uptime(st.num("uptime"));
    let up_width = cv.text(&SMALL, &up, 228, 9, TopRight, c::TEXT);
    cv.text(&SMALL, "up", 228 - up_width - 5, 9, TopRight, c::DIM);
    let load = st.num("cpu_load");
    cv.text(&BIG, &percent(load), 12, 24, TopLeft, c::TEXT);
    let clock = or_dashes(st.num("cpu_clock"), |s, v| write!(s, "{:.2} GHz", v / 1000.0));
    cv.text(&BODY, &clock, 228, 24, TopRight, c::TEXT);
    let temp = st.num("cpu_temp");
    let temp_text = or_dashes(temp, |s, v| write!(s, "{v:.1}\u{b0}C"));
    cv.text(&BODY, &temp_text, 228, 44, TopRight, temp_color(temp, warn.cpu));
    bar(cv, 12, 61, 216, 4, load / 100.0, c::CPU);

    card(cv, 4, 76, 232, 52, warn.ram);
    cv.text(&SMALL, "RAM", 12, 81, TopLeft, c::RAM);
    let (used, free, load) = (st.num("ram_used"), st.num("ram_free"), st.num("ram_load"));
    let ram = or_dashes(used + free, |s, total| write!(s, "{used:.1} / {total:.1} GB"));
    cv.text(&SMALL, &ram, 228, 81, TopRight, c::DIM);
    cv.text(&HEAD, &percent(load), 12, 98, TopLeft, c::TEXT);
    bar(cv, 72, 107, 156, 8, load / 100.0, c::RAM);

    let gpu1 = Gpu {
        label: cfg.gpu1_label,
        accent: c::AMD,
        temp: st.num("gpu1_temp"),
        load: gpu_load[0],
        mhz: st.num("gpu1_clock"),
        vram_gb: st.num("gpu1_vram") / 1024.0,
        vram_total_gb: st.num("gpu1_vramt") / 1024.0,
        warn: warn.gpu1,
    };
    let gpu2 = Gpu {
        label: cfg.gpu2_label,
        accent: c::NV,
        temp: st.num("gpu2_temp"),
        load: gpu_load[1],
        mhz: st.num("gpu2_clock"),
        vram_gb: st.num("gpu2_vram") / 1024.0,
        vram_total_gb: st.num("gpu2_vramt") / 1024.0,
        warn: warn.gpu2,
    };
    gpu_card(cv, 4, 134, &gpu1);
    gpu_card(cv, 122, 134, &gpu2);

    fans_card(cv, st);
    drive_card(cv, st, cfg);
}

fn fans_card(cv: &mut Canvas, st: &impl Stats) {
    card(cv, 4, 238, 114, 78, Warn::None);
    cv.text(&SMALL, "FANS", 12, 244, TopLeft, c::FAN);
    let rows = [("CPU", "cpu_fan", false), ("SYS", "sys_fan", false), ("RX", "gpu1_fan", true), ("RTX", "gpu2_fan", true)];
    for (i, (label, key, gpu)) in rows.into_iter().enumerate() {
        let y = 259 + 14 * i as i32;
        cv.text(&SMALL, label, 12, y, TopLeft, c::FAINT);
        let rpm = st.num(key);
        let stopped = gpu && rpm < 1.0;
        let text = or_dashes(rpm, |s, v| if stopped { s.write_str("stopped") } else { write!(s, "{v:.0} rpm") });
        cv.text(&SMALL, &text, 110, y, TopRight, if stopped { c::DIM } else { c::TEXT });
    }
}

fn drive_card(cv: &mut Canvas, st: &impl Stats, cfg: &Config) {
    card(cv, 122, 238, 114, 78, Warn::None);
    cv.text(&SMALL, cfg.drive_label, 130, 244, TopLeft, c::DISK);
    let (used, total) = (st.num("c_used"), st.num("c_total"));
    let frac = if total > 0.0 { used / total } else { f64::NAN };
    let color = severity(frac * 100.0, cfg.drive_warn_pct, cfg.drive_bad_pct);
    cv.text(&SMALL, &percent(frac * 100.0), 228, 244, TopRight, color);
    let sizes = or_dashes(used + total, |s, _| write!(s, "{used:.0}/{total:.0} GB"));
    cv.text(&SMALL, &sizes, 130, 264, TopLeft, c::TEXT);
    bar(cv, 130, 284, 98, 6, frac, c::DISK);
    let free = or_dashes(total - used, |s, v| write!(s, "{v:.0} GB free"));
    cv.text(&SMALL, &free, 130, 296, TopLeft, c::FAINT);
}

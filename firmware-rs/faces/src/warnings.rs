//! The box on the media face that lists the PC's usage and heat warnings.

use alloc::{format, string::String, vec::Vec};

use gfx::{Canvas, Datum::*, fonts::*};

use crate::{Warn, palette as c, parts::fit, printf};

#[derive(Clone, Copy, Debug)]
pub struct PcWarn<'a> {
    pub label: &'a str,
    pub value: f32,
    pub limit: f32,
    pub temp: bool,
    pub level: Warn,
}

fn join(warnings: &[PcWarn], temp: bool, style: usize) -> String {
    let (separator, gap) = [(", ", " "), (" ", " "), (" ", "")][style];
    let unit = if temp { "\u{b0}C" } else { "%" };
    let shown: Vec<_> = warnings.iter().filter(|w| w.temp == temp).collect();
    let second = shown.iter().find(|w| w.label == "GPU2").filter(|_| shown.iter().any(|w| w.label == "GPU1"));
    let mut parts: Vec<String> = Vec::new();
    for w in &shown {
        match (w.label, second) {
            ("GPU2", Some(_)) => {}
            ("GPU1", Some(two)) => parts.push(format!("GPU{gap}{:.0}/{:.0}", w.value, two.value)),
            (label, _) => parts.push(format!("{label}{gap}{:.0}", w.value)),
        }
    }
    if style == 0 { parts.join(&format!("{unit}{separator}")) + unit } else { parts.join(separator) + unit }
}

pub fn draw(cv: &mut Canvas, y: i32, warnings: &[PcWarn], average_ms: u32) -> i32 {
    let critical = warnings.iter().any(|w| w.level == Warn::Critical);
    let ram_critical = warnings.iter().any(|w| w.level == Warn::Critical && !w.temp);
    let kinds: Vec<bool> = [false, true].into_iter().filter(|t| warnings.iter().any(|w| w.temp == *t)).collect();
    let height = if warnings.len() > 1 && kinds.len() == 2 { 58 } else { 44 };
    let color = if critical { c::BAD } else { c::WARN };
    cv.fill_round_rect(8, y, 224, height, 6, color);
    cv.fill_round_rect(10, y + 2, 220, height - 4, 5, c::BG);

    if let [w] = warnings {
        let unit = if w.temp { "\u{b0}C" } else { "%" };
        let title = match w.label {
            label if w.temp => format!("{label} HOT {:.0}\u{b0}C", w.value),
            "RAM" => format!("{} RAM {:.0}%", if critical { "CRITICAL" } else { "HIGH" }, w.value),
            label => format!("HIGH {label} {} {:.0}%", if label == "VRAM" { "USE" } else { "LOAD" }, w.value),
        };
        let short = format!("{} {:.0}{unit}", w.label, w.value);
        cv.text(&BODY, fit(&BODY, 206, &[&title, &short]), 18, y + 6, TopLeft, color);
        let seconds = printf::float("%g", average_ms as f64 / 1000.0);
        let limit = printf::float("%g", w.limit as f64);
        cv.text(&SMALL, &format!("{seconds}s average over the {limit}{unit} limit"), 18, y + 25, TopLeft, c::DIM);
        return height;
    }

    let n = warnings.len();
    let title = [format!("{n} PC WARNINGS"), format!("{n} WARNINGS")];
    cv.text(&BODY, fit(&BODY, 206, &[&title[0], &title[1]]), 18, y + 6, TopLeft, color);
    for (i, temp) in kinds.into_iter().enumerate() {
        let mut lines = [0, 1, 2].map(|style| join(warnings, temp, style));
        if temp {
            lines[0].insert_str(0, "Hot: ");
            lines[1].insert_str(0, "Hot ");
        }
        let color = if temp || ram_critical { c::BAD } else { c::WARN };
        cv.text(&SMALL, fit(&SMALL, 206, &[&lines[0], &lines[1], &lines[2]]), 18, y + 25 + 14 * i as i32, TopLeft, color);
    }
    height
}

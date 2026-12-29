//! The big clock with the PC's state on top.

use alloc::format;

use gfx::{Canvas, Datum::*, fonts::*};

use crate::{Clock, Going, palette as c};

const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

pub fn draw(cv: &mut Canvas, clock: Option<Clock>, going: Going, pc_on: bool, night: bool, afk: bool) {
    cv.clear(c::BG);
    let (label, dot) = match going {
        Going::Restart => ("PC Restarting", c::WARN),
        Going::UpdateRestart | Going::UpdateShutdown => ("PC Updating", c::WARN),
        _ if night && pc_on => ("Night mode", c::FAINT),
        _ if night => ("Night mode | PC asleep", c::FAINT),
        _ if afk && pc_on => ("AFK", c::FAINT),
        _ => ("PC Offline / Disconnected", c::BAD),
    };
    let width = SMALL.width(label) + 28;
    let x = 120 - width / 2;
    cv.fill_round_rect(x, 10, width, 22, 11, c::CARD);
    cv.fill_circle(x + 12, 21, 4, dot);
    cv.text(&SMALL, label, x + 20, 13, TopLeft, c::TEXT);

    let Some(now) = clock.map(|c| c.now()) else {
        cv.text(&DIGITS, "--", 120, 40, TopCenter, c::HOURS);
        cv.text(&DIGITS, "--", 120, 148, TopCenter, c::TEXT);
        cv.text(&BODY, "--", 120, 284, TopCenter, c::DIM);
        return;
    };
    cv.text(&CLOCK, &format!("{:02}", now.hour), 120, 33, TopCenter, c::HOURS);
    cv.text(&CLOCK, &format!("{:02}", now.minute), 120, 141, TopCenter, c::TEXT);
    let suffix = match (now.day % 100, now.day % 10) {
        (11..=13, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    };
    cv.text(&BODY, WEEKDAYS[now.weekday], 120, 268, TopCenter, c::DIM);
    cv.text(&BODY, &format!("{} {}{suffix} {}", MONTHS[now.month], now.day, now.year), 120, 292, TopCenter, c::DIM);
}

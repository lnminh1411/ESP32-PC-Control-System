//! Board clock and calendar dates.

use alloc::{format, string::String};

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const CLOCK_SET_AFTER: u32 = 1_700_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    pub ms: u64,
    pub unix: u32,
    pub utc_offset_s: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Local {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: i32,
    pub minute: i32,
    pub weekday: usize,
    pub day_of_year: u32,
}

impl Local {
    pub(crate) fn minute_of_day(&self) -> u32 {
        (self.hour * 60 + self.minute) as u32
    }
}

impl Clock {
    pub fn is_set(&self) -> bool {
        self.unix >= CLOCK_SET_AFTER
    }

    pub fn local(&self) -> Option<Local> {
        self.local_at(self.unix)
    }

    pub fn local_at(&self, unix: u32) -> Option<Local> {
        self.is_set().then(|| calendar(i64::from(unix) + i64::from(self.utc_offset_s)))
    }

    pub(crate) fn text(&self, unix: u32) -> String {
        match self.local_at(unix) {
            Some(t) if unix != 0 => format!("{:02}:{:02}", t.hour, t.minute),
            _ => "--:--".into(),
        }
    }

    pub(crate) fn text_with_day(&self, unix: u32) -> String {
        match self.local_at(unix) {
            Some(t) if unix != 0 => format!("{} {:02}:{:02}", DAYS[t.weekday], t.hour, t.minute),
            _ => "--:--".into(),
        }
    }

    pub(crate) fn minute_of_day(&self) -> u32 {
        self.local().map_or(0, |t| t.minute_of_day())
    }

    pub(crate) fn hours_between(&self, from: i32, to: i32) -> bool {
        self.local().is_some_and(|t| t.hour >= from || t.hour < to)
    }
}

pub(crate) fn calendar(seconds: i64) -> Local {
    let (days, second) = (seconds.div_euclid(86400), seconds.rem_euclid(86400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = (yoe + era * 400 + i64::from(month <= 2)) as i32;
    Local {
        year,
        month,
        day,
        hour: (second / 3600) as i32,
        minute: (second / 60 % 60) as i32,
        weekday: (days + 4).rem_euclid(7) as usize,
        day_of_year: (days - days_from_civil(year, 1, 1)) as u32,
    }
}

pub(crate) fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * ((i64::from(month) + 9) % 12) + 2) / 5 + i64::from(day) - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn date(text: &str) -> Option<(i32, u32, u32)> {
    let mut parts = text.splitn(3, '-').map(|p| p.trim().parse::<u32>());
    let (y, m, d) = (parts.next()?.ok()?, parts.next()?.ok()?, parts.next()?.ok()?);
    ((1..=9999).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d)).then_some((y as i32, m, d))
}

pub(crate) fn day_name(text: &str) -> &'static str {
    date(text).map_or("---", |(y, m, d)| DAYS[calendar(days_from_civil(y, m, d) * 86400).weekday])
}

pub(crate) fn parse_stamp(text: &str) -> Option<i64> {
    let (day, rest) = text.split_once('T')?;
    let (y, m, d) = date(day)?;
    let mut time = rest.splitn(3, ':');
    let (hour, minute) = (time.next()?.parse::<i64>().ok()?, time.next()?.get(..2)?.parse::<i64>().ok()?);
    Some(days_from_civil(y, m, d) * 86400 + hour * 3600 + minute * 60)
}

pub(crate) fn duration(minutes: i64) -> String {
    match minutes {
        ..60 => format!("{minutes} min"),
        m if m % 60 == 0 || m >= 600 => format!("{} h", (m + 30) / 60),
        m => format!("{} h {} min", m / 60, m % 60),
    }
}

pub(crate) fn long_duration(seconds: i64) -> String {
    match seconds / 60 {
        m @ ..1440 => duration(m),
        m => format!("{} d {} h", m / 1440, m % 1440 / 60),
    }
}

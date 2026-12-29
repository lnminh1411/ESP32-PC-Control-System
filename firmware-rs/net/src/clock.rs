//! The board's clock: network time first, the PC's time until then, and the time zone.

use crate::Stats;

pub const SET_AFTER: i64 = 1_700_000_000;
pub const NTP_EVERY_MS: u64 = 3_600_000;
const SAVE_EVERY_MS: u64 = 60_000;
const NTP_TO_UNIX_S: u64 = 2_208_988_800;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Local {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub weekday: u8,
    pub yearday: u16,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

#[derive(Default)]
pub struct Clock {
    unix_ms_at_start: Option<i64>,
    zone_min: i32,
    zone_from_pc: bool,
    from_network: bool,
    unsaved: bool,
    saved_ms: Option<u64>,
}

pub fn ntp_request(nonce: [u8; 8]) -> [u8; 48] {
    let mut packet = [0; 48];
    packet[0] = 0x23;
    packet[40..].copy_from_slice(&nonce);
    packet
}

pub fn ntp_answer(packet: &[u8], nonce: [u8; 8], round_trip_ms: u64) -> Option<i64> {
    let packet: &[u8; 48] = packet.first_chunk()?;
    let word = |at: usize| u32::from_be_bytes([packet[at], packet[at + 1], packet[at + 2], packet[at + 3]]) as u64;
    let (seconds, fraction) = (word(40), word(44));
    if packet[0] & 7 != 4 || packet[0] >> 6 == 3 || !(1..16).contains(&packet[1]) || seconds == 0 || packet[24..32] != nonce {
        return None;
    }
    let seconds = if seconds < NTP_TO_UNIX_S { seconds + (1 << 32) } else { seconds } - NTP_TO_UNIX_S;
    Some((seconds * 1000 + ((fraction * 1000) >> 32) + round_trip_ms / 2) as i64)
}

impl Clock {
    pub fn new(saved_zone_min: Option<i32>) -> Self {
        Self { zone_min: saved_zone_min.unwrap_or(0), ..Self::default() }
    }

    pub fn set_from_network(&mut self, unix_ms: i64, now_ms: u64) {
        self.from_network = true;
        self.unix_ms_at_start = Some(unix_ms - now_ms as i64);
    }

    pub fn on_sample(&mut self, stats: &dyn Stats, now_ms: u64) -> bool {
        let (epoch, zone) = (stats.num("pc.epoch"), stats.num("pc.tz_min"));
        if epoch.is_nan() || epoch < SET_AFTER as f64 {
            return false;
        }
        if (-840.0..=840.0).contains(&zone) {
            self.zone_from_pc = true;
            self.unsaved |= zone as i32 != self.zone_min;
            self.zone_min = zone as i32;
        }
        let pc_ms = (epoch * 1000.0) as i64;
        let set = !self.from_network && self.unix_ms(now_ms).is_none_or(|ms| (ms - pc_ms).abs() > 2000);
        if set {
            self.unix_ms_at_start = Some(pc_ms - now_ms as i64);
        }
        set
    }

    pub fn set_zone_from_forecast(&mut self, offset_s: i32) -> bool {
        let changed = !self.zone_from_pc && offset_s / 60 != self.zone_min;
        if changed {
            self.zone_min = offset_s / 60;
            self.unsaved = true;
        }
        changed
    }

    pub fn zone_to_save(&mut self, now_ms: u64) -> Option<i32> {
        let due = self.unsaved && self.saved_ms.is_none_or(|t| now_ms - t >= SAVE_EVERY_MS);
        if due {
            self.unsaved = false;
            self.saved_ms = Some(now_ms);
        }
        due.then_some(self.zone_min)
    }

    pub fn zone_min(&self) -> i32 {
        self.zone_min
    }

    pub fn unix_ms(&self, now_ms: u64) -> Option<i64> {
        self.unix_ms_at_start.map(|start| start + now_ms as i64)
    }

    pub fn unix_s(&self, now_ms: u64) -> Option<i64> {
        self.unix_ms(now_ms).map(|ms| ms.div_euclid(1000)).filter(|s| *s >= SET_AFTER)
    }

    pub fn local(&self, now_ms: u64) -> Option<Local> {
        self.unix_s(now_ms).map(|s| self.local_at(s))
    }

    pub fn local_at(&self, unix_s: i64) -> Local {
        let s = unix_s + self.zone_min as i64 * 60;
        let (days, second) = (s.div_euclid(86_400), s.rem_euclid(86_400));
        let shifted = days + 719_468;
        let era = shifted.div_euclid(146_097);
        let day_of_era = shifted.rem_euclid(146_097);
        let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let march_day = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let march_month = (5 * march_day + 2) / 153;
        let day = march_day - (153 * march_month + 2) / 5 + 1;
        let month = if march_month < 10 { march_month + 3 } else { march_month - 9 };
        let year = year_of_era + era * 400 + i64::from(month <= 2);
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let yearday = if month > 2 { march_day + 59 + i64::from(leap) } else { march_day - 306 };
        Local {
            year: year as i32,
            month: month as u8,
            day: day as u8,
            weekday: (days + 4).rem_euclid(7) as u8,
            yearday: yearday as u16,
            hour: (second / 3600) as u8,
            minute: (second / 60 % 60) as u8,
            second: (second % 60) as u8,
        }
    }
}

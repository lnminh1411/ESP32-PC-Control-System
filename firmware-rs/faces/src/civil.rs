//! Local date and time from Unix seconds.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    pub unix: i64,
    pub offset_s: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i32,
    pub month: usize,
    pub day: i32,
    pub weekday: usize,
    pub hour: i32,
    pub minute: i32,
}

impl Clock {
    pub fn now(&self) -> Civil {
        self.at(self.unix)
    }

    pub fn at(&self, unix: i64) -> Civil {
        let local = unix + self.offset_s as i64;
        let (days, second) = (local.div_euclid(86400), local.rem_euclid(86400));
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let month = if mp < 10 { mp + 2 } else { mp - 10 };
        Civil {
            year: (yoe + era * 400 + (month < 2) as i64) as i32,
            month: month as usize,
            day: (doy - (153 * mp + 2) / 5 + 1) as i32,
            weekday: (days + 4).rem_euclid(7) as usize,
            hour: (second / 3600) as i32,
            minute: (second / 60 % 60) as i32,
        }
    }
}

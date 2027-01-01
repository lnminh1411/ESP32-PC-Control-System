//! Tells a frozen Windows from a stopped helper: the stats went silent, and does the PC still take USB reports?

const SILENT_MS: u64 = 30_000;
const PROBE_EVERY_MS: u64 = 20_000;
const PROBE_LOST_MS: u64 = 60_000;
const PROBES_MIN: u32 = 5;
const HELPER_MS: u64 = 300_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Finding {
    Probe,
    HelperDown,
    Frozen,
    Recovered,
}

#[derive(Clone, Copy, Default)]
pub struct Link {
    pub on: bool,
    pub fresh: bool,
    pub going: bool,
    pub suspended: bool,
    pub since_ms: Option<u64>,
}

#[derive(Default)]
pub struct Freeze {
    since_ms: Option<u64>,
    had_stats: bool,
    silent_ms: Option<u64>,
    failed_ms: Option<u64>,
    fails: u32,
    answers: u32,
    asked_ms: Option<u64>,
    asking: bool,
    told: Option<Finding>,
}

impl Freeze {
    pub fn poll(&mut self, link: Link, now: u64) -> Option<Finding> {
        if !link.on || link.going || link.suspended || link.since_ms != self.since_ms {
            let told = self.told;
            *self = Self { since_ms: link.since_ms, ..Self::default() };
            return told.filter(|&t| t == Finding::Frozen).map(|_| Finding::Recovered);
        }
        if link.fresh {
            let told = self.told;
            *self = Self { since_ms: link.since_ms, had_stats: true, ..Self::default() };
            return told.filter(|&t| t == Finding::Frozen).map(|_| Finding::Recovered);
        }
        if !self.had_stats {
            return None;
        }
        let silent = now - *self.silent_ms.get_or_insert(now);
        if silent < SILENT_MS {
            return None;
        }
        let dead = self.failed_ms.is_some_and(|t| now - t >= settings::FREEZE_AFTER_S as u64 * 1000) && self.fails >= PROBES_MIN;
        let finding = if dead {
            Some(Finding::Frozen)
        } else if self.fails == 0 && self.answers >= PROBES_MIN && silent >= HELPER_MS {
            Some(Finding::HelperDown)
        } else {
            None
        };
        if finding.is_some() && finding != self.told {
            self.told = finding;
            return finding;
        }
        let wait = if self.asking { PROBE_LOST_MS } else { PROBE_EVERY_MS };
        if self.asked_ms.is_none_or(|t| now - t >= wait) {
            (self.asked_ms, self.asking) = (Some(now), true);
            return Some(Finding::Probe);
        }
        None
    }

    pub fn probed(&mut self, took: Option<bool>, now: u64) -> Option<Finding> {
        self.asking = false;
        match took {
            None => None,
            Some(false) => {
                self.fails += 1;
                self.failed_ms.get_or_insert(now);
                None
            }
            Some(true) => {
                (self.answers, self.fails, self.failed_ms) = (self.answers + 1, 0, None);
                self.told.take_if(|t| *t == Finding::Frozen).map(|_| Finding::Recovered)
            }
        }
    }

    pub fn is_frozen(&self) -> bool {
        self.told == Some(Finding::Frozen)
    }

    pub fn silent_min(&self, now: u64) -> Option<u64> {
        self.silent_ms.map(|t| (now - t) / 60_000).filter(|&m| m > 0)
    }

    pub fn answers_usb(&self) -> Option<bool> {
        (self.fails + self.answers > 0).then_some(self.fails == 0)
    }
}

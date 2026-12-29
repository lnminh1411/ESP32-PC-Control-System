//! When a Wi-Fi link that does not come back by itself gets a push, and which refusals are logged.

const SILENT_MS: u64 = 5 * 60_000;
const RESTART_MS: u64 = 10 * 60_000;
const REPEAT_MS: u64 = 60_000;

pub struct Watch {
    down_since_ms: u64,
    traffic_ms: u64,
    refused: Option<(u8, u64)>,
}

impl Watch {
    pub fn new(now_ms: u64) -> Self {
        Self { down_since_ms: now_ms, traffic_ms: now_ms, refused: None }
    }

    pub fn joined(&mut self, now_ms: u64) {
        self.traffic_ms = now_ms;
    }

    pub fn left(&mut self, now_ms: u64) {
        self.down_since_ms = now_ms;
    }

    pub fn traffic(&mut self, at_ms: u64) {
        self.traffic_ms = self.traffic_ms.max(at_ms);
    }

    pub fn refusal_is_news(&mut self, reason: u8, now_ms: u64) -> bool {
        let known = self.refused.is_some_and(|(last, logged)| last == reason && now_ms - logged < REPEAT_MS);
        if !known {
            self.refused = Some((reason, now_ms));
        }
        !known
    }

    pub fn is_silent(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.traffic_ms) >= SILENT_MS
    }

    pub fn driver_needs_restart(&mut self, now_ms: u64) -> bool {
        let due = now_ms - self.down_since_ms >= RESTART_MS;
        if due {
            self.down_since_ms = now_ms;
        }
        due
    }
}

//! What the music ring shares between the USB side, the panels and the console: band levels and counters.

use alloc::{format, string::String, vec, vec::Vec};

use embassy_sync::blocking_mutex::{Mutex, raw::CriticalSectionRawMutex};
use embassy_time::Instant;
use faces::vis::{Bands, CHANNELS, Levels};
use static_cell::StaticCell;

#[derive(Default)]
struct Stream {
    first_ms: u64,
    last: Option<(u8, u64)>,
    frames: u32,
    lost: u32,
    gap_sum: u64,
    gap_max: u64,
    over_50: u32,
    over_100: u32,
}

#[derive(Default)]
struct Pushes {
    count: u32,
    us: u64,
    us_max: u64,
    gap_max: u64,
    over_40: u32,
}

#[derive(Default)]
struct State {
    levels: Levels,
    enabled: bool,
    dark: bool,
    stream: Stream,
    pushes: Pushes,
}

#[derive(Clone, Copy)]
pub struct Music(&'static Mutex<CriticalSectionRawMutex, State>);

impl Music {
    pub(crate) fn new(enabled: bool) -> Music {
        static STATE: StaticCell<Mutex<CriticalSectionRawMutex, State>> = StaticCell::new();
        Music(STATE.init(Mutex::new(State { enabled, ..Default::default() })))
    }

    fn with<R>(&self, act: impl FnOnce(&mut State) -> R) -> R {
        self.0.lock(act)
    }

    pub fn put(&self, seq: u8, levels: &[u8; CHANNELS]) {
        let now = Instant::now().as_millis();
        self.with(|state| {
            let s = &mut state.stream;
            if let Some((last, at)) = s.last {
                let gap = now - at;
                s.lost += u32::from(seq.wrapping_sub(last).wrapping_sub(1));
                s.gap_sum += gap;
                s.gap_max = s.gap_max.max(gap);
                s.over_50 += u32::from(gap > 50);
                s.over_100 += u32::from(gap > 100);
            } else {
                s.first_ms = now;
            }
            s.last = Some((seq, now));
            s.frames += 1;
            state.levels.put(now, levels);
        });
    }

    pub(crate) fn read(&self, now_ms: u64) -> Bands {
        self.with(|state| state.levels.read(now_ms))
    }

    pub(crate) fn pushed(&self, us: u64, gap_ms: u64) {
        self.with(|state| {
            let p = &mut state.pushes;
            p.count += 1;
            p.us += us;
            p.us_max = p.us_max.max(us);
            p.gap_max = p.gap_max.max(gap_ms);
            p.over_40 += u32::from(gap_ms > 40);
        });
    }

    pub fn enabled(&self) -> bool {
        self.with(|state| state.enabled)
    }

    pub(crate) fn enable(&self, on: bool) {
        self.with(|state| state.enabled = on);
    }

    pub(crate) fn is_dark(&self) -> bool {
        self.with(|state| state.dark)
    }

    pub(crate) fn set_dark(&self, dark: bool) {
        self.with(|state| state.dark = dark);
    }

    pub(crate) fn reset(&self) {
        self.with(|state| (state.stream, state.pushes) = Default::default());
    }

    pub fn report(&self) -> Vec<String> {
        let now = Instant::now().as_millis();
        let (on, s, p) = self.with(|state| {
            let (s, p) = (&state.stream, &state.pushes);
            let age = now.saturating_sub(s.last.map_or(0, |l| l.1));
            let secs = now.saturating_sub(s.first_ms) / 1000;
            (
                state.enabled,
                (s.frames, secs, s.lost, s.gap_sum, s.gap_max, s.over_50, s.over_100, age),
                (p.count, p.us, p.us_max, p.gap_max, p.over_40),
            )
        });
        let (frames, secs, lost, gap_sum, gap_max, over_50, over_100, age) = s;
        let (count, us, us_max, ring_gap, over_40) = p;
        let rate = if secs > 0 { f64::from(frames) / secs as f64 } else { 0.0 };
        let gap = if frames > 1 { gap_sum as f64 / f64::from(frames - 1) } else { 0.0 };
        let push = if count > 0 { us as f64 / 1000.0 / f64::from(count) } else { 0.0 };
        vec![
            format!(
                "vis: {} | stream {frames} frames in {secs} s ({rate:.1}/s), lost {lost}, gap avg {gap:.1} max {gap_max} ms, >50 ms {over_50}, >100 ms {over_100}, last {age} ms ago",
                if on { "on" } else { "off" }
            ),
            format!("vis: ring {count} frames, push avg {push:.2} max {:.2} ms, gap max {ring_gap} ms, >40 ms {over_40}", us_max as f64 / 1000.0),
        ]
    }
}

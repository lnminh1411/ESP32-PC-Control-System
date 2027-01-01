//! The PC's recent past for the assistant: averages over fixed steps of time, as rows of numbers.

use alloc::{collections::VecDeque, string::String, vec::Vec};
use core::fmt::Write;
use serde_json::{Value, json};

pub const ROWS: usize = 7;

struct Slot {
    id: i64,
    count: u32,
    sums: [f32; ROWS],
}

pub struct Trend {
    step_s: i64,
    keep: i64,
    slots: VecDeque<Slot>,
}

impl Trend {
    pub fn new(step_s: i64, keep: i64) -> Self {
        Self { step_s, keep, slots: VecDeque::new() }
    }

    /// One sample; NaN counts as zero. Without samples (PC off) a step stays empty.
    pub fn add(&mut self, unix_s: i64, values: [f32; ROWS]) {
        let id = unix_s / self.step_s;
        if self.slots.back().is_some_and(|s| s.id > id) {
            self.slots.clear(); // the clock went back
        }
        if self.slots.back().is_none_or(|s| s.id != id) {
            self.slots.push_back(Slot { id, count: 0, sums: [0.0; ROWS] });
        }
        while self.slots.front().is_some_and(|s| s.id <= id - self.keep) {
            self.slots.pop_front();
        }
        if let Some(slot) = self.slots.back_mut() {
            slot.count += 1;
            for (sum, value) in slot.sums.iter_mut().zip(values) {
                *sum += if value.is_nan() { 0.0 } else { value };
            }
        }
    }

    /// Averages of one row, oldest first, the running step last; `-` where the PC was off.
    pub fn row(&self, row: usize, unix_s: i64) -> String {
        let now = unix_s / self.step_s;
        let mut text = String::new();
        for id in now - self.keep + 1..=now {
            if !text.is_empty() {
                text.push(' ');
            }
            let _ = match self.slots.iter().find(|s| s.id == id) {
                Some(s) => write!(text, "{:.0}", s.sums[row] / s.count as f32),
                None => write!(text, "-"),
            };
        }
        text
    }

    pub fn save(&self) -> Value {
        let slots = self.slots.iter().map(|s| {
            let averages: Vec<i64> = s.sums.iter().map(|sum| (sum / s.count as f32 + 0.5) as i64).collect();
            json!([s.id, s.count, averages])
        });
        slots.collect::<Vec<_>>().into()
    }

    pub fn load(&mut self, saved: &Value) {
        self.slots = saved.as_array().into_iter().flatten().filter_map(|v| {
            let count = v[1].as_u64().filter(|c| *c > 0)? as u32;
            Some(Slot { id: v[0].as_i64()?, count, sums: core::array::from_fn(|i| v[2][i].as_f64().unwrap_or(0.0) as f32 * count as f32) })
        }).collect();
    }
}

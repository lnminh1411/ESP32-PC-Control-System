//! The PC's values: numbers and texts by key, unknown once no sample arrived for a while.

use alloc::{format, string::String, vec::Vec};

const NUMBERS_MAX: usize = 192;
const TEXTS_MAX: usize = 96;
const KEY_MAX: usize = 23;
const TEXT_MAX: usize = 120;

type Key = heapless::String<KEY_MAX>;

#[derive(Default)]
pub struct Stats {
    numbers: Vec<(Key, f64)>,
    texts: Vec<(Key, heapless::String<TEXT_MAX>)>,
    sample_ms: Option<u64>,
    seq: u32,
}

#[derive(Clone, Copy)]
pub struct View<'a> {
    stats: &'a Stats,
    now_ms: u64,
}

fn cut<const N: usize>(text: &str) -> heapless::String<N> {
    heapless::String::try_from(&text[..text.floor_char_boundary(N)]).unwrap_or_default()
}

fn store<T>(table: &mut Vec<(Key, T)>, max: usize, key: &str, value: T) {
    let key: Key = cut(key);
    if let Some(entry) = table.iter_mut().find(|e| e.0 == key) {
        entry.1 = value;
    } else if table.len() < max {
        if table.capacity() == 0 {
            table.reserve_exact(max);
        }
        table.push((key, value));
    }
}

impl Stats {
    pub fn line(&mut self, line: &str, now_ms: u64) -> bool {
        if line.starts_with("@e") {
            self.sample_ms = Some(now_ms);
            self.seq = self.seq.wrapping_add(1);
            return true;
        }
        if let Some(rest) = line.strip_prefix("@s ") {
            for (key, value) in rest.split(' ').filter_map(|token| token.split_once('=')) {
                let number = value.parse().ok().filter(|v: &f64| (*v as f32).is_finite());
                store(&mut self.numbers, NUMBERS_MAX, key, number.unwrap_or(f64::NAN));
            }
        } else if let Some(rest) = line.strip_prefix("@t ") {
            let rest = rest.trim_start_matches(' ');
            let (key, text) = rest.split_once(' ').unwrap_or((rest, ""));
            if !key.is_empty() {
                store(&mut self.texts, TEXTS_MAX, key, cut(text));
            }
        }
        false
    }

    pub fn at(&self, now_ms: u64) -> View<'_> {
        View { stats: self, now_ms }
    }

    pub fn seq(&self) -> u32 {
        self.seq
    }

    pub fn counts(&self) -> (usize, usize) {
        (self.numbers.len(), self.texts.len())
    }

    pub fn number_at(&self, i: usize) -> (&str, f64) {
        self.numbers.get(i).map_or(("", f64::NAN), |e| (e.0.as_str(), e.1))
    }

    pub fn text_at(&self, i: usize) -> (&str, &str) {
        self.texts.get(i).map_or(("", ""), |e| (e.0.as_str(), e.1.as_str()))
    }

    pub fn list(&self, filter: &str, now_ms: u64) -> Vec<String> {
        let wanted = |key: &Key| key.to_ascii_lowercase().contains(&filter.to_ascii_lowercase());
        let numbers = self.numbers.iter().filter(|e| wanted(&e.0)).map(|(key, v)| {
            let places = if libm::floor(*v) == *v && v.abs() <= 9007199254740992.0 { 0 } else { 3 };
            if v.is_nan() { format!("  {key:<23}  {:>16}", "nan") } else { format!("  {key:<23}  {v:>16.places$}") }
        });
        let texts = self.texts.iter().filter(|e| wanted(&e.0)).map(|(key, text)| format!("  {key:<23}  \"{text}\""));
        let mut lines: Vec<String> = numbers.chain(texts).collect();
        lines.push(format!("pcstats: {} numbers, {} texts, {}", self.numbers.len(), self.texts.len(), self.at(now_ms).state()));
        lines
    }
}

impl<'a> View<'a> {
    fn within(&self, limit_ms: i32) -> bool {
        self.stats.sample_ms.is_some_and(|t| self.now_ms.saturating_sub(t) < limit_ms as u64)
    }

    pub fn num(&self, key: &str) -> f64 {
        let found = self.stats.numbers.iter().find(|e| e.0 == key).filter(|_| self.within(settings::PCSTATS_STALE_MS));
        found.map_or(f64::NAN, |e| e.1)
    }

    pub fn text(&self, key: &str) -> &'a str {
        let found = self.stats.texts.iter().find(|e| e.0 == key).filter(|_| self.within(settings::PCSTATS_STALE_MS));
        found.map_or("", |e| e.1.as_str())
    }

    pub fn fresh(&self) -> bool {
        self.within(settings::PCSTATS_FRESH_MS)
    }

    pub fn state(&self) -> &'static str {
        if self.fresh() { "live" } else { "no data" }
    }
}

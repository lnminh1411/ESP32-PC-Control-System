//! PC usage and temperature warnings, judged on the average of the last seconds of samples.

use alloc::{format, string::String, vec, vec::Vec};

use settings::*;

use crate::stats::View;

const AVERAGE_MS: core::ops::RangeInclusive<u64> = 500..=5000;
const SAMPLES: usize = 12;
const AI_HOLD_MS: u64 = 60_000;
const DEMO_MS: u64 = 60_000;
const DEMO: [f32; 10] = [93.0, 96.0, 97.0, 95.0, 94.0, 86.0, 84.0, 79.0, 77.0, 78.0];
const VRAM: &str = "gpu1_vram_pct";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    #[default]
    None,
    High,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Warning {
    pub label: &'static str,
    pub value: f32,
    pub limit: f32,
    pub temp: bool,
    pub level: Level,
}

#[derive(Debug, PartialEq)]
pub enum Save {
    Set(String, i32),
    Erase(String),
    EraseAll,
}

struct Metric {
    key: &'static str,
    label: &'static str,
    temp: bool,
    defaults: [Option<f32>; 2],
    limits: [Option<f32>; 2],
    samples: heapless::HistoryBuf<(u64, f32), SAMPLES>,
}

impl Warning {
    /// For the assistant: the card's own name, what was measured and its unit.
    pub fn words(&self) -> String {
        let name = match self.label {
            "GPU1" | "VRAM" => PC_GPU1_LABEL,
            "GPU2" => PC_GPU2_LABEL,
            other => other,
        };
        let (what, unit) = match (self.temp, self.label) {
            (true, _) => ("temperature", "C"),
            (false, "VRAM") => ("memory use", "%"),
            (false, "RAM") => ("use", "%"),
            _ => ("load", "%"),
        };
        format!("{name} {what} {:.0} {unit} (limit {:.0} {unit})", self.value, self.limit)
    }
}

pub struct Warnings {
    metrics: [Metric; 10],
    average_ms: u64,
    seq: u32,
    demo: Option<(u64, bool)>,
    ai_ms: Option<u64>,
}

fn limit_key(key: &str, critical: bool) -> String {
    format!("{key}.{}", if critical { 'c' } else { 'h' })
}

fn limit_text(limit: Option<f32>) -> String {
    limit.map_or("off".into(), |v| format!("{v:.1}"))
}

impl Metric {
    fn new(key: &'static str, label: &'static str, temp: bool, high: Option<f32>, critical: Option<f32>) -> Self {
        let defaults = [high, critical];
        Metric { key, label, temp, defaults, limits: defaults, samples: Default::default() }
    }

    fn average(&self, window_ms: u64, now_ms: u64) -> Option<f32> {
        let recent = self.samples.iter().filter(|s| now_ms.saturating_sub(s.0) <= window_ms);
        let (sum, count) = recent.fold((0.0, 0), |(sum, count), s| (sum + s.1, count + 1));
        (count > 0).then_some(sum / count as f32)
    }

    fn judge(&self, value: Option<f32>) -> Option<Warning> {
        let value = value?;
        let over = |limit: Option<f32>, level| limit.filter(|l| value > *l).map(|limit| (limit, level));
        let (limit, level) = over(self.limits[1], Level::Critical).or(over(self.limits[0], Level::High))?;
        Some(Warning { label: self.label, value, limit, temp: self.temp, level })
    }
}

impl Warnings {
    pub fn new(saved: impl Fn(&str) -> Option<i32>) -> Self {
        let mut metrics = [
            Metric::new("ram_load", "RAM", false, Some(PCWARN_RAM_LOAD_HIGH), Some(PCWARN_RAM_LOAD_CRIT)),
            Metric::new("cpu_load", "CPU", false, Some(PCWARN_CPU_LOAD_HIGH), None),
            Metric::new("gpu1_load", "GPU1", false, Some(PCWARN_GPU1_LOAD_HIGH), None),
            Metric::new("gpu2_load", "GPU2", false, Some(PCWARN_GPU2_LOAD_HIGH), None),
            Metric::new(VRAM, "VRAM", false, Some(PCWARN_GPU1_VRAM_HIGH), None),
            Metric::new("cpu_temp", "CPU", true, None, Some(PCWARN_CPU_TEMP_CRIT)),
            Metric::new("gpu1_temp", "GPU1", true, None, Some(PCWARN_GPU1_TEMP_CRIT)),
            Metric::new("gpu2_temp", "GPU2", true, None, Some(PCWARN_GPU2_TEMP_CRIT)),
            Metric::new("ram_temp", "RAM", true, None, Some(PCWARN_RAM_TEMP_CRIT)),
            Metric::new("vrm_temp", "VRM", true, None, Some(PCWARN_VRM_TEMP_CRIT)),
        ];
        for metric in &mut metrics {
            for (limit, critical) in metric.limits.iter_mut().zip([false, true]) {
                if let Some(tenths) = saved(&limit_key(metric.key, critical)) {
                    *limit = (tenths >= 0).then_some(tenths as f32 / 10.0);
                }
            }
        }
        let average = saved("avg_ms").and_then(|v| u64::try_from(v).ok()).filter(|v| AVERAGE_MS.contains(v));
        Warnings { metrics, average_ms: average.unwrap_or(PCWARN_AVG_MS as u64), seq: 0, demo: None, ai_ms: None }
    }

    pub fn sample(&mut self, stats: &View, seq: u32, local_ai_busy: bool, now_ms: u64) {
        if seq == self.seq {
            return;
        }
        self.seq = seq;
        if local_ai_busy {
            self.ai_ms = Some(now_ms);
        }
        for metric in &mut self.metrics {
            let value = if metric.key == VRAM {
                let total = stats.num("gpu1_vramt");
                if total > 0.0 { stats.num("gpu1_vram") / total * 100.0 } else { f64::NAN }
            } else {
                stats.num(metric.key)
            };
            if !value.is_nan() {
                metric.samples.write((now_ms, value as f32));
            }
        }
    }

    pub fn saved_keys(&self) -> impl Iterator<Item = String> {
        let limits = self.metrics.iter().flat_map(|m| [false, true].map(|critical| limit_key(m.key, critical)));
        limits.chain(["avg_ms".into()])
    }

    pub fn average_ms(&self) -> u64 {
        self.average_ms
    }

    fn demo(&self, now_ms: u64) -> Option<bool> {
        self.demo.filter(|d| now_ms < d.0).map(|d| d.1)
    }

    fn ai_held(&self, now_ms: u64) -> bool {
        self.ai_ms.is_some_and(|t| now_ms.saturating_sub(t) < AI_HOLD_MS)
    }

    fn active(&self, stats_fresh: bool, now_ms: u64) -> impl Iterator<Item = (&'static str, Warning)> {
        let (demo, held) = (self.demo(now_ms), self.ai_held(now_ms));
        self.metrics.iter().zip(DEMO).filter_map(move |(metric, all)| {
            let value = match demo {
                Some(true) => Some(if metric.key == "ram_load" { 85.0 } else { 10.0 }),
                Some(false) => Some(all),
                None if !stats_fresh || held && metric.key.starts_with("gpu2_") => None,
                None => metric.average(self.average_ms, now_ms),
            };
            metric.judge(value).map(|warning| (metric.key, warning))
        })
    }

    pub fn level(&self, key: &str, stats_fresh: bool, now_ms: u64) -> Level {
        self.active(stats_fresh, now_ms).find(|w| w.0 == key).map_or(Level::None, |w| w.1.level)
    }

    pub fn list(&self, stats_fresh: bool, now_ms: u64) -> Vec<Warning> {
        let mut found: Vec<_> = self.active(stats_fresh, now_ms).map(|w| w.1).collect();
        found.sort_by_key(|w| core::cmp::Reverse(w.level));
        found
    }

    fn show(&self, stats_fresh: bool, now_ms: u64) -> Vec<String> {
        let demo = if self.demo(now_ms).is_some() { ", demo on" } else { "" };
        let muted = if self.ai_held(now_ms) { ", gpu2 muted (local AI)" } else { "" };
        let mut lines = vec![format!("pcwarn: {} ms average{demo}{muted}", self.average_ms)];
        lines.extend(self.metrics.iter().map(|m| {
            let now = m.average(self.average_ms, now_ms).map_or("nan".into(), |v| format!("{v:.1}"));
            let unit = if m.temp { 'C' } else { '%' };
            format!("  {:<14} now {now:>6} {unit} | high {}, crit {}", m.key, limit_text(m.limits[0]), limit_text(m.limits[1]))
        }));
        lines.push(format!(
            "pcwarn: {} active | pcwarn set <metric> <high|crit> <value|off|default> | avg <ms> | reset | demo [one] | off",
            self.list(stats_fresh, now_ms).len()
        ));
        lines
    }

    pub fn command(&mut self, args: &str, stats_fresh: bool, now_ms: u64) -> (Vec<String>, Option<Save>) {
        let mut words = args.split_ascii_whitespace();
        let words = [(); 4].map(|()| words.next());
        let (line, save) = match words {
            [Some("demo"), what, ..] => {
                let one = what == Some("one");
                self.demo = Some((now_ms + DEMO_MS, one));
                (format!("pcwarn: demo ({}) for 60 s", if one { "RAM high only" } else { "every warning" }), None)
            }
            [Some("off"), ..] => {
                self.demo = None;
                ("pcwarn: demo off".into(), None)
            }
            [Some("avg"), ms, ..] => match ms.and_then(|ms| ms.parse().ok()).filter(|ms| AVERAGE_MS.contains(ms)) {
                Some(ms) => {
                    self.average_ms = ms;
                    (format!("pcwarn: {ms} ms average"), Some(Save::Set("avg_ms".into(), ms as i32)))
                }
                None => (format!("pcwarn: avg takes {}-{} ms", AVERAGE_MS.start(), AVERAGE_MS.end()), None),
            },
            [Some("reset"), ..] => {
                self.metrics.iter_mut().for_each(|m| m.limits = m.defaults);
                self.average_ms = PCWARN_AVG_MS as u64;
                ("pcwarn: defaults back".into(), Some(Save::EraseAll))
            }
            [Some("set"), Some(key), Some(which), Some(value)] => self.set(key, which, value),
            _ => return (self.show(stats_fresh, now_ms), None),
        };
        (vec![line], save)
    }

    fn set(&mut self, key: &str, which: &str, value: &str) -> (String, Option<Save>) {
        let metric = self.metrics.iter_mut().find(|m| m.key == key);
        let (Some(metric), "high" | "crit") = (metric, which) else {
            return ("pcwarn: usage pcwarn set <metric> <high|crit> <value|off|default> (metrics: see pcwarn)".into(), None);
        };
        let critical = which == "crit";
        let name = limit_key(key, critical);
        let (limit, save) = match value {
            "default" => (metric.defaults[usize::from(critical)], Save::Erase(name)),
            "off" => (None, Save::Set(name, -1)),
            _ => match value.parse().ok().filter(|v: &f32| *v > 0.0 && *v <= 150.0) {
                Some(v) => (Some(v), Save::Set(name, libm::roundf(v * 10.0) as i32)),
                None => return ("pcwarn: value 0-150, off or default".into(), None),
            },
        };
        metric.limits[usize::from(critical)] = limit;
        (format!("pcwarn: {key} {which} = {}", limit_text(limit)), Some(save))
    }
}

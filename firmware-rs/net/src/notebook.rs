//! The assistant's memory: notes.md about the owner and the PC, in the board's flash.

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

const FACTS: &str = "## Facts";
const LOG: &str = "## Log";
const NEW: &str = "# Notes\n\n## Owner\n\n## PC\n\n## System\n\n## Facts\n\n## Log\n";

pub struct Notebook(String);

impl Default for Notebook {
    fn default() -> Self {
        Self(NEW.into())
    }
}

/// Where a new line of this part goes. A missing part is added.
fn end_of(lines: &mut Vec<String>, head: &str) -> usize {
    let Some(at) = lines.iter().position(|l| l == head) else {
        // before the parts that grow, so that the text above them stays cached at Claude
        let at = lines.iter().position(|l| l == FACTS || l == LOG).filter(|_| head != LOG).unwrap_or(lines.len());
        lines.splice(at..at, [head.into(), String::new()]);
        return at + 1;
    };
    let next = lines[at + 1..].iter().position(|l| l.starts_with("## ")).map_or(lines.len(), |n| at + 1 + n);
    (at + 1..next).rev().find(|&i| !lines[i].trim().is_empty()).map_or(at + 1, |i| i + 1)
}

impl Notebook {
    pub fn load(text: String) -> Self {
        if text.is_empty() { Self::default() } else { Self(text) }
    }

    pub fn text(&self) -> &str {
        &self.0
    }

    /// `fact` and `log` are Claude's; the owner may also add to `owner`, `pc` and `system` and `remove` any line. False: nothing changed.
    pub fn change(&mut self, kind: &str, note: &str, when: &str, limit: usize) -> bool {
        let mut lines: Vec<String> = self.0.lines().map(str::to_string).collect();
        let line = if kind == "log" { format!("- {when} {note}") } else { format!("- {note}") };
        let head = match kind {
            "fact" => FACTS,
            "log" => LOG,
            "pc" => "## PC",
            "system" => "## System",
            "owner" => "## Owner",
            "drop" | "remove" => {
                let Some(at) = lines.iter().position(|l| *l == line) else { return false };
                // Claude may only take back a fact
                if kind == "drop" && lines[..at].iter().rfind(|l| l.starts_with("## ")).is_none_or(|l| l != FACTS) {
                    return false;
                }
                lines.remove(at);
                self.0 = lines.join("\n") + "\n";
                return true;
            }
            _ => return false,
        };
        if lines.contains(&line) {
            return false;
        }
        let at = end_of(&mut lines, head);
        lines.insert(at, line);
        self.0 = lines.join("\n") + "\n";
        self.trim(limit);
        true
    }

    /// Over the limit the oldest log lines go, then the oldest facts, a tenth at once: each cut breaks Claude's prompt cache.
    fn trim(&mut self, limit: usize) {
        if self.0.len() <= limit {
            return;
        }
        let (mut size, goal) = (self.0.len(), limit - limit / 10);
        let mut lines: Vec<&str> = self.0.lines().collect();
        for head in [LOG, FACTS] {
            let Some(from) = lines.iter().position(|l| *l == head).map(|at| at + 1) else { continue };
            let count = lines[from..].iter().take_while(|l| !l.starts_with("## ")).take_while(|l| {
                let over = size > goal;
                size -= if over { l.len() + 1 } else { 0 };
                over
            });
            let count = count.count();
            lines.drain(from..from + count);
        }
        self.0 = lines.join("\n") + "\n";
    }
}

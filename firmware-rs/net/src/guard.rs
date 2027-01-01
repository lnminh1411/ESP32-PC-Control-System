//! Keeps adult content and slurs out of what goes to Claude. The word list and the rule about minors come from
//! ContentGuard (local-llm-stack). Its second step, a local model that judges each hit, cannot run here, so everyday and
//! mild words were taken out of the list and every remaining hit hides the whole text. Titles without a listed word are
//! then judged by a small network (`guard_net.rs`).

use crate::{clip, guard_net};
use alloc::{collections::BTreeMap, string::String, vec::Vec};
use core::cell::RefCell;
use serde_json::Value;

/// One term per line in byte order: lower case, words separated by one space.
const TERMS: &str = include_str!("guard_terms.txt");
/// Bad inside any word too: site and app names.
const STEMS: [&str; 2] = ["hentai", "porn"];
/// From here on a title counts as adult: 0.3 % of normal test titles came this high, and 89 % of adult ones.
const NET_LIMIT: i32 = 19_901;
/// Shorter titles say too little.
const NET_LETTERS: usize = 8;
const KNOWN_TITLES: usize = 1500;
const LEARN_AT_ONCE: usize = 6;
const HIDDEN: &str = "(hidden)";
const MINORS: [&str; 20] = [
    "child", "children", "kid", "kids", "minor", "minors", "underage", "preteen", "toddler", "schoolgirl", "schoolgirls", "schoolboy", "teen", "teens",
    "girl", "girls", "boy", "boys", "yo", "old",
];

pub struct Guard {
    words: Vec<&'static str>,
    phrases: Vec<&'static str>,
    /// Verdicts by hash of the title: the network takes a few ms each.
    known: RefCell<BTreeMap<u64, bool>>,
}

fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

fn unleet(c: char) -> char {
    match c {
        '@' | '4' => 'a',
        '3' => 'e',
        '1' => 'i',
        '0' => 'o',
        '$' | '5' => 's',
        '7' => 't',
        c => c,
    }
}

impl Default for Guard {
    fn default() -> Self {
        let (phrases, words) = TERMS.lines().partition(|t| t.contains(' '));
        Self { words, phrases, known: RefCell::default() }
    }
}

impl Guard {
    fn is_term(&self, word: &str) -> bool {
        STEMS.iter().any(|s| word.contains(s)) || self.words.binary_search(&word).is_ok()
    }

    pub fn is_unfit(&self, text: &str) -> bool {
        let text: String = text.chars().flat_map(char::to_lowercase).collect();
        let mut spaced = String::from(" ");
        let (mut minor, mut sexy) = (false, false);
        for word in text.split(|c: char| !(c.is_alphanumeric() || c == '@' || c == '$')).filter(|w| !w.is_empty()) {
            if self.is_term(word) {
                return true;
            }
            minor |= MINORS.contains(&word);
            sexy |= word == "sexy";
            if !word.chars().any(char::is_alphabetic) {
                spaced.push_str(word);
                spaced.push(' ');
                continue;
            }
            let plain: String = word.chars().map(unleet).collect();
            for part in plain.split(|c: char| !c.is_alphabetic()).filter(|p| !p.is_empty()) {
                if self.is_term(part) {
                    return true;
                }
                spaced.push_str(part);
                spaced.push(' ');
            }
        }
        minor && sexy || self.phrases.iter().any(|p| spaced.match_indices(p).any(|(at, _)| spaced[..at].ends_with(' ') && spaced[at + p.len()..].starts_with(' ')))
    }

    /// A song or window title: the words first, then the network.
    pub fn is_bad_title(&self, title: &str) -> bool {
        let id = hash(title);
        if let Some(&bad) = self.known.borrow().get(&id) {
            return bad;
        }
        let bad = self.is_unfit(title) || title.chars().count() >= NET_LETTERS && guard_net::score(title) > NET_LIMIT;
        let mut known = self.known.borrow_mut();
        if known.len() >= KNOWN_TITLES {
            known.clear();
        }
        known.insert(id, bad);
        bad
    }

    /// Judges a few titles ahead, so that a question need not wait for hundreds of them.
    pub fn learn<'a>(&self, titles: impl Iterator<Item = &'a str>) {
        for title in titles.filter(|t| !self.known.borrow().contains_key(&hash(t))).take(LEARN_AT_ONCE) {
            self.is_bad_title(title);
        }
    }

    /// Takes the titles out of the text, also where a longer one was cut.
    fn without(text: &mut String, titles: &[&str], hidden: &mut usize) {
        for title in titles {
            for part in [*title, clip(title, 80), clip(title, 60)] {
                if text.contains(part) {
                    *text = text.replace(part, HIDDEN);
                    *hidden += 1;
                }
            }
        }
    }

    /// Lists in one text are separated by "; ": only the bad entries go.
    fn clean(&self, text: &mut String, hidden: &mut usize) {
        if !self.is_unfit(text) {
            return;
        }
        let parts: Vec<&str> = text.split("; ").map(|part| if self.is_unfit(part) { HIDDEN } else { part }).collect();
        *hidden += 1;
        *text = if parts.contains(&HIDDEN) { parts.join("; ") } else { HIDDEN.into() };
    }

    /// Hides `titles` and bad words in a text for Discord, a push or the log, a line at a time.
    pub fn tidy(&self, text: &mut String, titles: &[&str]) {
        Self::without(text, titles, &mut 0);
        if self.is_unfit(text) {
            let lines: Vec<&str> = text.split('\n').map(|line| if self.is_unfit(line) { HIDDEN } else { line }).collect();
            *text = lines.join("\n");
        }
    }

    /// Hides every bad text in the question, and `titles` wherever they stand. Returns how many there were.
    pub fn filter(&self, value: &mut Value, titles: &[&str]) -> usize {
        let mut hidden = 0;
        match value {
            Value::String(text) => {
                Self::without(text, titles, &mut hidden);
                self.clean(text, &mut hidden);
            }
            Value::Array(list) => hidden = list.iter_mut().map(|v| self.filter(v, titles)).sum(),
            Value::Object(map) => hidden = map.iter_mut().map(|(_, v)| self.filter(v, titles)).sum(),
            _ => {}
        }
        hidden
    }

    /// The notes without their bad lines, and how many those were.
    pub fn lines(&self, text: &str) -> (String, usize) {
        let mut hidden = 0;
        let keep = |line: &&str| {
            let unfit = self.is_unfit(line);
            hidden += usize::from(unfit);
            !unfit
        };
        let kept: String = text.split_inclusive('\n').filter(keep).collect();
        (kept, hidden)
    }
}

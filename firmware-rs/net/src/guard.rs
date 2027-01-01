//! Keeps adult content and slurs out of what goes to Claude. The word list and the rule about minors come from
//! ContentGuard (local-llm-stack). Its second step, a local model that judges each hit, cannot run here, so everyday and
//! mild words were taken out of the list and every remaining hit hides the whole text.

use alloc::{string::String, vec::Vec};
use serde_json::Value;

/// One term per line in byte order: lower case, words separated by one space.
const TERMS: &str = include_str!("guard_terms.txt");
/// Bad inside any word too: site and app names.
const STEMS: [&str; 2] = ["hentai", "porn"];
const HIDDEN: &str = "(hidden)";
const MINORS: [&str; 20] = [
    "child", "children", "kid", "kids", "minor", "minors", "underage", "preteen", "toddler", "schoolgirl", "schoolgirls", "schoolboy", "teen", "teens",
    "girl", "girls", "boy", "boys", "yo", "old",
];

pub struct Guard {
    words: Vec<&'static str>,
    phrases: Vec<&'static str>,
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
        Self { words, phrases }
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

    /// Lists in one text are separated by "; ": only the bad entries go.
    fn clean(&self, text: &mut String, hidden: &mut usize) {
        if !self.is_unfit(text) {
            return;
        }
        let parts: Vec<&str> = text.split("; ").map(|part| if self.is_unfit(part) { HIDDEN } else { part }).collect();
        *hidden += 1;
        *text = if parts.contains(&HIDDEN) { parts.join("; ") } else { HIDDEN.into() };
    }

    /// Hides every bad text in the question. Returns how many there were.
    pub fn filter(&self, value: &mut Value) -> usize {
        let mut hidden = 0;
        match value {
            Value::String(text) => self.clean(text, &mut hidden),
            Value::Array(list) => hidden = list.iter_mut().map(|v| self.filter(v)).sum(),
            Value::Object(map) => hidden = map.iter_mut().map(|(_, v)| self.filter(v)).sum(),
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

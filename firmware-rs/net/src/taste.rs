//! Checks a message before it goes out. The persona asks for the same things, but a small model forgets; this does not.
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Subjects with several names. One that came up in the last `REST` messages has to rest.
const GROUPS: [(&str, &[&str]); 5] = [
    (CARDS, &["rtx", "3050", "rx", "6600", "gpu", "gpus", "vram"]),
    (LOAD, &["cpu", "ram", "load", "core", "cores", "fan", "fans"]),
    (WEATHER, &["weather", "rain", "rainy", "raining", "cloud", "clouds", "cloudy", "sunny", "sky", "outside", "umbrella"]),
    (MUSIC, &["song", "songs", "music", "playlist", "track", "tune", "chorus", "spotify", "vocaloid", "listening"]),
    (ABSENCE, &["chair", "desk", "away", "nobody", "empty"]),
];
pub const CARDS: &str = "the graphics cards";
pub const LOAD: &str = "the load of the PC";
pub const WEATHER: &str = "the weather";
pub const MUSIC: &str = "music";
pub const ABSENCE: &str = "the desk and the empty chair";
const REST: usize = 3;
/// Any other word is worn out when it was in `WORN` of the last `RECENT` messages.
const RECENT: usize = 4;
const WORN: usize = 2;
/// Long enough to be a subject, without the plural s.
const WORD: usize = 4;
/// Say nothing about the subject.
const COMMON: &str = " also away back been both come cool cold cozy cute days does done down each easy else even ever feel full gets give \
    goes gone good half hard have here high hope hour into just keep know last left like long look love made make more most much need next \
    nice okay only over paws said same says some soft stay such sure tail take tell than that them then they this time tiny very wait want \
    warm week well were what when will with yeah your about after again almost already always another anyway around because before being board comfy could doing entire \
    evening every everything finally first friday giving going great happy having honestly hours instead keeping later little looking lovely \
    maybe might minutes monday morning never night nothing other perfect please proud purring quiet quite rather really right running \
    saturday screens should since small something still straight sunday sweet there these things think third those three through thursday \
    today together tonight tuesday under until watching wednesday where which while whole without working would yours yourself ";

fn stem(word: &str) -> &str {
    word.strip_suffix('s').unwrap_or(word)
}

fn subjects(text: &str) -> BTreeSet<String> {
    let text = text.to_lowercase();
    let words = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    words
        .filter_map(|word| {
            if let Some((group, _)) = GROUPS.iter().find(|(_, names)| names.contains(&word)) {
                return Some(group.to_string());
            }
            let common = COMMON.contains(&format!(" {word} ")) || word.parse::<u32>().is_ok();
            (stem(word).chars().count() >= WORD && !common).then(|| stem(word).to_string())
        })
        .collect()
}

/// "Minh, ..." or "Honestly, ...": a name or an opener, not a subject.
fn opener(text: &str) -> Option<String> {
    let (word, _) = text.split_once(',')?;
    word.chars().all(char::is_alphanumeric).then(|| stem(&word.to_lowercase()).into())
}

/// What the next message should leave alone. `said` has the newest message last.
pub fn worn<'a>(said: impl DoubleEndedIterator<Item = &'a String> + Clone) -> Vec<String> {
    let recent: Vec<_> = said.clone().rev().take(RECENT).map(|t| subjects(t)).collect();
    let openers: Vec<String> = said.filter_map(|t| opener(t)).collect();
    let all: BTreeSet<&String> = recent.iter().flatten().filter(|s| !openers.contains(s)).collect();
    let is_group = |subject: &str| GROUPS.iter().any(|g| g.0 == subject);
    let is_worn = |subject: &String| {
        if is_group(subject) { recent.iter().take(REST).any(|m| m.contains(subject)) } else { recent.iter().filter(|m| m.contains(subject)).count() >= WORN }
    };
    all.into_iter().filter(|s| is_worn(s)).cloned().collect()
}

/// Why `text` should not go out, if there is a reason. News may be about a worn subject.
pub fn fault<'a>(text: &str, said: impl DoubleEndedIterator<Item = &'a String> + Clone, news: bool) -> Option<String> {
    if text.contains(['?', '？']) {
        return Some("it asks something, and you cannot hear an answer".into());
    }
    let new = subjects(text);
    let same = |old: &&String| {
        let old = subjects(old);
        let shared = new.intersection(&old).count();
        shared >= 3 && shared * 2 >= new.len().min(old.len())
    };
    if let Some(old) = said.clone().rev().find(same) {
        return Some(format!("it repeats \"{old}\""));
    }
    if news {
        return None;
    }
    let tired: Vec<String> = worn(said).into_iter().filter(|s| new.contains(s)).collect();
    (!tired.is_empty()).then(|| format!("it is about {} again", tired.join(", ")))
}

fn is_nya(word: &str) -> bool {
    let bare = word.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    bare.strip_prefix("ny").is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c == 'a'))
}

/// True when the next message may hold a "nya": one in three to five, `random` picks which.
pub fn nya_due<'a>(said: impl DoubleEndedIterator<Item = &'a String>, random: u32) -> bool {
    !said.rev().take(2 + random as usize % 3).any(|text| text.split_whitespace().any(is_nya))
}

/// For the board's own bot, which is not NyAIka: no "nya" and no emoji of hers.
pub fn plain(text: &str) -> String {
    const HERS: [char; 5] = ['✨', '💖', '💻', '🚀', '🐾'];
    without_nya(&text.replace(HERS, ""))
}

/// The text without its "nya"s; the end of a sentence stays one.
pub fn without_nya(text: &str) -> String {
    let mut kept: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        if !is_nya(word) {
            kept.push(word.into());
            continue;
        }
        let Some(last) = kept.last_mut() else { continue };
        let end = word.chars().rev().find(|c| ".!".contains(*c)).unwrap_or(if word.ends_with('~') { '.' } else { ',' });
        if last.ends_with(',') {
            last.pop();
        }
        if last.ends_with(char::is_alphanumeric) {
            last.push(end);
        }
    }
    kept.join(" ")
}

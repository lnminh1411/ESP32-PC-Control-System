//! Turns the #define lines of settings.h into Rust constants. That file holds secrets: no value is ever printed.

use std::{collections::BTreeMap, env, fs, path::Path};

fn defines(path: &Path) -> BTreeMap<String, String> {
    println!("cargo::rerun-if-changed={}", path.display());
    let text = fs::read_to_string(path).unwrap_or_else(|_| panic!("{} is not readable", path.display()));
    let mut found = BTreeMap::new();
    for line in text.replace("\r", "").replace("\\\n", " ").lines() {
        let Some((key, value)) = line.trim_start().strip_prefix("#define ").and_then(|l| l.trim_start().split_once(char::is_whitespace)) else {
            continue;
        };
        if !key.starts_with("HOST_") && !key.contains('(') {
            found.entry(key.to_string()).or_insert_with(|| without_comment(value).trim().to_string());
        }
    }
    found
}

fn without_comment(value: &str) -> &str {
    let (mut quoted, mut escaped) = (false, false);
    for (i, c) in value.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '/' if !quoted && value[i..].starts_with("//") => return &value[..i],
            _ => {}
        }
    }
    value
}

fn split(list: &str) -> Vec<&str> {
    let (mut parts, mut depth, mut quoted, mut escaped, mut from) = (Vec::new(), 0, false, false, 0);
    for (i, c) in list.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '{' | '(' if !quoted => depth += 1,
            '}' | ')' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                parts.push(list[from..i].trim());
                from = i + 1;
            }
            _ => {}
        }
    }
    parts.push(list[from..].trim());
    parts.retain(|p| !p.is_empty());
    parts
}

fn constant(value: &str) -> Option<(String, String)> {
    let inner = value.strip_prefix('{').and_then(|v| v.strip_suffix('}'));
    let parts = split(value);
    if parts.len() > 1 || inner.is_some() {
        let parts = if parts.len() > 1 { parts } else { split(inner?) };
        let items: Vec<_> = parts.iter().map(|p| constant(p)).collect::<Option<_>>()?;
        let kind = &items.first()?.0;
        if items.iter().any(|i| i.0 != *kind) {
            return None;
        }
        let values: Vec<_> = items.iter().map(|i| i.1.as_str()).collect();
        return Some((format!("[{kind}; {}]", items.len()), format!("[{}]", values.join(", "))));
    }
    if value.starts_with('"') {
        return Some(("&str".into(), value.into()));
    }
    if value == "true" || value == "false" {
        return Some(("bool".into(), value.into()));
    }
    let number = value.trim_end_matches(['f', 'F']);
    if number.contains('.') && number.parse::<f32>().is_ok() {
        return Some(("f32".into(), format!("{number}_f32")));
    }
    if value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && value.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return Some(("&str".into(), format!("{value:?}")));
    }
    let whole = value.trim_end_matches(['u', 'U', 'l', 'L']);
    if whole.parse::<u32>().is_ok_and(|n| n > i32::MAX as u32) {
        return Some(("u32".into(), whole.into()));
    }
    let plain = whole.starts_with("0x") || whole.chars().all(|c| c.is_ascii_digit() || " ()*+-".contains(c));
    (plain && !whole.is_empty()).then(|| ("i32".into(), whole.into()))
}

fn main() {
    let folder = Path::new("../../firmware/main");
    let mut values = defines(&folder.join("settings_or_example.h"));
    let mut example = values.clone();
    example.extend(defines(&folder.join("settings_example.h")));
    let own = folder.join("settings.h");
    if env::var_os("CARGO_FEATURE_OWN").is_some() && own.is_file() {
        values.extend(defines(&own));
    } else {
        values = example.clone();
    }
    let mut out = String::new();
    for (key, value) in &values {
        let Some((kind, mut value)) = constant(value) else { panic!("{key} has a form this script does not know") };
        let known = example.get(key).and_then(|v| constant(v)).map(|c| c.0);
        let kind = match known.as_deref() {
            Some("f32") if kind == "i32" => {
                value = format!("({value}) as f32");
                "f32".into()
            }
            Some(k) if !k.starts_with('[') && k != kind => panic!("{key} has another type than in settings_example.h"),
            _ => kind,
        };
        out += &format!("pub const {key}: {kind} = {value};\n");
    }
    fs::write(Path::new(&env::var("OUT_DIR").unwrap()).join("settings.rs"), out).unwrap();
}

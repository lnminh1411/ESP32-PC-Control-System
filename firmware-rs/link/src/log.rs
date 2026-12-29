//! What every log line goes through before it leaves the board: length, line end, secrets.

use alloc::string::String;

const LINE_MAX: usize = 255;
const MARKS: [&str; 6] = ["appid=", "apikey=", "api_key=", "token=", "key=", "/webhooks/"];

pub fn clean(mut line: String) -> String {
    for mark in MARKS {
        if let Some(at) = line.find(mark) {
            line.truncate(at + mark.len());
            line.truncate(line.floor_char_boundary(LINE_MAX - "<redacted>".len()));
            line.push_str("<redacted>");
        }
    }
    line.truncate(line.floor_char_boundary(LINE_MAX));
    line.truncate(line.trim_end_matches(['\r', '\n']).len());
    line
}

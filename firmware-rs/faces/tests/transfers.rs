//! Broken transfers from the PC.

use faces::{cover::Cover, textimg::TextImages};

#[test]
fn a_broken_transfer_says_so() {
    let _why = testwhy::why!(
        "Rust port 2026-12-29: broken cover and text-image transfers vanished without a word, and these lines found 536bc3f and 9fb4405; both report a line"
    );
    let (mut cover, mut images) = (Cover::default(), TextImages::default());
    let mut art = |line: &str| cover.line(line);
    assert_eq!(art("@a begin 7 72 96 444"), None);
    assert_eq!(art("@a d AAAA"), None);
    assert_eq!(art("@a end 7 1").as_deref(), Some("art: 7 incomplete (3 bytes, crc ff41d912 vs 00000001)"));
    assert_eq!(art("@a begin 8 72 96 444"), None);
    assert_eq!(art("@a d A*AA").as_deref(), Some("art: bad chunk, dropping 8"));
    assert_eq!(art("@a d AAAA"), None, "told once for each transfer");

    let mut text = |line: &str| images.line(line, 0);
    assert_eq!(text("@x begin 7 16 0 4 2 1"), None);
    assert_eq!(text("@x d AAAA"), None);
    assert_eq!(text("@x end 7 ff41d912").as_deref(), Some("textimg: 7 incomplete (3 of 4 bytes)"));
    assert_eq!(text("@x begin 8 16 0 4 2 1"), None);
    assert_eq!(text("@x d AAAAAAAA").as_deref(), Some("textimg: bad chunk, dropping 8"));
}

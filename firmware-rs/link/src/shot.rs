//! A panel screenshot as base64 lines for the CDC console; scripts/panel_shot.py turns them into a PNG.

use alloc::{format, string::String, vec::Vec};

use base64::{Engine, engine::general_purpose::STANDARD};

const CHUNK_PIXELS: usize = 384;

pub fn lines(panel: usize, w: usize, h: usize, wire: &[u16]) -> impl Iterator<Item = String> {
    let data = wire.chunks(CHUNK_PIXELS).map(|pixels| {
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_ne_bytes()).collect();
        format!("SHOT d {}\n", STANDARD.encode(bytes))
    });
    core::iter::once(format!("SHOT begin {panel} {w} {h}\n")).chain(data).chain(core::iter::once("SHOT end\n".into()))
}

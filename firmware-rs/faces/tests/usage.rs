//! The usage screen against a capture of the C++ firmware.

use std::{collections::HashMap, fs::File, io::BufReader};

use faces::{Clock, Cyclone, Face, Faces, Rain, Scene, Stats, pc, screens::Presence};
use gfx::Canvas;

struct Fixed(HashMap<&'static str, f64>, HashMap<&'static str, &'static str>);
impl Stats for Fixed {
    fn num(&self, key: &str) -> f64 {
        *self.0.get(key).unwrap_or(&f64::NAN)
    }
    fn text(&self, key: &str) -> &str {
        self.1.get(key).copied().unwrap_or_default()
    }
}

#[test]
fn matches_the_cpp_screen() {
    let _why = testwhy::why!("verified: usage_cpp.png is the usage screen of the C++ firmware (panel_shot.py, 2026-12-28); the Rust face replaces it and must give the same pixels");
    let unix = 1_798_468_499;
    let after = |days: i64, h: i64, m: i64, s: i64| (unix + ((days * 24 + h) * 60 + m) * 60 + s) as f64;
    let stats = Fixed(
        HashMap::from([
            ("claude.s_pct", 2.0), ("claude.w_pct", 38.0),
            ("claude.s_reset_ts", after(0, 4, 55, 1)), ("claude.w_reset_ts", after(1, 6, 25, 1)),
            ("agy1.flash_5h_pct", 79.7), ("agy1.flash_wk_pct", 95.0),
            ("agy1.flash_5h_reset_ts", after(0, 3, 57, 24)), ("agy1.flash_wk_reset_ts", after(6, 22, 33, 24)),
            ("ai.requests", 0.0), ("ai.errors", 0.0),
        ]),
        HashMap::from([("claude.plan", "Claude Max"), ("agy1.plan", "Pro"), ("ai.phase_name", "asleep")]),
    );
    let scene = Scene {
        now_ms: 10_000,
        stats: &stats,
        seq: 1,
        clock: Some(Clock { unix, offset_s: 7 * 3600 }),
        presence: Presence { pc_on: true, ..Default::default() },
        going_age_ms: 0,
        warnings: &[],
        warn_average_ms: 2000,
        levels: Default::default(),
        weather: None,
        rain: &Rain::default(),
        cyclone: &Cyclone::default(),
    };
    let cfg = pc::Config { gpu1_label: "", gpu2_label: "", drive_label: "", drive_warn_pct: 80.0, drive_bad_pct: 92.0 };
    let mut buf = vec![0u16; 240 * 320];
    Faces::new(cfg).draw(Face::Usage, &mut Canvas::new(&mut buf, 240, 320), &scene);

    let mut png = png::Decoder::new(BufReader::new(File::open("tests/usage_cpp.png").unwrap())).read_info().unwrap();
    let mut want = vec![0; png.output_buffer_size().unwrap()];
    png.next_frame(&mut want).unwrap();
    let bytes = want.len() / buf.len();
    let wrong: Vec<_> = want
        .chunks(bytes)
        .zip(&buf)
        .enumerate()
        .filter(|(_, (px, got))| got.swap_bytes() != (px[0] as u16 >> 3) << 11 | (px[1] as u16 >> 2) << 5 | px[2] as u16 >> 3)
        .map(|(i, _)| (i % 240, i / 240))
        .collect();
    assert!(wrong.is_empty(), "{} pixels differ from the C++ screen; first {:?}", wrong.len(), &wrong[..wrong.len().min(12)]);
}

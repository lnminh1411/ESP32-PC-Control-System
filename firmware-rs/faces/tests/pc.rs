//! Screen 1 against a capture of the C++ firmware.

use std::{collections::HashMap, fs::File, io::BufReader};

use faces::{Stats, pc};
use gfx::Canvas;

struct Fixed(HashMap<&'static str, f64>);
impl Stats for Fixed {
    fn num(&self, key: &str) -> f64 {
        *self.0.get(key).unwrap_or(&f64::NAN)
    }
}

#[test]
fn matches_the_cpp_screen() {
    let _why = testwhy::why!("verified: pc_cpp.png is screen 1 of the C++ firmware (panel_shot.py, 2026-12-28); the Rust face replaces it and must give the same pixels");
    let st = Fixed(HashMap::from([
        ("uptime", 17894.0), ("cpu_load", 54.0), ("cpu_clock", 5290.0), ("cpu_temp", 48.0),
        ("ram_used", 35.3), ("ram_free", 28.2), ("ram_load", 55.6),
        ("gpu1_temp", 32.0), ("gpu1_clock", 64.0), ("gpu1_vram", 2020.0), ("gpu1_vramt", 8176.0),
        ("gpu2_temp", 27.0), ("gpu2_clock", 210.0), ("gpu2_vram", 430.0), ("gpu2_vramt", 6144.0),
        ("cpu_fan", 1301.0), ("sys_fan", 1110.0), ("gpu1_fan", 1479.0), ("gpu2_fan", 1616.0),
        ("c_used", 411.0), ("c_total", 920.0),
    ]));
    let cfg = pc::Config { gpu1_label: "RX 6600", gpu2_label: "RTX 3050", drive_label: "C:", drive_warn_pct: 80.0, drive_bad_pct: 92.0 };
    let mut buf = vec![0u16; 240 * 320];
    let mut cv = Canvas::new(&mut buf, 240, 320);
    pc::draw(&mut cv, &st, &cfg, Default::default(), [0.0, 18.0]);

    let mut png = png::Decoder::new(BufReader::new(File::open("tests/pc_cpp.png").unwrap())).read_info().unwrap();
    let mut want = vec![0; png.output_buffer_size().unwrap()];
    png.next_frame(&mut want).unwrap();
    let bytes = want.len() / (240 * 320);
    let mut wrong = Vec::new();
    for (i, px) in want.chunks(bytes).enumerate() {
        let c = cv.pixels()[i].swap_bytes();
        let got = [(c >> 11) as u8, (c >> 5 & 63) as u8, (c & 31) as u8];
        let want = [px[0] >> 3, px[1] >> 2, px[2] >> 3];
        if got != want {
            wrong.push((i % 240, i / 240, got, want));
        }
    }
    let rows: std::collections::BTreeMap<_, usize> = wrong.iter().fold(Default::default(), |mut m, w| { *m.entry(w.1).or_default() += 1; m });
    assert!(wrong.is_empty(), "{} pixels differ from the C++ screen; by row {rows:?}; first {:?}", wrong.len(), &wrong[..wrong.len().min(12)]);
}

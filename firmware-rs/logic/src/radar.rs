//! Rain falling now, read from RainViewer's newest radar tile around one place.

use alloc::{
    format,
    string::{String, ToString},
    vec,
};
use core::f64::consts::PI;

use serde_json::Value as Json;
use settings::*;

const TILE: u32 = 256;
pub(crate) const LIST_URL: &str = "https://api.rainviewer.com/public/weather-maps.json";

#[rustfmt::skip]
const COLOURS: [(i32, u32); 77] = [
    (-10, 0x636159), (-9, 0x66635a), (-8, 0x69665c), (-7, 0x6c685d), (-6, 0x6f6b5f), (-5, 0x726e61),
    (-4, 0x757062), (-3, 0x787364), (-2, 0x7c7565), (-1, 0x7f7867), (0, 0x827b69), (1, 0x857d6a),
    (2, 0x88806c), (3, 0x8b826d), (4, 0x8e856f), (5, 0x928871), (6, 0x9e9375), (7, 0xaa9e79),
    (8, 0xb6a97e), (9, 0xc2b482), (10, 0xcec087), (11, 0xd2c48b), (12, 0xd6c88f), (13, 0xdacc93),
    (14, 0xded097), (15, 0x88ddee), (16, 0x6cd1eb), (17, 0x51c5e8), (18, 0x36bae5), (19, 0x1baee2),
    (20, 0x00a3e0), (21, 0x009ad5), (22, 0x0091ca), (23, 0x0088bf), (24, 0x007fb4), (25, 0x0077aa),
    (26, 0x0070a3), (27, 0x00699c), (28, 0x006295), (29, 0x005b8e), (30, 0x005588), (31, 0x005180),
    (32, 0x004e78), (33, 0x004a70), (34, 0x004768), (35, 0xffee00), (36, 0xffe000), (37, 0xffd200),
    (38, 0xffc500), (39, 0xffb700), (40, 0xffaa00), (41, 0xff9f00), (42, 0xff9500), (43, 0xff8b00),
    (44, 0xff8100), (45, 0xff4400), (46, 0xf23600), (47, 0xe62800), (48, 0xd91b00), (49, 0xcd0d00),
    (50, 0xc10000), (51, 0xa80000), (52, 0x8f0000), (53, 0x760000), (54, 0x5d0000), (55, 0xffaaff),
    (56, 0xff9fff), (57, 0xff95ff), (58, 0xff8bff), (59, 0xff81ff), (60, 0xff77ff), (61, 0xff6cff),
    (62, 0xff62ff), (63, 0xff58ff), (64, 0xff4eff), (65, 0xffffff), (75, 0x00ff00),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Radar {
    pub(crate) fetched: u32,
    pub(crate) frame: u32,
    pub(crate) dbz_here: Option<i32>,
    pub(crate) pixels_here: u32,
    pub(crate) mmh_here: f32,
    pub(crate) near_km: Option<u32>,
}

impl Radar {
    pub(crate) fn raining_here(&self) -> bool {
        self.dbz_here.is_some() && self.pixels_here >= RADAR_HERE_MIN_PX as u32
    }

    pub(crate) fn echo_within(&self, km: u32) -> bool {
        self.near_km.is_some_and(|near| near <= km)
    }
}

fn dbz_of(rgba: [u8; 4]) -> Option<i32> {
    let [r, g, b, a] = rgba;
    let rgb = u32::from_be_bytes([0, r, g, b]);
    COLOURS.iter().find(|c| a > 0 && c.1 == rgb).map(|c| c.0).filter(|&dbz| dbz >= RADAR_RAIN_DBZ)
}

fn mmh(dbz: i32) -> f32 {
    libm::powf(libm::powf(10.0, dbz as f32 / 10.0) / 200.0, 1.0 / 1.6)
}

pub(crate) fn tile_url(list: &[u8], place: (f64, f64)) -> Option<(String, u32)> {
    let json: Json = serde_json::from_slice(list).ok()?;
    let last = json["radar"]["past"].as_array()?.last()?;
    let (host, path, frame) = (json["host"].as_str()?, last["path"].as_str()?, last["time"].as_f64()?);
    Some((format!("{host}{path}/{TILE}/7/{:.4}/{:.4}/2/0_0.png", place.0, place.1), frame as u32))
}

pub(crate) fn read_tile(png: &[u8], latitude: f64, frame: u32, now: u32) -> Result<Radar, String> {
    let header = minipng::decode_png_header(png).map_err(|e| e.to_string())?;
    if (header.width(), header.height()) != (TILE, TILE) {
        return Err(format!("tile is {}x{}", header.width(), header.height()));
    }
    let mut pixels = vec![0; header.required_bytes_rgba8bpc()];
    let mut image = minipng::decode_png(png, &mut pixels).map_err(|e| e.to_string())?;
    image.convert_to_rgba8bpc().map_err(|e| e.to_string())?;

    let km_per_pixel = 40_075.0 * libm::cos(latitude * PI / 180.0) / f64::from(128 * TILE);
    let here = (f64::from(RADAR_HERE_KM) / km_per_pixel + 0.5) as i32;
    let (mut dbz_here, mut pixels_here, mut nearest) = (None, 0, None);
    for (i, &rgba) in image.pixels().as_chunks::<4>().0.iter().enumerate() {
        let Some(dbz) = dbz_of(rgba) else { continue };
        let (dx, dy) = (i as i32 % TILE as i32 - 128, i as i32 / TILE as i32 - 128);
        let square = dx * dx + dy * dy;
        nearest = Some(nearest.map_or(square, |n: i32| n.min(square)));
        if square <= here * here {
            pixels_here += 1;
            dbz_here = dbz_here.max(Some(dbz));
        }
    }
    Ok(Radar {
        fetched: now,
        frame,
        dbz_here,
        pixels_here,
        mmh_here: dbz_here.map_or(0.0, mmh),
        near_km: nearest.map(|n| (libm::sqrt(n.into()) * km_per_pixel + 0.5) as u32),
    })
}

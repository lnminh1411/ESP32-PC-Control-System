//! Distances on the globe.

use core::f64::consts::PI;

pub(crate) const KM_PER_DEGREE: f64 = 111.139;

pub(crate) fn distance_km(a: (f64, f64), b: (f64, f64)) -> f64 {
    let rad = PI / 180.0;
    let (half_lat, half_lon) = ((b.0 - a.0) * rad / 2.0, (b.1 - a.1) * rad / 2.0);
    let (sin_lat, sin_lon) = (libm::sin(half_lat), libm::sin(half_lon));
    let h = sin_lat * sin_lat + libm::cos(a.0 * rad) * libm::cos(b.0 * rad) * sin_lon * sin_lon;
    2.0 * 6371.0 * libm::atan2(libm::sqrt(h), libm::sqrt(1.0 - h))
}

pub(crate) fn offset(place: (f64, f64), east_km: f64, north_km: f64) -> (f64, f64) {
    let mut cos_lat = libm::cos(place.0 * PI / 180.0);
    if cos_lat.abs() < 0.01 {
        cos_lat = 0.01;
    }
    let mut lon = place.1 + east_km / (KM_PER_DEGREE * cos_lat);
    while lon > 180.0 {
        lon -= 360.0;
    }
    while lon < -180.0 {
        lon += 360.0;
    }
    (place.0 + north_km / KM_PER_DEGREE, lon)
}

pub(crate) fn valid(place: (f64, f64)) -> bool {
    place.0.abs() <= 90.0 && place.1.abs() <= 180.0
}

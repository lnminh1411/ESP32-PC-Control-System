//! Tropical cyclones from GDACS: which are near, their tracks, and when one reaches home.

use alloc::{format, string::String, vec::Vec};

use settings::*;

use crate::{geo, time};

pub(crate) const MAX_STORMS: usize = 3;
const MAX_POINTS: usize = 64;
const MAX_AHEAD_S: i64 = 15 * 86400;
const FEATURE: &[u8] = b"{\"type\":\"Feature\"";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Candidate {
    pub(crate) event: u32,
    pub(crate) advisory: u32,
    pub(crate) name: String,
    pub(crate) wind_kmh: u32,
    pub(crate) km: f32,
}

#[derive(Clone, Debug, PartialEq)]
struct Point {
    time: u32,
    lat: f32,
    lon: f32,
    class: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Track {
    pub(crate) event: u32,
    pub(crate) advisory: u32,
    pub(crate) name: String,
    wind_kmh: u32,
    points: Vec<Point>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cyclone {
    pub tracked: bool,
    pub active: bool,
    pub super_typhoon: bool,
    pub tropical_storm: bool,
    pub name: String,
    pub arrives: u32,
    pub km: u32,
    pub closest_km: u32,
    pub wind_kmh: u32,
}

impl Cyclone {
    pub(crate) fn kind(&self) -> &'static str {
        if self.super_typhoon {
            "Super Typhoon"
        } else if self.tropical_storm {
            "Tropical Storm"
        } else {
            "Typhoon"
        }
    }
}

fn find(text: &[u8], needle: &[u8]) -> Option<usize> {
    let first = needle[0];
    let mut from = 0;
    loop {
        from += text.get(from..)?.iter().position(|&b| b == first)?;
        if text[from..].starts_with(needle) {
            return Some(from);
        }
        from += 1;
    }
}

fn after<'a>(text: &'a [u8], key: &str) -> Option<&'a [u8]> {
    find(text, key.as_bytes()).map(|at| &text[at + key.len()..])
}

fn leading_number(text: &[u8]) -> Option<(f64, &[u8])> {
    let end = text.iter().position(|b| !matches!(b, b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E')).unwrap_or(text.len());
    let number = core::str::from_utf8(&text[..end]).ok()?.parse().ok()?;
    Some((number, &text[end..]))
}

fn number(text: &[u8], key: &str) -> Option<f64> {
    leading_number(after(text, key)?).map(|n| n.0)
}

fn string(text: &[u8], key: &str) -> Option<String> {
    let rest = after(text, key)?;
    let end = rest.iter().position(|&b| b == b'"')?;
    Some(String::from_utf8_lossy(&rest[..end]).into_owned())
}

fn numbers<const N: usize>(mut text: &[u8]) -> Option<[f64; N]> {
    let mut found = [0.0; N];
    for value in &mut found {
        let start = text.iter().position(|b| !matches!(b, b',' | b'[' | b']' | b' '))?;
        (*value, text) = leading_number(&text[start..])?;
    }
    Some(found)
}

fn features(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = find(text, FEATURE).map_or(&[][..], |at| &text[at..]);
    core::iter::from_fn(move || {
        let end = find(rest.get(1..)?, FEATURE).map_or(rest.len(), |at| at + 1);
        let feature;
        (feature, rest) = rest.split_at(end);
        (!feature.is_empty()).then_some(feature)
    })
}

pub(crate) fn list_url(now: u32) -> String {
    let day = |t: i64| {
        let d = time::calendar(t);
        format!("{:04}-{:02}-{:02}", d.year, d.month, d.day)
    };
    let now = i64::from(now);
    format!(
        "https://www.gdacs.org/gdacsapi/api/events/geteventlist/SEARCH?eventlist=TC&fromDate={}&toDate={}",
        day(now - 10 * 86400),
        day(now + 86400)
    )
}

pub(crate) fn track_url(storm: &Candidate) -> String {
    format!("https://www.gdacs.org/gdacsapi/api/polygons/getgeometry?eventtype=TC&eventid={}&episodeid={}", storm.event, storm.advisory)
}

fn read_candidate(feature: &[u8], home: (f64, f64)) -> Option<Candidate> {
    let [lon, lat] = numbers(after(feature, "\"coordinates\":[")?)?;
    if string(feature, "\"iscurrent\":\"")? != "true" {
        return None;
    }
    let name = string(feature, "\"eventname\":\"")?;
    let wind = number(feature, "\"severity\":").filter(|&w| w > 0.0 && w < 600.0).unwrap_or(0.0);
    let km = geo::distance_km(home, (lat, lon)) as f32;
    (km <= CYCLONE_FETCH_KM).then_some(Candidate {
        event: number(feature, "\"eventid\":")? as u32,
        advisory: number(feature, "\"episodeid\":")? as u32,
        name: name.rsplit_once('-').filter(|(name, _)| !name.is_empty()).map_or(name.as_str(), |(name, _)| name).into(),
        wind_kmh: wind as u32,
        km,
    })
}

pub(crate) fn read_list(body: &[u8], home: (f64, f64)) -> Vec<Candidate> {
    let mut near: Vec<_> = features(body).filter_map(|f| read_candidate(f, home)).collect();
    near.sort_by(|a, b| a.km.total_cmp(&b.km));
    near.truncate(MAX_STORMS);
    near
}

fn read_point(feature: &[u8], now: i64) -> Option<Point> {
    let key = string(feature, "\"key\":\"").filter(|k| k.len() == 8 && k.bytes().all(|b| b.is_ascii_digit()))?;
    let part = |at: usize| key[at..at + 2].parse::<u32>().unwrap_or(0);
    let (month, day, hour, minute) = (part(0), part(2), part(4), part(6));
    let [west, south, east, north] = numbers(after(feature, "\"bbox\":[")?)?;
    let (lat, lon) = ((south + north) / 2.0, (west + east) / 2.0);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || !geo::valid((lat, lon)) {
        return None;
    }
    let today = time::calendar(now);
    let year = today.year - i32::from(month > today.month + 6) + i32::from(month + 6 < today.month);
    let time = time::days_from_civil(year, month, day) * 86400 + i64::from(hour * 3600 + minute * 60);
    (time <= now + MAX_AHEAD_S).then_some(Point { time: time as u32, lat: lat as f32, lon: lon as f32, class: String::new() })
}

struct Segment {
    from: (f32, f32),
    to: (f32, f32),
    class: String,
}

fn read_segment(feature: &[u8]) -> Option<Segment> {
    let [lon1, lat1, lon2, lat2] = numbers(after(feature, "\"coordinates\":[[")?)?;
    let class = string(feature, "\"polygonlabel\":\"")?;
    Some(Segment { from: (lon1 as f32, lat1 as f32), to: (lon2 as f32, lat2 as f32), class: class.chars().take(3).collect() })
}

pub(crate) fn read_track(body: &[u8], storm: &Candidate, now: u32) -> Option<Track> {
    let (mut points, mut segments) = (Vec::new(), Vec::new());
    for feature in features(body) {
        let class = string(feature, "\"Class\":\"").unwrap_or_default();
        if class.starts_with("Point_Polygon_Point_") && points.len() < MAX_POINTS {
            points.extend(read_point(feature, now.into()));
        } else if class.starts_with("Line_Line_") && segments.len() < MAX_POINTS {
            segments.extend(read_segment(feature));
        }
    }
    points.sort_by_key(|p| p.time);
    for point in &mut points {
        let near = |(lon, lat): (f32, f32)| (lon - point.lon).abs() < 0.15 && (lat - point.lat).abs() < 0.15;
        let ends = segments.iter().find(|s| near(s.to)).filter(|s| !s.class.is_empty());
        if let Some(segment) = ends.or_else(|| segments.iter().find(|s| near(s.from))) {
            point.class.clone_from(&segment.class);
        }
    }
    (!points.is_empty()).then(|| Track {
        event: storm.event,
        advisory: storm.advisory,
        name: storm.name.clone(),
        wind_kmh: storm.wind_kmh,
        points,
    })
}

fn is_typhoon(class: &str) -> bool {
    class.starts_with('H') || class == "TY" || class == "STY" || matches!(class.as_bytes(), [b'C', b'1'..=b'5', ..])
}

impl Track {
    fn km_at(&self, time: u32, home: (f64, f64)) -> f32 {
        let next = self.points.partition_point(|p| p.time < time);
        let (lat, lon) = match (next.checked_sub(1).map(|i| &self.points[i]), self.points.get(next)) {
            (Some(a), Some(b)) => {
                let part = (time - a.time) as f32 / (b.time - a.time) as f32;
                (a.lat + part * (b.lat - a.lat), a.lon + part * (b.lon - a.lon))
            }
            (Some(p), None) | (None, Some(p)) => (p.lat, p.lon),
            (None, None) => return f32::INFINITY,
        };
        geo::distance_km(home, (lat.into(), lon.into())) as f32
    }

    pub(crate) fn judge(&self, home: (f64, f64), now: u32) -> Cyclone {
        let (Some(first), Some(last)) = (self.points.first(), self.points.last()) else { return Cyclone::default() };
        let stale = now > last.time + 12 * 3600;
        let km = self.km_at(now, home);
        let in_range = !stale && km <= CYCLONE_HOME_KM;
        let (mut closest, mut closest_time, mut arrives) = (km, now, 0);
        if !stale {
            for time in (now.max(first.time)..=last.time).step_by(900) {
                let km = self.km_at(time, home);
                if km < closest {
                    (closest, closest_time) = (km, time);
                }
                if arrives == 0 && km <= CYCLONE_HOME_KM {
                    arrives = time;
                }
            }
        }
        let when = if in_range { now } else if arrives > 0 { arrives } else { closest_time };
        let class = self.points.iter().min_by_key(|p| p.time.abs_diff(when)).map_or("", |p| &p.class);
        let typhoon = if class.is_empty() { self.wind_kmh >= 118 } else { is_typhoon(class) };
        let storm = typhoon || if class.is_empty() { self.wind_kmh >= 63 } else { class == "TS" || class == "STS" };
        Cyclone {
            tracked: storm && (in_range || arrives > 0),
            active: storm && in_range,
            super_typhoon: typhoon && (class == "STY" || self.wind_kmh >= 184),
            tropical_storm: storm && !typhoon,
            name: self.name.clone(),
            arrives: if in_range { 0 } else { arrives },
            km: km as u32,
            closest_km: closest as u32,
            wind_kmh: self.wind_kmh,
        }
    }
}

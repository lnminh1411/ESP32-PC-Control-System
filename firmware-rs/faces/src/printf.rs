//! The C printf float conversions that layout files and the metrics list use.

use alloc::{format, string::String};

pub fn valid(format: &str) -> bool {
    let mut conversions = 0;
    let mut rest = format;
    while let Some(at) = rest.find('%') {
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix('%') {
            rest = after;
            continue;
        }
        if Spec::read(&mut rest).is_none() {
            return false;
        }
        conversions += 1;
    }
    conversions == 1
}

pub fn float(format: &str, value: f64) -> String {
    let mut out = String::new();
    let mut rest = format;
    while let Some(at) = rest.find('%') {
        out += &rest[..at];
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix('%') {
            out.push('%');
            rest = after;
        } else if let Some(spec) = Spec::read(&mut rest) {
            out += &spec.write(value);
        }
    }
    out + rest
}

const MAX: usize = 64;

struct Spec {
    left: bool,
    plus: bool,
    space: bool,
    point: bool,
    zero: bool,
    width: usize,
    precision: Option<usize>,
    kind: u8,
}

impl Spec {
    fn read(rest: &mut &str) -> Option<Spec> {
        let flags = rest.len() - rest.trim_start_matches(['-', '+', ' ', '#', '0']).len();
        let (flags, after) = rest.split_at(flags);
        let number = |s: &mut &str| {
            let digits = s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let (n, after) = s.split_at(digits);
            *s = after;
            if n.is_empty() { 0 } else { n.parse().unwrap_or(MAX).min(MAX) }
        };
        *rest = after;
        let width = number(rest);
        let mut precision = None;
        if let Some(after) = rest.strip_prefix('.') {
            *rest = after;
            precision = Some(number(rest));
        }
        let kind = *rest.as_bytes().first().filter(|k| b"fFeEgG".contains(k))?;
        *rest = &rest[1..];
        let has = |c| flags.contains(c);
        Some(Spec { left: has('-'), plus: has('+'), space: has(' '), point: has('#'), zero: has('0'), width, precision, kind })
    }

    fn write(&self, value: f64) -> String {
        let size = value.abs();
        let precision = self.precision.unwrap_or(6);
        let mut digits = if !size.is_finite() {
            String::from(if size.is_nan() { "nan" } else { "inf" })
        } else {
            match self.kind | 0x20 {
                b'f' => self.fixed(size, precision),
                b'e' => self.scientific(size, precision),
                _ => self.shortest(size, precision.max(1)),
            }
        };
        if self.kind.is_ascii_uppercase() {
            digits.make_ascii_uppercase();
        }
        let sign = match () {
            _ if value.is_sign_negative() && !value.is_nan() => "-",
            _ if self.plus => "+",
            _ if self.space => " ",
            _ => "",
        };
        let pad = self.width.saturating_sub(sign.len() + digits.len());
        match () {
            _ if self.left => format!("{sign}{digits}{:pad$}", ""),
            _ if self.zero && size.is_finite() => format!("{sign}{:0<pad$}{digits}", ""),
            _ => format!("{:pad$}{sign}{digits}", ""),
        }
    }

    fn fixed(&self, size: f64, precision: usize) -> String {
        let point = if self.point && precision == 0 { "." } else { "" };
        format!("{size:.precision$}{point}")
    }

    fn scientific(&self, size: f64, precision: usize) -> String {
        let text = format!("{size:.precision$e}");
        let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let point = if self.point && precision == 0 { "." } else { "" };
        let exponent: i32 = exponent.parse().unwrap_or(0);
        format!("{mantissa}{point}e{}{:02}", if exponent < 0 { '-' } else { '+' }, exponent.abs())
    }

    fn shortest(&self, size: f64, precision: usize) -> String {
        let rounded = format!("{size:.*e}", precision - 1);
        let exponent: i32 = rounded.split_once('e').and_then(|(_, e)| e.parse().ok()).unwrap_or(0);
        let trim = |s: &str| String::from(if self.point || !s.contains('.') { s } else { s.trim_end_matches('0').trim_end_matches('.') });
        if (-4..precision as i32).contains(&exponent) {
            return trim(&self.fixed(size, (precision as i32 - 1 - exponent) as usize));
        }
        let text = self.scientific(size, precision - 1);
        let (mantissa, tail) = text.split_once('e').unwrap_or((&text, "+00"));
        trim(mantissa) + "e" + tail
    }
}

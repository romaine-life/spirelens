//! Go's time text: Duration's String and Round, and the RFC 3339 layouts spirelens-db writes.

use chrono::{DateTime, Local, Offset, TimeZone, Utc};

pub const NS: i64 = 1;
pub const MS: i64 = 1_000_000;
pub const SECOND: i64 = 1_000_000_000;

/// time.Duration.Round.
pub fn round(d: i64, m: i64) -> i64 {
    if m <= 0 {
        return d;
    }
    let less_than_half = |x: i64, y: i64| (x as u64).wrapping_add(x as u64) < y as u64;
    let mut r = d % m;
    if d < 0 {
        r = -r;
        if less_than_half(r, m) {
            return d + r;
        }
        let d1 = d - m + r;
        if d1 < d {
            return d1;
        }
        return i64::MIN;
    }
    if less_than_half(r, m) {
        return d - r;
    }
    let d1 = d + m - r;
    if d1 > d {
        return d1;
    }
    i64::MAX
}

fn frac(v: u64, prec: u32) -> (String, u64) {
    let mut digits = Vec::new();
    let mut v = v;
    let mut print = false;
    for _ in 0..prec {
        let digit = v % 10;
        print = print || digit != 0;
        if print {
            digits.push((b'0' + digit as u8) as char);
        }
        v /= 10;
    }
    let mut s = String::new();
    if print {
        s.push('.');
        s.extend(digits.iter().rev());
    }
    (s, v)
}

/// time.Duration.String.
pub fn duration_string(d: i64) -> String {
    let neg = d < 0;
    let mut u = d.unsigned_abs();
    let mut out;
    if u < SECOND as u64 {
        if u == 0 {
            return "0s".to_string();
        }
        let (unit, prec) = if u < 1_000 {
            ("ns", 0)
        } else if u < 1_000_000 {
            ("\u{b5}s", 3)
        } else {
            ("ms", 6)
        };
        let (f, rest) = frac(u, prec);
        out = format!("{rest}{f}{unit}");
    } else {
        let (f, rest) = frac(u, 9);
        u = rest;
        out = format!("{}{f}s", u % 60);
        u /= 60;
        if u > 0 {
            out = format!("{}m{out}", u % 60);
            u /= 60;
            if u > 0 {
                out = format!("{u}h{out}");
            }
        }
    }
    if neg {
        out.insert(0, '-');
    }
    out
}

/// time.RFC3339 of a time in its zone: "Z" for UTC, else the offset.
pub fn rfc3339(t: &DateTime<Local>) -> String {
    let offset = t.offset().fix().local_minus_utc();
    if offset == 0 {
        t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    } else {
        t.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
    }
}

/// time.Now().Format(time.RFC3339).
pub fn now_local_rfc3339() -> String {
    rfc3339(&Local::now())
}

/// time.Now().UTC().Format("2006-01-02T15:04:05Z").
pub fn now_utc() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// time.Unix(sec, 0).UTC().Format(time.RFC3339).
pub fn unix_to_iso(sec: i64) -> String {
    match Utc.timestamp_opt(sec, 0).single() {
        Some(t) => t.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        None => String::new(),
    }
}

/// time.Unix(sec, 0).Local().Format("2006-01-02").
pub fn local_date(sec: i64) -> String {
    match Local.timestamp_opt(sec, 0).single() {
        Some(t) => t.format("%Y-%m-%d").to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_print_as_go_prints_them() {
        assert_eq!(duration_string(round(1_234_567_890, MS)), "1.235s");
        assert_eq!(
            duration_string(round(3 * SECOND + 250 * MS, 100 * MS)),
            "3.3s"
        );
        assert_eq!(duration_string(0), "0s");
        assert_eq!(duration_string(251 * MS), "251ms");
        assert_eq!(duration_string(1_500), "1.5\u{b5}s");
        assert_eq!(duration_string(999), "999ns");
        assert_eq!(duration_string(61 * SECOND), "1m1s");
        assert_eq!(duration_string(3_723 * SECOND + 500 * MS), "1h2m3.5s");
        assert_eq!(duration_string(-2 * SECOND), "-2s");
        assert_eq!(
            duration_string(round(10_532_000_000 + 400_000, MS)),
            "10.532s"
        );
    }
}

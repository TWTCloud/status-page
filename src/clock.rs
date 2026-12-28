//! UTC conversions on Unix seconds. A few civil-calendar functions suffice;
//! no date crate is needed for RFC 3339, UTC days and X.509 validity.

use std::time::{SystemTime, UNIX_EPOCH};

pub const DAY: i64 = 86_400;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// Howard Hinnant's days_from_civil / civil_from_days, proleptic Gregorian.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

pub fn from_fields(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Option<i64> {
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    Some(days_from_civil(year, month, day) * DAY + (hour * 3600 + minute * 60 + second) as i64)
}

pub fn day_start(t: i64) -> i64 {
    t - t.rem_euclid(DAY)
}

pub fn date(t: i64) -> String {
    let (y, m, d) = civil_from_days(t.div_euclid(DAY));
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn stamp(t: i64) -> String {
    let s = t.rem_euclid(DAY);
    format!("{}T{:02}:{:02}:{:02}Z", date(t), s / 3600, s % 3600 / 60, s % 60)
}

/// For a reader: to the minute, with the zone in words.
pub fn utc_minute(t: i64) -> String {
    let s = t.rem_euclid(DAY);
    format!("{} {:02}:{:02} UTC", date(t), s / 3600, s % 3600 / 60)
}

fn number(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn date_time(text: &str, separators: &[u8]) -> Option<i64> {
    let b = text.as_bytes();
    if b.len() != 19 || b[4] != b'-' || b[7] != b'-' || !separators.contains(&b[10]) || b[13] != b':' || b[16] != b':' {
        return None;
    }
    from_fields(
        number(&text[0..4])? as i64,
        number(&text[5..7])?,
        number(&text[8..10])?,
        number(&text[11..13])?,
        number(&text[14..16])?,
        number(&text[17..19])?,
    )
}

/// Strict form written by this program: `YYYY-MM-DDTHH:MM:SSZ`.
pub fn parse_stamp(text: &str) -> Option<i64> {
    date_time(text.strip_suffix('Z')?, b"T")
}

/// Uptime Kuma heartbeat times: `YYYY-MM-DD[ T]HH:MM:SS[.fff][Z|±HH:MM]`,
/// naive values being UTC (same reading as the former Python collector).
pub fn parse_lenient(text: &str) -> Option<i64> {
    if text.len() < 19 || !text.is_char_boundary(19) {
        return None;
    }
    let base = date_time(&text[..19], b"T ")?;
    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || digits > 9 {
            return None;
        }
        rest = &fraction[digits..];
    }
    let offset = match rest {
        "" | "Z" => 0,
        _ if rest.len() == 6 && rest.as_bytes()[3] == b':' => {
            let sign = match rest.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let (h, m) = (number(&rest[1..3])?, number(&rest[4..6])?);
            if h > 23 || m > 59 {
                return None;
            }
            sign * (h * 3600 + m * 60) as i64
        }
        _ => return None,
    };
    Some(base - offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_day_boundaries() {
        let t = parse_stamp("2026-12-31T23:59:59Z").unwrap();
        assert_eq!(stamp(t), "2026-12-31T23:59:59Z");
        assert_eq!(date(t + 1), "2027-01-01");
        assert_eq!(day_start(t + 1), t + 1);
        assert_eq!(
            stamp(parse_stamp("2028-02-29T00:00:00Z").unwrap()),
            "2028-02-29T00:00:00Z"
        );
        assert_eq!(parse_stamp("2027-02-29T00:00:00Z"), None);
        assert_eq!(parse_stamp("2026-12-31T23:59:59"), None);
        assert_eq!(stamp(0), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn kuma_forms() {
        let utc = parse_stamp("2026-12-11T10:00:00Z").unwrap();
        assert_eq!(parse_lenient("2026-12-11 10:00:00.123"), Some(utc));
        assert_eq!(parse_lenient("2026-12-11T10:00:00Z"), Some(utc));
        assert_eq!(parse_lenient("2026-12-11T11:00:00+01:00"), Some(utc));
        assert_eq!(parse_lenient("2026-12-11T10:00:00.Z"), None);
        assert_eq!(parse_lenient("2026-12-11T10:00:00 junk"), None);
        assert_eq!(parse_lenient("2026-12-11é10:00:00"), None);
    }
}

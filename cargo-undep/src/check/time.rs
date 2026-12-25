//! Minimal UTC time helpers built only on `std::time`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Whole seconds since the Unix epoch, or `None` for timestamps before it.
pub(crate) fn unix_seconds(time: SystemTime) -> Option<i64> {
    let duration = time.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(duration.as_secs()).ok()
}

/// Whole seconds elapsed from `earlier` to `later`, clamped to zero when
/// `later` precedes `earlier`.
pub(crate) fn elapsed_secs(later: SystemTime, earlier: SystemTime) -> i64 {
    later
        .duration_since(earlier)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Parse an RFC 3339 timestamp into a UTC `SystemTime`.
///
/// Fractional seconds are truncated. The accepted shape is
/// `YYYY-MM-DDTHH:MM:SS[.fraction](Z|±HH:MM)`, which covers crates.io
/// metadata timestamps.
pub(crate) fn parse_rfc3339(text: &str) -> Option<SystemTime> {
    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return None;
    }

    let year = parse_digits(&bytes[0..4])?;
    expect(bytes, 4, b'-')?;
    let month = parse_digits(&bytes[5..7])?;
    expect(bytes, 7, b'-')?;
    let day = parse_digits(&bytes[8..10])?;
    if !matches!(bytes.get(10), Some(b'T' | b't' | b' ')) {
        return None;
    }
    let hour = parse_digits(&bytes[11..13])?;
    expect(bytes, 13, b':')?;
    let minute = parse_digits(&bytes[14..16])?;
    expect(bytes, 16, b':')?;
    let second = parse_digits(&bytes[17..19])?;

    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }

    let mut index = 19;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == start {
            return None;
        }
    }

    let offset_seconds = match bytes.get(index) {
        Some(b'Z' | b'z') => {
            index += 1;
            0
        }
        Some(sign @ (b'+' | b'-')) => {
            if bytes.len() != index + 6 {
                return None;
            }
            expect(bytes, index + 3, b':')?;
            let offset_hour = parse_digits(&bytes[index + 1..index + 3])?;
            let offset_minute = parse_digits(&bytes[index + 4..index + 6])?;
            if offset_hour > 23 || offset_minute > 59 {
                return None;
            }
            let seconds = offset_hour * 3_600 + offset_minute * 60;
            index += 6;
            if *sign == b'-' { -seconds } else { seconds }
        }
        _ => return None,
    };
    if index != bytes.len() {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let seconds = days
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)?
        .checked_sub(offset_seconds)?;
    if seconds >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    }
}

fn parse_digits(bytes: &[u8]) -> Option<i64> {
    if bytes.is_empty() {
        return None;
    }
    let mut value = 0i64;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(i64::from(byte - b'0'))?;
    }
    Some(value)
}

fn expect(bytes: &[u8], index: usize, expected: u8) -> Option<()> {
    (bytes.get(index) == Some(&expected)).then_some(())
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(text: &str) -> i64 {
        unix_seconds(parse_rfc3339(text).unwrap()).unwrap()
    }

    #[test]
    fn parses_utc_offsets_and_fractional_seconds() {
        assert_eq!(secs("1970-01-01T00:00:00Z"), 0);
        assert_eq!(
            secs("2024-01-01T00:00:00.123456Z"),
            secs("2024-01-01T00:00:00Z")
        );
        assert_eq!(
            secs("2024-01-01T08:00:00+08:00"),
            secs("2024-01-01T00:00:00Z")
        );
        assert_eq!(
            secs("2023-12-31T19:00:00-05:00"),
            secs("2024-01-01T00:00:00Z")
        );
        assert_eq!(
            secs("2024-03-01T00:00:00Z") - secs("2024-02-28T00:00:00Z"),
            2 * 86_400
        );
        assert_eq!(
            secs("2025-03-01T00:00:00Z") - secs("2025-02-28T00:00:00Z"),
            86_400
        );
    }

    #[test]
    fn rejects_invalid_timestamps() {
        assert!(parse_rfc3339("").is_none());
        assert!(parse_rfc3339("2024-13-01T00:00:00Z").is_none());
        assert!(parse_rfc3339("2023-02-29T00:00:00Z").is_none());
        assert!(parse_rfc3339("2024-01-01T00:00:00").is_none());
        assert!(parse_rfc3339("2024-01-01T00:00:00.Z").is_none());
        assert!(parse_rfc3339("2024-01-01T00:00:00+24:00").is_none());
        assert!(parse_rfc3339("2024-01-01T00:00:00Zjunk").is_none());
    }
}

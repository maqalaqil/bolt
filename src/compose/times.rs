//! Points in time, as the engine and the command line write them.
use super::units;
use anyhow::{Context, Result};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DAY: i64 = 86_400;

/// Days from 1970-01-01, after Howard Hinnant's days_from_civil.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

/// Seconds and nanoseconds of an RFC 3339 time. A date alone and a time
/// without a zone count as UTC.
pub(super) fn parse(text: &str) -> Option<(i64, u32)> {
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let digits = text.get(range)?;
        digits.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
        digits.parse().ok()
    };
    let mark = |at: usize, set: &[u8]| text.as_bytes().get(at).is_some_and(|b| set.contains(b));
    if !(mark(4, b"-") && mark(7, b"-")) {
        return None;
    }
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let start = days(year, month, day) * DAY;
    if text.len() == 10 {
        return Some((start, 0));
    }
    if !(mark(10, b"Tt ") && mark(13, b":") && mark(16, b":")) {
        return None;
    }
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut rest = &text[19..];
    let mut nanos = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if !(1..=9).contains(&digits) {
            return None;
        }
        nanos = format!("{:0<9}", &fraction[..digits]).parse().ok()?;
        rest = &fraction[digits..];
    }
    let offset = match rest.as_bytes() {
        [] | [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let part = |range: std::ops::Range<usize>| rest.get(range)?.parse::<i64>().ok();
            let seconds = part(1..3)? * 3600 + part(4..6)? * 60;
            if *sign == b'-' {
                -seconds
            } else {
                seconds
            }
        }
        _ => return None,
    };
    let seconds = start + hour * 3600 + minute * 60 + second - offset;
    Some((seconds, nanos))
}

/// UTC in RFC 3339 form.
pub(super) fn show(nanos: u64) -> String {
    let (seconds, nanos) = ((nanos / 1_000_000_000) as i64, nanos % 1_000_000_000);
    let (day, second) = (seconds / DAY, seconds % DAY);
    // The inverse of `days`, also after Howard Hinnant.
    let shifted = day + 719_468;
    let (era, of_era) = (shifted / 146_097, shifted % 146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let part = (5 * of_year + 2) / 153;
    let date = of_year - (153 * part + 2) / 5 + 1;
    let month = if part < 10 { part + 3 } else { part - 9 };
    let year = year + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{date:02}T{:02}:{:02}:{:02}.{nanos:09}Z",
        second / 3600,
        second / 60 % 60,
        second % 60
    )
}

pub(super) fn now() -> Duration {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default()
}

/// The engine wants Unix time. People also write dates and `10m`.
pub(super) fn instant(text: &str) -> Result<String> {
    let plain = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let (seconds, nanos) = text.split_once('.').unwrap_or((text, "0"));
    if plain(seconds) && plain(nanos) {
        return Ok(text.to_owned());
    }
    if let Some((seconds, nanos)) = parse(text) {
        return Ok(format!("{seconds}.{nanos:09}"));
    }
    let ago = units::duration(text)
        .with_context(|| format!("expected a time or a duration, not {text:?}"))?;
    let at = now().saturating_sub(ago);
    Ok(format!("{}.{:09}", at.as_secs(), at.subsec_nanos()))
}

/// A rough age in Docker's words.
pub(super) fn age(seconds: i64) -> String {
    let (minutes, hours) = (seconds / 60, (seconds + 1800) / 3600);
    match seconds {
        ..1 => "Less than a second".into(),
        1 => "1 second".into(),
        2..60 => format!("{seconds} seconds"),
        60..120 => "About a minute".into(),
        _ if minutes < 60 => format!("{minutes} minutes"),
        _ if hours == 1 => "About an hour".into(),
        _ if hours < 48 => format!("{hours} hours"),
        _ if hours < 24 * 14 => format!("{} days", hours / 24),
        _ if hours < 24 * 60 => format!("{} weeks", hours / 24 / 7),
        _ if hours < 24 * 365 * 2 => format!("{} months", hours / 24 / 30),
        _ => format!("{} years", hours / 24 / 365),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_become_unix_time() {
        for (text, expected) in [
            ("1970-01-01", (0, 0)),
            ("2024-02-29T12:30:05Z", (1_709_209_805, 0)),
            ("2024-02-29T14:30:05.25+02:00", (1_709_209_805, 250_000_000)),
            ("2000-03-01 00:00:00", (951_868_800, 0)),
            ("0001-01-01T00:00:00Z", (-62_135_596_800, 0)),
        ] {
            assert_eq!(parse(text), Some(expected), "{text}");
        }
        for text in [
            "",
            "2024",
            "2024-13-01",
            "2024-01-01T25:00:00Z",
            "2024-01-01T00:00:00+x",
            "é024-01-01",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
        assert_eq!(instant("12.5").unwrap(), "12.5");
        assert_eq!(instant("1970-01-02").unwrap(), "86400.000000000");
        assert!(instant("10m").is_ok());
        assert!(instant("soon").is_err());
        for seconds in [0, 951_868_799, 951_868_800, 1_709_209_805, 4_102_444_799] {
            let text = show(seconds * 1_000_000_000 + 7);
            assert_eq!(parse(&text), Some((seconds as i64, 7)), "{text}");
        }
        assert_eq!(age(0), "Less than a second");
        assert_eq!(age(61), "About a minute");
        assert_eq!(age(7200), "2 hours");
    }
}

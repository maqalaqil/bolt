//! Scalar notations in Compose files: sizes, durations, booleans and shell
//! command lines. Results use the same spelling as `docker compose config`.
use anyhow::{bail, ensure, Context, Result};
use std::time::Duration;

/// Return bytes for a size such as 64m, 1.5GiB or "10 mb".
pub(super) fn bytes(text: &str) -> Result<u64> {
    let invalid = || format!("invalid size {text:?}");
    let end = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let unit = text[end..].trim().to_ascii_lowercase();
    let scale = match unit.trim_end_matches('b').trim_end_matches('i') {
        "" if matches!(unit.as_str(), "" | "b") => 1u64,
        "k" => 1 << 10,
        "m" => 1 << 20,
        "g" => 1 << 30,
        "t" => 1 << 40,
        "p" => 1 << 50,
        _ => bail!(invalid()),
    };
    if let Ok(whole) = text[..end].parse::<u64>() {
        return whole.checked_mul(scale).with_context(invalid);
    }
    let value = text[..end].parse::<f64>().ok().with_context(invalid)? * scale as f64;
    ensure!(value < u64::MAX as f64, invalid());
    Ok(value as u64)
}

/// Parse a Go duration with the additional day and week units.
pub(super) fn duration(text: &str) -> Result<Duration> {
    let invalid = || format!("invalid duration {text:?}. Use units such as 1m30s");
    if text == "0" {
        return Ok(Duration::ZERO);
    }
    ensure!(!text.is_empty() && text.len() <= 64, invalid());
    let mut rest = text;
    let mut total = 0f64;
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .with_context(invalid)?;
        let value: f64 = rest[..end].parse().ok().with_context(invalid)?;
        rest = &rest[end..];
        let (nanos, unit) = [
            ("ns", 1.),
            ("us", 1e3),
            ("µs", 1e3),
            ("ms", 1e6),
            ("s", 1e9),
            ("m", 60e9),
            ("h", 3600e9),
            ("d", 86400e9),
            ("w", 604800e9),
        ]
        .into_iter()
        .find_map(|(unit, nanos)| rest.starts_with(unit).then_some((nanos, unit)))
        .with_context(invalid)?;
        total += value * nanos;
        rest = &rest[unit.len()..];
    }
    ensure!(total <= i64::MAX as f64, invalid());
    Ok(Duration::from_nanos(total.round() as u64))
}

/// Format a duration like Go, for example 1m30s, 1.5s or 100ms.
pub(super) fn show_duration(value: Duration) -> String {
    let fraction = |whole: u64, part: u64, width: usize| {
        if part == 0 {
            return whole.to_string();
        }
        let digits = format!("{part:0width$}");
        format!("{whole}.{}", digits.trim_end_matches('0'))
    };
    let nanos = value.as_nanos() as u64;
    match nanos {
        0 => "0s".into(),
        1..1_000 => format!("{nanos}ns"),
        1_000..1_000_000 => format!("{}µs", fraction(nanos / 1_000, nanos % 1_000, 3)),
        1_000_000..1_000_000_000 => {
            format!("{}ms", fraction(nanos / 1_000_000, nanos % 1_000_000, 6))
        }
        _ => {
            let seconds = value.as_secs();
            let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
            let mut out = String::new();
            if hours > 0 {
                out += &format!("{hours}h");
            }
            if hours > 0 || minutes > 0 {
                out += &format!("{minutes}m");
            }
            out + &fraction(seconds % 60, value.subsec_nanos().into(), 9) + "s"
        }
    }
}

pub(super) fn boolean(text: &str) -> Option<bool> {
    match text.to_ascii_lowercase().as_str() {
        "true" | "yes" | "y" | "on" => Some(true),
        "false" | "no" | "n" | "off" => Some(false),
        _ => None,
    }
}

/// Format a YAML float as Go does, so 3.10 becomes 3.1 and 1e6 becomes 1e+06.
pub(super) fn float(value: f64) -> String {
    if value == 0. {
        return "0".into();
    }
    let scientific = format!("{value:e}");
    let (digits, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if !(-4..6).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{digits}e{sign}{:02}", exponent.abs());
    }
    value.to_string()
}

/// Split a command line into words. Like Docker Compose, stop at an unquoted
/// shell operator. The second result reports that text after it was dropped.
pub(super) fn words(text: &str) -> Result<(Vec<String>, bool)> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => word.get_or_insert_default().push(c),
            (_, '\\') => {
                let next = chars.next().context("command ends with a backslash")?;
                word.get_or_insert_default().push(next);
            }
            (Some(_), _) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, ' ' | '\t' | '\r' | '\n') => words.extend(word.take()),
            (None, ';' | '&' | '|' | '<' | '>') => {
                words.extend(word.take());
                return Ok((words, true));
            }
            (None, _) => word.get_or_insert_default().push(c),
        }
    }
    ensure!(quote.is_none(), "command has an unterminated quote");
    words.extend(word);
    Ok((words, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_use_binary_multiples() {
        for (text, expected) in [
            ("10", 10),
            ("1gb", 1 << 30),
            ("1.5g", 3 << 29),
            ("10 mb", 10 << 20),
            ("1GiB", 1 << 30),
            ("64M", 64 << 20),
            ("5b", 5),
            ("1t", 1 << 40),
        ] {
            assert_eq!(bytes(text).unwrap(), expected, "{text}");
        }
        for bad in ["", "abc", "-1", "1x", "1.2.3m", "99999999999p", "m", "1ib"] {
            assert!(bytes(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn durations_round_trip_in_go_notation() {
        for (text, expected) in [
            ("90s", "1m30s"),
            ("1d", "24h0m0s"),
            ("100us", "100µs"),
            ("1h30m", "1h30m0s"),
            ("1.5h", "1h30m0s"),
            ("1.5s", "1.5s"),
            ("2500ms", "2.5s"),
            ("1.25ms", "1.25ms"),
            ("0", "0s"),
            ("0s", "0s"),
        ] {
            let value = duration(text).unwrap();
            assert_eq!(show_duration(value), expected, "{text}");
            assert_eq!(duration(expected).unwrap(), value);
        }
        for bad in ["", "10", "s", "-1s", "1 s", "1.2.3s", "999999w", "1x"] {
            assert!(duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn floats_print_like_go() {
        for (value, expected) in [
            (3.10, "3.1"),
            (1.0, "1"),
            (0.5, "0.5"),
            (1e6, "1e+06"),
            (0.00001, "1e-05"),
            (-2.5, "-2.5"),
        ] {
            assert_eq!(float(value), expected);
        }
    }

    #[test]
    fn command_lines_split_like_docker_compose() {
        let split = |text| words(text).unwrap();
        for (text, expected) in [
            ("a \"b c\" d", &["a", "b c", "d"][..]),
            ("a 'b'\n c", &["a", "b", "c"]),
            ("a\\ b", &["a b"]),
            ("a ''", &["a", ""]),
            ("a #b", &["a", "#b"]),
            ("sh -c \"x 'y' && z\"", &["sh", "-c", "x 'y' && z"]),
            (" ", &[]),
        ] {
            assert_eq!(
                split(text),
                (expected.iter().map(|s| s.to_string()).collect(), false)
            );
        }
        assert_eq!(split("a b && c"), (vec!["a".into(), "b".into()], true));
        assert!(words("\"unfinished").is_err());
        assert!(words("a\\").is_err());
    }
}

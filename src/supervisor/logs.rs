//! Native log snapshots use the bounded, merged byte history of each service.
use super::{request, send};
use anyhow::{ensure, Context, Result};
use std::{ffi::OsString, iter::Peekable, path::Path, time::Duration};

const TAIL_USAGE: &str = "expected --tail in whole lines from 0 to 262144";

pub(super) fn count(value: &str) -> Result<usize> {
    ensure!(value.bytes().all(|b| b.is_ascii_digit()), TAIL_USAGE);
    let n: usize = value.parse().context(TAIL_USAGE)?;
    // Even if every byte in the 256 KiB history is a newline, it cannot
    // contain more than this many lines. Never allocate based on user input.
    ensure!(n <= 256 * 1024, TAIL_USAGE);
    Ok(n)
}

pub(super) fn tail_option(
    args: &mut Peekable<impl Iterator<Item = OsString>>,
) -> Result<Option<usize>> {
    match args.peek().and_then(|arg| arg.to_str()) {
        Some("--tail") => {
            args.next();
            let arg = args.next().context(TAIL_USAGE)?;
            Ok(Some(count(arg.to_str().context(TAIL_USAGE)?)?))
        }
        Some(flag) if flag.starts_with("--tail=") => {
            let n = count(&flag["--tail=".len()..])?;
            args.next();
            Ok(Some(n))
        }
        _ => Ok(None),
    }
}

pub fn compose_logs(
    base: &Path,
    key: &str,
    mut args: Peekable<impl Iterator<Item = OsString>>,
) -> Result<i32> {
    let tail = tail_option(&mut args)?;
    let usage = "usage: bolt compose logs [--tail N] [SERVICE]";
    let service = args.next();
    let name = match &service {
        Some(value) => {
            let name = value.to_str().context(usage)?;
            crate::mounts::validate_name(name).context(usage)?;
            name
        }
        None => "",
    };
    ensure!(args.next().is_none(), usage);
    snapshot(base, key, name, None, tail)
}

pub(super) fn snapshot(
    base: &Path,
    key: &str,
    name: &str,
    id: Option<&str>,
    tail: Option<usize>,
) -> Result<i32> {
    // Older supervisors reject nonempty logs-id options and filters with a
    // colon. Never fall back to an unguarded or unbounded request.
    let header = match (id, tail) {
        (Some(id), Some(n)) => format!("logs-id {id}:tail={n}"),
        (Some(id), None) => format!("logs-id {id}:"),
        (None, Some(n)) => format!("logs-tail {name}:tail={n}"),
        (None, None) => return request(base, key, "logs", Some(name)),
    };
    send(base, key, &header, Duration::ZERO)
}

pub(super) fn last_lines(data: &[u8], n: usize) -> &[u8] {
    if n == 0 {
        return &[];
    }
    // A trailing newline terminates a line. An unterminated final fragment
    // also counts, and bytes (including CR, NUL and non-UTF-8) stay intact.
    let body = data.strip_suffix(b"\n").unwrap_or(data);
    let start = body
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, b)| **b == b'\n')
        .nth(n - 1)
        .map_or(0, |(i, _)| i + 1);
    &data[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_counts_empty_binary_and_incomplete_lines() {
        assert_eq!(last_lines(b"", 1), b"");
        assert_eq!(last_lines(b"abc", 0), b"");
        assert_eq!(last_lines(b"abc", 1), b"abc");
        assert_eq!(last_lines(b"a\n\n", 1), b"\n");
        assert_eq!(last_lines(b"\n\n", 2), b"\n\n");
        assert_eq!(last_lines(b"a\nb\r\n", 1), b"b\r\n");
        assert_eq!(last_lines(b"a\nb\n\xff\0", 2), b"b\n\xff\0");
        assert_eq!(last_lines(b"a\nb\n", 262144), b"a\nb\n");
    }

    #[test]
    fn tail_limits_are_checked_on_both_sides_of_the_socket() {
        for bad in [
            "",
            "-1",
            "+1",
            " 3",
            "3.0",
            "all",
            "262145",
            "18446744073709551616",
        ] {
            assert!(count(bad).is_err(), "{bad:?}");
        }
        assert_eq!(count("0").unwrap(), 0);
        assert_eq!(count("262144").unwrap(), 262144);
    }
}

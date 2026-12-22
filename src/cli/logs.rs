//! Read a bounded snapshot by immutable API ID, never by container name.
use super::{
    args::{Args, Opt},
    list,
};
use crate::client::{Client, LogHeaders};
use anyhow::{ensure, Context, Result};
use serde_json::json;
use std::{io::Read, path::Path, time::Duration};

const LINES: usize = 100;
const INPUT: usize = 512 * 1024;
const DISPLAY: usize = 32 * 1024;

fn target(id: &str) -> Result<String> {
    ensure!(
        id.len() == 64
            && id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        "use a full 64-character API container ID from bolt container ls --all --json"
    );
    Ok(format!(
        "/v1.44/containers/{id}/logs?stdout=1&stderr=1&tail={LINES}"
    ))
}

pub(super) fn execute(local: &Path, args: Vec<String>) -> Result<i32> {
    let args = Args::parse(
        args,
        "usage: bolt container logs [--json] [--wsl] ID",
        &[Opt::flag("--json", None), Opt::flag("--wsl", None)],
    )?;
    let id = &args.names(1, 1)?[0];
    let route = target(id)?;
    let mut client = Client::new(list::endpoint(local, &args), Some(Duration::from_secs(5)));
    list::require_bolt(|path| client.json("GET", path, None))?;
    let reply = client.send("GET", &route, None)?;
    ensure!(
        reply.status() == 200,
        "log request failed (HTTP {})",
        reply.status()
    );
    let headers = reply.logs.context("expected a framed Bolt log response")?;
    let (text, truncated) = decode(reply, headers)?;
    if args.has("--json") {
        println!("{}", json!({"id":id, "text":text, "truncated":truncated}));
    } else {
        if truncated {
            eprintln!("bolt: earlier log output was omitted");
        }
        print!("{text}");
    }
    Ok(0)
}

fn decode(reader: impl Read, headers: LogHeaders) -> Result<(String, bool)> {
    let mut bytes = Vec::new();
    reader.take(INPUT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= INPUT, "log reply exceeds 512 KiB");
    if !headers.raw {
        let mut frames = bytes.as_slice();
        let mut output = Vec::with_capacity(bytes.len());
        while !frames.is_empty() {
            let Some(([1 | 2, 0, 0, 0, a, b, c, d], rest)) = frames.split_first_chunk::<8>() else {
                anyhow::bail!("malformed Docker log frame")
            };
            let n = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
            let (data, pending) = rest
                .split_at_checked(n)
                .context("incomplete Docker log frame")?;
            output.extend_from_slice(data);
            frames = pending;
        }
        bytes = output;
    }
    // Clip the decoded text too. Invalid UTF-8 can expand when replaced.
    let mut text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
    text = text
        .chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                '�'
            } else {
                c
            }
        })
        .collect();
    let mut start = text.len().saturating_sub(DISPLAY);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    if let Some((index, _)) = text
        .strip_suffix('\n')
        .unwrap_or(&text)
        .rmatch_indices('\n')
        .nth(LINES - 1)
    {
        start = start.max(index + 1);
    }
    text.drain(..start);
    Ok((text, headers.truncated || start != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTY: LogHeaders = LogHeaders {
        raw: true,
        truncated: false,
    };
    const FRAMES: LogHeaders = LogHeaders {
        raw: false,
        truncated: false,
    };

    #[test]
    fn only_full_ids_and_a_fixed_snapshot_route() {
        let id = "ab".repeat(32);
        assert_eq!(
            target(&id).unwrap(),
            format!("/v1.44/containers/{id}/logs?stdout=1&stderr=1&tail=100")
        );
        for invalid in [
            "name",
            "a/b",
            &id[..32],
            &id.to_uppercase(),
            &format!("{}?", &id[1..]),
        ] {
            assert!(target(invalid).is_err());
        }
        assert!(execute(Path::new("/unused"), vec!["--follow".into(), id]).is_err());
    }

    #[test]
    fn frames_are_joined_in_wire_order_and_raw_output_is_never_guessed() {
        let input = b"\x01\0\0\0\0\0\0\x02x\xc3\x02\0\0\0\0\0\0\x02\xa9\n";
        assert_eq!(decode(&input[..], FRAMES).unwrap(), ("xé\n".into(), false));
        assert_ne!(decode(&input[..], TTY).unwrap().0, "xé\n");
        for malformed in [
            &input[..7],
            &input[..19],
            &b"\x03\0\0\0\0\0\0\0"[..],
            &b"\x01\0\0\0\xff\xff\xff\xff"[..],
        ] {
            assert!(decode(malformed, FRAMES).is_err());
        }
    }

    #[test]
    fn size_line_and_history_limits_are_visible() {
        let input = "🟡".repeat(DISPLAY / 4) + "!";
        let (tail, clipped) = decode(input.as_bytes(), TTY).unwrap();
        assert!(clipped && tail.len() <= DISPLAY && tail.ends_with('!'));
        assert!(decode(&vec![0; INPUT + 1][..], TTY).is_err());
        let many = "abc\n".repeat(LINES + 1);
        assert_eq!(
            decode(many.as_bytes(), TTY).unwrap(),
            ("abc\n".repeat(LINES), true)
        );
        let missing = LogHeaders {
            truncated: true,
            ..TTY
        };
        assert_eq!(
            decode(&b"<b>\r\n\x1b\xff"[..], missing).unwrap(),
            ("<b>\n��".into(), true)
        );
        assert_eq!(decode(&b""[..], FRAMES).unwrap(), (String::new(), false));
    }
}

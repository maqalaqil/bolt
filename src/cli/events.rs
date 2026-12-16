//! `bolt events`: one line for each event until the stream or the reader ends.
use super::{
    args::{Args, Opt},
    escape, explain, filters,
    format::{plain, Format},
    Server,
};
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Write},
    time::{Duration, UNIX_EPOCH},
};

const MAX_EVENT: u64 = 1024 * 1024;

pub(super) fn execute(server: &mut Server, args: Vec<String>) -> Result<i32> {
    let usage = "usage: bolt events [--since TIME] [--until TIME] [--filter KEY=VALUE]... \
                 [--format json|TEMPLATE]";
    let options = [
        Opt::value("--since", None),
        Opt::value("--until", None),
        Opt::value("--filter", Some("-f")),
        Opt::value("--format", None),
    ];
    let args = Args::parse(args, usage, &options)?;
    args.names(0, 0)?;
    let format = Format::parse(args.get("--format"))?;
    let mut query = filters(&args)?;
    for name in ["--since", "--until"] {
        if let Some(value) = args.get(name) {
            let mark = if query.is_empty() { '?' } else { '&' };
            query.push_str(&format!("{mark}{}={}", &name[2..], escape(value)));
        }
    }
    let reply = server
        .client
        .send("GET", &format!("/v1.44/events{query}"), None)
        .and_then(|reply| reply.success())
        .map_err(explain)?;
    let mut reader = BufReader::new(reply);
    let mut out = io::stdout().lock();
    let mut text = Vec::new();
    loop {
        text.clear();
        if io::Read::take(&mut reader, MAX_EVENT).read_until(b'\n', &mut text)? == 0 {
            return Ok(0);
        }
        let event: Value = serde_json::from_slice(&text).context("invalid event")?;
        let line = match format {
            Format::Pretty => describe(&event),
            _ => format.render(&event)?,
        };
        match writeln!(out, "{line}").and_then(|()| out.flush()) {
            // The reader, for example head, has seen enough.
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(0),
            result => result?,
        }
    }
}

fn describe(event: &Value) -> String {
    let at = event["timeNano"].as_u64().map(Duration::from_nanos);
    let mut line = format!(
        "{} {} {} {}",
        crate::api::timestamp(at.and_then(|at| UNIX_EPOCH.checked_add(at))),
        plain(&event["Type"]),
        plain(&event["Action"]),
        plain(&event["Actor"]["ID"])
    );
    if let Some(attributes) = event["Actor"]["Attributes"].as_object() {
        let list: Vec<_> = attributes
            .iter()
            .map(|(key, value)| format!("{key}={}", plain(value)))
            .collect();
        if !list.is_empty() {
            line.push_str(&format!(" ({})", list.join(", ")));
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn describes_an_event_on_one_line() {
        let event = json!({
            "Type": "container", "Action": "die", "timeNano": 1_500_000_000u64,
            "Actor": {"ID": "abc", "Attributes": {"exitCode": "3", "name": "web"}}
        });
        assert_eq!(
            describe(&event),
            "1970-01-01T00:00:01.500000000Z container die abc (exitCode=3, name=web)"
        );
    }
}

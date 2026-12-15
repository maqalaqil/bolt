//! Standalone service generations persist through retries but never through
//! removal and recreation. A generation is a concurrency guard, not a secret.
use super::{request, response, send, shutdown, stop, stop_timeout};
use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsString,
    fs::File,
    io::Read,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub struct Identity<'a> {
    pub(super) id: String,
    pub(super) tag: &'a str,
    pub(super) started_at: u64,
}

impl<'a> Identity<'a> {
    pub fn new(tag: &'a str) -> Result<Self> {
        let mut bytes = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        Ok(Self {
            id: format!("{:032x}", u128::from_be_bytes(bytes)),
            tag,
            started_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        })
    }
}

pub(super) fn inspect(base: &Path, key: &str) -> Result<serde_json::Value> {
    // A colon cannot occur in a service name. Older supervisors reject this
    // filter before sending a success byte. Never turn missing metadata into
    // a fabricated identity, or retry a guarded operation without its ID.
    let socket = response(base, key, "inspect-job :json", Duration::ZERO)?;
    let row: serde_json::Value = serde_json::from_reader(socket.take(8192))?;
    ensure!(
        row["name"].as_str() == key.strip_prefix("run-"),
        "unexpected service name"
    );
    Ok(row)
}

pub fn service_request(
    base: &Path,
    action: &str,
    args: impl Iterator<Item = OsString>,
) -> Result<i32> {
    let mut args = args.peekable();
    let mut grace = None;
    let mut id = None;
    loop {
        if args.peek().is_some_and(|arg| arg == "--id") {
            ensure!(id.is_none(), "duplicate --id");
            args.next();
            let value = args
                .next()
                .and_then(|s| s.into_string().ok())
                .context("expected job ID")?;
            ensure!(
                value.len() == 32
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "expected the 32-character ID from bolt ps --json"
            );
            id = Some(value);
        } else if action == "stop" && grace.is_none() {
            grace = stop_timeout(&mut args)?;
            if grace.is_none() {
                break;
            }
        } else {
            break;
        }
    }
    let name = args
        .next()
        .and_then(|s| s.into_string().ok())
        .context("expected job name")?;
    ensure!(args.next().is_none(), "expected one job name");
    crate::mounts::validate_name(&name)?;
    let key = format!("run-{name}");
    if let Some(id) = id {
        if action == "stop" {
            let timeout = grace.unwrap_or(shutdown::DEFAULT_GRACE);
            return send(
                base,
                &key,
                &format!("stop-id {id}:timeout={}", timeout.as_secs()),
                timeout,
            );
        }
        return send(base, &key, &format!("logs-id {id}:"), Duration::ZERO);
    }
    if action == "stop" {
        stop(base, &key, grace)
    } else {
        request(base, &key, action, Some(&name))
    }
}

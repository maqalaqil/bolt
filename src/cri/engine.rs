//! Pods and containers as containers of Bolt's API server (`bolt serve`),
//! which already owns their lifecycle, logs and exec. The runtime keeps no
//! state of its own: everything it needs is in the containers' labels.
use crate::client::Client;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

/// Labels under which the runtime records what the kubelet asked for.
pub(super) const KIND: &str = "io.kubernetes.bolt.kind";
pub(super) const SANDBOX: &str = "io.kubernetes.bolt.sandbox";
pub(super) const METADATA: &str = "io.kubernetes.bolt.metadata";
pub(super) const LABELS: &str = "io.kubernetes.bolt.labels";
pub(super) const ANNOTATIONS: &str = "io.kubernetes.bolt.annotations";
pub(super) const LOG: &str = "io.kubernetes.bolt.log";
pub(super) const IMAGE: &str = "io.kubernetes.bolt.image";
pub(super) const IP: &str = "io.kubernetes.bolt.ip";

pub(super) struct Engine {
    socket: PathBuf,
}

/// Docker's container names allow fewer characters than Kubernetes names.
pub(super) fn safe_name(parts: &[&str]) -> String {
    let joined = parts.join("_");
    joined
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '.' | '-' => c,
            _ => '-',
        })
        .collect()
}

/// A path segment or query value, percent-encoded.
fn escape(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte.into())
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

impl Engine {
    pub(super) fn new(socket: &Path) -> Self {
        Self {
            socket: socket.to_owned(),
        }
    }

    fn client(&self, timeout: Option<Duration>) -> Client {
        Client::new(&self.socket, timeout.or(Some(Duration::from_secs(120))))
    }

    /// Whether the API server answers, within a few seconds.
    pub(super) fn ping(&self) -> Result<()> {
        self.client(Some(Duration::from_secs(5)))
            .send("GET", "/_ping", None)?
            .success()?;
        Ok(())
    }

    pub(super) fn create(&self, name: &str, body: &Value) -> Result<String> {
        let reply = self.client(None).json(
            "POST",
            &format!("/v1.44/containers/create?name={}", escape(name)),
            Some(body),
        )?;
        reply["Id"]
            .as_str()
            .map(str::to_owned)
            .context("the engine returned no container ID")
    }

    pub(super) fn start(&self, id: &str) -> Result<()> {
        self.client(None).json(
            "POST",
            &format!("/v1.44/containers/{}/start", escape(id)),
            None,
        )?;
        Ok(())
    }

    /// Stop with a grace period; a container that is not running is fine.
    pub(super) fn stop(&self, id: &str, seconds: i64) -> Result<()> {
        let seconds = seconds.clamp(0, 600);
        let wait = Duration::from_secs(seconds as u64 + 30);
        self.client(Some(wait)).json(
            "POST",
            &format!("/v1.44/containers/{}/stop?t={seconds}", escape(id)),
            None,
        )?;
        Ok(())
    }

    /// Remove; a container that is gone already is fine.
    pub(super) fn remove(&self, id: &str) -> Result<()> {
        match self.client(None).json(
            "DELETE",
            &format!("/v1.44/containers/{}?force=1&v=1", escape(id)),
            None,
        ) {
            Err(e) if format!("{e:#}").contains("HTTP 404") => Ok(()),
            other => other.map(drop),
        }
    }

    pub(super) fn inspect(&self, id: &str) -> Result<Option<Value>> {
        match self.client(None).json(
            "GET",
            &format!("/v1.44/containers/{}/json", escape(id)),
            None,
        ) {
            Err(e) if format!("{e:#}").contains("HTTP 404") => Ok(None),
            other => other.map(Some),
        }
    }

    /// Every container of one kind that this runtime made, inspected.
    pub(super) fn all(&self, kind: &str) -> Result<Vec<Value>> {
        let filters = json!({"label": [format!("{KIND}={kind}")]}).to_string();
        let list = self.client(None).json(
            "GET",
            &format!("/v1.44/containers/json?all=1&filters={}", escape(&filters)),
            None,
        )?;
        let mut out = Vec::new();
        for row in list.as_array().into_iter().flatten() {
            let Some(id) = row["Id"].as_str() else {
                continue;
            };
            // A container removed in between is simply not listed.
            if let Some(details) = self.inspect(id)? {
                out.push(details);
            }
        }
        Ok(out)
    }

    /// Run a command to its end: standard output, standard error, exit code.
    pub(super) fn exec(
        &self,
        id: &str,
        command: &[String],
        timeout: Option<Duration>,
    ) -> Result<(Vec<u8>, Vec<u8>, i32)> {
        ensure!(!command.is_empty(), "the command is empty");
        let created = self.client(None).json(
            "POST",
            &format!("/v1.44/containers/{}/exec", escape(id)),
            Some(&json!({"Cmd": command, "AttachStdout": true, "AttachStderr": true})),
        )?;
        let exec = created["Id"]
            .as_str()
            .context("the engine returned no exec ID")?;
        let mut client = self.client(timeout.or(Some(Duration::from_secs(3600))));
        let mut reply = client
            .send(
                "POST",
                &format!("/v1.44/exec/{}/start", escape(exec)),
                Some(&json!({"Detach": false, "Tty": false})),
            )?
            .success()?;
        let mut raw = Vec::new();
        reply.read_to_end(&mut raw)?;
        let (stdout, stderr) = demultiplex(&raw);
        let status =
            self.client(None)
                .json("GET", &format!("/v1.44/exec/{}/json", escape(exec)), None)?;
        let code = status["ExitCode"].as_i64().unwrap_or(-1) as i32;
        Ok((stdout, stderr, code))
    }
}

/// Docker's stream format: an 8-byte header with the stream and the length.
pub(super) fn demultiplex(mut raw: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    while raw.len() >= 8 {
        let size = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
        let end = (8 + size).min(raw.len());
        match raw[0] {
            2 => stderr.extend_from_slice(&raw[8..end]),
            _ => stdout.extend_from_slice(&raw[8..end]),
        }
        raw = &raw[end..];
    }
    (stdout, stderr)
}

/// A label that holds a JSON map, such as the kubelet's labels.
pub(super) fn map_label(details: &Value, key: &str) -> BTreeMap<String, String> {
    details["Config"]["Labels"][key]
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default()
}

pub(super) fn label<'a>(details: &'a Value, key: &str) -> &'a str {
    details["Config"]["Labels"][key]
        .as_str()
        .unwrap_or_default()
}

/// The labels of a new container: the runtime's own and the kubelet's maps.
pub(super) fn labels(
    kind: &str,
    metadata: &Value,
    kubelet: &BTreeMap<String, String>,
    annotations: &BTreeMap<String, String>,
) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert(KIND.into(), kind.into());
    out.insert(METADATA.into(), metadata.to_string().into());
    out.insert(LABELS.into(), json!(kubelet).to_string().into());
    out.insert(ANNOTATIONS.into(), json!(annotations).to_string().into());
    out
}

/// Nanoseconds since 1970 from Docker's RFC 3339 UTC times; 0 when unset.
pub(super) fn nanos(text: &str) -> i64 {
    fn number(text: &str) -> Option<i64> {
        text.parse().ok()
    }
    let parse = || -> Option<i64> {
        let text = text.strip_suffix('Z')?;
        let (date, time) = text.split_once('T')?;
        let mut date = date.split('-');
        let (y, m, d) = (
            number(date.next()?)?,
            number(date.next()?)?,
            number(date.next()?)?,
        );
        let (clock, fraction) = time.split_once('.').unwrap_or((time, ""));
        let mut clock = clock.split(':');
        let (h, min, s) = (
            number(clock.next()?)?,
            number(clock.next()?)?,
            number(clock.next()?)?,
        );
        if y <= 1 {
            return Some(0);
        }
        // Days from 1970-01-01 in the proleptic Gregorian calendar.
        let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * m + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        let digits: String = fraction.chars().take(9).collect();
        let fraction = if digits.is_empty() {
            0
        } else {
            number(&digits)? * 10i64.pow(9 - digits.len() as u32)
        };
        Some(((days * 24 + h) * 60 + min) * 60 * 1_000_000_000 + s * 1_000_000_000 + fraction)
    };
    parse().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_names_and_streams_convert() {
        assert_eq!(nanos("1970-01-01T00:00:01Z"), 1_000_000_000);
        assert_eq!(nanos("2026-12-18T10:20:30.5Z"), 1_797_589_230_500_000_000);
        assert_eq!(nanos("0001-01-01T00:00:00Z"), 0);
        assert_eq!(nanos("garbage"), 0);
        assert_eq!(
            safe_name(&["k8s", "web", "ns/x", "u:1"]),
            "k8s_web_ns-x_u-1"
        );
        assert_eq!(escape("a b/c"), "a%20b%2Fc");
        let raw = [
            &[1, 0, 0, 0, 0, 0, 0, 2][..],
            b"ok",
            &[2, 0, 0, 0, 0, 0, 0, 3],
            b"bad",
        ]
        .concat();
        assert_eq!(demultiplex(&raw), (b"ok".to_vec(), b"bad".to_vec()));
    }
}

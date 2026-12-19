//! Registries limit how many requests a client may send. Wait when they ask
//! for it, as long as that is reasonable, and explain it to the user.
use super::{http::Response, pull::Progress};
use anyhow::{bail, Result};
use serde_json::Value;
use std::{
    collections::hash_map::RandomState,
    fmt,
    hash::{BuildHasher, Hasher},
    sync::{Condvar, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Attempts of one request, the first one included.
const ATTEMPTS: u32 = 7;
/// No request waits longer than this in total. Many registries count requests
/// per minute, so a full minute must fit.
const LIMIT: Duration = Duration::from_secs(75);
/// Nobody needs an explanation for a shorter pause.
const NOTICEABLE: Duration = Duration::from_millis(500);
/// How often a waiting pull checks if its client is still there.
const CHECK: Duration = Duration::from_millis(250);

/// The registry refuses more requests for now. Another attempt right away
/// would only be refused again.
#[derive(Debug)]
pub(crate) struct Limited(String);

impl fmt::Display for Limited {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Limited {}

/// The refusals of one request so far.
#[derive(Default)]
pub(super) struct Refusals {
    count: u32,
    first: Option<Instant>,
}

#[derive(Default)]
struct State {
    /// The registry asked for silence until then.
    until: Option<Instant>,
    /// The user knows about the pause until then.
    told: Option<Instant>,
    stopped: bool,
}

/// Shared by all requests of a pull. If one of them has to wait, the others
/// do so too instead of running into the same limit.
pub(super) struct Patience<'a> {
    registry: String,
    known: bool,
    progress: Option<&'a dyn Progress>,
    state: Mutex<State>,
    changed: Condvar,
}

impl<'a> Patience<'a> {
    /// Without `progress`, a refusal is final at once. `known` tells if the
    /// requests carry credentials.
    pub fn new(registry: String, known: bool, progress: Option<&'a dyn Progress>) -> Self {
        Self {
            registry,
            known,
            progress,
            state: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    pub fn wait_with(&mut self, progress: &'a dyn Progress) {
        self.progress = Some(progress);
    }

    /// End every wait, because the pull has ended.
    pub fn stop(&self) {
        self.state.lock().unwrap().stopped = true;
        self.changed.notify_all();
    }

    /// Return when requests are welcome, usually at once.
    pub fn ready(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        while let Some(left) = state
            .until
            .and_then(|until| until.checked_duration_since(Instant::now()))
            .filter(|left| !left.is_zero())
        {
            if state.stopped {
                bail!("stopped");
            }
            if self.progress.is_some_and(Progress::cancelled) {
                return Err(
                    super::client::Denied("the client cancelled the request".into()).into(),
                );
            }
            state = self.changed.wait_timeout(state, left.min(CHECK)).unwrap().0;
        }
        Ok(())
    }

    /// Pass a normal reply on. `None` means that the request was refused for
    /// now and may be sent again as soon as `ready` returns.
    pub fn check<'r>(
        &self,
        mut reply: Response<'r>,
        refusals: &mut Refusals,
    ) -> Result<Option<Response<'r>>> {
        if !matches!(reply.status, 429 | 503) {
            return Ok(Some(reply));
        }
        let now = Instant::now();
        refusals.count += 1;
        let deadline = *refusals.first.get_or_insert(now) + LIMIT;
        let asked = asked(&reply);
        let pause = asked.filter(|pause| !pause.is_zero()).unwrap_or_else(|| {
            let pause = growing(refusals.count);
            // Clients that were refused together should not come back together.
            pause + pause.min(Duration::from_secs(2)).mul_f64(random() / 2.0)
        });
        let Some(progress) = self
            .progress
            .filter(|_| refusals.count < ATTEMPTS && now + pause <= deadline)
        else {
            return Err(self.refused(&mut reply, asked).into());
        };
        let status = reply.status;
        // Read the rest, so that the connection can be used again.
        let _ = reply.body(64 * 1024);
        let mut state = self.state.lock().unwrap();
        state.until = state.until.max(Some(now + pause));
        let tell = pause >= NOTICEABLE && state.told.is_none_or(|until| until <= now);
        if tell {
            state.told = state.until;
        }
        drop(state);
        if tell {
            progress.waiting(&format!(
                "{} {}, waiting {} before the next attempt",
                self.registry,
                reason(status),
                readable(pause)
            ));
        }
        Ok(None)
    }

    fn refused(&self, reply: &mut Response, asked: Option<Duration>) -> Limited {
        let body = reply.body(64 * 1024).unwrap_or_default();
        let mut text = format!("{} {}", self.registry, reason(reply.status));
        let message = message(&body);
        if !message.is_empty() {
            text.push_str(&format!(": {}", message.trim_end_matches('.')));
        }
        match asked.filter(|pause| !pause.is_zero()) {
            Some(pause) => text.push_str(&format!(". Try again in {}", readable(pause))),
            None => text.push_str(". Try again later"),
        }
        if reply.status == 429 {
            text.push_str(if self.known {
                ". The limit of the account that you are logged in with applies"
            } else {
                ", or log in with `bolt login`, as many registries allow more to known users"
            });
        }
        Limited(text)
    }
}

/// The message of a registry's error document. Registries are outside our
/// control, so keep terminal codes out.
pub(super) fn message(body: &[u8]) -> String {
    let details: Value = serde_json::from_slice(body).unwrap_or_default();
    let text = details["errors"][0]["message"].as_str().unwrap_or_default();
    text.chars().filter(|c| !c.is_control()).take(300).collect()
}

fn reason(status: u16) -> &'static str {
    match status {
        429 => "allows no more requests for now (HTTP 429)",
        _ => "is not available for now (HTTP 503)",
    }
}

/// Many refusals are over after a moment, so the first pauses are short.
fn growing(refusals: u32) -> Duration {
    Duration::from_millis(match refusals {
        0 | 1 => 50,
        2 => 250,
        3 => 1000,
        4 => 4000,
        5 => 16_000,
        _ => 30_000,
    })
}

/// From 0 to 1. The standard library seeds its hash maps at random.
fn random() -> f64 {
    let value = RandomState::new().build_hasher().finish();
    (value >> 32) as f64 / f64::from(u32::MAX)
}

/// How long the reply asks to wait.
fn asked(reply: &Response) -> Option<Duration> {
    if let Some(text) = reply.header("retry-after") {
        return retry_after(text, SystemTime::now());
    }
    exhausted(
        reply.header("ratelimit-remaining")?,
        reply.header("ratelimit-limit"),
    )
}

/// Seconds, or a date such as `Sun, 06 Nov 1994 08:49:37 GMT`.
fn retry_after(text: &str, now: SystemTime) -> Option<Duration> {
    let text = text.trim();
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        // A number beyond any clock is still a long time.
        return Some(Duration::from_secs(
            text.parse().unwrap_or(u64::MAX).min(365 * 86_400),
        ));
    }
    let parts: Vec<_> = text.split_ascii_whitespace().collect();
    let [_, day, month, year, time, "GMT"] = parts[..] else {
        return None;
    };
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let clock: Vec<u64> = time
        .split(':')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let [hour @ 0..=23, minute @ 0..=59, second @ 0..=60] = clock[..] else {
        return None;
    };
    let month = months.iter().position(|m| *m == month)? as u64;
    let day: u64 = day.parse().ok().filter(|day| (1..=31).contains(day))?;
    let year: u64 = year.parse().ok().filter(|y| (1970..=9999).contains(y))?;
    // Count from March, so that a leap day is the last day of a year.
    let (y, m) = if month < 2 {
        (year - 1, month + 10)
    } else {
        (year, month - 2)
    };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + day - 1 - 719_468;
    let at = UNIX_EPOCH + Duration::from_secs(days * 86_400 + hour * 3600 + minute * 60 + second);
    Some(at.duration_since(now).unwrap_or_default())
}

/// Docker Hub reports its quota as `0;w=21600`: nothing left in a window of
/// six hours. A short pause cannot help then.
fn exhausted(remaining: &str, limit: Option<&str>) -> Option<Duration> {
    let (count, rest) = remaining.split_once(';').unwrap_or((remaining, ""));
    if count.trim() != "0" {
        return None;
    }
    let window = |text: &str| {
        text.split(';')
            .find_map(|part| part.trim().strip_prefix("w="))
            .and_then(|seconds| seconds.parse().ok())
    };
    let seconds: u64 = window(rest).or_else(|| window(limit?))?;
    Some(Duration::from_secs(seconds.min(365 * 86_400)))
}

fn readable(pause: Duration) -> String {
    let seconds = pause.as_secs_f64().ceil() as u64;
    let (count, unit) = match seconds {
        0..=119 => (seconds, "second"),
        120..=7199 => (seconds.div_ceil(60), "minute"),
        _ => (seconds.div_ceil(3600), "hour"),
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wanted_pause_is_read_in_every_form() {
        // 1994-11-06 08:49:37 UTC
        let now = UNIX_EPOCH + Duration::from_secs(784_111_777);
        let seconds = |text: &str| retry_after(text, now).map(|d| d.as_secs());
        assert_eq!(seconds("7"), Some(7));
        assert_eq!(seconds(" 0 "), Some(0));
        assert_eq!(seconds("99999999999999999999999"), Some(365 * 86_400));
        assert_eq!(seconds("Sun, 06 Nov 1994 08:49:47 GMT"), Some(10));
        assert_eq!(seconds("Sun, 06 Nov 1994 08:49:07 GMT"), Some(0));
        // Over the leap day of 1996: 365 + 116 days.
        assert_eq!(seconds("Fri, 01 Mar 1996 08:49:37 GMT"), Some(481 * 86_400));
        for bad in [
            "",
            "-1",
            "1.5",
            "soon",
            "Sun, 06 Nov 1994 08:49:47 CET",
            "Sun, 06 Nov 1994 25:49:47 GMT",
            "Sun, 00 Nov 1994 08:49:47 GMT",
            "Sun, 06 Nov 99999999999999999999 08:49:47 GMT",
        ] {
            assert_eq!(seconds(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_empty_quota_lasts_for_its_window() {
        let seconds = |left, limit| exhausted(left, limit).map(|d| d.as_secs());
        assert_eq!(seconds("0;w=21600", None), Some(21_600));
        assert_eq!(seconds("0", Some("100;w=21600")), Some(21_600));
        assert_eq!(seconds("0", None), None);
        assert_eq!(seconds("5;w=21600", None), None);
    }

    #[test]
    fn pauses_grow_and_fit_the_limit() {
        let pauses: Vec<_> = (1..ATTEMPTS).map(|n| growing(n).as_millis()).collect();
        assert_eq!(pauses, [50, 250, 1000, 4000, 16_000, 30_000]);
        // Each one can get up to a second longer.
        assert!(pauses.iter().map(|p| p + 1000).sum::<u128>() < LIMIT.as_millis());
        assert!((0..100).all(|_| (0.0..=1.0).contains(&random())));
    }

    #[test]
    fn times_are_readable() {
        let text = |ms| readable(Duration::from_millis(ms));
        assert_eq!(text(900), "1 second");
        assert_eq!(text(1100), "2 seconds");
        assert_eq!(text(150_000), "3 minutes");
        assert_eq!(text(21_600_000), "6 hours");
    }
}

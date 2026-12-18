//! Health probes run as exec commands inside a live service. The supervisor
//! polls their pidfds and owns their cancellation, just as for client exec.
pub(crate) use crate::api::health::Config as Declared;
use crate::{exec::Options, runtime};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs::File,
    io::Read,
    os::fd::{AsRawFd, OwnedFd},
    time::{Duration, Instant, SystemTime},
};

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub enum Test {
    Shell(String),
    List(Vec<String>),
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test: Option<Test>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_period: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_interval: Option<String>,
}

#[derive(Clone)]
pub struct Check {
    pub(crate) command: Options,
    pub(crate) interval: Duration,
    pub(crate) timeout: Duration,
    pub(crate) retries: u32,
    pub(crate) start_period: Duration,
    pub(crate) start_interval: Duration,
}

/// The result of one probe, as Docker's clients show it.
pub(crate) struct Entry {
    pub(crate) start: SystemTime,
    pub(crate) end: SystemTime,
    pub(crate) code: i32,
    pub(crate) output: String,
}

const MAX_OUTPUT: usize = 4096;
const MAX_ENTRIES: usize = 5;

/// Keeps the start of a probe's output and reads the rest, so that a verbose
/// probe is neither blocked nor stored.
struct Output {
    /// None after the probe has closed it. It would wake the loop forever.
    pipe: Option<File>,
    text: Vec<u8>,
    truncated: bool,
}

impl Output {
    fn drain(&mut self) {
        let mut buffer = [0u8; 8192];
        // A bounded turn. The pipe stays readable if there is more.
        for _ in 0..16 {
            let Some(pipe) = &mut self.pipe else {
                return;
            };
            match pipe.read(&mut buffer) {
                Ok(0) => self.pipe = None,
                Ok(count) => {
                    let room = (MAX_OUTPUT - self.text.len()).min(count);
                    self.text.extend_from_slice(&buffer[..room]);
                    self.truncated |= room < count;
                }
                Err(_) => return,
            }
        }
    }

    fn finish(mut self) -> String {
        self.drain();
        let mut text = String::from_utf8_lossy(&self.text).into_owned();
        if self.truncated {
            text.push_str("...");
        }
        text
    }
}

// Parse integer components without rounding or saturating malformed input.
fn duration(mut text: &str, allow_zero: bool) -> Result<Duration> {
    ensure!(!text.is_empty() && text.len() <= 64, "invalid duration");
    if allow_zero && text == "0" {
        return Ok(Duration::ZERO);
    }
    let mut total = 0u64;
    while !text.is_empty() {
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        let value = text[..digits].parse::<u64>().context("expected integer")?;
        let (scale, rest) = [("ms", 1), ("s", 1_000), ("m", 60_000), ("h", 3_600_000)]
            .into_iter()
            .find_map(|(unit, scale)| text[digits..].strip_prefix(unit).map(|s| (scale, s)))
            .context("expected h, m, s or ms")?;
        total = value
            .checked_mul(scale)
            .and_then(|n| total.checked_add(n))
            .filter(|ms| *ms <= 86_400_000)
            .context("duration exceeds 24h")?;
        text = rest;
    }
    ensure!(allow_zero || total > 0, "duration must be at least 1ms");
    Ok(Duration::from_millis(total))
}

impl Config {
    /// Check the settings and bring them into Docker's form. The image can
    /// complete them later.
    pub fn declare(&self, literal: impl Fn(&str) -> Result<String>) -> Result<Declared> {
        let disabled = matches!(&self.test, Some(Test::List(v)) if v == &["NONE"]);
        if self.disable || disabled {
            ensure!(
                (!self.disable || self.test.is_none())
                    && self.interval.is_none()
                    && self.timeout.is_none()
                    && self.retries.is_none()
                    && self.start_period.is_none()
                    && self.start_interval.is_none(),
                "a disabled healthcheck cannot include other settings"
            );
            return Ok(Declared::disabled());
        }
        let shell = |script: &str| -> Result<Vec<String>> {
            ensure!(!script.trim().is_empty(), "empty healthcheck shell command");
            Ok(vec!["CMD-SHELL".into(), literal(script)?])
        };
        let test = match &self.test {
            None => None,
            Some(Test::Shell(script)) => Some(shell(script)?),
            Some(Test::List(list)) => Some(match list.as_slice() {
                [mode, args @ ..] if mode == "CMD" => std::iter::once(Ok(mode.clone()))
                    .chain(args.iter().map(|arg| literal(arg)))
                    .collect::<Result<_>>()?,
                [mode, script] if mode == "CMD-SHELL" => shell(script)?,
                _ => bail!("expected a healthcheck command, CMD, CMD-SHELL or NONE"),
            }),
        };
        let time = |name: &str, value: &Option<String>, allow_zero| {
            let parse = |text: &str| duration(text, allow_zero);
            value
                .as_deref()
                .map(parse)
                .transpose()
                .with_context(|| format!("healthcheck {name}"))
        };
        ensure!(
            self.retries != Some(0),
            "healthcheck retries must be positive"
        );
        Declared::new(
            test,
            Times {
                interval: time("interval", &self.interval, false)?,
                timeout: time("timeout", &self.timeout, false)?,
                start_period: time("start_period", &self.start_period, true)?,
                start_interval: time("start_interval", &self.start_interval, false)?,
            },
            self.retries,
        )
    }
}

/// Times that the user chose.
pub(crate) struct Times {
    pub(crate) interval: Option<Duration>,
    pub(crate) timeout: Option<Duration>,
    pub(crate) start_period: Option<Duration>,
    pub(crate) start_interval: Option<Duration>,
}

// The in-service reaper enforces the actual deadline. Give it a bounded
// window to collect killed descendants without blocking the supervisor.
const REAP_BUDGET: Duration = Duration::from_millis(250);

struct Probe {
    child: runtime::Child,
    pidfd: Option<OwnedFd>,
    started: Instant,
    begun: SystemTime,
    output: Option<Output>,
}

impl Probe {
    fn launch(
        check: &Check,
        service: &runtime::Child,
        job: &runtime::Job,
        now: Instant,
        record: bool,
    ) -> Result<Self> {
        // No inherited stdin or output. A probe never writes to the service's
        // log. Its output is discarded unless there is a record of results.
        let null = File::options().read(true).write(true).open("/dev/null")?;
        let (output, stdout) = if record {
            let (pipe, writer) = crate::api::logs::output_pipe()?;
            let output = Output {
                pipe: Some(pipe),
                text: Vec::new(),
                truncated: false,
            };
            (Some(output), writer)
        } else {
            (None, null.try_clone()?.into())
        };
        let stderr = stdout.try_clone()?;
        let stdio = [null.into(), stdout, stderr];
        let begun = SystemTime::now();
        let mut child = service.spawn_probe(job, &check.command, &stdio, now + check.timeout)?;
        Ok(Self {
            pidfd: child.pidfd().ok(),
            child,
            started: now,
            begun,
            output,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Starting,
    Healthy,
    Unhealthy,
}

pub struct Monitor {
    check: Check,
    state: State,
    failures: u32,
    grace_end: Instant,
    next: Instant,
    probe: Option<Probe>,
    results: Option<VecDeque<Entry>>,
    retry: Option<runtime::Retry>,
}

impl Monitor {
    /// A monitor that keeps the last results and their output.
    pub(crate) fn recording(check: Check) -> Self {
        Self {
            results: Some(VecDeque::new()),
            ..Self::new(check)
        }
    }

    pub(crate) fn results(&self) -> impl Iterator<Item = &Entry> {
        self.results.iter().flatten()
    }

    pub(crate) fn failures(&self) -> u32 {
        self.failures
    }

    pub(crate) fn cancel(&mut self) {
        self.probe = None;
    }

    /// The container has exited. Docker reports it as unhealthy from now on.
    pub(crate) fn end(&mut self) {
        self.probe = None;
        self.state = State::Unhealthy;
    }

    fn note(&mut self, entry: Entry) {
        if let Some(results) = &mut self.results {
            if results.len() == MAX_ENTRIES {
                results.pop_front();
            }
            results.push_back(entry);
        }
    }

    pub fn new(check: Check) -> Self {
        let now = Instant::now();
        let mut monitor = Self {
            check,
            state: State::Starting,
            failures: 0,
            grace_end: now,
            next: now,
            probe: None,
            results: None,
            retry: None,
        };
        monitor.reset(now);
        monitor
    }

    pub fn stop(&mut self) {
        // Child::drop cancels the probe's process group and reaps its leader.
        self.probe = None;
        self.state = State::Starting;
        self.failures = 0;
    }

    pub fn reset(&mut self, now: Instant) {
        self.stop();
        self.grace_end = now + self.check.start_period;
        self.schedule(now);
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn status(&self) -> &'static str {
        match self.state {
            State::Starting => "starting",
            State::Healthy => "healthy",
            State::Unhealthy => "unhealthy",
        }
    }

    fn starting(&self, when: Instant) -> bool {
        self.state == State::Starting && when < self.grace_end
    }

    fn schedule(&mut self, now: Instant) {
        self.next = if self.starting(now) {
            (now + self.check.start_interval).min(self.grace_end)
        } else {
            now + self.check.interval
        };
    }

    fn record(&mut self, started: Instant, finished: Instant, success: bool) {
        // A probe launched during grace may finish after it. Once a probe
        // succeeds, subsequent failures count even before the grace deadline.
        // An exit may already be queued when the supervisor wakes after a
        // deadline. A late successful exit cannot establish readiness.
        if success && finished < started + self.check.timeout {
            self.failures = 0;
            self.state = State::Healthy;
        } else if !self.starting(started) {
            self.failures = self.failures.saturating_add(1);
            if self.failures >= self.check.retries {
                self.state = State::Unhealthy;
            }
        }
        self.schedule(finished);
    }

    pub fn watch(&self, fds: &mut Vec<libc::pollfd>) -> Instant {
        let Some(probe) = &self.probe else {
            return self.next;
        };
        let deadline = probe.started + self.check.timeout + REAP_BUDGET;
        if let Some(pipe) = probe
            .output
            .as_ref()
            .and_then(|output| output.pipe.as_ref())
        {
            fds.push(libc::pollfd {
                fd: pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        if let Some(fd) = &probe.pidfd {
            fds.push(libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            deadline
        } else {
            // An exec already in flight still needs reaping if pidfd_open
            // failed due to a transient descriptor limit.
            deadline.min(Instant::now() + Duration::from_millis(50))
        }
    }

    pub fn tick(
        &mut self,
        now: Instant,
        service: &runtime::Child,
        job: &runtime::Job,
    ) -> Result<()> {
        if let Some(probe) = &mut self.probe {
            if let Some(output) = &mut probe.output {
                output.drain();
            }
            let code = match probe.child.try_wait()? {
                Some(code) => code,
                None if now >= probe.started + self.check.timeout + REAP_BUDGET => {
                    probe.child.stop()?;
                    -1
                }
                None => return Ok(()),
            };
            let started = probe.started;
            let probe = self.probe.take().expect("a probe in progress");
            if let Some(output) = probe.output {
                let text = output.finish();
                let late = now >= started + self.check.timeout;
                self.note(Entry {
                    start: probe.begun,
                    end: SystemTime::now(),
                    code: if late { -1 } else { code },
                    output: if late {
                        let limit = self.check.timeout;
                        format!("Health check exceeded timeout ({limit:?}): {text}")
                    } else {
                        text
                    },
                });
            }
            self.record(started, now, code == 0);
        } else if now >= self.next {
            match Probe::launch(&self.check, service, job, now, self.results.is_some()) {
                Ok(probe) => {
                    self.probe = Some(probe);
                    self.retry = None;
                }
                // A missing executable, unsupported setns or full cgroup
                // consumes one attempt without terminating a live service.
                // Only a container that divides its cgroup gets another try.
                Err(error) => {
                    self.retry = runtime::Retry::after(&error, self.retry, Instant::now());
                    if let Some(retry) = self.retry {
                        self.next = retry.next;
                    } else {
                        let at = SystemTime::now();
                        self.note(Entry {
                            start: at,
                            end: at,
                            code: -1,
                            output: format!("{error:#}"),
                        });
                        self.record(now, now, false);
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile(text: &str) -> Result<Option<Check>> {
        let yaml = yaml_serde::from_str(text)?;
        let config: Config = yaml_serde::from_value(yaml)?;
        config.declare(|s| Ok(s.replace("$$", "$")))?.complete(None)
    }

    #[test]
    fn commands_and_disabled_checks() {
        let exec = compile("test: [CMD, /bin/check, 'two words', '$$literal']")
            .unwrap()
            .unwrap();
        assert_eq!(exec.command.argv, ["/bin/check", "two words", "$literal"]);
        assert_eq!(exec.interval, Duration::from_secs(30));
        assert_eq!(exec.timeout, Duration::from_secs(30));
        assert_eq!(exec.retries, 3);
        assert_eq!(exec.start_period, Duration::ZERO);
        assert_eq!(exec.start_interval, Duration::from_secs(5));
        for text in [
            "test: [CMD-SHELL, 'test -f $$READY']",
            "test: 'test -f $$READY'",
        ] {
            let check = compile(text).unwrap().unwrap();
            assert_eq!(check.command.argv, ["/bin/sh", "-c", "test -f $READY"]);
        }
        for text in ["test: [NONE]", "disable: true"] {
            assert!(compile(text).unwrap().is_none());
        }
    }

    #[test]
    fn an_image_completes_the_chosen_settings() -> Result<()> {
        let image = serde_json::json!({
            "Healthcheck":{"Test":["CMD","check"],"Interval":2_000_000_000u64,"Retries":7}
        });
        let image = crate::config::Defaults::from_oci(&image)?;
        let complete = |config: Config| {
            let own = config.declare(|s| Ok(s.to_owned()))?;
            own.complete(image.metadata())
        };
        let check = complete(Config::default())?.unwrap();
        assert_eq!(check.command.argv, ["check"]);
        assert_eq!((check.interval.as_secs(), check.retries), (2, 7));
        let check = complete(Config {
            test: Some(Test::Shell("own".into())),
            interval: Some("3s".into()),
            ..Config::default()
        })?
        .unwrap();
        assert_eq!(check.command.argv, ["/bin/sh", "-c", "own"]);
        assert_eq!((check.interval.as_secs(), check.retries), (3, 7));
        let off = Config {
            disable: true,
            ..Config::default()
        };
        assert!(complete(off)?.is_none());
        assert!(Declared::default().complete(None)?.is_none());
        Ok(())
    }

    #[test]
    fn invalid_checks_fail_before_startup() {
        for text in [
            "{interval: 1s}",
            "test: []",
            "test: [CMD]",
            "test: [CMD, '']",
            "test: [SHELL, x]",
            "test: [CMD-SHELL, '  ']",
            "test: [CMD-SHELL, a, b]",
            "test: [NONE, a]",
            "{disable: true, test: [CMD, x]}",
            "{disable: true, retries: 1}",
            "{test: [NONE], timeout: 1s}",
            "{test: echo, retries: 0}",
            "{test: echo, timeout: 0s}",
            "{test: echo, extra: x}",
            "{test: echo, start_interval: 0ms}",
            "{test: echo, interval: 1}",
            r#"test: [CMD, "x\0y"]"#,
        ] {
            assert!(compile(text).is_err(), "{text}");
        }
    }

    #[test]
    fn bounded_duration_components() {
        assert_eq!(
            duration("1m2s3ms", false).unwrap(),
            Duration::from_millis(62_003)
        );
        assert_eq!(duration("24h", false).unwrap(), Duration::from_secs(86_400));
        assert_eq!(duration("0s", true).unwrap(), Duration::ZERO);
        for text in [
            "",
            "0",
            "1",
            " 1s",
            "-1ms",
            "1.5s",
            "1m2",
            "10ns",
            "ms",
            "1s５ms",
            "24h1ms",
            "18446744073709551615h",
            "1s18446744073709551615ms",
        ] {
            assert!(duration(text, false).is_err(), "{text}");
        }
    }

    #[test]
    fn late_success_cannot_satisfy_readiness() {
        let check = compile("{test: truecmd, retries: 1, timeout: 50ms}")
            .unwrap()
            .unwrap();
        let mut monitor = Monitor::new(check);
        let start = Instant::now();
        monitor.reset(start);
        monitor.record(start, start + Duration::from_millis(51), true);
        assert_eq!(monitor.state(), State::Unhealthy);
        let next = monitor.next;
        monitor.record(next, next + Duration::from_millis(49), true);
        assert_eq!(monitor.state(), State::Healthy);
    }

    #[test]
    fn grace_is_bounded_and_success_ends_it_early() {
        let check = compile(
            "{test: truecmd, retries: 2, start_period: 2s, start_interval: 1s, interval: 50ms}",
        )
        .unwrap()
        .unwrap();
        let mut monitor = Monitor::new(check);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        monitor.reset(start);
        assert_eq!(monitor.watch(&mut vec![]), at(1000));
        monitor.record(at(1000), at(1200), false);
        assert_eq!(monitor.watch(&mut vec![]), at(2000));
        monitor.record(at(1999), at(2010), false);
        assert_eq!(monitor.failures, 0);
        monitor.record(at(2060), at(2070), false);
        assert_eq!(monitor.state(), State::Starting);
        monitor.record(at(2120), at(2130), false);
        assert_eq!(monitor.status(), "unhealthy");
        monitor.record(at(2180), at(2190), true);
        assert_eq!(monitor.status(), "healthy");
        monitor.reset(start);
        assert_eq!(monitor.status(), "starting");
        monitor.record(at(1000), at(1010), true);
        assert_eq!(monitor.watch(&mut vec![]), at(1060));
        monitor.record(at(1060), at(1070), false);
        assert_eq!(monitor.status(), "healthy");
        monitor.record(at(1120), at(1130), false);
        assert_eq!(monitor.status(), "unhealthy");
    }
}

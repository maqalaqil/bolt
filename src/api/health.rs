//! Docker's health checks for API containers. The event loop starts and reaps
//! the probes, so a container without a check costs nothing.
use super::{monitor::timestamp, Container};
use crate::{
    config::Metadata,
    exec::Options,
    health::{Check, Monitor, State, Times},
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::{Duration, Instant, SystemTime};

/// `Healthcheck` of a container or an image, with times in nanoseconds. Zero
/// and an empty test mean that nothing was chosen.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "PascalCase")]
pub(crate) struct Config {
    #[serde(skip_serializing_if = "Option::is_none")]
    test: Option<Vec<String>>,
    #[serde(skip_serializing_if = "is_zero", deserialize_with = "nullable")]
    interval: i64,
    #[serde(skip_serializing_if = "is_zero", deserialize_with = "nullable")]
    timeout: i64,
    #[serde(skip_serializing_if = "is_zero", deserialize_with = "nullable")]
    start_period: i64,
    #[serde(skip_serializing_if = "is_zero", deserialize_with = "nullable")]
    start_interval: i64,
    #[serde(skip_serializing_if = "is_zero", deserialize_with = "nullable")]
    retries: i64,
}

/// The Python SDK writes null for every time it was not given.
fn nullable<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    Ok(Option::<i64>::deserialize(deserializer)?.unwrap_or_default())
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

impl Config {
    pub(super) fn parse(value: &Value) -> Result<Option<Self>> {
        if value.is_null() {
            return Ok(None);
        }
        ensure!(value.is_object(), "expected Healthcheck object");
        let config: Self = serde_json::from_value(value.clone()).context("invalid Healthcheck")?;
        config.check()?;
        Ok(Some(config))
    }

    pub(crate) fn new(
        test: Option<Vec<String>>,
        times: Times,
        retries: Option<u32>,
    ) -> Result<Self> {
        let nanoseconds = |time: Option<Duration>| {
            let time = time.unwrap_or_default().as_nanos();
            i64::try_from(time).context("a time of the healthcheck is too long")
        };
        let config = Self {
            test,
            interval: nanoseconds(times.interval)?,
            timeout: nanoseconds(times.timeout)?,
            start_period: nanoseconds(times.start_period)?,
            start_interval: nanoseconds(times.start_interval)?,
            retries: retries.unwrap_or_default().into(),
        };
        config.check()?;
        Ok(config)
    }

    pub(crate) fn disabled() -> Self {
        Self {
            test: Some(vec!["NONE".into()]),
            ..Self::default()
        }
    }

    pub(crate) fn off(&self) -> bool {
        self.test.as_deref().is_some_and(|test| test == ["NONE"])
    }

    /// The user asked for a check, completely or in part.
    pub(crate) fn chosen(&self) -> bool {
        !self.off() && *self != Self::default()
    }

    /// The check of a service, with what the image declares in the gaps.
    pub(crate) fn complete(&self, image: Option<&Metadata>) -> Result<Option<Check>> {
        if self.off() {
            return Ok(None);
        }
        let declared = image
            .and_then(Metadata::healthcheck)
            .map(Self::parse)
            .transpose()
            .context("the image declares an unusable health check")?
            .flatten();
        let check = self.clone().or(declared.unwrap_or_default()).check()?;
        ensure!(
            check.is_some() || !self.chosen(),
            "the health check has no command, and the image declares none"
        );
        Ok(check)
    }

    /// Take from the image's check what this one leaves open, as Docker does.
    pub(super) fn or(self, image: Self) -> Self {
        let first = |own: i64, other: i64| if own == 0 { other } else { own };
        Self {
            test: self.test.filter(|test| !test.is_empty()).or(image.test),
            interval: first(self.interval, image.interval),
            timeout: first(self.timeout, image.timeout),
            start_period: first(self.start_period, image.start_period),
            start_interval: first(self.start_interval, image.start_interval),
            retries: first(self.retries, image.retries),
        }
    }

    /// The probe to run, or none if the check is off or was never defined.
    pub(super) fn check(&self) -> Result<Option<Check>> {
        let time = |name: &str, value: i64, default: u64| match value {
            0 => Ok(Duration::from_secs(default)),
            1_000_000.. => Ok(Duration::from_nanos(value.unsigned_abs())),
            _ => bail!("{name} in Healthcheck cannot be less than 1ms"),
        };
        let interval = time("Interval", self.interval, 30)?;
        let timeout = time("Timeout", self.timeout, 30)?;
        let start_period = time("StartPeriod", self.start_period, 0)?;
        let start_interval = time("StartInterval", self.start_interval, 5)?;
        let retries = u32::try_from(self.retries)
            .ok()
            .context("Retries in Healthcheck cannot be negative or exceed 4294967295")?;
        let argv = match self.test.as_deref().unwrap_or_default() {
            [] => return Ok(None),
            [mode] if mode == "NONE" => return Ok(None),
            [mode, argv @ ..] if mode == "CMD" => argv.to_vec(),
            [mode, script] if mode == "CMD-SHELL" => {
                vec!["/bin/sh".into(), "-c".into(), script.clone()]
            }
            _ => bail!("expected NONE, CMD or CMD-SHELL in the Test of Healthcheck"),
        };
        let command = Options {
            argv,
            ..Options::default()
        };
        command.validate().context("invalid Healthcheck command")?;
        Ok(Some(Check {
            command,
            interval,
            timeout,
            retries: if retries == 0 { 3 } else { retries },
            start_period,
            start_interval,
        }))
    }
}

/// State of a container that has a check.
pub(super) struct Health(Monitor);

impl Health {
    pub(super) fn new(config: Option<&Config>) -> Result<Option<Box<Self>>> {
        let check = config.map(Config::check).transpose()?.flatten();
        Ok(check.map(|check| Box::new(Self(Monitor::recording(check)))))
    }

    /// The process runs. Its checks and the start period begin now.
    pub(super) fn begin(&mut self) {
        self.0.reset(Instant::now());
    }

    /// Kill and reap the current probe. The kernel keeps PID 1 of a
    /// container until every process in it has been reaped, and only this
    /// server can reap a probe. Waiting for PID 1 first would never end.
    pub(super) fn cancel(&mut self) {
        self.0.cancel();
    }

    pub(super) fn end(&mut self) {
        self.0.end();
    }

    pub(super) fn status(&self) -> &'static str {
        self.0.status()
    }

    pub(super) fn describe(&self) -> Value {
        let log: Vec<_> = self
            .0
            .results()
            .map(|entry| {
                json!({
                    "Start":timestamp(Some(entry.start)), "End":timestamp(Some(entry.end)),
                    "ExitCode":entry.code, "Output":entry.output
                })
            })
            .collect();
        json!({"Status":self.status(), "FailingStreak":self.0.failures(), "Log":log})
    }
}

impl Container {
    /// What `docker ps` appends to the time a container is up.
    pub(super) fn health_note(&self) -> &'static str {
        match self.health.as_ref().map(|health| health.0.state()) {
            None => "",
            Some(State::Starting) => " (health: starting)",
            Some(State::Healthy) => " (healthy)",
            Some(State::Unhealthy) => " (unhealthy)",
        }
    }

    /// A paused container cannot run a probe, so its health stays as it was.
    fn probing(&self) -> bool {
        self.ready && self.stopping.is_none() && !self.paused
    }

    /// Wake up in time for the next probe or the end of the current one.
    pub(super) fn watch_health(&self, fds: &mut Vec<libc::pollfd>, timeout: &mut i32) {
        let Some(health) = self.health.as_ref().filter(|_| self.probing()) else {
            return;
        };
        let wait = health
            .0
            .watch(fds)
            .saturating_duration_since(Instant::now());
        // Round up, or the loop would spin through the last millisecond.
        let wait = wait.as_micros().div_ceil(1000);
        *timeout = (*timeout).min(i32::try_from(wait).unwrap_or(i32::MAX));
    }

    pub(super) fn check_health(&mut self) -> Result<()> {
        let running = self.probing();
        let (Some(health), Some(child)) = (&mut self.health, &self.child) else {
            return Ok(());
        };
        if !running {
            health.cancel();
            return Ok(());
        }
        let before = health.0.state();
        health.0.tick(Instant::now(), child, &self.job)?;
        if health.0.state() != before {
            let action = match health.0.state() {
                State::Healthy => "health_status: healthy",
                State::Unhealthy => "health_status: unhealthy",
                State::Starting => return Ok(()),
            };
            self.events.record(action, SystemTime::now());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(value: Value) -> Result<Option<Check>> {
        Config::parse(&value)?.context("no Healthcheck")?.check()
    }

    #[test]
    fn docker_py_nulls_keep_the_defaults() -> Result<()> {
        // The Python SDK writes null for every time it was not given.
        let body = json!({"Test":["CMD-SHELL","true"],"Interval":1_000_000_000_i64,
            "Timeout":null,"Retries":null,"StartPeriod":null});
        let plain = json!({"Test":["CMD-SHELL","true"],"Interval":1_000_000_000_i64});
        assert_eq!(Config::parse(&body)?, Config::parse(&plain)?);
        assert_eq!(check(body)?.unwrap().timeout, Duration::from_secs(30));
        let all = json!({"Test":null,"Interval":null,"Timeout":null,"Retries":null,
            "StartPeriod":null,"StartInterval":null});
        assert_eq!(Config::parse(&all)?, Some(Config::default()));
        Ok(())
    }

    #[test]
    fn docker_checks_have_defaults_and_limits() -> Result<()> {
        let found = check(json!({"Test":["CMD-SHELL","test -e /ok"]}))?.unwrap();
        assert_eq!(found.command.argv, ["/bin/sh", "-c", "test -e /ok"]);
        assert_eq!(
            (found.interval, found.timeout),
            (Duration::from_secs(30), Duration::from_secs(30))
        );
        assert_eq!((found.retries, found.start_period), (3, Duration::ZERO));
        assert_eq!(found.start_interval, Duration::from_secs(5));
        let found = check(json!({
            "Test":["CMD","/bin/check","two words"], "Interval":1_000_000, "Timeout":2_500_000_000u64,
            "Retries":1, "StartPeriod":60_000_000_000u64, "StartInterval":7_000_000
        }))?
        .unwrap();
        assert_eq!(found.command.argv, ["/bin/check", "two words"]);
        assert_eq!(found.interval, Duration::from_millis(1));
        assert_eq!(found.timeout, Duration::from_millis(2500));
        assert_eq!(
            (found.retries, found.start_interval),
            (1, Duration::from_millis(7))
        );
        for value in [
            json!({"Test":["NONE"]}),
            json!({"Test":[]}),
            json!({"Interval":1_000_000_000}),
        ] {
            assert!(check(value)?.is_none());
        }
        assert!(Config::parse(&Value::Null)?.is_none());
        for value in [
            json!([]),
            json!({"Test":"true"}),
            json!({"Test":["true"]}),
            json!({"Test":["CMD"]}),
            json!({"Test":["CMD",""]}),
            json!({"Test":["CMD-SHELL"]}),
            json!({"Test":["CMD-SHELL","a","b"]}),
            json!({"Test":["CMD","true"],"Interval":999_999}),
            json!({"Test":["CMD","true"],"Timeout":-1}),
            json!({"Test":["CMD","true"],"StartPeriod":1}),
            json!({"Test":["CMD","true"],"StartInterval":10}),
            json!({"Test":["CMD","true"],"Retries":-1}),
            json!({"Test":["CMD","true"],"Extra":1}),
        ] {
            assert!(Config::parse(&value).is_err(), "{value}");
        }
        Ok(())
    }
}

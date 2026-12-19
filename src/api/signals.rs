//! Docker control requests target only a daemon-owned namespace PID 1.
//! A stop belongs to the container, so its deadline survives client disconnects.
use super::{error, filters::decode_query_value, query_args, Container, Http, Pending, Reply};
use crate::{config::Metadata, supervisor::DEFAULT_GRACE};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
pub(super) struct Config {
    pub(super) signal: Option<Box<str>>,
    pub(super) timeout: Option<u16>,
}

fn timeout(seconds: u64) -> Result<u16> {
    ensure!(seconds <= 600, "stop timeout exceeds 600 seconds");
    Ok(seconds as u16)
}

impl Config {
    pub(super) fn parse(body: &Value) -> Result<Self> {
        let mut config = Self::default();
        if let Some(value) = body.get("StopSignal") {
            let name = value.as_str().context("StopSignal must be a string")?;
            signal(name)?;
            config.signal = Some(name.into());
        }
        if let Some(value) = body.get("StopTimeout") {
            config.timeout = Some(timeout(
                value
                    .as_u64()
                    .context("StopTimeout must be a nonnegative integer")?,
            )?);
        }
        Ok(config)
    }
}

#[derive(Debug)]
pub(super) struct Stop {
    deadline: Option<Instant>,
    pub(super) done: Rc<Cell<Option<bool>>>,
    pub(super) requested: bool,
}

/// Real-time signals as Docker names them. The C library reserves two.
fn real_time(name: &str) -> Option<i32> {
    const FIRST: i32 = 34;
    const LAST: i32 = 64;
    let offset = |digits: &str| digits.parse::<u8>().ok().map(i32::from);
    let number = match name {
        "RTMIN" => FIRST,
        "RTMAX" => LAST,
        _ => match name.strip_prefix("RTMIN+") {
            Some(digits) => FIRST + offset(digits)?,
            None => LAST - offset(name.strip_prefix("RTMAX-")?)?,
        },
    };
    (FIRST..=LAST).contains(&number).then_some(number)
}

/// The signal that asks a service to stop: the user's, the image's or TERM.
pub(crate) fn stop(own: Option<&str>, image: Option<&Metadata>) -> Result<i32> {
    if let Some(name) = own {
        return signal(name).with_context(|| format!("invalid stop signal {name:?}"));
    }
    match image.and_then(Metadata::stop_signal) {
        Some(name) => {
            signal(name).with_context(|| format!("the image declares the stop signal {name:?}"))
        }
        None => Ok(libc::SIGTERM),
    }
}

pub(crate) fn signal(value: &str) -> Result<i32> {
    ensure!(value.len() <= 16, "invalid signal");
    let value = value.to_ascii_uppercase();
    if value.bytes().all(|b| b.is_ascii_digit()) {
        let number = value.parse().context("invalid signal")?;
        ensure!(
            matches!(number, 1..=31 | 34..=64),
            "expected a Linux signal from 1 to 31 or 34 to 64"
        );
        return Ok(number);
    }
    Ok(match value.strip_prefix("SIG").unwrap_or(&value) {
        "HUP" => libc::SIGHUP,
        "INT" => libc::SIGINT,
        "QUIT" => libc::SIGQUIT,
        "ILL" => libc::SIGILL,
        "TRAP" => libc::SIGTRAP,
        "ABRT" | "IOT" => libc::SIGABRT,
        "BUS" => libc::SIGBUS,
        "FPE" => libc::SIGFPE,
        "KILL" => libc::SIGKILL,
        "USR1" => libc::SIGUSR1,
        "SEGV" => libc::SIGSEGV,
        "USR2" => libc::SIGUSR2,
        "PIPE" => libc::SIGPIPE,
        "ALRM" => libc::SIGALRM,
        "TERM" => libc::SIGTERM,
        "STKFLT" => libc::SIGSTKFLT,
        "CHLD" | "CLD" => libc::SIGCHLD,
        "CONT" => libc::SIGCONT,
        "STOP" => libc::SIGSTOP,
        "TSTP" => libc::SIGTSTP,
        "TTIN" => libc::SIGTTIN,
        "TTOU" => libc::SIGTTOU,
        "URG" => libc::SIGURG,
        "XCPU" => libc::SIGXCPU,
        "XFSZ" => libc::SIGXFSZ,
        "VTALRM" => libc::SIGVTALRM,
        "PROF" => libc::SIGPROF,
        "WINCH" => libc::SIGWINCH,
        "IO" | "POLL" => libc::SIGIO,
        "PWR" => libc::SIGPWR,
        "SYS" => libc::SIGSYS,
        name => real_time(name).context("unrecognized Linux signal")?,
    })
}

fn options(config: &Config, stop: bool, query: &str) -> Result<(i32, Duration)> {
    let mut opts = query_args(query)?;
    let sig = match opts.remove("signal") {
        Some(value) => signal(&decode_query_value(value)?)?,
        None if stop => config
            .signal
            .as_deref()
            .map(signal)
            .transpose()?
            .unwrap_or(libc::SIGTERM),
        None => libc::SIGKILL,
    };
    let grace = if stop {
        match opts.remove("t") {
            Some(value) => {
                let value = decode_query_value(value)?;
                ensure!(
                    value.bytes().all(|b| b.is_ascii_digit()),
                    "invalid stop timeout"
                );
                let seconds = value.parse().context("invalid stop timeout")?;
                Duration::from_secs(timeout(seconds)?.into())
            }
            None => config
                .timeout
                .map_or(DEFAULT_GRACE, |s| Duration::from_secs(s.into())),
        }
    } else {
        Duration::ZERO
    };
    ensure!(opts.is_empty(), "unsupported stop or kill query");
    Ok((sig, grace))
}

impl Container {
    pub(super) fn control(&mut self, stop: bool, query: &str) -> Result<Reply> {
        let (sig, grace) = options(&self.options.stop, stop, query)?;
        if self.restarting() && (stop || self.ends_with(sig)) {
            self.cancel_retry();
            return Ok(Http(204, Value::Null));
        }
        if self.child.is_none() || self.reap(false)?.is_some() {
            return Ok(if stop {
                Http(304, Value::Null)
            } else {
                error(409, "container is not running")
            });
        }
        let manual = stop || self.ends_with(sig);
        let child = self.child.as_ref().unwrap();
        let force = sig == libc::SIGKILL || (stop && grace.is_zero());
        // A signal other than KILL need not end the process. Never attach a
        // timeout or implicitly kill exec sessions for a plain signal request.
        if !stop && !force {
            return Ok(match child.signal(sig) {
                Ok(()) => {
                    self.retry.manual |= manual;
                    self.events.signal(sig);
                    self.resume()?;
                    Http(204, Value::Null)
                }
                Err(_) => error(500, "could not signal container"),
            });
        }
        let deadline = (!force).then(|| Instant::now() + grace);
        if self.stopping.is_none() || force {
            let signal = if force { libc::SIGKILL } else { sig };
            if child.signal(signal).is_err() {
                return Ok(error(500, "could not signal container"));
            }
            self.events.signal(signal);
            self.resume()?;
        }
        self.retry.manual |= manual;
        let active = self.stopping.get_or_insert_with(|| Stop {
            requested: stop,
            deadline,
            done: Rc::default(),
        });
        // Concurrent stops join the first one and can only shorten its grace.
        // None means SIGKILL has already been sent, pending the final reap.
        active.requested |= stop;
        active.deadline = active.deadline.min(deadline);
        Ok(Reply::Wait(Pending::Stopped(active.done.clone())))
    }

    /// Docker takes these signals as the wish to stop the container. After
    /// any other one, the restart policy still applies.
    fn ends_with(&self, sig: i32) -> bool {
        let own = self.options.stop.signal.as_deref().map(signal);
        let own = own.and_then(Result::ok).unwrap_or(libc::SIGTERM);
        sig == libc::SIGKILL || sig == own
    }

    pub(super) fn check_stop(&mut self, timeout: &mut i32) {
        let Some(active) = &mut self.stopping else {
            return;
        };
        let Some(deadline) = active.deadline else {
            return;
        };
        // A program that does not run yet cannot react to its stop signal. Its
        // launcher may wait for files much longer than the stop may take.
        let waits = self.startup.as_ref().is_some_and(|s| s.waits);
        let deadline = deadline.checked_duration_since(Instant::now());
        let remaining = deadline.filter(|_| !waits).unwrap_or_default();
        if !remaining.is_zero() {
            // Round up to milliseconds to avoid spinning near the deadline.
            *timeout = (*timeout).min(remaining.as_nanos().div_ceil(1_000_000) as i32);
            return;
        }
        active.deadline = None;
        // Never waitpid synchronously here. The normal pidfd/pipe watches
        // drain output and reap all exec children before publishing the exit.
        if self.child.as_ref().unwrap().signal(libc::SIGKILL).is_err() {
            active.done.set(Some(false));
            self.stopping = None;
            *timeout = 0;
        } else {
            self.events.signal(libc::SIGKILL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_defaults_apply_only_to_unset_stop_options() -> Result<()> {
        use serde_json::json;
        let config = Config::parse(&json!({"StopSignal":"HUP", "StopTimeout":0}))?;
        assert_eq!(options(&config, true, "")?, (libc::SIGHUP, Duration::ZERO));
        assert_eq!(
            options(&config, false, "")?,
            (libc::SIGKILL, Duration::ZERO)
        );
        assert_eq!(
            options(&config, true, "signal=INT&t=8")?,
            (libc::SIGINT, Duration::from_secs(8))
        );
        for body in [
            json!({"StopSignal":2}),
            json!({"StopSignal":"%53IGINT"}),
            json!({"StopSignal":"bad"}),
            json!({"StopTimeout":-1}),
            json!({"StopTimeout":"0"}),
            json!({"StopTimeout":601}),
        ] {
            assert!(Config::parse(&body).is_err(), "{body}");
        }
        Ok(())
    }

    #[test]
    fn parse_standard_signals_and_bounded_timeouts() -> Result<()> {
        let options = |stop, query: &str| options(&Config::default(), stop, query);
        assert_eq!(options(false, "")?, (libc::SIGKILL, Duration::ZERO));
        assert_eq!(options(true, "")?, (libc::SIGTERM, DEFAULT_GRACE));
        for name in ["INT", "sigInt", "2", "%53IGINT"] {
            assert_eq!(options(false, &format!("signal={name}"))?.0, libc::SIGINT);
        }
        for (name, number) in [
            ("SIGRTMIN%2B3", 37),
            ("RTMIN", 34),
            ("rtmax", 64),
            ("RTMAX-14", 50),
            ("64", 64),
        ] {
            assert_eq!(options(false, &format!("signal={name}"))?.0, number);
        }
        assert_eq!(
            options(true, "signal=USR1&t=600")?,
            (libc::SIGUSR1, Duration::from_secs(600))
        );
        assert_eq!(options(true, "t=0")?.1, Duration::ZERO);
        for query in [
            "signal=0",
            "signal=-1",
            "signal=32",
            "signal=65",
            "signal=RTMIN%2B31",
            "signal=RTMAX-31",
            "signal=RTMIN%2B-1",
            "signal=NO",
            "signal=SIG",
            "signal=",
            "signal=9&signal=15",
            "signal=9%26t%3D2",
            "other=true",
        ] {
            assert!(options(true, query).is_err(), "{query}");
            assert!(options(false, query).is_err(), "{query}");
        }
        for query in [
            "t=601",
            "t=",
            "t=-1",
            "t=0&t=30",
            "t=+1",
            "t=1.0",
            "t=18446744073709551616",
        ] {
            assert!(options(true, query).is_err(), "{query}");
        }
        assert!(options(false, "t=5").is_err());
        Ok(())
    }
}

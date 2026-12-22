//! Project-wide shutdown. Keep the control socket and both log pipes active
//! while each service gets its own grace period.
use super::{handle, poll, send, Control, Service, STOP};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::Write,
    iter::Peekable,
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

/// How long a container has to stop unless it or the caller says otherwise.
/// The API uses the same time, and so does Docker.
pub(crate) const DEFAULT_GRACE: Duration = Duration::from_secs(10);
pub(crate) const MAX_GRACE: Duration = Duration::from_secs(600);
const TIMEOUT_USAGE: &str = "expected --timeout in whole seconds from 0 to 600";

pub(super) fn parse_seconds(input: &str) -> Result<Duration> {
    ensure!(input.bytes().all(|b| b.is_ascii_digit()), TIMEOUT_USAGE);
    let seconds: u64 = input.parse().context(TIMEOUT_USAGE)?;
    ensure!(seconds <= MAX_GRACE.as_secs(), TIMEOUT_USAGE);
    Ok(Duration::from_secs(seconds))
}

pub fn stop_timeout(
    args: &mut Peekable<impl Iterator<Item = OsString>>,
) -> Result<Option<Duration>> {
    match args.peek().and_then(|arg| arg.to_str()) {
        Some("-t" | "--timeout") => {
            args.next();
            let arg = args.next().context(TIMEOUT_USAGE)?;
            Ok(Some(parse_seconds(arg.to_str().context(TIMEOUT_USAGE)?)?))
        }
        Some(flag) if flag.starts_with("--timeout=") => {
            let grace = parse_seconds(&flag["--timeout=".len()..])?;
            args.next();
            Ok(Some(grace))
        }
        _ => Ok(None),
    }
}

pub fn stop(base: &Path, key: &str, grace: Option<Duration>) -> Result<i32> {
    match grace {
        // A supervisor from an older binary recognizes "down" only. Use
        // a distinct action with an invalid service name for custom grace
        // so unsupported timeouts cannot turn into immediate SIGKILL.
        Some(d) => send(base, key, &format!("shutdown timeout={}", d.as_secs()), d),
        // Only the live supervisor knows the periods from startup. Allow
        // the largest supported one without changing the legacy request.
        None if key.starts_with("compose-") => send(base, key, "down ", MAX_GRACE),
        None => send(base, key, "down ", DEFAULT_GRACE),
    }
}

pub(super) struct Shutdown {
    started: Instant,
    grace: Option<Duration>,
    waiters: Vec<UnixStream>,
}

impl Shutdown {
    pub fn new(client: Option<UnixStream>, grace: Option<Duration>) -> Self {
        Self {
            started: Instant::now(),
            grace,
            waiters: client.into_iter().collect(),
        }
    }

    pub fn wait(
        &mut self,
        control: &Control,
        jobs: &mut BTreeMap<&str, Service<'_>>,
        detached: bool,
    ) -> Result<()> {
        if self.grace == Some(Duration::ZERO) {
            return Ok(());
        }
        let mut deadlines = BTreeMap::new();
        for (&name, service) in jobs.iter_mut() {
            let end = self.started + self.grace.unwrap_or(service.task.stop_grace);
            let force = Instant::now() >= end;
            service.begin_shutdown(force)?;
            if !force && service.live().is_some() {
                deadlines.insert(name, end);
            }
        }
        let mut fds = Vec::new();
        while !deadlines.is_empty() && !STOP.load(Ordering::Relaxed) {
            fds.clear();
            fds.push(libc::pollfd {
                fd: control.listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            // Recheck STOP even if a signal arrives just before poll.
            let now = Instant::now();
            let mut wake = now + Duration::from_secs(1);
            for (&name, job) in jobs.iter_mut() {
                if let Some(&end) = deadlines.get(name) {
                    if now >= end {
                        // Do not block on reaping one service while the others
                        // still need their pipes drained and deadlines watched.
                        if let Some(child) = job.live() {
                            child.signal(libc::SIGKILL)?;
                        }
                        deadlines.remove(name);
                    } else {
                        wake = wake.min(end);
                    }
                }
                job.watch(&mut fds, &mut wake);
            }
            if deadlines.is_empty() {
                break;
            }
            if !poll(&mut fds, wake)? {
                continue;
            }
            for (&name, job) in jobs.iter_mut() {
                job.drain_shutdown(&fds)?;
                if job.live().is_none() {
                    deadlines.remove(name);
                }
            }
            if fds[0].revents & libc::POLLIN == 0
                || deadlines.is_empty()
                || deadlines.values().any(|&end| end <= Instant::now())
            {
                continue;
            }
            if let Ok((client, _)) = control.listener.accept() {
                if let Ok(Some((mut client, grace))) = handle(client, None, jobs, detached) {
                    if self.waiters.len() >= 32 {
                        let _ = client.write_all(b"\x01too many stop requests");
                    } else {
                        // A second stop may expedite cleanup, never delay it.
                        let now = Instant::now();
                        for (&name, end) in &mut deadlines {
                            *end = (*end).min(now + grace.unwrap_or(jobs[name].task.stop_grace));
                        }
                        self.waiters.push(client);
                    }
                }
            }
        }
        // The caller drops all services now. Child::drop sends SIGKILL to
        // unreaped survivors, then waits for the entire namespace to exit.
        Ok(())
    }

    pub fn acknowledge(self) {
        for mut client in self.waiters {
            let _ = client.write_all(&[0]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_bounded_whole_seconds_before_the_name() {
        for (flags, expected) in [
            ("", None),
            ("-t 0", Some(0)),
            ("--timeout 600", Some(600)),
            ("--timeout=45", Some(45)),
        ] {
            let args = format!("{flags} lab");
            let mut args = args.split_whitespace().map(OsString::from).peekable();
            assert_eq!(
                stop_timeout(&mut args).unwrap(),
                expected.map(Duration::from_secs)
            );
            assert_eq!(args.next().unwrap(), "lab");
        }
        for flags in [
            "-t",
            "-t -1",
            "--timeout 601",
            "--timeout=+2",
            "--timeout=1.5",
            "--timeout=",
            "--timeout=18446744073709551616",
        ] {
            let mut args = flags.split_whitespace().map(OsString::from).peekable();
            assert!(stop_timeout(&mut args).is_err(), "{flags}");
        }
    }
}

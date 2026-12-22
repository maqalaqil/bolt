//! A service keeps its launch settings, logs and volume leases. Only its restart policy can change.
//! Every retry gets a fresh PID 1, namespace set and disposable scratch layer.
use super::{Startup, Task};
use crate::{
    api::logs::Logs,
    health::{Monitor, State},
    pool::Gate,
    runtime,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Write,
    os::fd::{AsRawFd, OwnedFd},
    str::FromStr,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Restart {
    #[default]
    Never,
    OnFailure(Option<u32>),
    Always,
    UnlessStopped,
}

impl FromStr for Restart {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Ok(match value {
            "no" => Self::Never,
            "always" => Self::Always,
            "unless-stopped" => Self::UnlessStopped,
            "on-failure" => Self::OnFailure(None),
            _ => {
                let n = value.strip_prefix("on-failure:").context(
                    "expected restart policy no, always, unless-stopped or on-failure[:N]",
                )?;
                ensure!(n.bytes().all(|b| b.is_ascii_digit()), "invalid retry count");
                let n: u32 = n.parse().context("invalid retry count")?;
                ensure!(n > 0, "retry count must be positive");
                Self::OnFailure(Some(n))
            }
        })
    }
}

impl std::fmt::Display for Restart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Never => f.write_str("no"),
            Self::Always => f.write_str("always"),
            Self::UnlessStopped => f.write_str("unless-stopped"),
            Self::OnFailure(None) => f.write_str("on-failure"),
            Self::OnFailure(Some(count)) => write!(f, "on-failure:{count}"),
        }
    }
}

impl Restart {
    pub fn restarts_success(self) -> bool {
        matches!(self, Self::Always | Self::UnlessStopped)
    }

    fn retry(self, code: i32, restarts: u32) -> bool {
        match self {
            Self::OnFailure(limit) => code != 0 && limit.is_none_or(|max| restarts < max),
            _ => self.restarts_success(),
        }
    }
}

pub(crate) fn backoff(previous: Duration, uptime: Duration) -> Duration {
    if previous.is_zero() || uptime >= Duration::from_secs(10) {
        Duration::from_millis(100)
    } else {
        (previous * 2).min(Duration::from_secs(60))
    }
}

struct Attempt {
    child: runtime::Child,
    pidfd: Option<OwnedFd>,
    startup: Option<Startup>,
    executed: Option<Instant>,
}

enum Phase {
    Pending,
    Active(Attempt),
    Backoff { until: Instant, code: i32 },
    Exited(i32),
}

pub(super) struct Service<'a> {
    pub task: Task<'a>,
    pub logs: Logs,
    health: Option<Monitor>,
    phase: Phase,
    leases: Vec<File>,
    ever_started: bool,
    restarts: u32,
    delay: Duration,
}

impl<'a> Service<'a> {
    pub fn new(mut task: Task<'a>) -> Self {
        Self {
            health: task.health.take().map(Monitor::new),
            task,
            logs: Logs::default(),
            phase: Phase::Pending,
            leases: Vec::new(),
            ever_started: false,
            restarts: 0,
            delay: Duration::ZERO,
        }
    }

    // Only a successful exec of this specific attempt authorizes setns.
    pub fn live(&self) -> Option<&runtime::Child> {
        match &self.phase {
            Phase::Active(a) if a.executed.is_some() => Some(&a.child),
            _ => None,
        }
    }

    pub fn completed(&self) -> bool {
        matches!(self.phase, Phase::Exited(0))
    }

    pub fn started(&self) -> bool {
        self.ever_started
    }

    pub fn ready(&self) -> Result<bool> {
        let name = self.task.name;
        ensure!(
            !matches!(self.phase, Phase::Exited(_)),
            "service {name} exited before readiness"
        );
        if self.live().is_none() {
            return Ok(false);
        }
        match self.health.as_ref().map(Monitor::state) {
            Some(State::Unhealthy) => bail!("service {name} is unhealthy"),
            Some(State::Starting) => Ok(false),
            Some(State::Healthy) | None => Ok(true),
        }
    }

    pub fn due(&self, jobs: &BTreeMap<&str, Self>, now: Instant) -> Result<bool> {
        match self.phase {
            Phase::Backoff { until, .. } => return Ok(now >= until),
            Phase::Pending => (),
            _ => return Ok(false),
        }
        // Evaluate all health requirements, even when another prerequisite
        // is still starting. A failed check must unblock the waiting caller.
        let mut healthy = true;
        for name in &self.task.healthy {
            healthy &= jobs[name].ready()?;
        }
        Ok(healthy
            && self.task.started.iter().all(|n| jobs[n].started())
            && self.task.completed.iter().all(|n| jobs[n].completed()))
    }

    pub fn launch(&mut self, detached: bool) -> Result<()> {
        let task = &self.task;
        let (gate, ack) = Gate::immediate()?;
        let mut child = if detached {
            self.logs.spawn_gated(&task.image, &task.job, Some(gate))?
        } else {
            eprintln!("bolt: starting {}", task.name);
            runtime::spawn_gated(&task.image, &task.job, Some(gate), true)?
        };
        // Acquire the new lease before releasing the previous one.
        self.leases = child.take_volume_leases();
        if matches!(self.phase, Phase::Backoff { .. }) {
            self.restarts = self.restarts.saturating_add(1);
        }
        self.phase = Phase::Active(Attempt {
            pidfd: child.pidfd().ok(),
            child,
            startup: Some(Startup::new(ack)),
            executed: None,
        });
        Ok(())
    }

    pub fn watch(&mut self, fds: &mut Vec<libc::pollfd>, wake: &mut Instant) {
        let attempt = match &self.phase {
            Phase::Backoff { until, .. } => {
                *wake = (*wake).min(*until);
                return;
            }
            Phase::Active(a) => a,
            _ => return,
        };
        self.logs.watch(fds);
        let mut listen = |fd| {
            fds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
        };
        if let Some(fd) = &attempt.pidfd {
            listen(fd.as_raw_fd());
        } else {
            *wake = (*wake).min(Instant::now() + Duration::from_millis(50));
        }
        if let Some(startup) = &attempt.startup {
            listen(startup.ack.as_raw_fd());
        } else if let Some(monitor) = self.health.as_ref().filter(|_| attempt.executed.is_some()) {
            *wake = (*wake).min(monitor.watch(fds));
        }
    }

    /// Return a terminal exit code only after applying the retry policy.
    pub fn advance(
        &mut self,
        fds: &[libc::pollfd],
        detached: bool,
        selected: bool,
    ) -> Result<Option<i32>> {
        let Phase::Active(a) = &mut self.phase else {
            return Ok(None);
        };
        self.logs.drain(Some(fds));
        let status = a.child.try_wait()?;
        let now = Instant::now();
        if let Some(startup) = &mut a.startup {
            match startup.executed() {
                Ok(false) => return Ok(None),
                Ok(true) => {
                    a.executed = Some(now);
                    self.ever_started = true;
                    if let Some(monitor) = &mut self.health {
                        monitor.reset(now);
                    }
                }
                Err(e) if detached => return Err(e),
                // Preserve foreground launcher errors (including 126/127).
                // No retry or health check until exec actually succeeded.
                Err(_) => (),
            }
            a.startup = None;
        }
        let Some(code) = status else {
            if let Some(monitor) = self.health.as_mut().filter(|_| a.executed.is_some()) {
                monitor.tick(now, &a.child, &self.task.job)?;
            }
            return Ok(None);
        };

        if let Some(monitor) = &mut self.health {
            monitor.stop();
        }
        self.logs.drain(None);
        if let Some(start) = a
            .executed
            .filter(|_| !selected && self.task.restart.retry(code, self.restarts))
        {
            self.delay = backoff(self.delay, now.duration_since(start));
            self.phase = Phase::Backoff {
                until: now + self.delay,
                code,
            };
            if !detached {
                eprintln!(
                    "bolt: {} exited with {code}, restarting in {:?}",
                    self.task.name, self.delay
                );
            }
            return Ok(None);
        }
        self.leases.clear();
        self.phase = Phase::Exited(code);
        Ok(Some(code))
    }

    pub fn begin_shutdown(&mut self, force: bool) -> Result<()> {
        // Dropping the monitor cancels any in-flight probe. Never let a
        // pending launch or a retry enter the workload during shutdown.
        self.health = None;
        if let Some(child) = self.live() {
            child.signal(if force {
                libc::SIGKILL
            } else {
                self.task.stop_signal
            })?;
        } else if !matches!(self.phase, Phase::Exited(_)) {
            self.phase = Phase::Exited(125);
        }
        Ok(())
    }

    pub fn drain_shutdown(&mut self, fds: &[libc::pollfd]) -> Result<()> {
        if let Phase::Active(a) = &mut self.phase {
            self.logs.drain(Some(fds));
            if let Some(code) = a.child.try_wait()? {
                self.logs.drain(None);
                // Preserve volume leases until the entire project is gone.
                self.phase = Phase::Exited(code);
            }
        }
        Ok(())
    }

    pub fn describe(&self, out: &mut impl Write, stopping: bool) -> Result<()> {
        let name = self.task.name;
        match &self.phase {
            Phase::Pending => write!(out, "{name}\t-\tpending")?,
            Phase::Backoff { code, .. } => write!(out, "{name}\t-\trestarting (exit {code})")?,
            Phase::Exited(code) => write!(out, "{name}\t-\texited ({code})")?,
            Phase::Active(a) if a.executed.is_none() => write!(out, "{name}\t-\tstarting")?,
            Phase::Active(a) if stopping => write!(out, "{name}\t{}\tstopping", a.child.pid())?,
            Phase::Active(a) => {
                write!(out, "{name}\t{}\trunning", a.child.pid())?;
                if let Some(health) = &self.health {
                    write!(out, " ({})", health.status())?;
                }
            }
        }
        if self.task.restart != Restart::Never {
            write!(out, " [restarts={}]", self.restarts)?;
        }
        writeln!(out)?;
        Ok(())
    }

    pub fn inspect(
        &self,
        identity: &super::Identity<'_>,
        stopping: bool,
    ) -> Result<serde_json::Value> {
        let (status, exit_code) = match &self.phase {
            Phase::Pending => ("pending", None),
            Phase::Backoff { code, .. } => ("restarting", Some(*code)),
            Phase::Exited(code) => ("exited", Some(*code)),
            Phase::Active(a) if a.executed.is_none() => ("starting", None),
            Phase::Active(_) if stopping => ("stopping", None),
            Phase::Active(_) => ("running", None),
        };
        let job = &self.task.job;
        let ports = job.network.published(None)?;
        Ok(serde_json::json!({
            "name": self.task.name, "id": identity.id, "image": identity.tag,
            "started_at": identity.started_at, "pid": self.live().map(runtime::Child::pid),
            "status": status, "exit_code": exit_code, "restarts": self.restarts,
            "health": self.health.as_ref().filter(|_| status == "running").map(Monitor::status),
            "network": job.network.mode_name(), "ports": ports.lines().collect::<Vec<_>>(),
            "read_only": job.read_only, "init": job.init, "restart_policy": self.task.restart.to_string(),
            "scratch_mb": job.scratch_mb, "memory_mb": job.limits.memory.map(|bytes| bytes.div_ceil(1 << 20)),
            "cpus": job.limits.cpus(), "pids_limit": job.limits.pids,
            "mount_count": job.mounts.len(), "env_count": job.env.len(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_limits_count_relaunches_only() {
        for bad in [
            "",
            "yes",
            "always:3",
            "on-failure:",
            "on-failure:0",
            "on-failure:+1",
            "on-failure:4294967296",
        ] {
            assert!(bad.parse::<Restart>().is_err(), "{bad}");
        }
        let policy: Restart = "on-failure:2".parse().unwrap();
        assert!(policy.retry(9, 0));
        assert!(policy.retry(9, 1));
        assert!(!policy.retry(9, 2));
        assert!(!policy.retry(0, 0));
        assert!(!Restart::Never.retry(1, 0));
        assert!(Restart::OnFailure(None).retry(1, u32::MAX));
        assert!(Restart::Always.retry(0, 0));
        assert!(Restart::UnlessStopped.retry(0, 2));
    }

    #[test]
    fn exponential_backoff_caps_and_resets() {
        let mut delay = backoff(Duration::ZERO, Duration::ZERO);
        assert_eq!(delay, Duration::from_millis(100));
        assert_eq!(backoff(delay, Duration::ZERO), Duration::from_millis(200));
        for _ in 0..30 {
            delay = backoff(delay, Duration::ZERO);
        }
        assert_eq!(delay, Duration::from_secs(60));
        assert_eq!(
            backoff(delay, Duration::from_secs(10)),
            Duration::from_millis(100)
        );
    }
}

//! Change or suspend a running container. Containers without limits have no
//! cgroup until the first of these requests needs one.
use super::{docker, error, purge::Report, Container, Http, Pending, Reply, State};
use crate::limits::{Adoption, Freezer, Limits, Setup};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

/// A process that waits for a device can take long to stop. It cannot run its
/// program meanwhile, so answer the pause request after this time anyway.
const PAUSE_WAIT: Duration = Duration::from_millis(100);

/// Most processes stop within microseconds. Look often at first, so that the
/// client does not wait for a clock tick.
const AT_ONCE: Duration = Duration::from_micros(20);
const OFTEN: Duration = Duration::from_micros(50);
const EAGER: Duration = Duration::from_millis(1);

/// A change that the kernel has not finished yet. Dropping it answers the
/// request, because another request or the end of the container replaced it.
pub(super) struct Pausing {
    pause: bool,
    /// Set until the kernel has told every process.
    helper: Option<Freezer>,
    since: Instant,
    done: Report,
}

impl Pausing {
    fn answer(&self, code: u16, body: Value) {
        self.done.replace(Some((code, body)));
    }
}

impl Drop for Pausing {
    fn drop(&mut self) {
        if self.done.borrow().is_none() {
            self.answer(204, Value::Null);
        }
    }
}

fn refused(error: &dyn std::fmt::Display) -> (u16, Value) {
    let message = format!("cannot pause or unpause container: {error:#}");
    (500, json!({"message":message}))
}

/// Docker's client sends every field. Zero, null and "" leave it unchanged,
/// and -1 removes an existing task limit or CPU quota.
fn changed(limits: &Limits, body: &[u8]) -> Result<Limits> {
    let mut body: Value = serde_json::from_slice(body)?;
    let fields = body.as_object_mut().context("expected JSON object")?;
    let mut limits = limits.clone();
    if fields.get("PidsLimit").is_some_and(|v| *v == -1) {
        limits.pids = None;
    }
    fields.retain(|key, value| !docker::host_unset(key, value));
    if let Some(field) = fields.keys().find(|k| {
        matches!(k.as_str(), "ShmSize" | "Ulimits")
            || !crate::limits::HOST_FIELDS.contains(&k.as_str())
    }) {
        anyhow::bail!("cannot update container option {field:?}");
    }
    crate::limits::parse_host(fields, &mut limits)?;
    limits.validate()?;
    Ok(limits)
}

impl Container {
    /// Give the running container a cgroup if it started without one.
    /// Returns when to handle the request again, or nothing once it has one.
    fn confine(&mut self, setup: &mut Setup, commands: &[libc::pid_t]) -> Result<Option<Instant>> {
        let child = self.child.as_mut().context("container is not running")?;
        if child.group().is_some() {
            return Ok(None);
        }
        if let Some(when) = setup.advance()? {
            return Ok(Some(when));
        }
        let adoption = match &mut self.adoption {
            Some(adoption) => adoption,
            None => self.adoption.insert(Adoption::new()?),
        };
        let mut roots = vec![child.pid()];
        roots.extend(commands);
        let when = adoption.advance(&roots)?;
        if when.is_none() {
            let group = self.adoption.take().map(Adoption::finish);
            child.set_group(group.context("missing cgroup")?);
        }
        Ok(when)
    }

    fn update(
        &mut self,
        setup: &mut Setup,
        body: &[u8],
        commands: &[libc::pid_t],
    ) -> Result<Reply> {
        let limits = changed(&self.job.limits, body)?;
        if self.running() && limits != self.job.limits {
            let confined = match self.confine(setup, commands) {
                Ok(Some(when)) => return Ok(Reply::Wait(Pending::Later(when))),
                result => result,
            };
            if confined.is_ok() {
                self.count_from_now(commands);
            }
            let old = &self.job.limits;
            let group = self.child.as_ref().and_then(|c| c.group());
            let applied = confined.and_then(|_| {
                let group = group.context("missing cgroup")?;
                group.update(old, &limits).inspect_err(|_| {
                    // Never leave half of a change in place.
                    if let Err(e) = group.update(&limits, old) {
                        eprintln!("bolt: restoring container limits: {e:#}");
                    }
                })
            });
            if let Err(e) = applied {
                return Ok(error(500, &format!("cannot update container: {e:#}")));
            }
        }
        self.job.limits = limits;
        self.events.record("update", SystemTime::now());
        Ok(Http(200, json!({"Warnings":[]})))
    }

    fn pause(&mut self, setup: &mut Setup, pause: bool, commands: &[libc::pid_t]) -> Result<Reply> {
        if !self.running() {
            return Ok(error(409, "container is not running"));
        }
        // Wait for the result of an earlier change, which can still fail.
        if self.pausing.as_ref().is_some_and(|p| p.helper.is_some()) {
            return Ok(Reply::Wait(Pending::Later(Instant::now() + OFTEN)));
        }
        if self.paused == pause {
            return Ok(error(
                409,
                if pause {
                    "container is already paused"
                } else {
                    "container is not paused"
                },
            ));
        }
        if pause && self.stopping.is_some() {
            return Ok(error(409, "container is stopping"));
        }
        let confined = match self.confine(setup, commands) {
            Ok(Some(when)) => return Ok(Reply::Wait(Pending::Later(when))),
            result => result,
        };
        let group = self.child.as_ref().and_then(|c| c.group());
        let begun = confined.and_then(|_| group.context("missing cgroup")?.freeze(pause));
        let helper = match begun {
            Ok(helper) => helper,
            Err(e) => {
                let (code, body) = refused(&e);
                return Ok(Http(code, body));
            }
        };
        // A command must not enter from here on.
        self.paused = pause;
        if helper.is_none() {
            self.record_pause(pause);
        }
        let done = Report::default();
        self.pausing = Some(Pausing {
            pause,
            helper,
            since: Instant::now(),
            done: Rc::clone(&done),
        });
        self.follow_pause(false);
        let answer = done.take();
        Ok(match answer {
            Some((code, body)) => Http(code, body),
            None => Reply::Wait(Pending::Report(done)),
        })
    }

    /// Continue a change in progress. `wait` is for requests that replace it.
    fn follow_pause(&mut self, wait: bool) {
        let Some(pausing) = &mut self.pausing else {
            return;
        };
        if let Some(helper) = &mut pausing.helper {
            let Some(outcome) = helper.outcome(wait) else {
                return;
            };
            pausing.helper = None;
            pausing.since = Instant::now();
            if let Err(e) = outcome {
                let (code, body) = refused(&e);
                pausing.answer(code, body);
                self.paused = !pausing.pause;
                self.pausing = None;
                return;
            }
            let pause = pausing.pause;
            self.record_pause(pause);
        }
        let Some(Pausing { pause, since, .. }) = &self.pausing else {
            return;
        };
        let group = self.child.as_ref().and_then(|c| c.group());
        // Without its state there is nothing left to wait for.
        let stopped = || group.is_none_or(|g| g.frozen().unwrap_or(true));
        // One process stops sooner than the event loop could come back.
        while *pause && !stopped() && since.elapsed() < PAUSE_WAIT {
            if since.elapsed() >= AT_ONCE {
                return;
            }
        }
        self.pausing = None;
    }

    fn record_pause(&mut self, pause: bool) {
        let action = if pause { "pause" } else { "unpause" };
        self.events.record(action, SystemTime::now());
    }

    /// Only the client that pauses waits for this. The event loop looks at it
    /// between other requests. Returns when to look again.
    pub(super) fn check_pause(
        &mut self,
        fds: &mut Vec<libc::pollfd>,
        timeout: &mut i32,
    ) -> Option<Duration> {
        self.pausing.as_ref()?;
        self.follow_pause(false);
        let Some(pausing) = &self.pausing else {
            *timeout = 0;
            return None;
        };
        if let Some(helper) = &pausing.helper {
            fds.push(super::pollfd(helper.descriptor(), libc::POLLIN));
            return None;
        }
        let eager = pausing.since.elapsed() < EAGER;
        Some(if eager { OFTEN } else { EAGER })
    }

    /// Let a signalled container act on it, even if it was paused.
    pub(super) fn resume(&mut self) -> Result<()> {
        // The writes must not overtake each other.
        self.follow_pause(true);
        self.pausing = None;
        if std::mem::take(&mut self.paused) {
            if let Some(group) = self.child.as_ref().and_then(|c| c.group()) {
                if let Some(mut helper) = group.freeze(false)? {
                    helper.outcome(true).context("missing result")??;
                }
            }
            self.record_pause(false);
        }
        Ok(())
    }
}

impl State {
    /// Containers that start with a cgroup never have to move. Ask for it as
    /// early as possible, and keep serving meanwhile. A host without cgroups
    /// only matters to a request that needs one, which then asks again.
    pub(super) fn claim_cgroups(&mut self, timeout: &mut i32) {
        if self.claimed {
            return;
        }
        match self.cgroups.advance() {
            Ok(Some(when)) => {
                let left = when.saturating_duration_since(Instant::now());
                *timeout = (*timeout).min(left.as_nanos().div_ceil(1_000_000) as i32);
            }
            Ok(None) => {
                self.claimed = true;
                crate::limits::spare::stock();
            }
            Err(_) => self.claimed = true,
        }
    }

    /// Processes of running execs. They are not descendants of the container.
    pub(super) fn commands(&self, id: &str) -> Vec<libc::pid_t> {
        self.execs
            .values()
            .filter(|record| record.owner == id)
            .filter_map(|record| record.pid())
            .collect()
    }

    /// Handle one request, or return None for another operation.
    pub(super) fn resource_request(
        &mut self,
        id: &str,
        method: &str,
        action: &str,
        query: &str,
        body: &[u8],
    ) -> Option<Result<Reply>> {
        if !matches!(
            (method, action),
            ("POST", "update" | "pause" | "unpause") | ("GET", "stats" | "top")
        ) {
            return None;
        }
        let commands = self.commands(id);
        let Some(c) = self.jobs.get_mut(id) else {
            return Some(Ok(error(404, "unknown or ambiguous container")));
        };
        if c.child.is_some() {
            if let Err(e) = c.reap(false) {
                return Some(Err(e));
            }
        }
        if method == "POST" && !query.is_empty() {
            return Some(Err(anyhow::anyhow!("unsupported {action} query")));
        }
        Some(match action {
            "update" => c.update(&mut self.cgroups, body, &commands),
            "pause" => c.pause(&mut self.cgroups, true, &commands),
            "unpause" => c.pause(&mut self.cgroups, false, &commands),
            "stats" => c.stats(id, query, commands),
            _ => c.top(query, &commands),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updating_the_cpu_quota_keeps_the_period_and_allows_removal() -> Result<()> {
        let original = changed(
            &Limits::default(),
            br#"{"CpuQuota":25000,"CpuPeriod":50000}"#,
        )?;
        let smaller = changed(&original, br#"{"CpuQuota":12500,"CpuPeriod":0}"#)?;
        assert_eq!(smaller.cpus(), Some(0.25));
        assert_eq!(changed(&smaller, br#"{"CpuQuota":0}"#)?, smaller);
        let cleared = changed(&smaller, br#"{"CpuQuota":-1}"#)?;
        assert_eq!(cleared.cpu_quota, None);
        assert_eq!(cleared.cpu_period, Some(50000));
        assert_eq!(cleared.settings()?[0].value, "max 50000");
        assert!(changed(&original, br#"{"CpuQuota":-1,"NanoCpus":1000000000}"#).is_err());
        Ok(())
    }

    #[test]
    fn updates_keep_what_the_client_leaves_out() -> Result<()> {
        // The body of `docker update --cpus 1.5`.
        let body = br#"{"CpuShares":0,"Memory":0,"NanoCpus":1500000000,"CgroupParent":"",
            "BlkioWeight":0,"BlkioWeightDevice":null,"CpuPeriod":0,"CpuQuota":0,"CpusetCpus":"",
            "CpusetMems":"","MemoryReservation":0,"MemorySwap":0,"MemorySwappiness":null,
            "OomKillDisable":null,"PidsLimit":0,"Ulimits":null,"Devices":null,
            "RestartPolicy":{"Name":"","MaximumRetryCount":0}}"#;
        let old = Limits {
            memory: Some(64 << 20),
            pids: Some(8),
            ..Limits::default()
        };
        let new = changed(&old, body)?;
        assert_eq!((new.memory, new.pids), (old.memory, old.pids));
        assert_eq!(new.cpu_quota, Some(150_000));
        assert_eq!(changed(&new, br#"{"PidsLimit":-1}"#)?.pids, None);
        assert_eq!(changed(&new, b"{}")?, new);
        for body in [
            r#"{"Memory":1}"#,
            r#"{"MemorySwap":1048576}"#,
            r#"{"ShmSize":1048576}"#,
            r#"{"BlkioWeight":10}"#,
            r#"{"Unknown":1}"#,
            r#"{"NanoCpus":1000000000,"CpuQuota":50000}"#,
            "[]",
        ] {
            assert!(changed(&old, body.as_bytes()).is_err(), "{body}");
        }
        Ok(())
    }
}

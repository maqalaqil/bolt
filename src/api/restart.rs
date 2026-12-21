//! Manual restarts are owned by the daemon. Disconnection or renaming a
//! container cannot redirect a queued launch or turn it into a one-way stop.
use super::{
    error, ports, runtime, standby, ChildWatch, Container, Exit, Http, Pending, Reply, State,
};
use anyhow::Result;
use serde_json::Value;
use std::{
    cell::Cell,
    io,
    rc::Rc,
    time::{Instant, SystemTime},
};

#[derive(Debug, Copy, Clone)]
pub(super) enum Outcome {
    Started,
    Cancelled,
    Failed,
}

impl Outcome {
    pub(super) fn reply(self) -> Reply {
        match self {
            Self::Started => Http(204, Value::Null),
            Self::Cancelled => error(409, "restart cancelled by a later stop or removal"),
            Self::Failed => error(500, "could not restart container, check daemon logs"),
        }
    }
}

pub(super) type Completion = Rc<Cell<Option<Outcome>>>;

pub(super) struct Request {
    id: String,
    stopped: Rc<Cell<Option<bool>>>,
    /// Systemd is still making room for the container's cgroup.
    later: Option<Instant>,
    done: Completion,
}

impl Container {
    fn blocked(&self) -> Option<Reply> {
        let reason = self.record.as_ref()?.blocked.as_ref()?;
        let message = format!("this server cannot start the container: {reason}");
        Some(error(409, &message))
    }

    fn restart_denial(&self) -> Option<Reply> {
        if let Some(denied) = self.blocked() {
            Some(denied)
        } else if self.options.auto_remove {
            Some(error(409, "cannot restart an auto-remove container"))
        } else if self.child.is_some()
            && !self.job.read_only
            && !self
                .job
                .restart_layer
                .as_ref()
                .is_some_and(|layer| layer.recoverable())
        {
            Some(error(409, "writable layer unavailable for restart. Recreate the container only if its scratch files can be discarded."))
        } else {
            None
        }
    }
}

impl State {
    pub(super) fn restart(&mut self, id: &str, query: &str) -> Result<Reply> {
        let Some(c) = self.jobs.get_mut(id) else {
            return Ok(error(404, "container removed"));
        };
        if let Some(denied) = c.restart_denial() {
            return Ok(denied);
        }
        if c.stopping.is_some() {
            return Ok(error(409, "container is already stopping"));
        }
        // Validate all options before signalling. A created or exited job
        // returns 304 from stop and can start without a polling round trip.
        match c.control(true, query)? {
            Http(304 | 204, _) => self.start_container(id, true),
            Reply::Wait(Pending::Stopped(stopped)) => {
                let done = Completion::default();
                self.restarts.push(Request {
                    id: id.to_owned(),
                    stopped,
                    later: None,
                    done: done.clone(),
                });
                Ok(Reply::Wait(Pending::Restarted(done)))
            }
            other => Ok(other),
        }
    }

    pub(super) fn cancel_restart(&mut self, id: &str) {
        if let Some(index) = self.restarts.iter().position(|req| req.id == id) {
            self.restarts
                .swap_remove(index)
                .done
                .set(Some(Outcome::Cancelled));
        }
    }

    /// When a restart that waits for systemd has to go on.
    pub(super) fn wake_restarts(&self, now: Instant, timeout: &mut i32) {
        for when in self.restarts.iter().filter_map(|r| r.later) {
            let left = when.saturating_duration_since(now);
            *timeout = (*timeout).min(left.as_nanos().div_ceil(1_000_000) as i32);
        }
    }

    pub(super) fn advance_restarts(&mut self) {
        let mut index = 0;
        while index < self.restarts.len() {
            let Some(stopped) = self.restarts[index].stopped.get() else {
                index += 1;
                continue;
            };
            if self.restarts[index]
                .later
                .is_some_and(|when| Instant::now() < when)
            {
                index += 1;
                continue;
            }
            let mut request = self.restarts.swap_remove(index);
            let reply = stopped.then(|| self.start_container(&request.id, true));
            if let Some(Ok(Reply::Wait(Pending::Later(when)))) = reply {
                request.later = Some(when);
                self.restarts.insert(index, request);
                index += 1;
                continue;
            }
            let success = matches!(reply, Some(Ok(Http(204, _))));
            request.done.set(Some(if success {
                Outcome::Started
            } else {
                Outcome::Failed
            }));
        }
    }

    pub(super) fn start_container(&mut self, id: &str, restart: bool) -> Result<Reply> {
        let linked = self.resolve_links(id);
        let lender = self.lender(id);
        let Some(c) = self.jobs.get_mut(id) else {
            return Ok(error(404, "container removed"));
        };
        if let Some(denied) = c.blocked() {
            return Ok(denied);
        }
        if self.files.busy(id) {
            return Ok(error(
                409,
                "files are still being copied into this container",
            ));
        }
        // A container of an earlier server has a result but no process.
        let repeated = c.child.is_some() || c.exit.get().is_some();
        if repeated {
            if self.removals.iter().any(|(removed, ..)| removed == id) {
                return Ok(error(409, "container is being removed"));
            }
            if c.stopping.is_some() {
                return Ok(error(409, "container is stopping"));
            }
            if c.reap(false)?.is_none() {
                return Ok(Http(304, Value::Null));
            }
            if let Some(denied) = c.restart_denial() {
                return Ok(denied);
            }
        }
        // Only a container that needs a cgroup waits until systemd has made
        // room for it. Nothing has changed yet when the request comes back.
        let delegated = match c.job.delegate(&mut self.cgroups) {
            Ok(Some(when)) => return Ok(Reply::Wait(Pending::Later(when))),
            result => result.map(drop),
        };
        if repeated {
            // A prepared exec must never cross into another PID namespace.
            // The old child and its immutable exit stay visible if a port,
            // limit or other resource cannot be reacquired on this attempt.
            self.execs.retain(|_, r| r.owner != id);
            c.logs.reset_attempt(c.options.stdio);
        }
        let mut foreground = None;
        let child = match crate::pool::Gate::immediate().and_then(|(mut gate, ack)| {
            delegated?;
            // Reserve first so a collision can never run the user's command.
            linked?;
            if let Some(lender) = lender? {
                c.job.network.borrow_from(lender);
            }
            c.job.network.claim_addresses()?;
            let ports = ports::Active::reserve(c.options.ports.as_deref(), &c.job.network)?;
            // The relay's pidfd and bridge DNS activation can fail after
            // clone. A retryable start error must never run the payload.
            let release = (ports.is_some() || c.job.network.api_network().is_some())
                .then(|| gate.hold())
                .transpose()?;
            let mut child = c.logs.spawn_with(|capture| {
                if let Some((child, pin)) =
                    self.standby
                        .start(&self.retirement, &c.image, &c.job, &capture, &gate)
                {
                    c.mount_pin = pin;
                    return Ok(child);
                }
                if !self.standby.disabled
                    && !capture.tty
                    && capture.stdin.is_none()
                    && standby::eligible(&c.job)
                {
                    foreground = Some(Instant::now());
                }
                runtime::spawn_captured(&c.image, &c.job, capture, Some(gate))
            })?;
            let pidfd = if ports.is_some() {
                Some(child.pidfd()?)
            } else {
                child.pidfd().ok()
            };
            if let Some(release) = release {
                crate::pool::Gate::release(release)?;
            }
            c.pidfd = pidfd;
            c.ports = ports;
            c.startup = Some(crate::supervisor::Startup::new(ack));
            Ok(child)
        }) {
            Ok(child) => child,
            Err(e) => {
                if let Some(err) = e.downcast_ref::<io::Error>() {
                    if standby::pressure(err) {
                        self.retirement.discard();
                        self.standby.pause();
                    }
                }
                // Release pre-start subscribers but allow a later retry.
                if !repeated {
                    std::mem::take(&mut c.exit).set(Some(125));
                }
                c.job.network.deactivate();
                c.logs.reset_attempt(c.options.stdio);
                eprintln!("bolt: starting container {id}: {e:#}");
                if let Some(missing) = e.downcast_ref::<crate::image::MissingOwnership>() {
                    return Ok(error(500, &missing.to_string()));
                }
                if e.is::<crate::limits::Refused>() {
                    return Ok(error(500, &format!("{e:#}")));
                }
                if let Some(refused) = e.downcast_ref::<crate::network::Refused>() {
                    return Ok(error(500, &refused.to_string()));
                }
                return Ok(error(500, "could not launch job, check daemon logs"));
            }
        };
        let started = SystemTime::now();
        if repeated {
            c.exit = Exit::default();
            c.finished = None;
            c.ready = false;
            c.watch = ChildWatch::default();
        }
        c.started = Some(started);
        c.retry = Default::default();
        c.changed();
        c.events.record("start", started);
        if !c.job.network.enabled() {
            let elapsed = foreground.map(|start| start.elapsed());
            self.retirement.track(child.pid());
            if let Some(elapsed) = elapsed {
                self.retirement.observe_launch(elapsed);
            }
        }
        c.child = Some(child);
        if restart {
            c.events.record("restart", started);
        }
        Ok(Http(204, Value::Null))
    }
}

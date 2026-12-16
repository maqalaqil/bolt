//! Docker's restart policies: start a container again after it exited, and
//! after the server itself was restarted.
use super::{error, Container, Http, Reply, State};
use crate::supervisor::backoff;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Rule {
    #[default]
    No,
    Always,
    UnlessStopped,
    /// Only after a failure, and at most this often unless it is zero.
    OnFailure(u32),
}

impl Rule {
    /// Take the policy out of a create request, so that the rest can still
    /// be compared with the defaults of Docker's clients.
    pub(super) fn take(body: &mut Value) -> Result<Self> {
        let Some(host) = body.get_mut("HostConfig").and_then(Value::as_object_mut) else {
            return Ok(Self::No);
        };
        let Some(given) = host.remove("RestartPolicy") else {
            return Ok(Self::No);
        };
        let rule = if given.is_null() {
            Self::No
        } else {
            Self::parse(&given)?
        };
        ensure!(
            rule == Self::No || host.get("AutoRemove") != Some(&json!(true)),
            "can't create 'AutoRemove' container with restart policy"
        );
        Ok(rule)
    }

    fn parse(given: &Value) -> Result<Self> {
        let fields = given
            .as_object()
            .context("RestartPolicy must be an object")?;
        if let Some(field) = fields
            .keys()
            .find(|k| *k != "Name" && *k != "MaximumRetryCount")
        {
            bail!("unsupported RestartPolicy option {field:?}");
        }
        let name = match fields.get("Name") {
            None => "",
            Some(name) => name.as_str().context("invalid restart policy name")?,
        };
        let count = match fields.get("MaximumRetryCount") {
            None => 0,
            Some(count) => count.as_i64().context("invalid maximum retry count")?,
        };
        ensure!(
            count >= 0,
            "invalid restart policy: maximum retry count cannot be negative"
        );
        ensure!(
            count == 0 || name == "on-failure",
            "invalid restart policy: maximum retry count can only be used with 'on-failure'"
        );
        Ok(match name {
            "" | "no" => Self::No,
            "always" => Self::Always,
            "unless-stopped" => Self::UnlessStopped,
            "on-failure" => Self::OnFailure(count.try_into().context("invalid retry count")?),
            _ => bail!(
                "invalid restart policy: unknown policy '{name}'; use one of 'no', 'always', 'on-failure', or 'unless-stopped'"
            ),
        })
    }

    pub(super) fn inspect(self) -> Value {
        let (name, count) = match self {
            Self::No => ("no", 0),
            Self::Always => ("always", 0),
            Self::UnlessStopped => ("unless-stopped", 0),
            Self::OnFailure(count) => ("on-failure", count),
        };
        json!({"Name":name,"MaximumRetryCount":count})
    }

    fn applies(self, code: i32, restarts: u32) -> bool {
        match self {
            Self::No => false,
            Self::Always | Self::UnlessStopped => true,
            Self::OnFailure(limit) => code != 0 && (limit == 0 || restarts < limit),
        }
    }
}

/// What has happened since somebody last started the container.
#[derive(Debug, Default)]
pub(super) struct Retry {
    pub(super) count: u32,
    /// The user stopped it. Only "always" ignores that, and only when the
    /// server is restarted.
    pub(super) manual: bool,
    delay: Duration,
    due: Option<Instant>,
}

impl Container {
    pub(super) fn restarting(&self) -> bool {
        self.retry.due.is_some()
    }

    /// Decide what follows an exit that was just recorded.
    pub(super) fn plan_restart(&mut self, code: i32, uptime: Duration) {
        let rule = self.options.restart;
        if self.retry.manual || self.stopping.is_some() || !rule.applies(code, self.retry.count) {
            return;
        }
        self.retry.delay = backoff(self.retry.delay, uptime);
        self.retry.due = Some(Instant::now() + self.retry.delay);
        self.retry.count += 1;
    }

    /// Start again what the previous server ran.
    pub(super) fn resume(&mut self) {
        let wanted = match self.options.restart {
            Rule::UnlessStopped => !self.retry.manual,
            Rule::OnFailure(_) if self.retry.manual => false,
            rule => rule.applies(self.exit.get().unwrap_or(0), self.retry.count),
        };
        if wanted && self.started.is_some() {
            self.retry.due = Some(Instant::now());
        }
    }

    /// Stop or kill a container between two attempts.
    pub(super) fn cancel_retry(&mut self) -> bool {
        self.retry.due.take().is_some() && {
            self.retry.manual = true;
            self.changed();
            true
        }
    }

    pub(super) fn retry_due(&self, now: Instant, timeout: &mut i32) -> bool {
        let Some(due) = self.retry.due else {
            return false;
        };
        let left = due.saturating_duration_since(now);
        *timeout = (*timeout).min(left.as_nanos().div_ceil(1_000_000) as i32);
        left.is_zero()
    }
}

impl State {
    /// Start a container for its policy. A failure, such as a port that is
    /// still in use, counts as another attempt.
    pub(super) fn retry(&mut self, base: &Path, id: &str) {
        let Some(container) = self.jobs.get_mut(id) else {
            return;
        };
        let mut retry = std::mem::take(&mut container.retry);
        retry.due = None;
        let started = matches!(self.start_container(base, id, false), Ok(Http(204, _)));
        let Some(container) = self.jobs.get_mut(id) else {
            return;
        };
        container.retry = retry;
        if !started {
            let code = container.exit.get().filter(|code| *code != 0);
            container.plan_restart(code.unwrap_or(128), Duration::ZERO);
        }
    }
}

pub(super) fn denied(id: &str, action: &str) -> Reply {
    let message = match action {
        "remove" => format!("cannot remove container {id:?}: container is restarting: stop the container before removing or force remove"),
        _ => format!("Container {id} is restarting, wait until the container is running"),
    };
    error(409, &message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take(policy: Value, remove: bool) -> Result<Rule> {
        let mut body = json!({"HostConfig":{"RestartPolicy":policy,"AutoRemove":remove}});
        let rule = Rule::take(&mut body)?;
        assert!(body["HostConfig"].get("RestartPolicy").is_none());
        Ok(rule)
    }

    #[test]
    fn policies_are_checked_like_in_docker() {
        for (name, count, rule) in [
            ("", 0, Rule::No),
            ("no", 0, Rule::No),
            ("always", 0, Rule::Always),
            ("unless-stopped", 0, Rule::UnlessStopped),
            ("on-failure", 0, Rule::OnFailure(0)),
            ("on-failure", 3, Rule::OnFailure(3)),
        ] {
            let policy = json!({"Name":name,"MaximumRetryCount":count});
            assert_eq!(take(policy, false).unwrap(), rule);
        }
        assert_eq!(take(Value::Null, true).unwrap(), Rule::No);
        for (policy, remove, message) in [
            (json!({"Name":"always"}), true, "AutoRemove"),
            (
                json!({"Name":"always","MaximumRetryCount":3}),
                false,
                "only be used",
            ),
            (
                json!({"Name":"on-failure","MaximumRetryCount":-1}),
                false,
                "negative",
            ),
            (json!({"Name":"x"}), false, "unknown policy 'x'"),
            (json!({"Name":1}), false, "name"),
            (json!({"Name":"no","Delay":1}), false, "Delay"),
            (json!("always"), false, "object"),
        ] {
            let error = take(policy, remove).unwrap_err().to_string();
            assert!(error.contains(message), "{error}");
        }
    }

    #[test]
    fn failures_count_up_to_the_limit() {
        assert!(Rule::Always.applies(0, 1000) && Rule::UnlessStopped.applies(1, 0));
        assert!(!Rule::No.applies(1, 0) && !Rule::OnFailure(0).applies(0, 0));
        assert!(Rule::OnFailure(0).applies(1, 1000) && Rule::OnFailure(2).applies(1, 1));
        assert!(!Rule::OnFailure(2).applies(1, 2));
    }
}

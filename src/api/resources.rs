//! Change or suspend a running container. Containers without limits have no
//! cgroup until the first of these requests needs one.
use super::{docker, error, Container, Http, Reply, State};
use crate::limits::Limits;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::SystemTime;

/// Docker's client sends every field. Zero, null and "" leave it unchanged,
/// and -1 removes the limit on tasks.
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
    // A new memory limit without a new total keeps the total, as in Docker.
    if fields.contains_key("CpuQuota") || fields.contains_key("CpuPeriod") {
        ensure!(
            !fields.contains_key("NanoCpus"),
            "choose NanoCpus or CpuQuota and CpuPeriod"
        );
    }
    crate::limits::parse_host(fields, &mut limits)?;
    limits.validate()?;
    Ok(limits)
}

impl Container {
    pub(super) fn running(&self) -> bool {
        self.child.is_some() && self.exit.get().is_none()
    }

    fn update(&mut self, body: &[u8], commands: &[libc::pid_t]) -> Result<Reply> {
        let limits = changed(&self.job.limits, body)?;
        if self.running() && limits != self.job.limits {
            let old = &self.job.limits;
            let child = self.child.as_mut().unwrap();
            let applied = child.confine(commands).and_then(|group| {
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

    fn pause(&mut self, pause: bool, commands: &[libc::pid_t]) -> Result<Reply> {
        if !self.running() {
            return Ok(error(409, "container is not running"));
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
        let child = self.child.as_mut().unwrap();
        if let Err(e) = child.confine(commands).and_then(|g| g.freeze(pause)) {
            return Ok(error(500, &format!("cannot pause container: {e:#}")));
        }
        self.paused = pause;
        let action = if pause { "pause" } else { "unpause" };
        self.events.record(action, SystemTime::now());
        Ok(Http(204, Value::Null))
    }

    /// Let a signalled container act on it, even if it was paused.
    pub(super) fn resume(&mut self) -> Result<()> {
        if std::mem::take(&mut self.paused) {
            if let Some(group) = self.child.as_ref().and_then(|c| c.group()) {
                group.freeze(false)?;
            }
            self.events.record("unpause", SystemTime::now());
        }
        Ok(())
    }
}

impl State {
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
            "update" => c.update(body, &commands),
            "pause" => c.pause(true, &commands),
            "unpause" => c.pause(false, &commands),
            "stats" => c.stats(id, query, commands),
            _ => c.top(query, &commands),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

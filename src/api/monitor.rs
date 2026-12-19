//! Read-only Docker metadata for the live, in-memory job table.
use super::{boolean, error, query_args, resolver, Container, Http, Reply, State};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

// Docker inspect timestamps are RFC 3339 UTC, with year 1 for unset events.
pub(crate) fn timestamp(at: Option<SystemTime>) -> String {
    let Some(at) = at else {
        return "0001-01-01T00:00:00Z".into();
    };
    let t = seconds(at) as i64;
    let mut tm = std::mem::MaybeUninit::uninit();
    // SAFETY: gmtime_r receives valid storage and initializes it on success.
    let tm = unsafe {
        if libc::gmtime_r(&t, tm.as_mut_ptr()).is_null() {
            return "0001-01-01T00:00:00Z".into();
        }
        tm.assume_init()
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        at.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos()
    )
}

impl Container {
    pub(super) fn name(&self, id: &str) -> String {
        match self.custom_name.as_deref() {
            Some(name) => format!("/{name}"),
            None => format!("/bolt-{}", &id[..12]),
        }
    }

    fn state(&self) -> &'static str {
        if self.restarting() {
            "restarting"
        } else if self.exit.get().is_some() {
            "exited"
        } else if self.paused {
            "paused"
        } else if self.child.is_some() {
            "running"
        } else {
            "created"
        }
    }

    fn status(&self) -> String {
        let elapsed = |t: SystemTime| t.elapsed().unwrap_or_default().as_secs();
        if let (Some(code), Some(finished)) = (self.exit.get(), self.finished) {
            let state = if self.restarting() {
                "Restarting"
            } else {
                "Exited"
            };
            format!("{state} ({code}) {} seconds ago", elapsed(finished))
        } else if let Some(started) = self.started {
            // Docker leaves out the health of a paused container.
            let suffix = if self.paused {
                " (Paused)"
            } else {
                self.health_note()
            };
            format!("Up {} seconds{suffix}", elapsed(started))
        } else {
            "Created".into()
        }
    }

    fn mount_points(&self) -> &[Value] {
        self.options
            .mounts
            .as_ref()
            .map_or(&[], |info| info.points.as_slice())
    }

    pub(super) fn inspect(&self, id: &str, query: &str) -> Result<Reply> {
        ensure!(
            query.is_empty() || query == "size=0",
            "unsupported inspect query"
        );
        let job = &self.job;
        let running = self.running();
        let pid = self
            .child
            .as_ref()
            .filter(|_| running)
            .map_or(0, |c| c.pid());
        let argv: Vec<_> = job.args.iter().map(|s| s.to_string_lossy()).collect();
        // Config keeps the two arrays separate. Path and Args describe exec.
        let (entrypoint, cmd) = argv.split_at(job.entrypoint.as_ref().map_or(0, Vec::len));
        let env: Vec<_> = job
            .env
            .iter()
            .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
            .collect();
        let mut details = json!({
            "Id":id, "Name":self.name(id), "Created":timestamp(Some(self.created)),
            "Image":self.image_id, "Path":argv[0], "Args":&argv[1..],
            "State":{
                "Status":self.state(), "Running":running || self.restarting(), "Restarting":self.restarting(), "Paused":self.paused, "Pid":pid, "ExitCode":self.exit.get().unwrap_or(0),
                "OOMKilled":self.child.as_ref().is_some_and(|c| c.out_of_memory()),
                "StartedAt":timestamp(self.started), "FinishedAt":timestamp(self.finished)
            },
            "Config":{
                "Image":self.tag, "User":job.user.as_str(), "Hostname":job.hostname, "Domainname":job.network.dns().domain, "Env":env,
                "ExposedPorts":self.options.exposed_ports(),
                "AttachStdout":self.options.attach[0], "AttachStderr":self.options.attach[1], "AttachStdin":self.options.stdio.attach,
                "OpenStdin":self.options.stdio.open, "StdinOnce":self.options.stdio.once,
                "StopSignal":self.options.stop.signal.as_deref().unwrap_or_default(),
                "StopTimeout":self.options.stop.timeout,
                "Entrypoint":(!entrypoint.is_empty()).then_some(entrypoint),
                "Cmd":(!cmd.is_empty()).then_some(cmd),
                "Volumes":self.options.mounts.as_ref().filter(|info| !info.volumes.is_empty()).map(|info| &info.volumes),
                "WorkingDir":job.cwd.to_string_lossy(), "Tty":self.options.stdio.terminal.is_some(),
                "Labels":self.options.labels.map()
            },
            "HostConfig":{
                "NetworkMode":self.network_mode(), "ReadonlyRootfs":job.read_only, "Init":job.init.then_some(true),
                "PortBindings":self.options.ports.as_ref().map(|p|p.bindings()),
                "PublishAllPorts":self.options.ports.as_ref().is_some_and(|p|p.all()),
                "Dns":resolver::servers(job), "DnsSearch":job.network.dns().search, "DnsOptions":job.network.dns().options,
                "ExtraHosts":resolver::added(job),
                "Binds":self.options.mounts.as_ref().map(|info|&info.binds),
                "Mounts":self.options.mounts.as_ref().map(|info|&info.mounts),
                "VolumesFrom":self.options.mounts.as_ref().filter(|info| !info.others.is_empty()).map(|info|&info.others),
                "Tmpfs":self.options.mounts.as_ref().filter(|info| !info.tmpfs.is_empty()).map(|info|&info.tmpfs),
                "GroupAdd":(!job.groups.is_empty()).then_some(&job.groups),
                "CapAdd":(!job.privileges.add.is_empty()).then_some(&job.privileges.add),
                "CapDrop":(!job.privileges.drop.is_empty()).then_some(&job.privileges.drop),
                "Privileged":job.privileges.privileged,
                "SecurityOpt":job.privileges.security_options(),
                "MaskedPaths":crate::runtime::paths::masked(&job.privileges),
                "ReadonlyPaths":crate::runtime::paths::read_only(&job.privileges),
                "AutoRemove":self.options.auto_remove,
                "ConsoleSize":self.options.stdio.terminal.unwrap_or_default(),
                "RestartPolicy":self.options.restart.inspect(),
                "LogConfig":self.options.log.inspect()
            },
            "Mounts":self.mount_points(), "NetworkSettings":{"Ports":self.port_map(),"Networks":self.network_settings(id)},
            "RestartCount":self.retry.count,
            "BoltLogsTruncated":self.logs.lost()
        });
        if let Some(host) = details["HostConfig"].as_object_mut() {
            job.limits.describe(host);
        }
        if let Some(config) = &self.options.health {
            details["Config"]["Healthcheck"] = json!(config);
        }
        if let Some(health) = &self.health {
            details["State"]["Health"] = health.describe();
        }
        Ok(Http(200, details))
    }
}

impl State {
    pub(super) fn list(&self, base: &std::path::Path, query: &str) -> Result<Reply> {
        let mut args = query_args(query)?;
        let all = boolean(args.remove("all"))?;
        // The Python SDK sends limit=-1. As in Docker, only a positive
        // limit limits.
        let limit = args
            .remove("limit")
            .map(str::parse::<i64>)
            .transpose()?
            .map_or(0, |n| usize::try_from(n).unwrap_or(0));
        let filters = super::filters::Filters::parse(args.remove("filters"))?;
        // The Python SDK also sends trunc_cmd, which Docker no longer reads.
        boolean(args.remove("trunc_cmd"))?;
        ensure!(
            !boolean(args.remove("size"))? && args.is_empty(),
            "unsupported list query"
        );
        let images = filters.ancestor_ids(base, self.jobs.values().map(|c| c.image_id.as_str()))?;
        // Resolve both anchors against the full table before applying any
        // other predicate. Sequence is unique even within a clock tick.
        let resolve = |name: &str| {
            self.jobs
                .get(self.expand_id(name, true).as_ref())
                .map(|c| c.sequence)
                .ok_or(())
        };
        let (Ok(before), Ok(since)) = (
            filters.before.as_deref().map(resolve).transpose(),
            filters.since.as_deref().map(resolve).transpose(),
        ) else {
            return Ok(error(404, "unknown or ambiguous container in list filter"));
        };
        let mut jobs: Vec<_> = self
            .jobs
            .iter()
            .filter_map(|(id, c)| {
                if before.is_some_and(|upper| c.sequence >= upper)
                    || since.is_some_and(|lower| c.sequence <= lower)
                    || !filters.matches_exit(c.exit.get())
                    || !filters.matches_health(c.health.as_ref().map(|health| health.status()))
                    || !filters.matches_labels(&c.options.labels)
                    || !filters.matches_mounts(&c.job.mounts)
                    || images
                        .as_ref()
                        .is_some_and(|ids| !ids.contains(&c.image_id))
                    || !(filters.matches_network(c.network_mode())
                        || c.job.network.networks().iter().any(|e| {
                            filters.matches_network(e.network())
                                || e.id().is_some_and(|id| filters.matches_network(id))
                        }))
                    || !filters.matches_ports(c.exposed_ports(), c.assigned())
                {
                    return None;
                }
                let name = c.name(id);
                filters
                    .matches(id, &name, c.state(), all || limit != 0)
                    .then_some((id, c, name))
            })
            .collect();
        jobs.sort_unstable_by_key(|(_, c, _)| std::cmp::Reverse(c.sequence));
        if limit != 0 {
            jobs.truncate(limit);
        }
        let rows = jobs
            .into_iter()
            .map(|(id, c, name)| {
                // Avoid replicating a 64 KiB command for every entry in a list.
                // Inspect returns all original arguments.
                let mut command = c
                    .job
                    .args
                    .iter()
                    .map(|s| s.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(" ");
                if command.len() > 512 {
                    command = command.chars().take(128).collect();
                    command.push('…');
                }
                json!({
                    "Id":id, "Names":[name], "Image":c.tag, "ImageID":c.image_id,
                    "Command":command, "Created":seconds(c.created), "State":c.state(),
                    "Status":c.status(), "Labels":c.options.labels.map(), "Ports":c.summary_ports(), "Mounts":c.mount_points(),
                    "HostConfig":{"NetworkMode":c.network_mode()}, "NetworkSettings":{"Networks":c.network_settings(id)}
                })
            })
            .collect();
        Ok(Http(200, serde_json::Value::Array(rows)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timestamps_are_utc() {
        assert_eq!(timestamp(None), "0001-01-01T00:00:00Z");
        assert_eq!(
            timestamp(Some(UNIX_EPOCH)),
            "1970-01-01T00:00:00.000000000Z"
        );
    }
}

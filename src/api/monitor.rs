//! Read-only Docker metadata for the live, in-memory job table.
use super::{boolean, query_args, Container, Http, Reply, State};
use anyhow::{ensure, Result};
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

// Docker inspect timestamps are RFC 3339 UTC, with year 1 for unset events.
fn timestamp(at: Option<SystemTime>) -> String {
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

fn name(id: &str) -> String {
    format!("/bolt-{}", &id[..12])
}

impl Container {
    fn state(&self) -> &'static str {
        if self.exit.get().is_some() {
            "exited"
        } else if self.child.is_some() {
            "running"
        } else {
            "created"
        }
    }

    fn status(&self) -> String {
        let elapsed = |t: SystemTime| t.elapsed().unwrap_or_default().as_secs();
        if let (Some(code), Some(finished)) = (self.exit.get(), self.finished) {
            format!("Exited ({code}) {} seconds ago", elapsed(finished))
        } else if let Some(started) = self.started {
            format!("Up {} seconds", elapsed(started))
        } else {
            "Created".into()
        }
    }

    pub(super) fn inspect(&self, id: &str, query: &str) -> Result<Reply> {
        ensure!(
            query.is_empty() || query == "size=0",
            "unsupported inspect query"
        );
        let job = &self.job;
        let running = self.state() == "running";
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
        Ok(Http(
            200,
            json!({
                "Id":id, "Name":name(id), "Created":timestamp(Some(self.created)),
                "Image":self.image_id, "Path":argv[0], "Args":&argv[1..],
                "State":{
                    "Status":self.state(), "Running":running, "Pid":pid, "ExitCode":self.exit.get().unwrap_or(0),
                    "StartedAt":timestamp(self.started), "FinishedAt":timestamp(self.finished)
                },
                "Config":{
                    "Image":self.tag, "Hostname":job.hostname, "Env":env,
                    "Entrypoint":(!entrypoint.is_empty()).then_some(entrypoint),
                    "Cmd":(!cmd.is_empty()).then_some(cmd),
                    "WorkingDir":job.cwd.to_string_lossy(), "Tty":false, "Labels":{}
                },
                "HostConfig":{
                    "NetworkMode":"none", "ReadonlyRootfs":job.read_only,
                    "Memory":job.limits.memory_mb.unwrap_or_default() << 20,
                    "PidsLimit":job.limits.pids,
                    "NanoCpus":(job.limits.cpus.unwrap_or_default() * 1_000_000_000.0).round() as u64,
                    "LogConfig":{"Type":"local","Config":{}}
                },
                "Mounts":[], "NetworkSettings":{"Ports":{},"Networks":{}},
                "BoltLogsTruncated":self.logs.truncated
            }),
        ))
    }
}

impl State {
    // Inspect, logs and exec allow a generated name or the short ID shown in ps.
    // Resolve uniquely even if two records have the same prefix.
    pub(super) fn read_id(&self, requested: &str) -> Option<String> {
        let prefix = requested.strip_prefix("bolt-").unwrap_or(requested);
        if prefix.len() < 12 || (prefix != requested && prefix.len() != 12) {
            return None;
        }
        let mut ids = self.jobs.keys().filter(|s| s.starts_with(prefix));
        let first = ids.next()?;
        ids.next().is_none().then(|| first.clone())
    }

    pub(super) fn list(&self, query: &str) -> Result<Reply> {
        let mut args = query_args(query)?;
        let all = boolean(args.remove("all"))?;
        let limit = args
            .remove("limit")
            .map(str::parse::<usize>)
            .transpose()?
            .unwrap_or(0);
        ensure!(
            !boolean(args.remove("size"))? && args.is_empty(),
            "unsupported list query"
        );
        let mut jobs: Vec<_> = self
            .jobs
            .iter()
            .filter(|(_, c)| all || c.state() == "running")
            .collect();
        jobs.sort_unstable_by_key(|(_, c)| std::cmp::Reverse(c.sequence));
        if limit != 0 {
            jobs.truncate(limit);
        }
        let rows = jobs
            .into_iter()
            .map(|(id, c)| {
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
                    "Id":id, "Names":[name(id)], "Image":c.tag, "ImageID":c.image_id,
                    "Command":command, "Created":seconds(c.created), "State":c.state(),
                    "Status":c.status(), "Labels":{}, "Ports":[], "Mounts":[],
                    "HostConfig":{"NetworkMode":"none"}, "NetworkSettings":{"Networks":{}}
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

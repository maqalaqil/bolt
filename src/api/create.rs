//! Turn a create request into a container, when it arrives and again when
//! another server takes over the store.
use super::{
    docker, error, logs, parse_create, records, ChildWatch, Container, CreateOptions, Exit, Http,
    Reply, State,
};
use crate::{image::Resolved, logfile::Writer, runtime};
use anyhow::{Error, Result};
use serde_json::json;
use std::{path::Path, time::SystemTime};

/// What a container keeps from the moment of its creation.
pub(super) struct Origin<'a> {
    pub(super) id: &'a str,
    pub(super) sequence: u64,
    pub(super) created: SystemTime,
    pub(super) name: Option<Box<str>>,
    pub(super) restored: bool,
}

impl State {
    pub(super) fn create_container(
        &mut self,
        base: &Path,
        query: &str,
        body: &[u8],
    ) -> Result<Reply> {
        let name = docker::create_query(query, body)?;
        // A deferred pull replays the entire request. Check again on replay,
        // and reserve a name only on successful insert.
        if name.as_ref().is_some_and(|n| self.name_taken(n)) {
            return Ok(error(409, "container name is already in use"));
        }
        if self.jobs.len() >= 64 {
            return Ok(error(409, "remove containers before creating more"));
        }
        let (tag, mut job, mut options) = parse_create(body)?;
        if let Some(info) = &options.mounts {
            for other in info.others() {
                let (name, read_only) = other?;
                let Some(other) = self.jobs.get(self.expand_id(name, true).as_ref()) else {
                    return Ok(error(404, &format!("No such container: {name}")));
                };
                crate::mounts::inherit(&mut job.mounts, &other.job.mounts, read_only);
            }
            info.declare(&mut job.mounts)?;
            self.shares.authorize(base, &mut job.mounts)?;
        }
        let (image, _) = match self.lookup(base, &tag) {
            Ok(p) => p,
            Err(reply) => return Ok(reply),
        };
        image.apply(&mut job, false)?;
        if let Some(metadata) = image.metadata() {
            options.inherit(metadata, &mut job.mounts)?;
        }
        if !job.user.is_root() || !job.groups.is_empty() {
            runtime::identity::require()?;
        }
        self.configure_network(&mut job.network, name.as_deref())?;
        self.resolve_share(&mut job)?;
        if let Some(ports) = options.ports.as_deref() {
            self.check_network_ids(ports.network_ids())?;
        }
        let created = SystemTime::now();
        let id = self.new_id(created);
        let origin = Origin {
            id: &id,
            sequence: self.next,
            created,
            name,
            restored: false,
        };
        let (mut container, failure) = self.assemble(base, origin, &image, tag, job, options);
        if let Some(error) = failure {
            return Err(error);
        }
        if container.options.auto_remove {
            self.auto_remove.push((id.clone(), container.exit.clone()));
        } else {
            if !container.job.read_only {
                container.job.restart_layer = Some(Default::default());
            }
            let request = std::str::from_utf8(body)?.to_owned();
            container.record = Some(records::Entry::new(request, image.reference()));
        }
        container.events.record("create", created);
        let warnings = container
            .options
            .ports
            .as_ref()
            .map_or(&[][..], |ports| ports.warnings());
        let reply = Http(201, json!({"Id":id,"Warnings":warnings}));
        self.jobs.insert(id, container);
        Ok(reply)
    }

    /// Also return why the volumes are unavailable, if they are. The result
    /// can still be shown and removed, but not started.
    pub(super) fn assemble(
        &mut self,
        base: &Path,
        origin: Origin,
        image: &Resolved,
        tag: String,
        mut job: runtime::Job,
        mut options: CreateOptions,
    ) -> (Container, Option<Error>) {
        if options.stdio.terminal.is_some() && !job.env.iter().any(|(k, _)| k == "TERM") {
            job.env.push(("TERM".into(), "xterm".into()));
        }
        job.configure_node();
        // Socket controllers need to distinguish a sibling's address from
        // their own loopback. Keep explicit image and client settings.
        if job.mounts.iter().any(|mount| mount.engine_socket())
            && !job.env.iter().any(|(key, _)| key == "container")
        {
            job.env.push(("container".into(), "bolt".into()));
        }
        let failure = options.mounts.as_mut().and_then(|info| {
            info.prepare(base, &job.mounts, |name| self.events.volume(name, "create"))
                .err()
        });
        // A bad health check is refused at create time. A restored record
        // passed that check once, so this never fails for one.
        let (health, failure) = match super::health::Health::new(options.health.as_deref()) {
            Ok(health) => (health, failure),
            Err(error) => (None, failure.or(Some(error))),
        };
        let mut logs = logs::Logs::new(options.stdio);
        if options.log.stores() {
            let path = records::log_path(base, origin.id);
            // Only a container of an earlier server can have a log already.
            logs.store(if origin.restored {
                Writer::reopen(path, options.log.limits)
            } else {
                Writer::new(path, options.log.limits)
            });
        }
        let name = origin.name.as_deref();
        let container = Container {
            events: self
                .events
                .container(origin.id, name, &tag, options.labels.clone()),
            record: None,
            sequence: origin.sequence,
            custom_name: origin.name,
            logs,
            options,
            removed: None,
            tag,
            created: origin.created,
            started: None,
            finished: None,
            image_id: format!("sha256:{}", image.id()),
            image: image.root.clone(),
            job,
            child: None,
            pidfd: None,
            mount_pin: None,
            ports: None,
            exit: Exit::default(),
            startup: None,
            ready: false,
            watch: ChildWatch::default(),
            stopping: None,
            health,
            paused: false,
            pausing: None,
            adoption: None,
            unlimited: None,
            retry: Default::default(),
        };
        (container, failure)
    }
}

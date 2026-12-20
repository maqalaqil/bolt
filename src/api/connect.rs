//! Connect API containers to networks and disconnect them, live if they run.
use super::{error, networks, Container, Http, Reply, State};
use crate::network::{Endpoint, NetworkRequest, Target};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::{
    thread,
    time::{Duration, Instant},
};

const STARTING: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Connect {
    container: String,
    #[serde(default)]
    endpoint_config: Value,
    // docker-java includes this unused property in network connect calls.
    // A unit accepts JSON null only. Real endpoint options still go through
    // the regular EndpointConfig checks.
    #[serde(default, rename = "containerConfig")]
    _container_config: (),
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Disconnect {
    container: String,
    #[serde(default)]
    force: bool,
}

impl Container {
    /// True while the program runs. A start that is under way finishes first.
    fn settled(&mut self) -> Result<bool> {
        let deadline = Instant::now() + STARTING;
        while self.child.is_some() && self.exit.get().is_none() {
            if self.can_exec()? {
                return Ok(true);
            }
            ensure!(self.stopping.is_none(), "the container is stopping");
            ensure!(Instant::now() < deadline, "the container is still starting");
            thread::sleep(Duration::from_millis(1));
        }
        Ok(false)
    }

    fn change_network(
        &mut self,
        change: impl FnOnce(&mut crate::network::Mode, Option<&Target>) -> Result<bool>,
    ) -> Result<()> {
        let running = self.settled()?;
        let handle = self.pidfd.as_ref().filter(|_| running);
        let target = match (&self.child, handle) {
            (Some(child), Some(handle)) => Some(Target {
                pid: child.pid(),
                handle,
            }),
            _ => None,
        };
        ensure!(
            !running || target.is_some(),
            "this kernel cannot pin a running container"
        );
        let moved = change(&mut self.job.network, target.as_ref())?;
        if let (true, Some(ports), Some(handle)) = (moved, &mut self.ports, &self.pidfd) {
            ports
                .renew(&self.job.network, handle)
                .context("moving published ports")?;
        }
        Ok(())
    }
}

impl State {
    /// `networks/NAME/connect` and `networks/NAME/disconnect`.
    pub(super) fn network_action(&mut self, path: &str, body: &[u8]) -> Result<Reply> {
        let (key, action) = path.rsplit_once('/').context("unknown endpoint")?;
        crate::mounts::validate_name(key)?;
        let (container, request) = match action {
            "connect" => {
                let body: Connect = serde_json::from_slice(body)?;
                let request = networks::endpoint(key, &body.endpoint_config)?;
                if let Some(id) = body.endpoint_config["NetworkID"]
                    .as_str()
                    .filter(|i| !i.is_empty())
                {
                    self.check_network_ids(&[(key.to_owned(), id.to_owned())])?;
                }
                (body.container, Some(request))
            }
            "disconnect" => {
                let body: Disconnect = serde_json::from_slice(body)?;
                // Forcing removes endpoints that a lost engine left behind.
                // Bolt keeps none.
                let _ = body.force;
                (body.container, None)
            }
            _ => return Ok(error(404, "unknown endpoint")),
        };
        let Some(network) = self.network_name(key)? else {
            return Ok(error(404, &format!("network {key} not found")));
        };
        let id = self.expand_id(&container, false).into_owned();
        let Some(c) = self.jobs.get(&id) else {
            return Ok(error(404, "unknown or ambiguous container"));
        };
        if c.job.network.api_network().is_none() || !networks::bridged(&network) {
            return Ok(error(
                403,
                "containers without a bridge network of their own cannot join others",
            ));
        }
        let all = c.job.network.networks();
        let position = all.iter().position(|e| e.network() == network);
        let result = match (request, position) {
            (Some(_), Some(_)) => {
                let text = format!("container is already connected to network {network}");
                return Ok(error(403, &text));
            }
            (None, None) => {
                let text = format!("container is not connected to network {network}");
                return Ok(error(403, &text));
            }
            (Some(request), None) => self.connect(&id, request),
            (None, Some(index)) => {
                let c = self.jobs.get_mut(&id).context("lost container")?;
                c.change_network(|mode, target| mode.disconnect(index, target))
            }
        };
        if let Err(e) = result {
            eprintln!("bolt: changing the networks of container {id}: {e:#}");
            return Ok(error(500, &format!("{e:#}")));
        }
        Ok(Http(200, Value::Null))
    }

    fn connect(&mut self, id: &str, request: NetworkRequest) -> Result<()> {
        let mut endpoint = Endpoint::new(request);
        let name = self.jobs.get(id).and_then(|c| c.custom_name.clone());
        self.assign_endpoint(&mut endpoint, name.as_deref())?;
        let c = self.jobs.get_mut(id).context("lost container")?;
        c.change_network(|mode, target| mode.connect(endpoint, target))
    }
}

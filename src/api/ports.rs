//! Opt-in, per-job TCP publishing. Bind only explicit IPv4 localhost
//! addresses. A Docker client asking for all interfaces must get an error.
use super::{networks::DEFAULT, Container};
use crate::network;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{collections::BTreeSet, os::fd::OwnedFd};

const MODE: &str = "bolt-loopback";
const LOCAL: &str = "127.0.0.1";
const MAX_PORTS: usize = 32;

#[derive(Debug, Default)]
pub(super) struct Config {
    loopback: bool,
    project: Option<(String, Vec<String>)>,
    exposed: BTreeSet<u16>,
    requested: Vec<(u16, u16)>,
}

fn target(key: &str) -> Result<u16> {
    let port = network::container_port(key)?;
    ensure!(
        key == format!("{port}/tcp"),
        "expected a TCP port such as 8080/tcp"
    );
    Ok(port)
}

impl Config {
    pub(super) fn parse(body: &Value) -> Result<Option<Box<Self>>> {
        let host = &body["HostConfig"];
        let mode = match &host["NetworkMode"] {
            Value::Null => "default",
            mode => mode.as_str().context("NetworkMode must be a string")?,
        };
        let loopback = mode == MODE;
        let project = if loopback || mode == "none" {
            ensure!(
                body.get("NetworkingConfig").is_none(),
                "built-in modes have no configurable endpoints"
            );
            None
        } else if matches!(mode, "" | "default" | DEFAULT) {
            let aliases = super::networks::endpoint_aliases(body, DEFAULT)?;
            Some((DEFAULT.to_owned(), aliases))
        } else {
            super::networks::validate_project(mode)
                .context("unsupported HostConfig.NetworkMode")?;
            Some((
                mode.to_owned(),
                super::networks::endpoint_aliases(body, mode)?,
            ))
        };
        let exposed = body.get("ExposedPorts");
        let bindings = host.get("PortBindings");
        if !loopback && project.is_none() && exposed.is_none() && bindings.is_none() {
            return Ok(None);
        }
        let mut config = Self {
            loopback,
            project,
            ..Self::default()
        };
        if let Some(value) = exposed {
            for (port, options) in value.as_object().context("expected ExposedPorts object")? {
                ensure!(
                    options.as_object().is_some_and(|v| v.is_empty()),
                    "expected empty exposed port options"
                );
                config.exposed.insert(target(port)?);
            }
        }
        if let Some(value) = bindings {
            for (port, values) in value.as_object().context("expected PortBindings object")? {
                ensure!(
                    loopback || config.project.is_some(),
                    "port publishing requires a private network"
                );
                let target = target(port)?;
                config.exposed.insert(target);
                let values = values.as_array().context("expected port binding array")?;
                ensure!(!values.is_empty(), "missing host port mapping");
                for binding in values {
                    let fields = binding
                        .as_object()
                        .context("expected port binding object")?;
                    ensure!(
                        fields.len() == 2 && binding["HostIp"] == LOCAL,
                        "publish explicitly on 127.0.0.1"
                    );
                    let host = binding["HostPort"]
                        .as_str()
                        .context("HostPort must be a decimal string")?;
                    ensure!(
                        host.bytes().all(|v| v.is_ascii_digit()),
                        "invalid host port"
                    );
                    let host = if host.is_empty() {
                        0
                    } else {
                        host.parse::<u16>().context("invalid host port")?
                    };
                    ensure!(
                        !config
                            .requested
                            .iter()
                            .any(|&(h, t)| h == host && (h != 0 || t == target)),
                        "duplicate port mapping"
                    );
                    ensure!(
                        config.requested.len() < MAX_PORTS,
                        "at most 32 published TCP ports"
                    );
                    config.requested.push((host, target));
                }
            }
        }
        ensure!(
            config.exposed.len() <= MAX_PORTS,
            "at most 32 exposed TCP ports"
        );
        Ok(Some(Box::new(config)))
    }

    pub(super) fn configure(&self, mode: &mut network::Mode) -> Result<()> {
        if self.loopback {
            mode.enable_api_loopback()?;
        } else if let Some((name, aliases)) = &self.project {
            mode.request_project(name, aliases)?;
        }
        Ok(())
    }

    pub(super) fn exposed(&self) -> Value {
        Value::Object(
            self.exposed
                .iter()
                .map(|p| (format!("{p}/tcp"), json!({})))
                .collect(),
        )
    }

    pub(super) fn bindings(&self) -> Value {
        port_map(&self.requested)
    }
}

fn port_map(pairs: &[(u16, u16)]) -> Value {
    let mut output = json!({});
    for &(host, target) in pairs {
        let key = format!("{target}/tcp");
        let row =
            json!({"HostIp":LOCAL,"HostPort":if host==0{String::new()}else{host.to_string()}});
        if let Some(list) = output[&key].as_array_mut() {
            list.push(row);
        } else {
            output[key] = json!([row]);
        }
    }
    output
}

enum Phase {
    Reserved(network::Bindings),
    Serving(network::Session),
}

pub(super) struct Active {
    assigned: Vec<(u16, u16)>,
    phase: Option<Phase>,
}

impl Active {
    pub(super) fn reserve(
        config: Option<&Config>,
        mode: &network::Mode,
    ) -> Result<Option<Box<Self>>> {
        let Some(c) = config.filter(|c| !c.requested.is_empty()) else {
            return Ok(None);
        };
        let bindings = network::bind_api_ports(&c.requested, mode)?;
        Ok(Some(Box::new(Self {
            assigned: bindings.assigned(),
            phase: Some(Phase::Reserved(bindings)),
        })))
    }

    // Only the first successful exec acknowledgement can start a relay.
    // Transfer ownership of the listeners once, and never retry on the host.
    pub(super) fn start(&mut self, pidfd: Option<&OwnedFd>) -> Result<()> {
        let Some(Phase::Reserved(bindings)) = self.phase.take() else {
            anyhow::bail!("port relay already started")
        };
        self.phase = Some(Phase::Serving(
            bindings.start(pidfd.context("publishing requires a pidfd")?)?,
        ));
        Ok(())
    }

    pub(super) fn check(&mut self) -> Result<()> {
        if let Some(Phase::Serving(session)) = &mut self.phase {
            session.check()?;
        }
        Ok(())
    }
}

impl Container {
    pub(super) fn network_mode(&self) -> &str {
        if let Some(name) = self.job.network.api_network() {
            name
        } else if self.options.ports.as_ref().is_some_and(|c| c.loopback) {
            MODE
        } else {
            "none"
        }
    }

    pub(super) fn exposed_ports(&self) -> impl Iterator<Item = &u16> {
        self.options.ports.iter().flat_map(|c| &c.exposed)
    }

    pub(super) fn assigned(&self) -> &[(u16, u16)] {
        self.ports
            .as_ref()
            .map_or(&[], |active| active.assigned.as_slice())
    }

    pub(super) fn port_map(&self) -> Value {
        let mut ports = port_map(self.assigned());
        if let Some(config) = &self.options.ports {
            for &p in &config.exposed {
                let key = format!("{p}/tcp");
                if ports.get(&key).is_none() {
                    ports[key] = Value::Null;
                }
            }
        }
        ports
    }

    pub(super) fn summary_ports(&self) -> Vec<Value> {
        let Some(config) = &self.options.ports else {
            return vec![];
        };
        let mut rows = Vec::new();
        for &port in &config.exposed {
            let before = rows.len();
            for &(host, target) in self.assigned() {
                if target == port {
                    rows.push(
                        json!({"PrivatePort":target,"Type":"tcp","IP":LOCAL,"PublicPort":host}),
                    );
                }
            }
            if before == rows.len() {
                rows.push(json!({"PrivatePort":port,"Type":"tcp"}));
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn publishing_never_widens_or_silently_drops_the_requested_network() {
        let request = |mode: &str, port: &str, host: &str, number: &str| {
            json!({
                "HostConfig":{"NetworkMode":mode,"PortBindings":{port:[{"HostIp":host,"HostPort":number}]}}
            })
        };
        for (mode, port, ip, number) in [
            ("none", "80/tcp", LOCAL, "8080"),
            ("host", "80/tcp", LOCAL, "8080"),
            (MODE, "80/tcp", "0.0.0.0", "8080"),
            (MODE, "80/tcp", "", "8080"),
            (MODE, "80/udp", LOCAL, "80"),
            (MODE, "0/tcp", LOCAL, ""),
            (MODE, "80/tcp", LOCAL, "65536"),
            (MODE, "80/tcp", LOCAL, "+80"),
            (MODE, "80/tcp", LOCAL, "80-90"),
            (MODE, "080/tcp", LOCAL, "0"),
        ] {
            let body = request(mode, port, ip, number);
            assert!(Config::parse(&body).is_err(), "{body}");
        }
        let dynamic = Config::parse(&request(MODE, "80/tcp", LOCAL, ""))
            .unwrap()
            .unwrap();
        assert_eq!(dynamic.requested, [(0, 80)]);
        let both = port_map(&[(8000, 80), (8001, 80)]);
        assert_eq!(both["80/tcp"].as_array().unwrap().len(), 2);
        assert_eq!(both["80/tcp"][1]["HostPort"], "8001");
    }
}

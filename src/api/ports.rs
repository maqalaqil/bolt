//! Publish container ports on the host with Docker's options.
use super::{networks::DEFAULT, Container};
use crate::network::{
    self,
    ports::{self, Assigned, Protocol, Request, MAX},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{collections::BTreeSet, ffi::OsString, net::IpAddr, os::fd::OwnedFd, sync::OnceLock};

const MODE: &str = "bolt-loopback";
const NEEDS_NETWORK: &str = "port publishing requires a private network";

/// Where ports without an address are published. Unset means everywhere, as
/// with Docker.
static PUBLISH_IP: OnceLock<IpAddr> = OnceLock::new();

/// Take `--publish-ip ADDRESS` out of the daemon's options.
pub(super) fn options(
    mut all: impl Iterator<Item = OsString>,
) -> Result<std::vec::IntoIter<OsString>> {
    let mut rest = Vec::new();
    while let Some(option) = all.next() {
        if option != "--publish-ip" {
            rest.push(option);
            continue;
        }
        let text = all.next().and_then(|v| v.into_string().ok());
        let ip = text.and_then(|v| v.parse().ok());
        let ip = ip.context("--publish-ip needs an IP address such as 127.0.0.1")?;
        ensure!(PUBLISH_IP.set(ip).is_ok(), "repeated --publish-ip");
    }
    Ok(rest.into_iter())
}

type Port = (u16, Protocol);

#[derive(Debug, Default)]
pub(super) struct Config {
    loopback: bool,
    share: Option<network::Share>,
    /// Port options that have no effect on the host's network.
    discarded: bool,
    networks: Vec<network::NetworkRequest>,
    /// Network IDs that the client repeated in its endpoints, by network.
    network_ids: Vec<(String, String)>,
    exposed: BTreeSet<Port>,
    requested: Vec<Request>,
    /// The client's bindings, for inspection.
    bindings: Map<String, Value>,
    /// Also publish exposed ports that have no binding of their own.
    all: bool,
}

/// Read one entry of a port list. A missing address means every address.
fn binding(value: &Value, (target, protocol): Port) -> Result<(Request, Value)> {
    let fields = value
        .as_object()
        .context("expected a port binding object")?;
    let field = |name: &str| match fields.get(name) {
        None | Some(Value::Null) => Ok(""),
        Some(text) => text
            .as_str()
            .with_context(|| format!("{name} must be a string")),
    };
    ensure!(
        fields
            .keys()
            .all(|key| key == "HostIp" || key == "HostPort"),
        "unknown port binding option"
    );
    let (ip, port) = (field("HostIp")?, field("HostPort")?);
    let request = Request {
        address: match ip {
            "" => None,
            ip => Some(
                ip.parse()
                    .with_context(|| format!("invalid HostIp {ip:?}"))?,
            ),
        },
        host: match port {
            "" => (0, 0),
            port => ports::range(port).context("invalid HostPort")?,
        },
        target,
        protocol,
    };
    Ok((request, json!({"HostIp":ip,"HostPort":port})))
}

impl Config {
    pub(super) fn network_ids(&self) -> &[(String, String)] {
        &self.network_ids
    }

    pub(super) fn parse(body: &Value) -> Result<Option<Box<Self>>> {
        let host = &body["HostConfig"];
        let mode = match &host["NetworkMode"] {
            Value::Null => "default",
            mode => mode.as_str().context("NetworkMode must be a string")?,
        };
        let loopback = mode == MODE;
        let share = match mode.strip_prefix("container:") {
            Some(other) => Some(network::Share::Container(other.to_owned())),
            None => (mode == "host").then_some(network::Share::Host),
        };
        let networks = if loopback || mode == "none" || share.is_some() {
            ensure!(
                body.get("NetworkingConfig").is_none()
                    && matches!(body["MacAddress"].as_str(), None | Some(""))
                    && super::networks::empty(&host["Links"]),
                "built-in and shared networks have no configurable endpoints"
            );
            Vec::new()
        } else {
            let mode = match mode {
                "" | "default" => DEFAULT,
                mode => mode,
            };
            ensure!(
                super::networks::bridged(mode) && crate::mounts::validate_name(mode).is_ok(),
                "unsupported HostConfig.NetworkMode"
            );
            super::networks::endpoints(body, mode)?
        };
        let exposed = body.get("ExposedPorts");
        let bindings = host.get("PortBindings");
        let all = match &host["PublishAllPorts"] {
            Value::Null => false,
            all => all.as_bool().context("PublishAllPorts must be a boolean")?,
        };
        let network_ids = super::networks::repeated_ids(body);
        let connected = loopback || !networks.is_empty();
        if let Some(share) = share {
            return Self::shared(share, body).map(Some);
        }
        if !connected && exposed.is_none() && bindings.is_none() && !all {
            return Ok(None);
        }
        ensure!(!all || connected, NEEDS_NETWORK);
        let mut config = Self {
            loopback,
            networks,
            network_ids,
            all,
            ..Self::default()
        };
        if let Some(value) = exposed.filter(|v| !v.is_null()) {
            for (port, options) in value.as_object().context("expected ExposedPorts object")? {
                ensure!(
                    options.as_object().is_some_and(|v| v.is_empty()),
                    "expected empty exposed port options"
                );
                let ((first, last), protocol) = ports::services(port)?;
                ensure!(usize::from(last - first) < MAX, "too many exposed ports");
                config
                    .exposed
                    .extend((first..=last).map(|port| (port, protocol)));
            }
        }
        if let Some(value) = bindings.filter(|v| !v.is_null()) {
            for (port, values) in value.as_object().context("expected PortBindings object")? {
                ensure!(connected, NEEDS_NETWORK);
                let target = ports::service(port)?;
                config.exposed.insert(target);
                // Docker publishes a port without bindings on a free port.
                let any = [json!({})];
                let values = match values {
                    Value::Null => &any[..],
                    values => values.as_array().context("expected port binding array")?,
                };
                let values = if values.is_empty() { &any[..] } else { values };
                let mut rows = Vec::new();
                for value in values {
                    let (request, row) = binding(value, target)?;
                    ensure!(
                        config.requested.len() < MAX,
                        "at most {MAX} published ports"
                    );
                    config.requested.push(request);
                    rows.push(row);
                }
                let key = format!("{}/{}", target.0, target.1);
                ensure!(
                    config.bindings.insert(key, Value::Array(rows)).is_none(),
                    "duplicate container port {port}"
                );
            }
        }
        ensure!(config.exposed.len() <= MAX, "at most {MAX} exposed ports");
        Ok(Some(Box::new(config)))
    }

    /// Nothing is published from the network of another. On the host, Docker
    /// drops the options with a warning, and the Docker CLI relies on it.
    fn shared(share: network::Share, body: &Value) -> Result<Box<Self>> {
        let host = &body["HostConfig"];
        let published = host["PublishAllPorts"] == true
            || !super::networks::empty(&host["PortBindings"])
            || !super::networks::empty(&body["ExposedPorts"]);
        let mut config = Self::default();
        if let network::Share::Container(_) = share {
            ensure!(
                !published,
                "conflicting options: port publishing and the container type network mode"
            );
            ensure!(
                matches!(body["Hostname"].as_str(), None | Some("")),
                "conflicting options: hostname and the network mode"
            );
        }
        config.discarded =
            host["PublishAllPorts"] == true || !super::networks::empty(&host["PortBindings"]);
        config.share = Some(share);
        Ok(Box::new(config))
    }

    pub(super) fn warnings(&self) -> &'static [&'static str] {
        if self.discarded {
            &["Published ports are discarded when using host network mode"]
        } else {
            &[]
        }
    }

    pub(super) fn configure(&self, mode: &mut network::Mode) -> Result<()> {
        if let Some(share) = &self.share {
            mode.share(share.clone())?;
        } else if self.loopback {
            mode.enable_api_loopback()?;
        } else if !self.networks.is_empty() {
            mode.request_networks(&self.networks)?;
        }
        Ok(())
    }

    /// The bindings of the client and those that it asked Bolt to add.
    fn requests(&self, mode: &network::Mode) -> Vec<Request> {
        let usual = mode.publish_address().or(PUBLISH_IP.get().copied());
        let mut requests = self.requested.clone();
        for request in &mut requests {
            request.address = request.address.or(usual);
        }
        if self.all {
            let published = |port: &Port| {
                let own = |r: &Request| (r.target, r.protocol) == *port;
                self.requested.iter().any(own)
            };
            let free = self.exposed.iter().filter(|port| !published(port));
            requests.extend(free.map(|&(target, protocol)| Request {
                address: usual,
                host: (0, 0),
                target,
                protocol,
            }));
        }
        requests
    }

    pub(super) fn exposed(&self) -> Value {
        let ports = self.exposed.iter();
        Value::Object(
            ports
                .map(|(port, protocol)| (format!("{port}/{protocol}"), json!({})))
                .collect(),
        )
    }

    pub(super) fn bindings(&self) -> Value {
        Value::Object(self.bindings.clone())
    }

    pub(super) fn all(&self) -> bool {
        self.all
    }
}

fn port_map(assigned: &[Assigned]) -> Value {
    let mut output = json!({});
    for port in assigned {
        let row = json!({
            "HostIp":port.host.ip().to_string(),"HostPort":port.host.port().to_string()
        });
        let key = format!("{}/{}", port.target, port.protocol);
        match output[&key].as_array_mut() {
            Some(rows) => rows.push(row),
            None => output[key] = json!([row]),
        }
    }
    output
}

enum Phase {
    Reserved(network::Bindings),
    Serving(network::Session),
}

pub(super) struct Active {
    assigned: Vec<Assigned>,
    phase: Option<Phase>,
}

impl Active {
    pub(super) fn reserve(
        config: Option<&Config>,
        mode: &network::Mode,
    ) -> Result<Option<Box<Self>>> {
        let requests = config.map(|c| c.requests(mode)).unwrap_or_default();
        let alone = mode.api_network().is_some() && mode.networks().is_empty();
        if requests.is_empty() || alone {
            return Ok(None);
        }
        let bindings = network::bind_api_ports(&requests, mode)?;
        Ok(Some(Box::new(Self {
            assigned: bindings.assigned(),
            phase: Some(Phase::Reserved(bindings)),
        })))
    }

    // Only the first successful exec acknowledgement can start a relay.
    // Transfer ownership of the sockets once, and never retry on the host.
    pub(super) fn start(&mut self, mode: &network::Mode, pidfd: Option<&OwnedFd>) -> Result<()> {
        let Some(Phase::Reserved(bindings)) = self.phase.take() else {
            anyhow::bail!("port relay already started")
        };
        let pidfd = pidfd.context("publishing requires a pidfd")?;
        self.phase = Some(Phase::Serving(bindings.start(mode, pidfd)?));
        Ok(())
    }

    /// Serve the same ports in the container's new main network.
    pub(super) fn renew(&mut self, mode: &network::Mode, pidfd: &OwnedFd) -> Result<()> {
        let request = |a: &Assigned| Request {
            address: Some(a.host.ip()),
            host: (a.host.port(), a.host.port()),
            target: a.target,
            protocol: a.protocol,
        };
        let requests: Vec<Request> = self.assigned.iter().map(request).collect();
        self.phase = None;
        if mode.networks().is_empty() {
            self.assigned.clear();
            return Ok(());
        }
        let bindings = network::bind_api_ports(&requests, mode)?;
        self.phase = Some(Phase::Serving(bindings.start(mode, pidfd)?));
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
        match self.job.network.shared() {
            Some(network::Share::Host) => return "host",
            Some(network::Share::Container(mode)) => return mode,
            None => (),
        }
        if let Some(name) = self.job.network.api_network() {
            name
        } else if self.options.ports.as_ref().is_some_and(|c| c.loopback) {
            MODE
        } else {
            "none"
        }
    }

    /// Connect to a port of this container, published or not. A service on a
    /// bridge has to listen on its network address, as for other containers.
    #[allow(dead_code)] // Local host names will use it.
    pub(super) fn dial(&self, port: u16) -> Result<std::net::TcpStream> {
        ensure!(
            self.child.is_some() && self.exit.get().is_none(),
            "the container is not running"
        );
        let address = match self.job.network.main_address() {
            Some(address) => address,
            None if self.network_mode() == MODE => std::net::Ipv4Addr::LOCALHOST,
            None => anyhow::bail!("the container has no network"),
        };
        let pidfd = self.pidfd.as_ref().context("missing container pidfd")?;
        network::dial(pidfd, std::net::SocketAddrV4::new(address, port))
    }

    pub(super) fn exposed_ports(&self) -> impl Iterator<Item = &Port> {
        self.options.ports.iter().flat_map(|c| &c.exposed)
    }

    pub(super) fn assigned(&self) -> &[Assigned] {
        self.ports
            .as_ref()
            .map_or(&[], |active| active.assigned.as_slice())
    }

    pub(super) fn port_map(&self) -> Value {
        let mut ports = port_map(self.assigned());
        for (port, protocol) in self.exposed_ports() {
            let key = format!("{port}/{protocol}");
            if ports.get(&key).is_none() {
                ports[key] = Value::Null;
            }
        }
        ports
    }

    pub(super) fn summary_ports(&self) -> Vec<Value> {
        let mut rows = Vec::new();
        for &(port, protocol) in self.exposed_ports() {
            let before = rows.len();
            let own = |a: &&Assigned| (a.target, a.protocol) == (port, protocol);
            for assigned in self.assigned().iter().filter(own) {
                rows.push(json!({
                    "PrivatePort":port,"Type":protocol.to_string(),
                    "IP":assigned.host.ip().to_string(),"PublicPort":assigned.host.port()
                }));
            }
            if before == rows.len() {
                rows.push(json!({"PrivatePort":port,"Type":protocol.to_string()}));
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn request(mode: &str, port: &str, bindings: Value) -> Value {
        json!({"HostConfig":{"NetworkMode":mode,"PortBindings":{port:bindings}}})
    }

    #[test]
    fn bindings_keep_the_requested_address_port_and_protocol() {
        let parse = |port: &str, binding: Value| {
            let body = request("bridge", port, json!([binding]));
            Config::parse(&body).unwrap().unwrap().requested[0]
        };
        let anywhere = Request {
            address: None,
            host: (8080, 8080),
            target: 80,
            protocol: Protocol::Tcp,
        };
        // Clients omit the address in three ways.
        for ip in [json!({}), json!({"HostIp":""}), json!({"HostIp":null})] {
            let mut body = ip;
            body["HostPort"] = json!("8080");
            assert_eq!(parse("80/tcp", body.clone()), anywhere);
            assert_eq!(parse("80", body), anywhere);
        }
        let local = parse(
            "53/udp",
            json!({"HostIp":"127.0.0.1","HostPort":"5000-5010"}),
        );
        assert_eq!(local.address, Some(Ipv4Addr::LOCALHOST.into()));
        assert_eq!((local.host, local.target), ((5000, 5010), 53));
        assert_eq!(local.protocol, Protocol::Udp);
        for empty in [
            json!([]),
            Value::Null,
            json!([{}]),
            json!([{"HostPort":"0"}]),
        ] {
            let config = Config::parse(&request("bridge", "80/tcp", empty)).unwrap();
            assert_eq!(config.unwrap().requested[0].host, (0, 0));
        }
    }

    #[test]
    fn publishing_never_silently_drops_an_option() {
        let row = |ip: &str, port: &str| json!([{"HostIp":ip,"HostPort":port}]);
        for (mode, port, bindings) in [
            ("none", "80/tcp", row("", "8080")),
            ("container:web", "80/tcp", row("", "8080")),
            (MODE, "0/tcp", row("", "")),
            (MODE, "80/sctp", row("", "80")),
            (MODE, "80-81/tcp", row("", "80")),
            (MODE, "80/tcp", row("localhost", "80")),
            (MODE, "80/tcp", row("", "65536")),
            (MODE, "80/tcp", row("", "+80")),
            (MODE, "80/tcp", row("", "90-80")),
            (MODE, "80/tcp", json!([{"HostPort":80}])),
            (MODE, "80/tcp", json!([{"HostPort":"80","Scope":"x"}])),
            (MODE, "80/tcp", json!({})),
        ] {
            let body = request(mode, port, bindings);
            assert!(Config::parse(&body).is_err(), "{body}");
        }
        let offline = json!({"HostConfig":{"NetworkMode":"none","PublishAllPorts":true}});
        assert!(Config::parse(&offline).is_err());
        // Docker starts such a container and says that the port has no effect.
        let shared = Config::parse(&request("host", "80/tcp", row("", "8080")));
        assert_eq!(shared.unwrap().unwrap().warnings().len(), 1);
    }

    #[test]
    fn publish_all_adds_only_exposed_ports_without_a_binding() {
        let body = json!({
            "ExposedPorts":{"80/tcp":{},"53/udp":{}},
            "HostConfig":{
                "NetworkMode":MODE,"PublishAllPorts":true,
                "PortBindings":{"80/tcp":[{"HostPort":"8080"}]}
            }
        });
        let requests = Config::parse(&body).unwrap().unwrap();
        let requests = requests.requests(&network::Mode::default());
        assert_eq!(requests.len(), 2);
        assert_eq!((requests[0].target, requests[0].host.0), (80, 8080));
        assert_eq!((requests[1].target, requests[1].host.0), (53, 0));
    }

    #[test]
    fn several_addresses_of_one_port_are_listed_together() {
        let assigned = |host: &str| Assigned {
            host: host.parse().unwrap(),
            target: 80,
            protocol: Protocol::Tcp,
        };
        let both = port_map(&[assigned("0.0.0.0:8000"), assigned("[::]:8000")]);
        assert_eq!(
            both["80/tcp"],
            json!([{"HostIp":"0.0.0.0","HostPort":"8000"},{"HostIp":"::","HostPort":"8000"}])
        );
    }
}
